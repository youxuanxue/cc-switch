#!/usr/bin/env python3
"""Pack and apply an encrypted secrets+state bundle for Mac-to-Mac restore."""

from __future__ import annotations

import argparse
import getpass
import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

SKILL_DIR = Path(__file__).resolve().parents[1]
DEFAULT_MANIFEST = SKILL_DIR / "manifest.json"
BUNDLE_FORMAT = 1
OPENSSL_ITERS = "600000"
DIR_SKIP_NAMES = frozenset({".DS_Store", ".git", ".gitignore"})
DEFAULT_KEYCHAIN_SERVICE = "secrets-bundle"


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
    return int(text, 8)


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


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


def build_allowlist(manifest: dict[str, Any]) -> tuple[dict[str, dict[str, Any]], list[tuple[str, dict[str, Any]]]]:
    exact: dict[str, dict[str, Any]] = {}
    dir_prefixes: list[tuple[str, dict[str, Any]]] = []
    for entry in manifest["entries"]:
        rel = _rel_path(entry["path"]).as_posix()
        if entry.get("kind") == "dir":
            dir_prefixes.append((rel.rstrip("/") + "/", entry))
        else:
            exact[rel] = entry
    dir_prefixes.sort(key=lambda item: len(item[0]), reverse=True)
    return exact, dir_prefixes


def resolve_allowlist_entry(
    rel_posix: str,
    exact: dict[str, dict[str, Any]],
    dir_prefixes: list[tuple[str, dict[str, Any]]],
) -> dict[str, Any] | None:
    if rel_posix in exact:
        return exact[rel_posix]
    for prefix, entry in dir_prefixes:
        if rel_posix.startswith(prefix):
            return entry
    return None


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
    return body.split("\n") if body else []


def merge_line_files(bundle_text: str, existing_text: str | None) -> str:
    """Union merge for known_hosts-style files; local host keys win on conflict."""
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
                continue
            host_keytypes.add(marker)
        out.append(line)
        seen.add(line)
    return ("\n".join(out) + "\n") if out else ""


def _restore_kind(meta: dict[str, Any], entry: dict[str, Any]) -> str:
    if entry.get("kind") == "merge-lines" or meta.get("kind") == "merge-lines":
        return "merge-lines"
    return "file"


def _restore_entry(
    src: Path,
    dst: Path,
    *,
    kind: str,
    mode: int,
    backup_root: Path,
    rel: Path,
) -> str:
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


def keychain_service_name() -> str:
    return os.environ.get("SECRETS_BUNDLE_KEYCHAIN_SERVICE") or DEFAULT_KEYCHAIN_SERVICE


def keychain_account_name() -> str:
    return os.environ.get("SECRETS_BUNDLE_KEYCHAIN_ACCOUNT") or getpass.getuser()


def read_keychain_passphrase(*, service: str | None = None, account: str | None = None) -> str | None:
    if sys.platform != "darwin" or not shutil.which("security"):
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
    phrase = proc.stdout[:-1] if proc.stdout.endswith("\n") else proc.stdout
    return phrase or None


def keychain_item_present(*, service: str | None = None, account: str | None = None) -> bool:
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


def store_keychain_passphrase(phrase: str, *, service: str | None = None, account: str | None = None) -> None:
    if not phrase:
        raise BundleError("empty passphrase")
    if sys.platform != "darwin" or not shutil.which("security"):
        raise BundleError("keychain passphrase storage requires macOS `security` CLI")
    svc = service or keychain_service_name()
    acct = account or keychain_account_name()
    proc = subprocess.run(
        ["security", "add-generic-password", "-U", "-s", svc, "-a", acct, "-w", phrase, "-T", "/usr/bin/security"],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        err = (proc.stderr or proc.stdout or "").strip() or f"exit {proc.returncode}"
        raise BundleError(f"keychain store failed: {err}")


def delete_keychain_passphrase(*, service: str | None = None, account: str | None = None) -> bool:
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


def _read_passphrase(explicit: str | None, *, confirm: bool = True) -> str:
    if explicit is not None:
        if not explicit:
            raise BundleError("empty passphrase")
        return explicit
    if "SECRETS_BUNDLE_PASSPHRASE" in os.environ:
        env = os.environ["SECRETS_BUNDLE_PASSPHRASE"]
        if not env:
            raise BundleError("SECRETS_BUNDLE_PASSPHRASE is empty")
        return env
    kc = read_keychain_passphrase()
    if kc is not None:
        return kc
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
        "openssl", "enc", "-aes-256-cbc", "-pbkdf2", "-iter", OPENSSL_ITERS,
        "-salt", "-in", str(src), "-out", str(dst), "-pass", "stdin",
    ]
    proc = subprocess.run(cmd, input=passphrase.encode("utf-8"), capture_output=True)
    if proc.returncode != 0:
        err = proc.stderr.decode("utf-8", errors="replace").strip()
        raise BundleError(f"openssl encrypt failed: {err or proc.returncode}")


