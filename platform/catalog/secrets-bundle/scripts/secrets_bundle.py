#!/usr/bin/env python3
"""Pack / apply / daily-watch an encrypted secrets+state bundle for Mac-to-Mac restore."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import signal
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import time
from datetime import date, datetime, timezone
from pathlib import Path
from typing import Any
from xml.sax.saxutils import escape


SKILL_DIR = Path(__file__).resolve().parents[1]
DEFAULT_MANIFEST = SKILL_DIR / "manifest.json"
BUNDLE_FORMAT = 1
OPENSSL_ITERS = "600000"
WATCH_STATE_VERSION = 1
LAUNCH_AGENT_LABEL = "local.secrets-bundle.daily-check"
DEFAULT_SCHEDULE_HOUR = 9
DEFAULT_SCHEDULE_MINUTE = 30
DEFAULT_RETENTION_DAYS = 3
DIR_SKIP_NAMES = frozenset({".DS_Store", ".git", ".gitignore"})
# Relative to $HOME — only present when iCloud Drive is actually mounted.
ICLOUD_DRIVE_REL = Path("Library") / "Mobile Documents" / "com~apple~CloudDocs"
ICLOUD_BUNDLE_DIRNAME = "secrets-bundle"
ICLOUD_LATEST_NAME = "secrets-bundle-latest.tar.gz.enc"
DEFAULT_KEYCHAIN_SERVICE = "secrets-bundle"
# Daily: secrets-bundle-YYYYMMDD.tar.gz.enc
# Manual/watch: secrets-bundle-YYYYMMDD-HHMMSS.tar.gz.enc
PACK_NAME_RE = re.compile(
    r"^secrets-bundle-(\d{8})(?:-\d{6})?\.tar\.gz\.enc$"
)
ICLOUD_PACK_NAME_RE = re.compile(
    r"^(?:secrets-bundle-latest\.tar\.gz\.enc|"
    r"secrets-bundle-\d{8}(?:-\d{6})?\.tar\.gz\.enc)$"
)


class BundleError(Exception):
    pass


def _utc_stamp() -> str:
    return datetime.now(timezone.utc).strftime("%Y%m%d-%H%M%S")


def _local_stamp() -> str:
    return datetime.now().strftime("%Y%m%d-%H%M%S")


def _load_manifest(path: Path) -> dict[str, Any]:
    data = json.loads(path.read_text(encoding="utf-8"))
    if int(data.get("version", 0)) != 1:
        raise BundleError(f"unsupported manifest version: {data.get('version')}")
    if not isinstance(data.get("entries"), list) or not data["entries"]:
        raise BundleError("manifest.entries must be a non-empty list")
    return data


def _home(explicit: str | None) -> Path:
    return Path(explicit).expanduser().resolve() if explicit else Path.home()


def _rel_path(entry_path: str) -> Path:
    raw = entry_path.strip().lstrip("/")
    if raw.startswith("~"):
        raise BundleError(f"manifest path must be relative to HOME, got {entry_path!r}")
    parts = Path(raw).parts
    if ".." in parts or parts[:1] == ("/",):
        raise BundleError(f"unsafe manifest path: {entry_path!r}")
    return Path(*parts)


def _parse_mode(mode: str | int | None, default: int = 0o600) -> int:
    if mode is None:
        return default
    if isinstance(mode, int):
        return mode
    text = str(mode).strip()
    if text.startswith("0o"):
        return int(text, 8)
    if text.startswith("0") and text.isdigit():
        return int(text, 8)
    return int(text, 8)


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def _state_path(home: Path) -> Path:
    return home / ".cache" / "secrets-bundle" / "watch-state.json"


def _log_path(home: Path) -> Path:
    return home / "Library" / "Logs" / "secrets-bundle-daily.log"


def _plist_path(home: Path) -> Path:
    return home / "Library" / "LaunchAgents" / f"{LAUNCH_AGENT_LABEL}.plist"


def iter_dir_files(root: Path) -> list[Path]:
    """Regular files under root, sorted; skip junk names; refuse symlinks."""
    if not root.is_dir():
        return []
    out: list[Path] = []
    for path in sorted(root.rglob("*")):
        rel_parts = path.relative_to(root).parts
        if path.name in DIR_SKIP_NAMES or any(part in DIR_SKIP_NAMES for part in rel_parts):
            continue
        if path.is_symlink():
            raise BundleError(f"refusing to pack symlink under dir: {path}")
        if path.is_file():
            out.append(path)
    return out


def fingerprint_entry(path: Path, *, kind: str = "file") -> dict[str, Any] | None:
    if kind == "dir":
        return None  # dirs expand to per-file fingerprints in collect_fingerprints
    if not path.is_file():
        return None
    st = path.stat()
    if kind == "sqlite":
        # Hash a consistent online backup, not the live main DB bytes (WAL noise).
        with tempfile.TemporaryDirectory(prefix="secrets-bundle-fp-") as tmp:
            snap = Path(tmp) / "snap.db"
            _copy_sqlite_snapshot(path, snap)
            digest = _sha256_file(snap)
            size = snap.stat().st_size
        return {
            "sha256": digest,
            "size": size,
            "mtime_ns": getattr(st, "st_mtime_ns", int(st.st_mtime * 1_000_000_000)),
            "kind": "sqlite",
        }
    return {
        "sha256": _sha256_file(path),
        "size": st.st_size,
        "mtime_ns": getattr(st, "st_mtime_ns", int(st.st_mtime * 1_000_000_000)),
        "kind": "file",
    }


def collect_fingerprints(manifest: dict[str, Any], home: Path) -> dict[str, dict[str, Any]]:
    out: dict[str, dict[str, Any]] = {}
    for entry in manifest["entries"]:
        rel = _rel_path(entry["path"])
        kind = entry.get("kind") or "file"
        src = home / rel
        if kind == "dir":
            if not src.is_dir():
                continue
            for path in iter_dir_files(src):
                file_rel = path.relative_to(home).as_posix()
                fp = fingerprint_entry(path, kind="file")
                if fp is not None:
                    out[file_rel] = fp
            continue
        fp = fingerprint_entry(src, kind=kind)
        if fp is not None:
            out[rel.as_posix()] = fp
    return out


def _restore_kind(meta: dict[str, Any], entry: dict[str, Any]) -> str:
    """Packed file kind wins; dir allowlist entries restore as plain files."""
    kind = meta.get("kind") or entry.get("kind") or "file"
    if kind == "dir":
        return "file"
    return str(kind)


def build_allowlist(manifest: dict[str, Any]) -> tuple[dict[str, dict[str, Any]], list[tuple[str, dict[str, Any]]]]:
    """Exact path → entry, plus ordered (prefix/, entry) for kind=dir."""
    exact: dict[str, dict[str, Any]] = {}
    dirs: list[tuple[str, dict[str, Any]]] = []
    for entry in manifest["entries"]:
        rel = _rel_path(entry["path"]).as_posix()
        kind = entry.get("kind") or "file"
        if kind == "dir":
            dirs.append((rel.rstrip("/") + "/", entry))
        else:
            exact[rel] = entry
    dirs.sort(key=lambda item: len(item[0]), reverse=True)
    return exact, dirs


def resolve_allowlist_entry(
    rel_s: str,
    exact: dict[str, dict[str, Any]],
    dirs: list[tuple[str, dict[str, Any]]],
) -> dict[str, Any] | None:
    if rel_s in exact:
        return exact[rel_s]
    for prefix, entry in dirs:
        if rel_s.startswith(prefix):
            rest = rel_s[len(prefix) :]
            if not rest or ".." in Path(rest).parts:
                return None
            return entry
    return None


def load_watch_state(home: Path) -> dict[str, Any] | None:
    path = _state_path(home)
    if not path.is_file():
        return None
    data = json.loads(path.read_text(encoding="utf-8"))
    if int(data.get("version", 0)) != WATCH_STATE_VERSION:
        raise BundleError(f"unsupported watch-state version: {data.get('version')}")
    return data


def save_watch_state(home: Path, files: dict[str, dict[str, Any]]) -> Path:
    path = _state_path(home)
    path.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "version": WATCH_STATE_VERSION,
        "updated_at": datetime.now(timezone.utc).isoformat(),
        "files": files,
    }
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    os.chmod(tmp, 0o600)
    os.replace(tmp, path)
    os.chmod(path, 0o600)
    return path


def diff_watch_state(
    current: dict[str, dict[str, Any]],
    baseline: dict[str, dict[str, Any]] | None,
) -> dict[str, list[str]]:
    baseline_files = (baseline or {}).get("files") or {}
    changed: list[str] = []
    added: list[str] = []
    removed: list[str] = []
    for path, fp in sorted(current.items()):
        old = baseline_files.get(path)
        if old is None:
            added.append(path)
        elif old.get("sha256") != fp.get("sha256"):
            changed.append(path)
    for path in sorted(baseline_files):
        if path not in current:
            removed.append(path)
    return {"changed": changed, "added": added, "removed": removed}


def _writer_matchers(
    writer: dict[str, Any],
) -> tuple[set[str], list[re.Pattern[str]]]:
    basenames = {str(x) for x in (writer.get("exec_basenames") or []) if x}
    patterns = [re.compile(expr) for expr in (writer.get("match_regexes") or []) if expr]
    # Legacy substrings: keep as regex literals for old manifests, but they are unsafe
    # if they are bare path fragments — prefer exec_basenames going forward.
    for needle in writer.get("substrings") or []:
        if needle:
            patterns.append(re.compile(re.escape(str(needle))))
    return basenames, patterns


def _command_exec_basename(cmd: str) -> str:
    first = cmd.split(None, 1)[0]
    return Path(first).name


def detect_writer_processes(manifest: dict[str, Any]) -> list[dict[str, str]]:
    """Match writers by executable basename (argv0) or explicit safe regexes.

    Intentionally does **not** match a bare repo path like `.../Codes/cc-switch` in
    another process's arguments — that previously caused false SIGTERM/SIGKILL.
    """
    hits: list[dict[str, str]] = []
    try:
        out = subprocess.check_output(["ps", "-ax", "-o", "pid=,command="], text=True)
    except (subprocess.CalledProcessError, FileNotFoundError):
        return hits
    writers = manifest.get("writers") or []
    compiled = [
        (w.get("label") or "writer", *_writer_matchers(w)) for w in writers
    ]
    my_pid = str(os.getpid())
    for line in out.splitlines():
        line = line.strip()
        if not line:
            continue
        parts = line.split(None, 1)
        if len(parts) < 2:
            continue
        pid, cmd = parts[0], parts[1]
        if pid == my_pid:
            continue
        if "secrets_bundle.py" in cmd or "secrets-bundle-" in cmd:
            continue
        base = _command_exec_basename(cmd)
        for label, basenames, patterns in compiled:
            if base in basenames or any(p.search(cmd) for p in patterns):
                hits.append({"label": label, "pid": pid, "cmd": cmd})
                break
    seen: set[str] = set()
    uniq: list[dict[str, str]] = []
    for item in hits:
        key = item["pid"]
        if key not in seen:
            seen.add(key)
            uniq.append(item)
    return uniq


def detect_writers(manifest: dict[str, Any]) -> list[str]:
    return [f"{h['label']} (pid {h['pid']})" for h in detect_writer_processes(manifest)]


def _require_quiet(manifest: dict[str, Any], force: bool) -> None:
    hits = detect_writers(manifest)
    if not hits:
        return
    msg = "writers still running:\n  - " + "\n  - ".join(hits)
    if force:
        print(f"WARNING: {msg}\ncontinuing because --force", file=sys.stderr)
        return
    raise BundleError(msg + "\nQuit them, or pass --force (SQLite may be inconsistent).")


def quit_writers(manifest: dict[str, Any], *, timeout_sec: float = 15.0) -> list[str]:
    """Best-effort quit of known writers. Returns human-readable actions taken."""
    actions: list[str] = []
    # Prefer Apple Event quit for the GUI app (macOS only).
    if shutil.which("osascript"):
        gui = subprocess.run(
            ["osascript", "-e", 'tell application "System Events" to (name of processes)'],
            capture_output=True,
            text=True,
        )
        if gui.returncode == 0 and "CC Switch" in gui.stdout:
            subprocess.run(
                ["osascript", "-e", 'tell application "CC Switch" to quit'],
                capture_output=True,
                text=True,
            )
            actions.append("osascript quit CC Switch")

    procs = detect_writer_processes(manifest)
    for item in procs:
        try:
            pid = int(item["pid"])
        except ValueError:
            continue
        try:
            os.kill(pid, signal.SIGTERM)
            actions.append(f"SIGTERM {item['label']} pid={pid}")
        except ProcessLookupError:
            continue
        except PermissionError:
            actions.append(f"permission denied SIGTERM pid={pid}")

    deadline = time.time() + timeout_sec
    while time.time() < deadline:
        if not detect_writer_processes(manifest):
            break
        time.sleep(0.4)

    leftover = detect_writer_processes(manifest)
    for item in leftover:
        try:
            pid = int(item["pid"])
            os.kill(pid, signal.SIGKILL)
            actions.append(f"SIGKILL {item['label']} pid={pid}")
        except (ProcessLookupError, PermissionError, ValueError):
            continue
    return actions


def _copy_sqlite_snapshot(src: Path, dst: Path) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    if dst.exists():
        dst.unlink()
    src_conn = sqlite3.connect(f"file:{src}?mode=ro", uri=True)
    try:
        dst_conn = sqlite3.connect(str(dst))
        try:
            src_conn.backup(dst_conn)
            dst_conn.commit()
        finally:
            dst_conn.close()
    finally:
        src_conn.close()


def _copy_entry(src: Path, dst: Path, kind: str) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    if kind == "sqlite":
        _copy_sqlite_snapshot(src, dst)
        return
    if src.is_symlink():
        raise BundleError(f"refusing to pack symlink: {src}")
    if not src.is_file():
        raise BundleError(f"not a regular file: {src}")
    shutil.copy2(src, dst)


def _split_text_lines(text: str) -> list[str]:
    if not text:
        return []
    body = text[:-1] if text.endswith("\n") else text
    if not body:
        return []
    return body.split("\n")


def merge_line_files(bundle_text: str, existing_text: str | None) -> str:
    """Union merge for known_hosts-style files: keep local lines, append new bundle lines.

    Exact-line dedupe. Does not replace an existing host key with a different key from
    the bundle (local wins on conflict of host+keytype marker when lines differ).
    """
    existing_lines = _split_text_lines(existing_text or "")
    bundle_lines = _split_text_lines(bundle_text)
    seen = set(existing_lines)
    host_keytypes: set[tuple[str, str]] = set()
    for line in existing_lines:
        parts = line.split()
        if len(parts) >= 2 and not line.lstrip().startswith("#"):
            host_keytypes.add((parts[0], parts[1]))

    out = list(existing_lines)
    for line in bundle_lines:
        if line in seen:
            continue
        parts = line.split()
        if len(parts) >= 2 and not line.lstrip().startswith("#"):
            marker = (parts[0], parts[1])
            if marker in host_keytypes:
                # Local already has this host+type with a different key — keep local.
                continue
            host_keytypes.add(marker)
        out.append(line)
        seen.add(line)
    if not out:
        return ""
    return "\n".join(out) + "\n"


def _restore_entry(
    src: Path,
    dst: Path,
    *,
    kind: str,
    mode: int,
    backup_root: Path,
    rel: Path,
) -> str:
    """Restore one allowlisted path. Returns action label (overwrite|merge|create)."""
    if dst.exists() or dst.is_symlink():
        bak = backup_root / rel
        bak.parent.mkdir(parents=True, exist_ok=True)
        if dst.is_symlink() or dst.is_file():
            shutil.copy2(dst, bak, follow_symlinks=True)
        else:
            raise BundleError(f"refusing to replace non-file destination: {dst}")

    dst.parent.mkdir(parents=True, exist_ok=True)
    tmp_dst = dst.with_name(dst.name + f".secrets-bundle.tmp.{os.getpid()}")

    if kind == "merge-lines":
        bundle_text = src.read_text(encoding="utf-8")
        existing = dst.read_text(encoding="utf-8") if dst.is_file() else None
        merged = merge_line_files(bundle_text, existing)
        tmp_dst.write_text(merged, encoding="utf-8")
        action = "merge" if existing is not None else "create"
    else:
        shutil.copy2(src, tmp_dst)
        action = "overwrite" if (dst.exists() or dst.is_symlink()) else "create"

    os.chmod(tmp_dst, mode)
    os.replace(tmp_dst, dst)
    os.chmod(dst, mode)
    return action


def _as_escape(text: str) -> str:
    return text.replace("\\", "\\\\").replace('"', '\\"')


def _notify(title: str, message: str) -> None:
    if shutil.which("terminal-notifier"):
        subprocess.run(
            [
                "terminal-notifier",
                "-title",
                title,
                "-message",
                message,
                "-group",
                "secrets-bundle",
            ],
            capture_output=True,
            text=True,
        )
        return
    if not shutil.which("osascript"):
        # Linux CI / headless: notification is best-effort only.
        print(f"notify: {title}: {message}")
        return
    subprocess.run(
        [
            "osascript",
            "-e",
            f'display notification "{_as_escape(message)}" with title "{_as_escape(title)}"',
        ],
        capture_output=True,
        text=True,
    )


def _dialog_confirm(changed_paths: list[str]) -> bool:
    if os.environ.get("SECRETS_BUNDLE_ASSUME_YES") == "1":
        return True
    preview = ", ".join(changed_paths[:6])
    if len(changed_paths) > 6:
        preview += f" …(+{len(changed_paths) - 6})"
    body = (
        f"白名单有 {len(changed_paths)} 处更新：{preview}\n\n"
        "确认后将退出 CC Switch / grok / codex / agy，并打包到桌面。"
    )
    script = (
        f'display dialog "{_as_escape(body)}" buttons {{"稍后", "打包"}} '
        f'default button "打包" cancel button "稍后" with title "secrets-bundle"'
    )
    proc = subprocess.run(["osascript", "-e", script], capture_output=True, text=True)
    return proc.returncode == 0


def keychain_service_name() -> str:
    return os.environ.get("SECRETS_BUNDLE_KEYCHAIN_SERVICE") or DEFAULT_KEYCHAIN_SERVICE


def keychain_account_name() -> str:
    env = os.environ.get("SECRETS_BUNDLE_KEYCHAIN_ACCOUNT")
    if env:
        return env
    import getpass

    return getpass.getuser()


def read_keychain_passphrase(
    *,
    service: str | None = None,
    account: str | None = None,
) -> str | None:
    """Read pack passphrase from macOS login keychain. Never prints the secret.

    Returns None when the item is missing or `security` is unavailable. Does not
    (and cannot) read the OS login password — only a dedicated keychain item.
    """
    if sys.platform != "darwin":
        return None
    if not shutil.which("security"):
        return None
    svc = service or keychain_service_name()
    acct = account or keychain_account_name()
    proc = subprocess.run(
        ["security", "find-generic-password", "-s", svc, "-a", acct, "-w"],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        return None
    # stdout is the secret plus a trailing newline from `security -w`.
    phrase = proc.stdout[:-1] if proc.stdout.endswith("\n") else proc.stdout
    return phrase or None


def keychain_item_present(
    *,
    service: str | None = None,
    account: str | None = None,
) -> bool:
    """True when the generic-password item exists (does not print the secret)."""
    if sys.platform != "darwin" or not shutil.which("security"):
        return False
    svc = service or keychain_service_name()
    acct = account or keychain_account_name()
    proc = subprocess.run(
        ["security", "find-generic-password", "-s", svc, "-a", acct],
        capture_output=True,
        text=True,
    )
    return proc.returncode == 0


def store_keychain_passphrase(
    phrase: str,
    *,
    service: str | None = None,
    account: str | None = None,
) -> None:
    """Create/update the keychain item. Never prints the secret."""
    if not phrase:
        raise BundleError("empty passphrase")
    if sys.platform != "darwin":
        raise BundleError("keychain passphrase storage requires macOS")
    if not shutil.which("security"):
        raise BundleError("`security` CLI not found")
    svc = service or keychain_service_name()
    acct = account or keychain_account_name()
    # Allow /usr/bin/security so LaunchAgent/`daily` can read without a UI prompt.
    cmd = [
        "security",
        "add-generic-password",
        "-U",
        "-s",
        svc,
        "-a",
        acct,
        "-w",
        phrase,
        "-T",
        "/usr/bin/security",
    ]
    proc = subprocess.run(cmd, capture_output=True, text=True)
    if proc.returncode != 0:
        err = (proc.stderr or proc.stdout or "").strip() or f"exit {proc.returncode}"
        raise BundleError(f"keychain store failed: {err}")


def delete_keychain_passphrase(
    *,
    service: str | None = None,
    account: str | None = None,
) -> bool:
    """Delete the keychain item. Returns False if it was already absent."""
    if sys.platform != "darwin" or not shutil.which("security"):
        return False
    svc = service or keychain_service_name()
    acct = account or keychain_account_name()
    proc = subprocess.run(
        ["security", "delete-generic-password", "-s", svc, "-a", acct],
        capture_output=True,
        text=True,
    )
    return proc.returncode == 0


def _passphrase_from_env() -> str | None:
    if "SECRETS_BUNDLE_PASSPHRASE" not in os.environ:
        return None
    env = os.environ["SECRETS_BUNDLE_PASSPHRASE"]
    if not env:
        raise BundleError("SECRETS_BUNDLE_PASSPHRASE is empty")
    return env


def _dialog_passphrase_prompt() -> str:
    script = (
        'display dialog "输入 secrets-bundle 打包口令" default answer "" with hidden answer '
        'buttons {"取消", "确定"} default button "确定" cancel button "取消" '
        'with title "secrets-bundle"'
    )
    proc = subprocess.run(["osascript", "-e", script], capture_output=True, text=True)
    if proc.returncode != 0:
        raise BundleError("passphrase dialog cancelled")
    for line in proc.stdout.splitlines():
        if "text returned:" in line:
            return line.split("text returned:", 1)[1].strip()
    raise BundleError("passphrase dialog returned no text")


def _dialog_passphrase() -> str:
    env = _passphrase_from_env()
    if env is not None:
        return env
    kc = read_keychain_passphrase()
    if kc is not None:
        return kc
    return _dialog_passphrase_prompt()


def _read_passphrase(explicit: str | None, *, confirm: bool = True) -> str:
    if explicit is not None:
        if not explicit:
            raise BundleError("empty passphrase")
        return explicit
    env = _passphrase_from_env()
    if env is not None:
        return env
    kc = read_keychain_passphrase()
    if kc is not None:
        return kc
    import getpass

    a = getpass.getpass("Bundle passphrase: ")
    if confirm:
        b = getpass.getpass("Confirm passphrase: ")
        if a != b:
            raise BundleError("passphrase mismatch")
    if not a:
        raise BundleError("empty passphrase")
    return a


def _openssl_encrypt(src: Path, dst: Path, passphrase: str) -> None:
    cmd = [
        "openssl",
        "enc",
        "-aes-256-cbc",
        "-pbkdf2",
        "-iter",
        OPENSSL_ITERS,
        "-salt",
        "-in",
        str(src),
        "-out",
        str(dst),
        "-pass",
        "stdin",
    ]
    proc = subprocess.run(cmd, input=passphrase.encode("utf-8"), capture_output=True)
    if proc.returncode != 0:
        err = proc.stderr.decode("utf-8", errors="replace").strip()
        raise BundleError(f"openssl encrypt failed: {err or proc.returncode}")


def _openssl_decrypt(src: Path, dst: Path, passphrase: str) -> None:
    cmd = [
        "openssl",
        "enc",
        "-d",
        "-aes-256-cbc",
        "-pbkdf2",
        "-iter",
        OPENSSL_ITERS,
        "-in",
        str(src),
        "-out",
        str(dst),
        "-pass",
        "stdin",
    ]
    proc = subprocess.run(cmd, input=passphrase.encode("utf-8"), capture_output=True)
    if proc.returncode != 0:
        err = proc.stderr.decode("utf-8", errors="replace").strip()
        raise BundleError(f"openssl decrypt failed (bad passphrase?): {err or proc.returncode}")


def cmd_list(manifest: dict[str, Any], home: Path) -> int:
    for entry in manifest["entries"]:
        rel = _rel_path(entry["path"])
        path = home / rel
        kind = entry.get("kind") or "file"
        if kind == "dir":
            if path.is_dir():
                n = len(iter_dir_files(path))
                status = f"dir:{n}"
            else:
                status = "missing"
        else:
            status = "present" if path.is_file() else "missing"
        req = "required" if entry.get("required") else "optional"
        print(f"{status:8} {req:8} {rel}")
    return 0


def cmd_baseline(manifest: dict[str, Any], home: Path) -> int:
    files = collect_fingerprints(manifest, home)
    path = save_watch_state(home, files)
    print(f"baseline saved ({len(files)} files) → {path}")
    return 0


def cmd_check(manifest: dict[str, Any], home: Path, *, as_json: bool) -> int:
    current = collect_fingerprints(manifest, home)
    baseline = load_watch_state(home)
    diff = diff_watch_state(current, baseline)
    dirty = bool(diff["changed"] or diff["added"] or diff["removed"])
    payload = {
        "dirty": dirty,
        "has_baseline": baseline is not None,
        **diff,
        "current_count": len(current),
    }
    if as_json:
        print(json.dumps(payload, indent=2, ensure_ascii=False))
    else:
        if baseline is None:
            print("no baseline (run: secrets_bundle.py baseline)")
        if not dirty:
            print("clean: whitelist unchanged since baseline")
        else:
            for label in ("changed", "added", "removed"):
                for item in diff[label]:
                    print(f"{label:8} {item}")
    return 1 if dirty else 0


def cmd_pack(
    manifest: dict[str, Any],
    home: Path,
    output: Path,
    passphrase: str | None,
    force: bool,
    *,
    update_baseline: bool = True,
    sync_icloud: bool = True,
    icloud_dir: Path | None = None,
) -> int:
    _require_quiet(manifest, force=force)
    phrase = _read_passphrase(passphrase)
    output = output.expanduser()
    if output.exists():
        raise BundleError(f"refusing to overwrite existing file: {output}")
    output.parent.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="secrets-bundle-pack-") as tmp:
        tmp_path = Path(tmp)
        payload = tmp_path / "payload"
        payload.mkdir()
        files_meta: list[dict[str, Any]] = []
        missing_required: list[str] = []
        skipped: list[str] = []

        for entry in manifest["entries"]:
            rel = _rel_path(entry["path"])
            src = home / rel
            required = bool(entry.get("required"))
            kind = entry.get("kind") or "file"
            default_mode = _parse_mode(entry.get("mode"))
            if not src.exists():
                if required:
                    missing_required.append(str(rel))
                else:
                    skipped.append(str(rel))
                continue
            if kind == "dir":
                if not src.is_dir():
                    raise BundleError(f"manifest kind=dir but not a directory: {rel}")
                children = iter_dir_files(src)
                if not children:
                    if required:
                        missing_required.append(str(rel))
                    else:
                        skipped.append(f"{rel} (empty)")
                    continue
                for child in children:
                    file_rel = child.relative_to(home)
                    # Keep child under the declared dir root.
                    try:
                        file_rel.relative_to(rel)
                    except ValueError as exc:
                        raise BundleError(f"dir child escaped root {rel}: {file_rel}") from exc
                    dst = payload / file_rel
                    _copy_entry(child, dst, kind="file")
                    mode = child.stat().st_mode & 0o777
                    if mode == 0:
                        mode = default_mode
                    os.chmod(dst, mode)
                    files_meta.append(
                        {
                            "path": file_rel.as_posix(),
                            "sha256": _sha256_file(dst),
                            "mode": oct(mode),
                            "size": dst.stat().st_size,
                            "kind": "file",
                            "from_dir": rel.as_posix(),
                        }
                    )
                continue

            dst = payload / rel
            _copy_entry(src, dst, kind=kind)
            os.chmod(dst, default_mode)
            files_meta.append(
                {
                    "path": rel.as_posix(),
                    "sha256": _sha256_file(dst),
                    "mode": oct(default_mode),
                    "size": dst.stat().st_size,
                    "kind": kind,
                }
            )

        if missing_required:
            raise BundleError("missing required paths:\n  - " + "\n  - ".join(missing_required))
        if not files_meta:
            raise BundleError("nothing to pack")

        index = {
            "format": BUNDLE_FORMAT,
            "created_at": datetime.now(timezone.utc).isoformat(),
            "source_home": str(home),
            "hostname": os.uname().nodename,
            "files": files_meta,
            "skipped_optional": skipped,
        }
        (payload / "BUNDLE.json").write_text(
            json.dumps(index, indent=2, ensure_ascii=False) + "\n",
            encoding="utf-8",
        )

        tar_path = tmp_path / "bundle.tar.gz"
        with tarfile.open(tar_path, "w:gz") as tar:
            tar.add(payload, arcname="payload")

        enc_tmp = tmp_path / "bundle.tar.gz.enc"
        _openssl_encrypt(tar_path, enc_tmp, phrase)
        shutil.move(str(enc_tmp), str(output))
        os.chmod(output, 0o600)

    if update_baseline:
        save_watch_state(home, collect_fingerprints(manifest, home))

    print(f"packed {len(files_meta)} files → {output}")
    if skipped:
        print("skipped optional missing:")
        for item in skipped:
            print(f"  - {item}")
    if sync_icloud:
        sync_pack_to_icloud(output, home, icloud_dir=icloud_dir, required=False)
    print("AirDrop the .enc file, then on the other Mac:")
    print(f"  python3 {SKILL_DIR / 'scripts' / 'secrets_bundle.py'} apply --input <file.enc>")
    return 0


def _safe_extract(tar: tarfile.TarFile, dest: Path) -> None:
    dest = dest.resolve()
    for member in tar.getmembers():
        name = member.name
        if name.startswith("/") or ".." in Path(name).parts:
            raise BundleError(f"unsafe tar member: {name}")
        target = (dest / name).resolve()
        if dest not in target.parents and target != dest:
            raise BundleError(f"tar member escapes destination: {name}")
    try:
        tar.extractall(dest, filter="data")
    except TypeError:
        tar.extractall(dest)


def cmd_apply(
    manifest: dict[str, Any],
    home: Path,
    input_path: Path,
    passphrase: str | None,
    force: bool,
    dry_run: bool,
) -> int:
    _require_quiet(manifest, force=force)
    phrase = _read_passphrase(passphrase, confirm=False)
    input_path = input_path.expanduser().resolve()
    if not input_path.is_file():
        raise BundleError(f"input not found: {input_path}")

    exact, dir_prefixes = build_allowlist(manifest)

    with tempfile.TemporaryDirectory(prefix="secrets-bundle-apply-") as tmp:
        tmp_path = Path(tmp)
        tar_path = tmp_path / "bundle.tar.gz"
        _openssl_decrypt(input_path, tar_path, phrase)
        extract_root = tmp_path / "extract"
        extract_root.mkdir()
        with tarfile.open(tar_path, "r:gz") as tar:
            _safe_extract(tar, extract_root)
        payload = extract_root / "payload"
        index_path = payload / "BUNDLE.json"
        if not index_path.is_file():
            raise BundleError("bundle missing BUNDLE.json")
        index = json.loads(index_path.read_text(encoding="utf-8"))
        if int(index.get("format", 0)) != BUNDLE_FORMAT:
            raise BundleError(f"unsupported bundle format: {index.get('format')}")

        planned: list[tuple[Path, Path, dict[str, Any], dict[str, Any]]] = []
        for meta in index.get("files") or []:
            rel = _rel_path(meta["path"])
            rel_s = rel.as_posix()
            entry = resolve_allowlist_entry(rel_s, exact, dir_prefixes)
            if entry is None:
                raise BundleError(f"bundle file not in local manifest allowlist: {rel_s}")
            src = payload / rel
            if not src.is_file():
                raise BundleError(f"bundle missing file payload: {rel_s}")
            digest = _sha256_file(src)
            if digest != meta.get("sha256"):
                raise BundleError(f"sha256 mismatch for {rel_s}")
            planned.append((src, home / rel, meta, entry))

        if dry_run:
            print(f"dry-run: would restore {len(planned)} files into {home}")
            for _, dst, meta, entry in planned:
                kind = _restore_kind(meta, entry)
                verb = "merge" if kind == "merge-lines" else "overwrite"
                print(f"  {verb} {meta['path']} → {dst} mode={meta.get('mode')}")
            return 0

        backup_root = home / ".cache" / "secrets-bundle" / "backup" / _utc_stamp()
        backup_root.mkdir(parents=True, exist_ok=True)
        restored = 0
        for src, dst, meta, entry in planned:
            mode = _parse_mode(meta.get("mode") or entry.get("mode"))
            kind = _restore_kind(meta, entry)
            action = _restore_entry(
                src,
                dst,
                kind=kind,
                mode=mode,
                backup_root=backup_root,
                rel=_rel_path(meta["path"]),
            )
            print(f"  {action:9} {meta['path']}")
            restored += 1

        print(f"applied {restored} files into {home}")
        print(f"pre-apply backup: {backup_root}")
        print("Note: ~/.config/cc0/env may need a per-host egress edit.")
        print("Note: shared OAuth refresh tokens can invalidate other machines.")
        print("Note: kind=merge-lines (e.g. .ssh/known_hosts) unions lines; local host keys win on conflict.")
    return 0


def pack_date_from_name(name: str) -> date | None:
    match = PACK_NAME_RE.match(name)
    if not match:
        return None
    try:
        return datetime.strptime(match.group(1), "%Y%m%d").date()
    except ValueError:
        return None


def icloud_drive_root(home: Path) -> Path | None:
    """Return the iCloud Drive root if it exists under home, else None."""
    root = home.expanduser() / ICLOUD_DRIVE_REL
    return root if root.is_dir() else None


def default_icloud_bundle_dir(home: Path) -> Path | None:
    root = icloud_drive_root(home)
    return None if root is None else root / ICLOUD_BUNDLE_DIRNAME


def publish_icloud_latest(enc: Path, dest_dir: Path) -> tuple[Path, list[str]]:
    """Copy enc to dest_dir/secrets-bundle-latest.tar.gz.enc; delete other pack copies.

    Returns (latest_path, deleted_paths). Only removes files whose names match the
    secrets-bundle pack naming scheme so unrelated files in dest_dir survive.
    """
    enc = enc.expanduser()
    if not enc.is_file():
        raise BundleError(f"icloud sync source missing: {enc}")
    dest_dir = dest_dir.expanduser()
    dest_dir.mkdir(parents=True, exist_ok=True)
    dest = dest_dir / ICLOUD_LATEST_NAME
    tmp = dest_dir / f".{ICLOUD_LATEST_NAME}.tmp.{os.getpid()}"
    try:
        shutil.copy2(enc, tmp)
        os.chmod(tmp, 0o600)
        os.replace(tmp, dest)
    finally:
        if tmp.exists():
            tmp.unlink()

    deleted: list[str] = []
    for path in sorted(dest_dir.iterdir()):
        if not path.is_file():
            continue
        if path.name == ICLOUD_LATEST_NAME:
            continue
        if path.name.startswith(".") and ".tmp." in path.name:
            path.unlink()
            deleted.append(str(path))
            continue
        if ICLOUD_PACK_NAME_RE.match(path.name):
            path.unlink()
            deleted.append(str(path))
    return dest, deleted


def sync_pack_to_icloud(
    enc: Path,
    home: Path,
    *,
    icloud_dir: Path | None = None,
    required: bool = False,
) -> Path | None:
    """Publish enc as the sole iCloud copy. Soft-fail unless required=True."""
    if icloud_dir is not None:
        dest_dir = icloud_dir.expanduser()
    else:
        dest_dir = default_icloud_bundle_dir(home)
        if dest_dir is None:
            msg = (
                "iCloud Drive root missing "
                f"({home / ICLOUD_DRIVE_REL}); skip cloud copy"
            )
            if required:
                raise BundleError(msg)
            print(f"WARN: {msg}")
            return None

    dest, deleted = publish_icloud_latest(enc, dest_dir)
    for path in deleted:
        print(f"icloud pruned {path}")
    print(f"icloud synced → {dest}")
    return dest


def prune_packs(
    output_dir: Path,
    *,
    keep_days: int = DEFAULT_RETENTION_DAYS,
    today: date | None = None,
) -> list[str]:
    """Delete Desktop secrets-bundle-*.enc older than keep_days local calendar days.

    Keeps files whose embedded YYYYMMDD is within [today-(keep_days-1), today].
    Returns deleted paths (as strings).
    """
    if keep_days < 1:
        raise BundleError("keep_days must be >= 1")
    output_dir = output_dir.expanduser()
    if not output_dir.is_dir():
        return []
    day = today or date.today()
    oldest = date.fromordinal(day.toordinal() - (keep_days - 1))
    deleted: list[str] = []
    for path in sorted(output_dir.iterdir()):
        if not path.is_file():
            continue
        stamped = pack_date_from_name(path.name)
        if stamped is None:
            continue
        if stamped < oldest:
            path.unlink()
            deleted.append(str(path))
    return deleted


def daily_pack_path(output_dir: Path, *, day: date | None = None) -> Path:
    stamp = (day or date.today()).strftime("%Y%m%d")
    return output_dir.expanduser() / f"secrets-bundle-{stamp}.tar.gz.enc"


def cmd_daily(
    manifest: dict[str, Any],
    home: Path,
    passphrase: str | None,
    *,
    output_dir: Path | None = None,
    keep_days: int = DEFAULT_RETENTION_DAYS,
    force: bool = True,
    sync_icloud: bool = True,
    icloud_dir: Path | None = None,
) -> int:
    """Unattended daily pack to Desktop + prune packs older than keep_days.

    Uses --force by default (writers may be running). Passphrase from
    --passphrase, SECRETS_BUNDLE_PASSPHRASE, login keychain item, or GUI dialog.
    Skips pack if today's daily file already exists; still prunes and refreshes
    the iCloud latest copy.
    """
    out_dir = (output_dir or (home / "Desktop")).expanduser()
    out_dir.mkdir(parents=True, exist_ok=True)
    output = daily_pack_path(out_dir)

    deleted = prune_packs(out_dir, keep_days=keep_days)
    for path in deleted:
        print(f"pruned {path}")

    if output.exists():
        print(f"today's pack already present → {output}")
        if sync_icloud:
            sync_pack_to_icloud(output, home, icloud_dir=icloud_dir, required=False)
        _notify("secrets-bundle", f"今日包已存在，已清理逾 {keep_days} 天旧包")
        return 0

    # Prefer env/keychain for LaunchAgent; fall back to dialog on Aqua.
    phrase = passphrase
    if phrase is None:
        phrase = _passphrase_from_env()
    if phrase is None:
        phrase = read_keychain_passphrase()
    if phrase is None and shutil.which("osascript"):
        phrase = _dialog_passphrase_prompt()
        # else let cmd_pack / _read_passphrase raise clearly

    rc = cmd_pack(
        manifest,
        home,
        output,
        passphrase=phrase,
        force=force,
        update_baseline=True,
        sync_icloud=sync_icloud,
        icloud_dir=icloud_dir,
    )
    deleted_after = prune_packs(out_dir, keep_days=keep_days)
    for path in deleted_after:
        print(f"pruned {path}")
    if rc == 0:
        _notify("secrets-bundle", f"已生成今日包（保留 {keep_days} 天）→ {output.name}")
    return rc


def cmd_watch(
    manifest: dict[str, Any],
    home: Path,
    *,
    output_dir: Path | None,
    passphrase: str | None,
    sync_icloud: bool = True,
    icloud_dir: Path | None = None,
) -> int:
    current = collect_fingerprints(manifest, home)
    baseline = load_watch_state(home)
    if baseline is None:
        path = save_watch_state(home, current)
        print(f"no baseline yet; created one without packing → {path}")
        _notify("secrets-bundle", "已建立基线，之后有白名单变更会提醒打包")
        return 0

    diff = diff_watch_state(current, baseline)
    dirty_paths = diff["changed"] + diff["added"] + diff["removed"]
    if not dirty_paths:
        print("clean: no whitelist changes")
        return 0

    summary = f"{len(dirty_paths)} whitelist updates"
    print(summary)
    for label in ("changed", "added", "removed"):
        for item in diff[label]:
            print(f"  {label}: {item}")

    _notify("secrets-bundle", f"{summary} — 确认后打包")
    if not _dialog_confirm(dirty_paths):
        print("deferred by user")
        return 2

    phrase = passphrase if passphrase is not None else _dialog_passphrase()
    skip_quit = os.environ.get("SECRETS_BUNDLE_SKIP_QUIT") == "1"
    if skip_quit:
        print("skip quit writers (SECRETS_BUNDLE_SKIP_QUIT=1)")
    else:
        actions = quit_writers(manifest)
        for action in actions:
            print(f"quit: {action}")
        leftover = detect_writers(manifest)
        if leftover:
            raise BundleError("could not quit writers:\n  - " + "\n  - ".join(leftover))

    out_dir = (output_dir or (home / "Desktop")).expanduser()
    out_dir.mkdir(parents=True, exist_ok=True)
    output = out_dir / f"secrets-bundle-{_local_stamp()}.tar.gz.enc"
    return cmd_pack(
        manifest,
        home,
        output,
        passphrase=phrase,
        force=skip_quit,
        update_baseline=True,
        sync_icloud=sync_icloud,
        icloud_dir=icloud_dir,
    )


def render_schedule_plist(
    *,
    python: str,
    script: str,
    home: str,
    hour: int,
    minute: int,
    log: str,
    keep_days: int = DEFAULT_RETENTION_DAYS,
) -> str:
    return f"""<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LAUNCH_AGENT_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{escape(python)}</string>
        <string>{escape(script)}</string>
        <string>--home</string>
        <string>{escape(home)}</string>
        <string>daily</string>
        <string>--keep-days</string>
        <string>{int(keep_days)}</string>
    </array>
    <key>StartCalendarInterval</key>
    <dict>
        <key>Hour</key>
        <integer>{hour}</integer>
        <key>Minute</key>
        <integer>{minute}</integer>
    </dict>
    <key>RunAtLoad</key>
    <false/>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>StandardOutPath</key>
    <string>{escape(log)}</string>
    <key>StandardErrorPath</key>
    <string>{escape(log)}</string>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
        <key>HOME</key>
        <string>{escape(home)}</string>
        <key>SECRETS_BUNDLE_SKIP_QUIT</key>
        <string>1</string>
    </dict>
</dict>
</plist>
"""


def cmd_schedule(
    home: Path,
    action: str,
    *,
    hour: int,
    minute: int,
    activate: bool,
    keep_days: int = DEFAULT_RETENTION_DAYS,
    manifest: dict[str, Any] | None = None,
) -> int:
    if action not in {"install", "uninstall", "status"}:
        raise BundleError(f"unknown schedule action: {action}")
    if keep_days < 1:
        raise BundleError("keep_days must be >= 1")
    plist = _plist_path(home)
    log = _log_path(home)
    domain = f"gui/{os.getuid()}"
    label_ref = f"{domain}/{LAUNCH_AGENT_LABEL}"

    if action == "status":
        loaded = subprocess.run(
            ["launchctl", "print", label_ref],
            capture_output=True,
            text=True,
        )
        print(f"plist: {'present' if plist.is_file() else 'missing'} ({plist})")
        print(f"log: {log}")
        print(f"launchctl: {'loaded' if loaded.returncode == 0 else 'not loaded'}")
        drive = icloud_drive_root(home)
        if drive is None:
            print(f"icloud: missing ({home / ICLOUD_DRIVE_REL})")
        else:
            latest = drive / ICLOUD_BUNDLE_DIRNAME / ICLOUD_LATEST_NAME
            if latest.is_file():
                print(f"icloud: present → {latest} ({latest.stat().st_size} bytes)")
            else:
                print(f"icloud: drive ok, no latest yet ({drive / ICLOUD_BUNDLE_DIRNAME})")
        svc = keychain_service_name()
        acct = keychain_account_name()
        if keychain_item_present(service=svc, account=acct):
            print(f"keychain: present (service={svc} account={acct}; secret not shown)")
        else:
            print(f"keychain: missing (service={svc} account={acct})")
        return 0

    if action == "uninstall":
        subprocess.run(["launchctl", "bootout", label_ref], capture_output=True, text=True)
        if plist.exists():
            plist.unlink()
            print(f"removed {plist}")
        else:
            print("plist already absent")
        return 0

    # install → LaunchAgent runs `daily` (pack + prune), not interactive watch.
    if not (0 <= hour <= 23 and 0 <= minute <= 59):
        raise BundleError("hour/minute out of range")
    python = os.environ.get("SECRETS_BUNDLE_PYTHON") or sys.executable
    script = str((SKILL_DIR / "scripts" / "secrets_bundle.py").resolve())
    body = render_schedule_plist(
        python=python,
        script=script,
        home=str(home),
        hour=hour,
        minute=minute,
        log=str(log),
        keep_days=keep_days,
    )
    plist.parent.mkdir(parents=True, exist_ok=True)
    log.parent.mkdir(parents=True, exist_ok=True)
    tmp = plist.with_suffix(".tmp")
    tmp.write_text(body, encoding="utf-8")
    os.replace(tmp, plist)
    print(f"wrote {plist} (daily pack {hour:02d}:{minute:02d}, keep {keep_days}d)")

    if load_watch_state(home) is None:
        mf = manifest if manifest is not None else _load_manifest(DEFAULT_MANIFEST)
        save_watch_state(home, collect_fingerprints(mf, home))
        print(f"created initial baseline → {_state_path(home)}")

    if not activate:
        print("skip launchctl (pass --activate to load now)")
        return 0

    subprocess.run(["launchctl", "bootout", label_ref], capture_output=True, text=True)
    boot = subprocess.run(
        ["launchctl", "bootstrap", domain, str(plist)],
        capture_output=True,
        text=True,
    )
    if boot.returncode != 0:
        raise BundleError(f"launchctl bootstrap failed: {boot.stderr.strip() or boot.stdout}")
    subprocess.run(["launchctl", "enable", label_ref], capture_output=True, text=True)
    print(f"loaded {label_ref}")
    print(f"log: {log}")
    print("Tip: store passphrase once via `secrets_bundle.py keychain set` for silent daily packs;")
    print("     or export SECRETS_BUNDLE_PASSPHRASE in the login session (never in the plist).")
    return 0


def cmd_keychain(action: str) -> int:
    svc = keychain_service_name()
    acct = keychain_account_name()
    if action == "status":
        if keychain_item_present(service=svc, account=acct):
            print(f"keychain: present (service={svc} account={acct}; secret not shown)")
        else:
            print(f"keychain: missing (service={svc} account={acct})")
        return 0
    if action == "delete":
        if delete_keychain_passphrase(service=svc, account=acct):
            print(f"keychain: deleted (service={svc} account={acct})")
        else:
            print(f"keychain: already absent (service={svc} account={acct})")
        return 0
    if action != "set":
        raise BundleError(f"unknown keychain action: {action}")

    print(
        "Store secrets-bundle pack passphrase in the login keychain.\n"
        "Not read from the macOS login-password API; type the same string if desired.\n"
        "Value will not be printed."
    )
    if sys.stdin.isatty():
        import getpass

        a = getpass.getpass("Bundle passphrase: ")
        b = getpass.getpass("Confirm passphrase: ")
    elif shutil.which("osascript"):
        a = _dialog_passphrase_prompt()
        # Second dialog for confirm — reuse prompt text via a one-off script.
        script = (
            'display dialog "再次输入 secrets-bundle 打包口令以确认" default answer "" '
            'with hidden answer buttons {"取消", "确定"} default button "确定" '
            'cancel button "取消" with title "secrets-bundle"'
        )
        proc = subprocess.run(["osascript", "-e", script], capture_output=True, text=True)
        if proc.returncode != 0:
            raise BundleError("passphrase confirm dialog cancelled")
        b = ""
        for line in proc.stdout.splitlines():
            if "text returned:" in line:
                b = line.split("text returned:", 1)[1].strip()
                break
        if not b and "text returned:" not in proc.stdout:
            raise BundleError("passphrase confirm dialog returned no text")
    else:
        raise BundleError("no TTY and no osascript; cannot prompt for passphrase")
    if a != b:
        raise BundleError("passphrase mismatch")
    if not a:
        raise BundleError("empty passphrase")
    store_keychain_passphrase(a, service=svc, account=acct)
    print(f"keychain: stored (service={svc} account={acct}; secret not shown)")
    return 0


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="secrets_bundle",
        description="Encrypt/pack or decrypt/apply high-value Mac secrets+state.",
    )
    p.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST, help="manifest.json path")
    p.add_argument("--home", default=None, help="HOME override (tests / alternate user)")
    sub = p.add_subparsers(dest="cmd", required=True)

    list_p = sub.add_parser("list", help="Show manifest paths vs current HOME")
    list_p.set_defaults(func="list")

    base_p = sub.add_parser("baseline", help="Save current whitelist fingerprints")
    base_p.set_defaults(func="baseline")

    check_p = sub.add_parser("check", help="Diff whitelist vs baseline")
    check_p.add_argument("--json", action="store_true")
    check_p.set_defaults(func="check")

    pack_p = sub.add_parser("pack", help="Create encrypted bundle")
    pack_p.add_argument(
        "--output",
        "-o",
        type=Path,
        default=None,
        help="Output .enc path (default: ~/Desktop/secrets-bundle-<local-ts>.tar.gz.enc)",
    )
    pack_p.add_argument("--passphrase", default=None)
    pack_p.add_argument("--force", action="store_true")
    pack_p.add_argument(
        "--no-baseline",
        action="store_true",
        help="Do not refresh watch baseline after pack",
    )
    pack_p.add_argument(
        "--no-icloud-sync",
        action="store_true",
        help="Do not copy the .enc into iCloud Drive after pack",
    )
    pack_p.add_argument(
        "--icloud-dir",
        type=Path,
        default=None,
        help="Override iCloud secrets-bundle dir (default: ~/Library/Mobile Documents/com~apple~CloudDocs/secrets-bundle)",
    )
    pack_p.set_defaults(func="pack")

    apply_p = sub.add_parser("apply", help="Decrypt and overwrite allowlisted paths")
    apply_p.add_argument("--input", "-i", type=Path, required=True)
    apply_p.add_argument("--passphrase", default=None)
    apply_p.add_argument("--force", action="store_true")
    apply_p.add_argument("--dry-run", action="store_true")
    apply_p.set_defaults(func="apply")

    watch_p = sub.add_parser(
        "watch",
        help="If whitelist changed since baseline: notify, confirm, quit writers, pack",
    )
    watch_p.add_argument(
        "--output-dir",
        type=Path,
        default=None,
        help="Directory for pack output (default: ~/Desktop)",
    )
    watch_p.add_argument("--passphrase", default=None)
    watch_p.add_argument(
        "--no-icloud-sync",
        action="store_true",
        help="Do not copy the .enc into iCloud Drive after pack",
    )
    watch_p.add_argument(
        "--icloud-dir",
        type=Path,
        default=None,
        help="Override iCloud secrets-bundle dir",
    )
    watch_p.set_defaults(func="watch")

    daily_p = sub.add_parser(
        "daily",
        help="Create today's Desktop pack (if missing) and prune packs older than keep-days",
    )
    daily_p.add_argument(
        "--output-dir",
        type=Path,
        default=None,
        help="Directory for packs (default: ~/Desktop)",
    )
    daily_p.add_argument(
        "--keep-days",
        type=int,
        default=DEFAULT_RETENTION_DAYS,
        help=f"Retain packs for this many local calendar days (default {DEFAULT_RETENTION_DAYS})",
    )
    daily_p.add_argument("--passphrase", default=None)
    daily_p.add_argument(
        "--no-force",
        action="store_true",
        help="Refuse to pack while writers are running (default: force)",
    )
    daily_p.add_argument(
        "--no-icloud-sync",
        action="store_true",
        help="Do not refresh the single iCloud latest copy",
    )
    daily_p.add_argument(
        "--icloud-dir",
        type=Path,
        default=None,
        help="Override iCloud secrets-bundle dir",
    )
    daily_p.set_defaults(func="daily")

    sched_p = sub.add_parser(
        "schedule",
        help="Install/uninstall LaunchAgent that runs daily pack+prune",
    )
    sched_p.add_argument("action", choices=["install", "uninstall", "status"])
    sched_p.add_argument("--hour", type=int, default=DEFAULT_SCHEDULE_HOUR)
    sched_p.add_argument("--minute", type=int, default=DEFAULT_SCHEDULE_MINUTE)
    sched_p.add_argument(
        "--keep-days",
        type=int,
        default=DEFAULT_RETENTION_DAYS,
        help=f"Retention passed to daily (default {DEFAULT_RETENTION_DAYS})",
    )
    sched_p.add_argument(
        "--activate",
        action="store_true",
        help="launchctl bootstrap after writing plist",
    )
    sched_p.set_defaults(func="schedule")

    kc_p = sub.add_parser(
        "keychain",
        help="Store/status/delete pack passphrase in the login keychain (never printed)",
    )
    kc_p.add_argument("action", choices=["set", "status", "delete"])
    kc_p.set_defaults(func="keychain")
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        home = _home(args.home)
        if args.func == "keychain":
            return cmd_keychain(args.action)
        manifest = _load_manifest(args.manifest)
        if args.func == "schedule":
            return cmd_schedule(
                home,
                args.action,
                hour=args.hour,
                minute=args.minute,
                activate=args.activate,
                keep_days=args.keep_days,
                manifest=manifest,
            )
        if args.func == "list":
            return cmd_list(manifest, home)
        if args.func == "baseline":
            return cmd_baseline(manifest, home)
        if args.func == "check":
            return cmd_check(manifest, home, as_json=args.json)
        if args.func == "pack":
            output = args.output or (
                home / "Desktop" / f"secrets-bundle-{_local_stamp()}.tar.gz.enc"
            )
            return cmd_pack(
                manifest,
                home,
                output,
                passphrase=args.passphrase,
                force=args.force,
                update_baseline=not args.no_baseline,
                sync_icloud=not args.no_icloud_sync,
                icloud_dir=args.icloud_dir,
            )
        if args.func == "apply":
            return cmd_apply(
                manifest,
                home,
                args.input,
                passphrase=args.passphrase,
                force=args.force,
                dry_run=args.dry_run,
            )
        if args.func == "watch":
            return cmd_watch(
                manifest,
                home,
                output_dir=args.output_dir,
                passphrase=args.passphrase,
                sync_icloud=not args.no_icloud_sync,
                icloud_dir=args.icloud_dir,
            )
        if args.func == "daily":
            return cmd_daily(
                manifest,
                home,
                passphrase=args.passphrase,
                output_dir=args.output_dir,
                keep_days=args.keep_days,
                force=not args.no_force,
                sync_icloud=not args.no_icloud_sync,
                icloud_dir=args.icloud_dir,
            )
        raise BundleError(f"unknown command: {args.func}")
    except BundleError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