def _openssl_decrypt(src: Path, dst: Path, passphrase: str) -> None:
    cmd = [
        "openssl", "enc", "-d", "-aes-256-cbc", "-pbkdf2", "-iter", OPENSSL_ITERS,
        "-in", str(src), "-out", str(dst), "-pass", "stdin",
    ]
    proc = subprocess.run(cmd, input=passphrase.encode("utf-8"), capture_output=True)
    if proc.returncode != 0:
        err = proc.stderr.decode("utf-8", errors="replace").strip()
        raise BundleError(f"openssl decrypt failed (bad passphrase?): {err or proc.returncode}")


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


def cmd_list(manifest: dict[str, Any], home: Path) -> int:
    for entry in manifest["entries"]:
        rel = _rel_path(entry["path"])
        path = home / rel
        kind = entry.get("kind") or "file"
        if kind == "dir":
            status = f"dir:{len(iter_dir_files(path))}" if path.is_dir() else "missing"
        else:
            status = "present" if path.is_file() else "missing"
        req = "required" if entry.get("required") else "optional"
        print(f"{status:8} {req:8} {rel}")
    return 0


def cmd_pack(manifest: dict[str, Any], home: Path, output: Path, passphrase: str | None) -> int:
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
                (missing_required if required else skipped).append(str(rel))
                continue
            if kind == "dir":
                if not src.is_dir():
                    raise BundleError(f"manifest kind=dir but not a directory: {rel}")
                children = iter_dir_files(src)
                if not children:
                    (missing_required if required else skipped).append(f"{rel} (empty)")
                    continue
                for child in children:
                    file_rel = child.relative_to(home)
                    dst = payload / file_rel
                    _copy_entry(child, dst, kind="file")
                    mode = (child.stat().st_mode & 0o777) or default_mode
                    os.chmod(dst, mode)
                    files_meta.append({
                        "path": file_rel.as_posix(),
                        "sha256": _sha256_file(dst),
                        "mode": oct(mode),
                        "size": dst.stat().st_size,
                        "kind": "file",
                        "from_dir": rel.as_posix(),
                    })
                continue

            dst = payload / rel
            _copy_entry(src, dst, kind=kind)
            os.chmod(dst, default_mode)
            files_meta.append({
                "path": rel.as_posix(),
                "sha256": _sha256_file(dst),
                "mode": oct(default_mode),
                "size": dst.stat().st_size,
                "kind": kind,
            })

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
        (payload / "BUNDLE.json").write_text(json.dumps(index, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

        tar_path = tmp_path / "bundle.tar.gz"
        with tarfile.open(tar_path, "w:gz") as tar:
            tar.add(payload, arcname="payload")

        enc_tmp = tmp_path / "bundle.tar.gz.enc"
        _openssl_encrypt(tar_path, enc_tmp, phrase)
        shutil.move(str(enc_tmp), str(output))
        os.chmod(output, 0o600)

    print(f"packed {len(files_meta)} files → {output}")
    if skipped:
        print("skipped optional missing:\n  - " + "\n  - ".join(skipped))
    return 0


def cmd_apply(
    manifest: dict[str, Any],
    home: Path,
    input_path: Path,
    passphrase: str | None,
    dry_run: bool,
) -> int:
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
            if _sha256_file(src) != meta.get("sha256"):
                raise BundleError(f"sha256 mismatch for {rel_s}")
            planned.append((src, home / rel, meta, entry))

        if dry_run:
            print(f"dry-run: would restore {len(planned)} files into {home}")
            for _, dst, meta, entry in planned:
                verb = "merge" if _restore_kind(meta, entry) == "merge-lines" else "overwrite"
                print(f"  {verb} {meta['path']} → {dst} mode={meta.get('mode')}")
            return 0

        backup_root = home / ".cache" / "secrets-bundle" / "backup" / _utc_stamp()
        backup_root.mkdir(parents=True, exist_ok=True)
        for src, dst, meta, entry in planned:
            mode = _parse_mode(meta.get("mode") or entry.get("mode"))
            action = _restore_entry(
                src, dst, kind=_restore_kind(meta, entry), mode=mode,
                backup_root=backup_root, rel=_rel_path(meta["path"]),
            )
            print(f"  {action:9} {meta['path']}")

        print(f"applied {len(planned)} files into {home} (backup: {backup_root})")
    return 0


def cmd_keychain(action: str) -> int:
    svc = keychain_service_name()
    acct = keychain_account_name()
    if action == "status":
        state = "present" if keychain_item_present(service=svc, account=acct) else "missing"
        print(f"keychain: {state} (service={svc} account={acct})")
        return 0
    if action == "delete":
        state = "deleted" if delete_keychain_passphrase(service=svc, account=acct) else "already absent"
        print(f"keychain: {state} (service={svc} account={acct})")
        return 0
    if not sys.stdin.isatty():
        raise BundleError("keychain set requires an interactive TTY")
    a = getpass.getpass("Bundle passphrase: ")
    b = getpass.getpass("Confirm passphrase: ")
    if a != b:
        raise BundleError("passphrase mismatch")
    store_keychain_passphrase(a, service=svc, account=acct)
    print(f"keychain: stored (service={svc} account={acct})")
    return 0


def cmd_selftest() -> int:
    with tempfile.TemporaryDirectory(prefix="secrets-bundle-test-") as tmp:
        root = Path(tmp)
        src_home = root / "src"
        dst_home = root / "dst"
        (src_home / ".ssh").mkdir(parents=True)
        (dst_home / ".ssh").mkdir(parents=True)
        (src_home / ".ssh" / "id_test").write_text("SECRET-KEY\n", encoding="utf-8")
        (src_home / ".ssh" / "known_hosts").write_text("hostA ssh-ed25519 AAA\nhostB ssh-ed25519 BBB\n", encoding="utf-8")
        (dst_home / ".ssh" / "known_hosts").write_text("hostA ssh-ed25519 LOCAL\n", encoding="utf-8")
        manifest = {
            "version": 1,
            "entries": [
                {"path": ".ssh/id_test", "required": True, "mode": "0600"},
                {"path": ".ssh/known_hosts", "kind": "merge-lines", "mode": "0644"},
            ],
        }
        bundle = root / "test.tar.gz.enc"
        assert cmd_pack(manifest, src_home, bundle, "test-pass-123") == 0
        assert cmd_apply(manifest, dst_home, bundle, "test-pass-123", dry_run=True) == 0
        assert not (dst_home / ".ssh" / "id_test").exists()
        assert cmd_apply(manifest, dst_home, bundle, "test-pass-123", dry_run=False) == 0
        assert (dst_home / ".ssh" / "id_test").read_text(encoding="utf-8") == "SECRET-KEY\n"
        merged = (dst_home / ".ssh" / "known_hosts").read_text(encoding="utf-8")
        assert "hostA ssh-ed25519 LOCAL" in merged and "hostB ssh-ed25519 BBB" in merged
    print("secrets-bundle selftest: PASS")
    return 0


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="secrets_bundle", description="Encrypt/pack or decrypt/apply secrets bundle.")
    p.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST, help="manifest.json path")
    p.add_argument("--home", default=None, help="HOME override")
    sub = p.add_subparsers(dest="cmd", required=True)

    sub.add_parser("list", help="Show manifest paths vs current HOME").set_defaults(func="list")

    pack_p = sub.add_parser("pack", help="Create encrypted bundle")
    pack_p.add_argument("--output", "-o", type=Path, default=None)
    pack_p.add_argument("--passphrase", default=None)
    pack_p.set_defaults(func="pack")

    apply_p = sub.add_parser("apply", help="Decrypt and restore allowlisted paths")
    apply_p.add_argument("--input", "-i", type=Path, required=True)
    apply_p.add_argument("--passphrase", default=None)
    apply_p.add_argument("--dry-run", action="store_true")
    apply_p.set_defaults(func="apply")

    kc_p = sub.add_parser("keychain", help="Store/status/delete pack passphrase in macOS login keychain")
    kc_p.add_argument("action", choices=["set", "status", "delete"])
    kc_p.set_defaults(func="keychain")

    sub.add_parser("selftest", help="Run self-contained pack/apply test").set_defaults(func="selftest")
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        if args.func == "selftest":
            return cmd_selftest()
        if args.func == "keychain":
            return cmd_keychain(args.action)
        home = _home(args.home)
        manifest = _load_manifest(args.manifest)
        if args.func == "list":
            return cmd_list(manifest, home)
        if args.func == "pack":
            output = args.output or (home / "Desktop" / f"secrets-bundle-{_local_stamp()}.tar.gz.enc")
            return cmd_pack(manifest, home, output, passphrase=args.passphrase)
        if args.func == "apply":
            return cmd_apply(manifest, home, args.input, passphrase=args.passphrase, dry_run=args.dry_run)
        raise BundleError(f"unknown command: {args.func}")
    except BundleError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
