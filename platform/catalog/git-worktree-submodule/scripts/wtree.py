#!/usr/bin/env python3
from __future__ import annotations

import argparse
import contextlib
import json
import os
import re
import shlex
import stat
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterator

try:
    import fcntl
except ImportError:  # pragma: no cover - non-POSIX fallback
    fcntl = None  # type: ignore[assignment]


class WtreeError(RuntimeError):
    pass


def _host_clean_script() -> Path | None:
    """Prefer installed host-clean; fall back to sibling Codes/infra-skills checkout."""
    candidates = [
        Path.home() / ".agents" / "skills" / "host-clean" / "scripts" / "host_clean.py",
        Path.home() / "Codes" / "infra-skills" / "host-clean" / "scripts" / "host_clean.py",
    ]
    for path in candidates:
        if path.is_file():
            return path
    return None


def cargo_reclaim_before_remove(paths: list[Path]) -> None:
    """Best-effort pre-delete Cargo Bound reclaim while worktree paths still exist.

    host-clean owns DevCache lifecycle; failures here must not block Git removal
    when cargo is unavailable, but incomplete reclaim is surfaced via stderr.
    """
    script = _host_clean_script()
    if script is None or not paths:
        return
    cmd = [
        sys.executable,
        str(script),
        "cargo",
        "reclaim-paths",
        "--before",
        "--json",
        *[str(path) for path in paths],
    ]
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    except OSError as exc:
        print(f"wtree: cargo reclaim-before skipped: {exc}", file=sys.stderr)
        return
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout or "").strip()
        print(
            f"wtree: cargo reclaim-before incomplete (continuing remove): {detail}",
            file=sys.stderr,
        )


@dataclass
class Worktree:
    path: Path
    head: str | None = None
    branch: str | None = None
    detached: bool = False
    bare: bool = False
    locked: bool = False
    prunable: bool = False


@dataclass(frozen=True)
class WorktreeSnapshot:
    common_dir: Path
    path: Path
    head: str | None
    branch: str | None
    detached: bool
    bare: bool
    locked: bool
    prunable: bool


@dataclass
class RepoContext:
    root: Path
    git_dir: Path
    common_dir: Path
    worktrees: list[Worktree]

    @property
    def main_worktree(self) -> Path:
        if not self.worktrees:
            raise WtreeError("git worktree list returned no worktrees")
        return self.worktrees[0].path


MANAGED_REGISTRY_FILE = "wtree-managed.json"
MANAGED_REGISTRY_VERSION = 1
MANAGED_STATES = {"active", "worktree-removed"}


@dataclass(frozen=True)
class ManagedWorktree:
    branch: str
    main_worktree: Path
    worktree: Path
    base: str
    created_at: str
    state: str


def run(
    args: list[str],
    *,
    cwd: Path | str | None = None,
    check: bool = True,
    capture: bool = True,
) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(
        args,
        cwd=str(cwd) if cwd is not None else None,
        text=True,
        stdout=subprocess.PIPE if capture else None,
        stderr=subprocess.PIPE if capture else None,
        check=False,
    )
    if check and proc.returncode != 0:
        command = " ".join(shlex.quote(part) for part in args)
        details = (proc.stderr or proc.stdout or "").strip()
        raise WtreeError(f"command failed ({proc.returncode}): {command}\n{details}")
    return proc


def git(cwd: Path | str, *args: str, check: bool = True) -> str:
    proc = run(["git", "-C", str(cwd), *args], check=check)
    return proc.stdout.strip() if proc.stdout else ""


def abs_git_path(cwd: Path | str, rev_parse_arg: str) -> Path:
    try:
        out = git(cwd, "rev-parse", "--path-format=absolute", rev_parse_arg)
        return Path(out).resolve()
    except WtreeError:
        out = git(cwd, "rev-parse", rev_parse_arg)
        path = Path(out)
        if not path.is_absolute():
            top = Path(git(cwd, "rev-parse", "--show-toplevel")).resolve()
            path = top / path
        return path.resolve()


def repo_root(path: Path | str) -> Path:
    return Path(git(Path(path), "rev-parse", "--show-toplevel")).resolve()


def parse_worktrees(output: str) -> list[Worktree]:
    worktrees: list[Worktree] = []
    current: Worktree | None = None
    for raw_line in output.splitlines():
        line = raw_line.rstrip("\n")
        if not line:
            if current is not None:
                worktrees.append(current)
                current = None
            continue
        key, _, value = line.partition(" ")
        if key == "worktree":
            if current is not None:
                worktrees.append(current)
            current = Worktree(path=Path(value).resolve())
        elif current is None:
            continue
        elif key == "HEAD":
            current.head = value
        elif key == "branch":
            current.branch = value
        elif key == "detached":
            current.detached = True
        elif key == "bare":
            current.bare = True
        elif key == "locked":
            current.locked = True
        elif key == "prunable":
            current.prunable = True
    if current is not None:
        worktrees.append(current)
    return worktrees


def repo_context(path: Path | str) -> RepoContext:
    root = repo_root(path)
    git_dir = abs_git_path(root, "--git-dir")
    common_dir = abs_git_path(root, "--git-common-dir")
    worktrees = parse_worktrees(git(root, "worktree", "list", "--porcelain"))
    return RepoContext(root=root, git_dir=git_dir, common_dir=common_dir, worktrees=worktrees)


SESSION_STATE_FILE = "wtree-session.json"
LEGACY_SESSION_STATE_FILE = ".wtree-session.json"
SESSION_STATE_SOURCES = {"add", "create", "add-existing", "switch"}
MANAGED_ENTRY_FIELDS = {"branch", "main_worktree", "worktree", "base", "created_at", "state"}


def slugify(value: str) -> str:
    slug = re.sub(r"[^a-z0-9]+", "-", value.strip().lower()).strip("-")
    return slug or "worktree"


def normalize_worktree_slug(ctx: RepoContext, raw_slug: str) -> str:
    slug = slugify(raw_slug)
    prefix = f"{ctx.root.name}-wt-"
    if slug.startswith(prefix):
        slug = slug[len(prefix) :].strip("-") or slug
    if slug.startswith("wt-"):
        slug = slug[3:].strip("-") or slug
    return slug or "worktree"


def default_worktree_path(ctx: RepoContext, raw_slug: str) -> Path:
    slug = normalize_worktree_slug(ctx, raw_slug)
    return (ctx.root.parent / f"{ctx.root.name}-wt-{slug}").resolve()


def default_branch_name(ctx: RepoContext, raw_slug: str) -> str:
    return f"chore/{normalize_worktree_slug(ctx, raw_slug)}"


def resolve_path_arg(path: str) -> Path:
    target = Path(path).expanduser()
    if not target.is_absolute():
        target = (Path.cwd() / target).resolve()
    else:
        target = target.resolve()
    return target


def ref_exists(repo: Path, ref: str) -> bool:
    proc = run(["git", "-C", str(repo), "show-ref", "--verify", "--quiet", ref], check=False)
    return proc.returncode == 0


def fetch_origin_mainline(repo: Path) -> None:
    proc = run(["git", "-C", str(repo), "remote", "get-url", "origin"], check=False)
    if proc.returncode != 0:
        return
    git(repo, "fetch", "--quiet", "origin", check=False)


def resolve_default_base(ctx: RepoContext, base: str | None, *, allow_head: bool = False) -> str:
    if base:
        return base
    if allow_head:
        return "HEAD"
    fetch_origin_mainline(ctx.root)
    for ref in ("origin/main", "origin/master", "main", "master"):
        if ref.startswith("origin/"):
            if ref_exists(ctx.root, f"refs/remotes/{ref}"):
                return ref
        elif ref_exists(ctx.root, f"refs/heads/{ref}"):
            return ref
    raise WtreeError(
        "cannot resolve origin/main for a fresh isolated worktree; "
        "fetch origin or pass --base explicitly, or use --allow-head-base as an escape hatch"
    )


def session_state_path(worktree: Path) -> Path:
    return abs_git_path(worktree, "--git-dir") / SESSION_STATE_FILE


def managed_registry_path(ctx: RepoContext) -> Path:
    return ctx.common_dir / MANAGED_REGISTRY_FILE


def _reject_duplicate_json_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise WtreeError(f"managed registry contains duplicate key: {key}")
        result[key] = value
    return result


def _private_regular_file(path: Path) -> os.stat_result:
    try:
        file_stat = path.lstat()
    except FileNotFoundError:
        raise WtreeError(f"managed registry does not exist: {path}") from None
    if stat.S_ISLNK(file_stat.st_mode):
        raise WtreeError(f"refusing symlink managed registry: {path}")
    if not stat.S_ISREG(file_stat.st_mode):
        raise WtreeError(f"managed registry is not a regular file: {path}")
    mode = stat.S_IMODE(file_stat.st_mode)
    if mode & ~0o600:
        raise WtreeError(f"managed registry permissions are broader than 0600: {path} ({mode:04o})")
    return file_stat


def _absolute_resolved_path(value: Any, *, field: str) -> Path:
    if not isinstance(value, str) or not value:
        raise WtreeError(f"managed registry {field} must be a non-empty absolute path")
    path = Path(value)
    if not path.is_absolute() or path != path.resolve():
        raise WtreeError(f"managed registry {field} must be a resolved absolute path: {value}")
    return path


def _aware_timestamp(value: Any, *, field: str) -> str:
    if not isinstance(value, str) or not value:
        raise WtreeError(f"managed registry {field} must be a timestamp")
    try:
        parsed = datetime.fromisoformat(value)
    except ValueError:
        raise WtreeError(f"managed registry {field} must be an ISO-8601 timestamp") from None
    if parsed.tzinfo is None:
        raise WtreeError(f"managed registry {field} must include a timezone")
    return value


def _managed_default_worktree_path(ctx: RepoContext, branch: str) -> Path | None:
    prefix = f"{ctx.main_worktree.name}-wt-"
    if branch.startswith("chore/"):
        suffix = branch.removeprefix("chore/")
    elif branch.startswith(prefix):
        suffix = branch.removeprefix(prefix)
    else:
        return None
    if not suffix or "/" in suffix or suffix != slugify(suffix):
        return None
    return (ctx.main_worktree.parent / f"{ctx.main_worktree.name}-wt-{suffix}").resolve()


def _worktree_by_path(ctx: RepoContext, path: Path) -> Worktree | None:
    resolved = path.resolve()
    for wt in ctx.worktrees:
        if wt.path.resolve() == resolved:
            return wt
    return None


def _reconcile_managed_entry_payload(ctx: RepoContext, payload: dict[str, Any]) -> dict[str, Any]:
    """Re-home registry entries when the recorded main checkout no longer exists."""
    reconciled = dict(payload)
    current_main = ctx.main_worktree.resolve()
    recorded_main = _absolute_resolved_path(reconciled["main_worktree"], field="main_worktree")
    if recorded_main != current_main and _worktree_by_path(ctx, recorded_main) is None:
        reconciled["main_worktree"] = str(current_main)
    return reconciled


def _managed_worktree_path_is_valid(ctx: RepoContext, *, branch: str, worktree: Path, expected_worktree: Path) -> bool:
    if worktree == expected_worktree:
        return True
    wt = _worktree_by_path(ctx, worktree)
    return wt is not None and wt.branch == f"refs/heads/{branch}"


def _managed_entry_from_payload(ctx: RepoContext, key: str, payload: Any) -> ManagedWorktree:
    if not isinstance(payload, dict) or set(payload) != MANAGED_ENTRY_FIELDS:
        raise WtreeError(f"managed registry entry {key!r} has an invalid schema")
    branch = payload["branch"]
    if not isinstance(branch, str) or not branch or branch != key:
        raise WtreeError(f"managed registry entry key does not match branch: {key!r}")
    expected_worktree = _managed_default_worktree_path(ctx, branch)
    if expected_worktree is None:
        raise WtreeError(f"managed registry branch is not a default wts branch: {branch}")
    main_worktree = _absolute_resolved_path(payload["main_worktree"], field="main_worktree")
    worktree = _absolute_resolved_path(payload["worktree"], field="worktree")
    if main_worktree != ctx.main_worktree.resolve():
        raise WtreeError(f"managed registry entry {branch!r} belongs to another main worktree")
    if not _managed_worktree_path_is_valid(
        ctx,
        branch=branch,
        worktree=worktree,
        expected_worktree=expected_worktree,
    ):
        raise WtreeError(f"managed registry entry {branch!r} has a non-default worktree path")
    base = payload["base"]
    if not isinstance(base, str) or not base:
        raise WtreeError(f"managed registry entry {branch!r} has an invalid base")
    created_at = _aware_timestamp(payload["created_at"], field="created_at")
    state = payload["state"]
    if not isinstance(state, str) or state not in MANAGED_STATES:
        raise WtreeError(f"managed registry entry {branch!r} has an unknown state")
    return ManagedWorktree(
        branch=branch,
        main_worktree=main_worktree,
        worktree=worktree,
        base=base,
        created_at=created_at,
        state=state,
    )


def load_managed_registry(ctx: RepoContext) -> dict[str, ManagedWorktree]:
    path = managed_registry_path(ctx)
    if not path.exists() and not path.is_symlink():
        return {}
    _private_regular_file(path)
    try:
        payload = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=_reject_duplicate_json_keys)
    except (OSError, json.JSONDecodeError) as exc:
        raise WtreeError(f"cannot read managed registry {path}: {exc}") from exc
    if not isinstance(payload, dict) or set(payload) != {"version", "entries"}:
        raise WtreeError(f"managed registry has an invalid top-level schema: {path}")
    if type(payload["version"]) is not int or payload["version"] != MANAGED_REGISTRY_VERSION:
        raise WtreeError(f"unsupported managed registry version: {payload['version']!r}")
    raw_entries = payload["entries"]
    if not isinstance(raw_entries, dict):
        raise WtreeError("managed registry entries must be an object")
    return {
        key: _managed_entry_from_payload(ctx, key, _reconcile_managed_entry_payload(ctx, entry))
        for key, entry in raw_entries.items()
    }


def write_managed_registry(ctx: RepoContext, entries: dict[str, ManagedWorktree]) -> None:
    path = managed_registry_path(ctx)
    if path.exists() or path.is_symlink():
        _private_regular_file(path)
    normalized: dict[str, ManagedWorktree] = {}
    for key, entry in entries.items():
        if not isinstance(entry, ManagedWorktree):
            raise WtreeError(f"managed registry entry {key!r} is not a ManagedWorktree")
        payload = {
            "branch": entry.branch,
            "main_worktree": str(entry.main_worktree),
            "worktree": str(entry.worktree),
            "base": entry.base,
            "created_at": entry.created_at,
            "state": entry.state,
        }
        normalized[key] = _managed_entry_from_payload(ctx, key, payload)
    serialized = {
        "version": MANAGED_REGISTRY_VERSION,
        "entries": {
            key: {
                "branch": entry.branch,
                "main_worktree": str(entry.main_worktree),
                "worktree": str(entry.worktree),
                "base": entry.base,
                "created_at": entry.created_at,
                "state": entry.state,
            }
            for key, entry in sorted(normalized.items())
        },
    }
    fd, temp_name = tempfile.mkstemp(prefix=f".{MANAGED_REGISTRY_FILE}.", suffix=".tmp", dir=path.parent)
    temp_path = Path(temp_name)
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as temp_file:
            json.dump(serialized, temp_file, indent=2, sort_keys=True)
            temp_file.write("\n")
            temp_file.flush()
            os.fsync(temp_file.fileno())
        os.replace(temp_path, path)
    except BaseException:
        with contextlib.suppress(OSError):
            os.close(fd)
        with contextlib.suppress(FileNotFoundError):
            temp_path.unlink()
        raise


def managed_entry_from_session_state(ctx: RepoContext, wt: Worktree) -> ManagedWorktree | None:
    if wt.bare or wt.detached or not wt.branch or not wt.branch.startswith("refs/heads/"):
        return None
    branch = wt.branch.removeprefix("refs/heads/")
    worktree = wt.path.resolve()
    expected_worktree = _managed_default_worktree_path(ctx, branch)
    if expected_worktree is None or worktree != expected_worktree:
        return None
    try:
        path = session_state_path(worktree)
        if path.is_symlink() or not path.is_file():
            return None
        payload = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=_reject_duplicate_json_keys)
    except (OSError, WtreeError, json.JSONDecodeError):
        return None
    expected_fields = {"workdir", "base", "branch", "detached", "main_worktree", "source", "bound_at"}
    if not isinstance(payload, dict) or set(payload) != expected_fields:
        return None
    if payload["source"] != "create" or payload["branch"] != branch or payload["detached"] is not False:
        return None
    try:
        recorded_worktree = _absolute_resolved_path(payload["workdir"], field="workdir")
        recorded_main = _absolute_resolved_path(payload["main_worktree"], field="main_worktree")
        created_at = _aware_timestamp(payload["bound_at"], field="bound_at")
    except WtreeError:
        return None
    base = payload["base"]
    if recorded_worktree != worktree or recorded_main != ctx.main_worktree.resolve():
        return None
    if not isinstance(base, str) or not base:
        return None
    return ManagedWorktree(
        branch=branch,
        main_worktree=recorded_main,
        worktree=recorded_worktree,
        base=base,
        created_at=created_at,
        state="active",
    )


def _inventory_item(
    *,
    item_type: str,
    path: Path | None,
    branch: str | None,
    head: str | None,
    ownership_source: str | None,
    state: str,
    reason: str | None = None,
    detail: str | None = None,
) -> dict[str, Any]:
    return {
        "item_type": item_type,
        "path": str(path) if path is not None else None,
        "branch": branch,
        "head": head,
        "ownership_source": ownership_source,
        "state": state,
        "reason": reason,
        "detail": detail,
    }


def _path_below(path: Path, root: Path) -> bool:
    try:
        path.resolve().relative_to(root.resolve())
        return True
    except ValueError:
        return False


def _local_branch_head(ctx: RepoContext, branch: str) -> str | None:
    proc = run(
        ["git", "-C", str(ctx.root), "rev-parse", "--verify", f"refs/heads/{branch}^{{commit}}"],
        check=False,
    )
    if proc.returncode != 0:
        return None
    return proc.stdout.strip() or None


def _origin_main_head(ctx: RepoContext) -> str | None:
    proc = run(
        [
            "git",
            "-C",
            str(ctx.root),
            "rev-parse",
            "--verify",
            "refs/remotes/origin/main^{commit}",
        ],
        check=False,
    )
    if proc.returncode != 0:
        return None
    return proc.stdout.strip() or None


class _CleanupBlocked(WtreeError):
    def __init__(self, reason: str, detail: str):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail


def fetch_exact_origin_main(ctx: RepoContext) -> str:
    command = [
        "git",
        "-C",
        str(ctx.root),
        "fetch",
        "--no-tags",
        "origin",
        "+refs/heads/main:refs/remotes/origin/main",
    ]
    proc = run(command, check=False)
    if proc.returncode != 0:
        details = (proc.stderr or proc.stdout or "git fetch failed").strip()
        missing_markers = ("couldn't find remote ref", "could not find remote ref")
        reason = "repo-origin-main-missing" if any(marker in details.lower() for marker in missing_markers) else "repo-fetch-failed"
        raise _CleanupBlocked(reason, details)
    head = _origin_main_head(ctx)
    if head is None:
        raise _CleanupBlocked(
            "repo-origin-main-missing",
            "fresh fetch did not resolve refs/remotes/origin/main^{commit}",
        )
    return head


def _normalized_process_path(value: str | Path) -> Path:
    return Path(os.path.abspath(os.path.expanduser(str(value)))).resolve(strict=False)


def _launcher_workspaces(argv: list[str]) -> tuple[list[Path], list[str]]:
    if not argv:
        return [], []
    executable = Path(argv[0]).name.lower()
    paths: list[Path] = []
    errors: list[str] = []
    index = 1
    while index < len(argv):
        argument = argv[index]
        value: str | None = None
        recognized = False
        if (executable == "codex" or executable.startswith("codex-")) and argument == "-C":
            recognized = True
            if index + 1 < len(argv):
                value = argv[index + 1]
                index += 1
        elif "cursor" in executable and argument == "--workspace":
            recognized = True
            if index + 1 < len(argv):
                value = argv[index + 1]
                index += 1
        elif "cursor" in executable and argument.startswith("--workspace="):
            recognized = True
            value = argument.partition("=")[2]
        if recognized:
            if not value:
                errors.append(f"launcher argument {argument!r} has no workspace path")
            else:
                paths.append(_normalized_process_path(value))
        index += 1
    return paths, errors


def _linux_active_worktree_paths() -> tuple[set[Path], list[str]]:
    active: set[Path] = set()
    errors: list[str] = []
    proc_root = Path("/proc")
    try:
        processes = list(proc_root.iterdir())
    except OSError as exc:
        return set(), [f"cannot enumerate /proc: {exc}"]
    uid = os.getuid()
    for process in processes:
        if not process.name.isdigit():
            continue
        try:
            if process.stat().st_uid != uid:
                continue
        except FileNotFoundError:
            continue
        except OSError as exc:
            errors.append(f"cannot inspect process {process.name}: {exc}")
            continue
        try:
            cwd = os.readlink(process / "cwd")
            active.add(_normalized_process_path(cwd))
        except FileNotFoundError:
            continue
        except OSError as exc:
            errors.append(f"cannot inspect cwd for process {process.name}: {exc}")
        try:
            raw_argv = (process / "cmdline").read_bytes()
            argv = [part.decode("utf-8") for part in raw_argv.split(b"\0") if part]
            launcher_paths, launcher_errors = _launcher_workspaces(argv)
            active.update(launcher_paths)
            errors.extend(f"process {process.name}: {error}" for error in launcher_errors)
        except FileNotFoundError:
            continue
        except (OSError, UnicodeDecodeError) as exc:
            errors.append(f"cannot inspect command for process {process.name}: {exc}")
    return active, errors


def _macos_active_worktree_paths() -> tuple[set[Path], list[str]]:
    active: set[Path] = set()
    errors: list[str] = []
    uid = os.getuid()
    ps = run(["ps", "-axo", "uid=,pid=,command="], check=False)
    if ps.returncode != 0:
        return set(), [f"cannot inspect same-user processes: {(ps.stderr or ps.stdout or '').strip()}"]
    commands: dict[int, list[str]] = {}
    same_user_pids: set[int] = set()
    for raw_line in ps.stdout.splitlines():
        fields = raw_line.strip().split(None, 2)
        if len(fields) < 2:
            if raw_line.strip():
                errors.append(f"malformed ps row: {raw_line.strip()!r}")
            continue
        try:
            row_uid = int(fields[0])
            pid = int(fields[1])
        except ValueError:
            errors.append(f"malformed ps row: {raw_line.strip()!r}")
            continue
        if row_uid != uid:
            continue
        same_user_pids.add(pid)
        command = fields[2] if len(fields) == 3 else ""
        try:
            commands[pid] = shlex.split(command) if command else []
        except ValueError as exc:
            errors.append(f"cannot parse command for process {pid}: {exc}")

    lsof = run(["/usr/sbin/lsof", "-n", "-Fpn", "-a", "-d", "cwd"], check=False)
    if lsof.returncode != 0:
        errors.append(f"cannot inspect process cwd values: {(lsof.stderr or lsof.stdout or '').strip()}")
    else:
        current_pid: int | None = None
        for line in lsof.stdout.splitlines():
            if not line:
                continue
            if line.startswith("p"):
                try:
                    current_pid = int(line[1:])
                except ValueError:
                    current_pid = None
                    errors.append(f"malformed lsof pid record: {line!r}")
            elif line.startswith("n"):
                if current_pid is None or current_pid not in same_user_pids or not line[1:]:
                    continue
                active.add(_normalized_process_path(line[1:]))
            elif line == "fcwd":
                continue
            else:
                errors.append(f"malformed lsof record: {line!r}")

    for pid, argv in commands.items():
        launcher_paths, launcher_errors = _launcher_workspaces(argv)
        active.update(launcher_paths)
        errors.extend(f"process {pid}: {error}" for error in launcher_errors)
    return active, errors


def detect_active_worktree_paths() -> tuple[set[Path], list[str]]:
    if sys.platform == "darwin":
        return _macos_active_worktree_paths()
    if sys.platform.startswith("linux"):
        return _linux_active_worktree_paths()
    return set(), [f"active worktree detection is unsupported on {sys.platform}"]


def git_operation_reason(worktree: Path) -> str | None:
    markers = (
        ("merge", "MERGE_HEAD", False),
        ("rebase", "rebase-merge", True),
        ("rebase", "rebase-apply", True),
        ("cherry-pick", "CHERRY_PICK_HEAD", False),
        ("revert", "REVERT_HEAD", False),
        ("bisect", "BISECT_LOG", False),
        ("sequencer", "sequencer", True),
    )
    for reason, marker, directory in markers:
        proc = run(
            ["git", "-C", str(worktree), "rev-parse", "--git-path", marker],
            check=False,
        )
        if proc.returncode != 0 or not proc.stdout.strip():
            return "git-state-unreadable"
        path = Path(proc.stdout.strip())
        if not path.is_absolute():
            path = worktree / path
        if (path.is_dir() if directory else path.is_file()):
            return reason
    return None


def _session_ownership(
    ctx: RepoContext,
    wt: Worktree,
    code_root: Path,
) -> tuple[ManagedWorktree | None, str, str]:
    worktree = wt.path.resolve()
    if worktree == ctx.main_worktree.resolve():
        return None, "worktree-unmanaged", "primary worktree is never cleanup-managed"
    if not _path_below(worktree, code_root):
        return None, "worktree-unmanaged", f"worktree is outside code root {code_root.resolve()}"
    if wt.bare or wt.detached or not wt.branch or not wt.branch.startswith("refs/heads/"):
        return None, "worktree-unmanaged", "detached, bare, or non-local-branch worktree is not managed"
    branch = wt.branch.removeprefix("refs/heads/")
    expected_worktree = _managed_default_worktree_path(ctx, branch)
    if expected_worktree is None or expected_worktree != worktree:
        return None, "worktree-unmanaged", "worktree path and branch do not match the default wts shape"
    try:
        linked_ctx = repo_context(worktree)
    except WtreeError as exc:
        return None, "worktree-owner-record-invalid", f"cannot validate worktree repository identity: {exc}"
    if linked_ctx.common_dir.resolve() != ctx.common_dir.resolve():
        return None, "worktree-owner-record-mismatch", "worktree belongs to another Git common directory"
    try:
        path = session_state_path(worktree)
    except WtreeError as exc:
        return None, "worktree-owner-record-invalid", f"cannot locate owner record: {exc}"
    if not path.exists() and not path.is_symlink():
        return None, "worktree-owner-record-missing", f"owner record is missing: {path}"
    try:
        file_stat = path.lstat()
    except OSError as exc:
        return None, "worktree-owner-record-invalid", f"cannot inspect owner record {path}: {exc}"
    if stat.S_ISLNK(file_stat.st_mode) or not stat.S_ISREG(file_stat.st_mode):
        return None, "worktree-owner-record-invalid", f"owner record is not a regular non-symlink file: {path}"
    try:
        payload = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=_reject_duplicate_json_keys)
    except (OSError, WtreeError, json.JSONDecodeError) as exc:
        return None, "worktree-owner-record-invalid", f"cannot read owner record {path}: {exc}"
    expected_fields = {"workdir", "base", "branch", "detached", "main_worktree", "source", "bound_at"}
    if not isinstance(payload, dict) or set(payload) != expected_fields:
        return None, "worktree-owner-record-invalid", f"owner record has an invalid schema: {path}"
    if payload["source"] != "create":
        return None, "worktree-unmanaged", f"owner record source is {payload['source']!r}, not 'create'"
    if payload["branch"] != branch or payload["detached"] is not False:
        return None, "worktree-owner-record-mismatch", "owner record branch or detached state disagrees with Git"
    if payload["base"] != "origin/main":
        return None, "worktree-owner-record-mismatch", "owner record base is not origin/main"
    try:
        recorded_worktree = _absolute_resolved_path(payload["workdir"], field="workdir")
        recorded_main = _absolute_resolved_path(payload["main_worktree"], field="main_worktree")
        created_at = _aware_timestamp(payload["bound_at"], field="bound_at")
    except WtreeError as exc:
        return None, "worktree-owner-record-invalid", f"owner record is invalid: {exc}"
    if recorded_worktree != worktree or recorded_main != ctx.main_worktree.resolve():
        return None, "worktree-owner-record-mismatch", "owner record paths disagree with Git registration"
    return (
        ManagedWorktree(
            branch=branch,
            main_worktree=recorded_main,
            worktree=recorded_worktree,
            base="origin/main",
            created_at=created_at,
            state="active",
        ),
        "",
        "",
    )


def managed_inventory(ctx: RepoContext, code_root: Path) -> dict[str, Any]:
    code_root = code_root.expanduser().resolve()
    managed: list[dict[str, Any]] = []
    preserved: list[dict[str, Any]] = []
    failures: list[dict[str, Any]] = []
    registry_error: WtreeError | None = None
    try:
        registry = load_managed_registry(ctx)
    except WtreeError as exc:
        registry = {}
        registry_error = exc
        failures.append(
            _inventory_item(
                item_type="branch",
                path=None,
                branch=None,
                head=None,
                ownership_source=None,
                state="preserved",
                reason="worktree-owner-record-invalid",
                detail=str(exc),
            )
        )

    consumed_registry: set[str] = set()
    entries_by_path = {entry.worktree.resolve(): entry for entry in registry.values() if entry.state == "active"}
    for wt in ctx.worktrees:
        worktree = wt.path.resolve()
        branch = wt.branch.removeprefix("refs/heads/") if wt.branch and wt.branch.startswith("refs/heads/") else None
        if worktree == ctx.main_worktree.resolve():
            preserved.append(
                _inventory_item(
                    item_type="worktree",
                    path=worktree,
                    branch=branch,
                    head=wt.head,
                    ownership_source=None,
                    state="preserved",
                    reason="worktree-unmanaged",
                    detail="primary worktree is never cleanup-managed",
                )
            )
            continue
        if registry_error is not None:
            preserved.append(
                _inventory_item(
                    item_type="worktree",
                    path=worktree,
                    branch=branch,
                    head=wt.head,
                    ownership_source=None,
                    state="preserved",
                    reason="worktree-owner-record-invalid",
                    detail=str(registry_error),
                )
            )
            if branch:
                preserved.append(
                    _inventory_item(
                        item_type="branch",
                        path=worktree,
                        branch=branch,
                        head=wt.head,
                        ownership_source=None,
                        state="preserved",
                        reason="branch-owner-unproven",
                        detail="invalid managed registry prevents branch ownership proof",
                    )
                )
            continue

        entry = registry.get(branch or "")
        path_entry = entries_by_path.get(worktree)
        if entry is None and path_entry is not None:
            preserved.extend(
                [
                    _inventory_item(
                        item_type="worktree",
                        path=worktree,
                        branch=branch,
                        head=wt.head,
                        ownership_source="registry",
                        state="preserved",
                        reason="worktree-owner-record-mismatch",
                        detail=f"registry expects branch {path_entry.branch!r} at this worktree",
                    ),
                    _inventory_item(
                        item_type="branch",
                        path=worktree,
                        branch=branch,
                        head=wt.head,
                        ownership_source=None,
                        state="preserved",
                        reason="branch-owner-unproven",
                        detail="the branch attached to the mismatched worktree has no ownership proof",
                    ),
                ]
            )
            continue

        if entry is not None:
            consumed_registry.add(entry.branch)
            if entry.state != "active" or entry.worktree.resolve() != worktree:
                reason = "worktree-owner-record-mismatch"
                detail = "active Git worktree disagrees with the registry lifecycle or path"
            elif entry.base != "origin/main":
                reason = "worktree-owner-record-mismatch"
                detail = "managed registry base is not origin/main"
            elif not _path_below(worktree, code_root):
                reason = "worktree-unmanaged"
                detail = f"worktree is outside code root {code_root.resolve()}"
            else:
                managed.extend(
                    [
                        _inventory_item(
                            item_type="worktree",
                            path=worktree,
                            branch=entry.branch,
                            head=wt.head,
                            ownership_source="registry",
                            state="potential",
                        ),
                        _inventory_item(
                            item_type="branch",
                            path=worktree,
                            branch=entry.branch,
                            head=wt.head,
                            ownership_source="registry",
                            state="potential",
                        ),
                    ]
                )
                continue
        else:
            session_entry, reason, detail = _session_ownership(ctx, wt, code_root)
            if session_entry is not None:
                managed.extend(
                    [
                        _inventory_item(
                            item_type="worktree",
                            path=worktree,
                            branch=session_entry.branch,
                            head=wt.head,
                            ownership_source="session-state",
                            state="potential",
                        ),
                        _inventory_item(
                            item_type="branch",
                            path=worktree,
                            branch=session_entry.branch,
                            head=wt.head,
                            ownership_source="session-state",
                            state="potential",
                        ),
                    ]
                )
                continue

        preserved.append(
            _inventory_item(
                item_type="worktree",
                path=worktree,
                branch=branch,
                head=wt.head,
                ownership_source="registry" if entry is not None else None,
                state="preserved",
                reason=reason,
                detail=detail,
            )
        )
        if branch:
            preserved.append(
                _inventory_item(
                    item_type="branch",
                    path=worktree,
                    branch=branch,
                    head=wt.head,
                    ownership_source="registry" if entry is not None else None,
                    state="preserved",
                    reason="branch-owner-unproven",
                    detail="worktree ownership was not proven, so its branch is preserved",
                )
            )

    for branch, entry in registry.items():
        if branch in consumed_registry:
            continue
        head = _local_branch_head(ctx, branch)
        if entry.state == "worktree-removed":
            if entry.base != "origin/main":
                preserved.append(
                    _inventory_item(
                        item_type="branch",
                        path=None,
                        branch=branch,
                        head=head,
                        ownership_source="registry",
                        state="preserved",
                        reason="branch-owner-unproven",
                        detail="managed registry base is not origin/main",
                    )
                )
                continue
            if not _path_below(entry.main_worktree, code_root) or not _path_below(entry.worktree, code_root):
                preserved.append(
                    _inventory_item(
                        item_type="branch",
                        path=None,
                        branch=branch,
                        head=head,
                        ownership_source="registry",
                        state="preserved",
                        reason="branch-owner-unproven",
                        detail=f"registry-owned branch belongs to a worktree outside code root {code_root}",
                    )
                )
                continue
            managed.append(
                _inventory_item(
                    item_type="branch",
                    path=None,
                    branch=branch,
                    head=head,
                    ownership_source="registry",
                    state="potential",
                )
            )
            continue
        preserved.extend(
            [
                _inventory_item(
                    item_type="worktree",
                    path=entry.worktree,
                    branch=branch,
                    head=head,
                    ownership_source="registry",
                    state="preserved",
                    reason="worktree-owner-record-mismatch",
                    detail="registry marks the worktree active, but Git does not register it",
                ),
                _inventory_item(
                    item_type="branch",
                    path=entry.worktree,
                    branch=branch,
                    head=head,
                    ownership_source="registry",
                    state="preserved",
                    reason="branch-owner-unproven",
                    detail="active registry lifecycle is inconsistent with Git worktree registration",
                ),
            ]
        )

    sort_key = lambda item: (item["item_type"], item["path"] or "", item["branch"] or "", item["reason"] or "")
    return {
        "repo": str(ctx.main_worktree.resolve()),
        "common_dir": str(ctx.common_dir.resolve()),
        "origin_main": _origin_main_head(ctx),
        "managed": sorted(managed, key=sort_key),
        "preserved": sorted(preserved, key=sort_key),
        "failures": sorted(failures, key=sort_key),
    }


def remove_matching_legacy_session_state(worktree: Path) -> None:
    """Remove only a legacy root record provably owned by this helper/worktree."""
    legacy = worktree / LEGACY_SESSION_STATE_FILE
    if not legacy.is_file() or legacy.is_symlink():
        return
    try:
        payload = json.loads(legacy.read_text(encoding="utf-8"))
        recorded_workdir = Path(payload["workdir"]).expanduser().resolve()
    except (OSError, KeyError, TypeError, ValueError, json.JSONDecodeError):
        return
    required = {"base", "branch", "detached", "main_worktree", "source", "bound_at"}
    if not required.issubset(payload):
        return
    if payload.get("source") not in SESSION_STATE_SOURCES:
        return
    if recorded_workdir != worktree.resolve():
        return
    legacy.unlink()


def write_session_state(
    worktree: Path,
    *,
    base: str,
    branch: str | None,
    detached: bool,
    main_worktree: Path,
    source: str,
) -> Path:
    payload = {
        "workdir": str(worktree.resolve()),
        "base": base,
        "branch": branch,
        "detached": detached,
        "main_worktree": str(main_worktree.resolve()),
        "source": source,
        "bound_at": datetime.now(timezone.utc).isoformat(),
    }
    path = session_state_path(worktree)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    remove_matching_legacy_session_state(worktree)
    return path


def branch_has_worktree(ctx: RepoContext, branch: str) -> Path | None:
    ref = branch if branch.startswith("refs/") else f"refs/heads/{branch}"
    matches = [wt.path for wt in ctx.worktrees if wt.branch == ref]
    if not matches:
        return None
    if len(matches) > 1:
        listed = ", ".join(str(path) for path in matches)
        raise WtreeError(f"branch {branch} matched multiple worktrees: {listed}")
    return matches[0]


def worktree_snapshot(ctx: RepoContext, wt: Worktree) -> WorktreeSnapshot:
    return WorktreeSnapshot(
        common_dir=ctx.common_dir.resolve(),
        path=wt.path.resolve(),
        head=wt.head,
        branch=wt.branch,
        detached=wt.detached,
        bare=wt.bare,
        locked=wt.locked,
        prunable=wt.prunable,
    )


def snapshot_for_worktree(ctx: RepoContext, target: Path) -> WorktreeSnapshot:
    matches = [wt for wt in ctx.worktrees if wt.path.resolve() == target.resolve()]
    if len(matches) != 1:
        raise WtreeError(f"worktree identity changed: expected one registration for {target}")
    return worktree_snapshot(ctx, matches[0])


@contextlib.contextmanager
def repo_lock(ctx: RepoContext) -> Iterator[None]:
    lock_path = ctx.common_dir / "wtree-submodule.lock"
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    with lock_path.open("w") as lock_file:
        if fcntl is not None:
            fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX)
        try:
            yield
        finally:
            if fcntl is not None:
                fcntl.flock(lock_file.fileno(), fcntl.LOCK_UN)


def submodule_paths(worktree: Path) -> list[str]:
    gitmodules = worktree / ".gitmodules"
    if not gitmodules.exists():
        return []
    proc = run(
        [
            "git",
            "-C",
            str(worktree),
            "config",
            "--file",
            ".gitmodules",
            "--name-only",
            "--get-regexp",
            r"^submodule\..*\.path$",
        ],
        check=False,
    )
    if proc.returncode != 0:
        return []
    paths: list[str] = []
    for key in proc.stdout.splitlines():
        value = git(worktree, "config", "--file", ".gitmodules", "--get", key)
        if value:
            paths.append(value)
    return paths


def gitlink_sha(worktree: Path, submodule_path: str) -> str | None:
    out = git(worktree, "ls-files", "-s", "--", submodule_path, check=False)
    if not out:
        return None
    meta = out.split("\t", 1)[0].split()
    if len(meta) < 2 or meta[0] != "160000":
        raise WtreeError(f"{submodule_path} is not recorded as a gitlink in {worktree}")
    return meta[1]


def is_empty_dir(path: Path) -> bool:
    return path.is_dir() and not any(path.iterdir())


def repo_toplevel_if_exact(path: Path) -> Path | None:
    if not path.exists() or path.is_symlink():
        return None
    proc = run(["git", "-C", str(path), "rev-parse", "--show-toplevel"], check=False)
    if proc.returncode != 0 or not proc.stdout:
        return None
    top = Path(proc.stdout.strip()).resolve()
    return top if top == path.resolve() else None


def is_dirty_repo(path: Path) -> bool:
    out = git(path, "status", "--porcelain=v1", "--untracked-files=all")
    return bool(out.strip())


def remote_contains(path: Path, commit: str) -> bool:
    out = git(path, "branch", "-r", "--contains", commit, check=False)
    return bool(out.strip())


def unpushed_local_refs(path: Path, expected_sha: str | None = None) -> list[str]:
    problems: list[str] = []
    branches = git(path, "for-each-ref", "--format=%(refname:short)", "refs/heads", check=False)
    for branch in [line.strip() for line in branches.splitlines() if line.strip()]:
        upstream_proc = run(
            ["git", "-C", str(path), "rev-parse", "--abbrev-ref", f"{branch}@{{upstream}}"],
            check=False,
        )
        if upstream_proc.returncode == 0 and upstream_proc.stdout.strip():
            upstream = upstream_proc.stdout.strip()
            ahead = git(path, "rev-list", "--count", f"{upstream}..{branch}", check=False)
            if ahead.isdigit() and int(ahead) > 0:
                problems.append(f"{branch} is {ahead} commit(s) ahead of {upstream}")
        else:
            tip = git(path, "rev-parse", branch)
            if not remote_contains(path, tip):
                problems.append(f"{branch} has no upstream and is not contained in any remote branch")

    head = git(path, "rev-parse", "HEAD", check=False)
    if head and expected_sha and head != expected_sha and not remote_contains(path, head):
        problems.append("detached HEAD is not contained in any remote branch")
    return problems


def cat_file_commit_exists(repo: Path, sha: str) -> bool:
    proc = run(["git", "-C", str(repo), "cat-file", "-e", f"{sha}^{{commit}}"], check=False)
    return proc.returncode == 0


def ensure_commit_available(canonical_submodule: Path, sha: str) -> None:
    if cat_file_commit_exists(canonical_submodule, sha):
        return
    git(canonical_submodule, "fetch", "--all", "--tags", "--prune")
    if not cat_file_commit_exists(canonical_submodule, sha):
        raise WtreeError(
            f"submodule commit {sha} is not available in {canonical_submodule}; "
            "fetch did not provide it"
        )


def ensure_canonical_submodule(ctx: RepoContext, submodule_path: str, needed_sha: str) -> tuple[Path, Path]:
    main = ctx.main_worktree
    canonical = main / submodule_path
    if canonical.is_symlink():
        raise WtreeError(f"canonical submodule path is a symlink, which Git rejects: {canonical}")
    if repo_toplevel_if_exact(canonical) is None:
        if canonical.exists() and not is_empty_dir(canonical):
            raise WtreeError(f"canonical submodule path exists but is not a git repo: {canonical}")
        git(main, "submodule", "update", "--init", "--", submodule_path)
    if repo_toplevel_if_exact(canonical) is None:
        raise WtreeError(f"failed to initialize canonical submodule checkout: {canonical}")
    ensure_commit_available(canonical, needed_sha)
    common_dir = abs_git_path(canonical, "--git-common-dir")
    return canonical, common_dir


def existing_canonical_submodule(ctx: RepoContext, submodule_path: str) -> tuple[Path, Path] | None:
    canonical = ctx.main_worktree / submodule_path
    if canonical.is_symlink() or repo_toplevel_if_exact(canonical) is None:
        return None
    return canonical, abs_git_path(canonical, "--git-common-dir")


def submodule_layout(target: Path, canonical_common_dir: Path) -> dict[str, Any]:
    if target.is_symlink():
        return {"kind": "symlink"}
    if not target.exists():
        return {"kind": "missing"}
    if is_empty_dir(target):
        return {"kind": "empty"}
    top = repo_toplevel_if_exact(target)
    if top is None:
        return {"kind": "non-git"}
    common_dir = abs_git_path(target, "--git-common-dir")
    head = git(target, "rev-parse", "HEAD", check=False) or None
    if common_dir == canonical_common_dir:
        return {"kind": "shared", "common_dir": str(common_dir), "head": head}
    return {"kind": "independent", "common_dir": str(common_dir), "head": head}


def ensure_convertible_submodule(path: Path, expected_sha: str, force: bool) -> None:
    if force:
        return
    if is_dirty_repo(path):
        raise WtreeError(f"refusing to convert dirty submodule checkout: {path}")
    problems = unpushed_local_refs(path, expected_sha)
    if problems:
        joined = "; ".join(problems)
        raise WtreeError(f"refusing to convert submodule with local-only refs: {path}: {joined}")


def remove_empty_dir(path: Path) -> None:
    if path.exists():
        if is_empty_dir(path):
            path.rmdir()
        else:
            raise WtreeError(f"path is not empty: {path}")


def ensure_shared_submodule(ctx: RepoContext, worktree: Path, submodule_path: str, force: bool) -> dict[str, Any]:
    expected_sha = gitlink_sha(worktree, submodule_path)
    if expected_sha is None:
        return {"path": submodule_path, "status": "not-recorded"}

    canonical, canonical_common_dir = ensure_canonical_submodule(ctx, submodule_path, expected_sha)
    target = worktree / submodule_path
    is_main_submodule = worktree.resolve() == ctx.main_worktree.resolve()

    if is_main_submodule:
        head = git(canonical, "rev-parse", "HEAD", check=False)
        if head != expected_sha:
            if is_dirty_repo(canonical) and not force:
                raise WtreeError(f"canonical submodule has dirty changes and is not at gitlink SHA: {canonical}")
            git(ctx.main_worktree, "submodule", "update", "--init", "--", submodule_path)
        git(worktree, "submodule", "init", "--", submodule_path)
        return {"path": submodule_path, "status": "canonical", "expected": expected_sha}

    layout = submodule_layout(target, canonical_common_dir)
    kind = layout["kind"]

    if kind == "symlink":
        if not force:
            raise WtreeError(f"submodule path is a symlink; rerun with --force to replace it: {target}")
        target.unlink()
        kind = "missing"

    if kind in {"missing", "empty"}:
        if kind == "empty":
            target.rmdir()
        target.parent.mkdir(parents=True, exist_ok=True)
        git(canonical, "worktree", "add", "--detach", str(target), expected_sha)
    elif kind == "shared":
        head = layout.get("head")
        if head != expected_sha:
            if is_dirty_repo(target) and not force:
                raise WtreeError(f"shared submodule worktree is dirty and at {head}, expected {expected_sha}: {target}")
            git(target, "checkout", "--detach", expected_sha)
    elif kind == "independent":
        ensure_convertible_submodule(target, expected_sha, force)
        git(worktree, "submodule", "deinit", "-f", "--", submodule_path, check=False)
        remove_empty_dir(target)
        git(canonical, "worktree", "add", "--detach", str(target), expected_sha)
    else:
        raise WtreeError(f"submodule path exists but is not a usable git checkout: {target}")

    git(worktree, "submodule", "init", "--", submodule_path)
    return {"path": submodule_path, "status": "shared", "expected": expected_sha}


def repair_submodules_locked(ctx: RepoContext, worktree: Path, *, force: bool = False) -> list[dict[str, Any]]:
    root = repo_root(worktree)
    paths = submodule_paths(root)
    return [ensure_shared_submodule(ctx, root, path, force) for path in paths]


def repair_submodules(worktree: Path, *, force: bool = False) -> list[dict[str, Any]]:
    root = repo_root(worktree)
    ctx = repo_context(root)
    with repo_lock(ctx):
        results = repair_submodules_locked(ctx, root, force=force)
    return results


@dataclass(frozen=True)
class AgentRuntime:
    name: str
    shell_tool: str
    shell_param: str
    file_tool_policy: str
    file_tool_note: str
    apply: str


def _runtime(
    *,
    name: str,
    shell_tool: str,
    shell_param: str,
    file_tool_policy: str,
    file_tool_note: str,
    apply: str,
) -> AgentRuntime:
    return AgentRuntime(
        name=name,
        shell_tool=shell_tool,
        shell_param=shell_param,
        file_tool_policy=file_tool_policy,
        file_tool_note=file_tool_note,
        apply=apply,
    )


RUNTIME_CODEX = _runtime(
    name="codex",
    shell_tool="shell",
    shell_param="workdir",
    file_tool_policy="absolute-under-workdir",
    file_tool_note="Set workdir on every shell/exec call; prefer absolute paths under workdir for file tools.",
    apply="Set workdir=<target> on the next and all subsequent shell/exec tool calls until the task ends.",
)
RUNTIME_CLAUDE = _runtime(
    name="claude-code",
    shell_tool="Bash",
    shell_param="cwd",
    file_tool_policy="cwd-relative-ok",
    file_tool_note="Set cwd on Bash and Read/Edit/Grep when the tool exposes cwd; otherwise use absolute paths under workdir.",
    apply="Set cwd=<target> on the next Bash call and on Read/Edit/Grep when cwd is available; otherwise prefix with cd <target> && ...",
)
RUNTIME_CURSOR = _runtime(
    name="cursor",
    shell_tool="Shell",
    shell_param="working_directory",
    file_tool_policy="absolute-required",
    file_tool_note=(
        "Cursor Shell honors working_directory, but Read/Write/StrReplace/Grep stay anchored to the "
        "opened workspace root. After switching, use absolute paths under session-workdir for every "
        "file tool call; set working_directory on every Shell call."
    ),
    apply=(
        "Set working_directory=<target> on the next and all subsequent Shell tool calls. "
        "For Read/Write/StrReplace/Grep, use absolute paths under <target> — do not rely on workspace-relative paths."
    ),
)
RUNTIME_KIRO = _runtime(
    name="kiro",
    shell_tool="shell",
    shell_param="cwd",
    file_tool_policy="absolute-under-workdir",
    file_tool_note="Set cwd/workdir on shell tools; prefer absolute paths under workdir for file tools.",
    apply="Set cwd=<target> on the next shell tool call, or prefix with cd <target> && ...",
)
RUNTIME_ANTIGRAVITY = _runtime(
    name="antigravity",
    shell_tool="shell",
    shell_param="workdir",
    file_tool_policy="absolute-under-workdir",
    file_tool_note="Set workdir on shell tools; prefer absolute paths under workdir for file tools.",
    apply="Set workdir=<target> on the next shell tool call, or prefix with cd <target> && ...",
)
RUNTIME_SHELL = _runtime(
    name="shell",
    shell_tool="shell",
    shell_param="cd",
    file_tool_policy="absolute-under-workdir",
    file_tool_note="Run cd in the interactive shell; use absolute paths when the shell cwd is not persistent.",
    apply="Run cd <target> in the interactive shell, or prefix subsequent commands with cd <target> && ...",
)


def detect_agent_runtime() -> AgentRuntime:
    env = os.environ
    if env.get("CODEX_THREAD_ID") or env.get("CODEX_CI") or env.get("CODEX_MANAGED_BY_NPM") or env.get("CODEX_SANDBOX"):
        return RUNTIME_CODEX
    if env.get("CLAUDECODE") or env.get("CLAUDE_CODE") or env.get("CLAUDE_SESSION_ID"):
        return RUNTIME_CLAUDE
    if (
        env.get("CURSOR_AGENT")
        or env.get("CURSOR_TRACE_ID")
        or env.get("CURSOR_WORKSPACE_ID")
        or env.get("CURSOR_INVOKED_AS") == "agent"
    ):
        return RUNTIME_CURSOR
    if env.get("KIRO_AGENT") or env.get("KIRO_SESSION_ID"):
        return RUNTIME_KIRO
    if env.get("ANTIGRAVITY") or env.get("ANTIGRAVITY_SESSION_ID") or env.get("GEMINI_ANTIGRAVITY"):
        return RUNTIME_ANTIGRAVITY
    return RUNTIME_SHELL


def runtime_as_dict(runtime: AgentRuntime) -> dict[str, str]:
    return {
        "name": runtime.name,
        "shell_tool": runtime.shell_tool,
        "shell_param": runtime.shell_param,
        "file_tool_policy": runtime.file_tool_policy,
        "file_tool_note": runtime.file_tool_note,
        "apply": runtime.apply,
    }


def script_path() -> Path:
    return Path(__file__).resolve()


CURSOR_APP_MACOS = Path("/Applications/Cursor.app")
CURSOR_CLI_CANDIDATES = (
    CURSOR_APP_MACOS / "Contents/Resources/app/bin/cursor",
    Path("/usr/local/bin/cursor"),
)


def find_cursor_cli() -> Path | None:
    for candidate in CURSOR_CLI_CANDIDATES:
        if candidate.is_file():
            return candidate
    proc = run(["sh", "-lc", "command -v cursor"], check=False)
    if proc.returncode == 0 and proc.stdout and proc.stdout.strip():
        return Path(proc.stdout.strip())
    return None


def workspace_switch_payload(target: Path, *, mode: str = "new-window") -> dict[str, Any]:
    target_text = str(target.resolve())
    cli = find_cursor_cli()
    commands: dict[str, str] = {}
    if cli is not None:
        commands["new_window"] = f"{shlex.quote(str(cli))} -n {shlex.quote(target_text)}"
        commands["reuse_window"] = f"{shlex.quote(str(cli))} -r {shlex.quote(target_text)}"
    if sys.platform == "darwin" and CURSOR_APP_MACOS.exists():
        commands["macos_open_new_window"] = f"open -a Cursor -n {shlex.quote(target_text)}"
    if mode == "reuse-window":
        recommended = commands.get("reuse_window") or commands.get("new_window") or commands.get("macos_open_new_window") or ""
    else:
        recommended = commands.get("new_window") or commands.get("macos_open_new_window") or commands.get("reuse_window") or ""
    return {
        "required_for_zero_pollution": True,
        "why": (
            "Cursor Agent Read/Write/StrReplace/Grep resolve relative paths against the opened workspace "
            "folder. Opening the worktree as the workspace root is the only way to stop polluting the "
            "main checkout."
        ),
        "current_session_cannot_retarget_workspace_root": True,
        "recommended_mode": mode,
        "recommended_command": recommended,
        "commands": commands,
        "after_open": (
            "Continue the task in the Cursor window whose workspace root is the worktree. "
            "Start a new Agent chat there if needed, and stop editing in the old window."
        ),
    }


def run_workspace_switch(target: Path, *, mode: str = "new-window", dry_run: bool = False) -> dict[str, Any]:
    payload = workspace_switch_payload(target, mode=mode)
    command = payload["recommended_command"]
    if not command:
        raise WtreeError(
            "no Cursor CLI found; run Cursor Command Palette → "
            "Shell Command: Install 'cursor' command, or open the worktree folder manually"
        )
    payload["command"] = command
    if dry_run:
        payload["executed"] = False
        payload["dry_run"] = True
        return payload
    proc = run(["sh", "-lc", command], check=False)
    payload["executed"] = proc.returncode == 0
    payload["exit_code"] = proc.returncode
    stderr = (proc.stderr or "").strip()
    stdout = (proc.stdout or "").strip()
    if stderr:
        payload["stderr"] = stderr
    if stdout:
        payload["stdout"] = stdout
    if proc.returncode != 0:
        raise WtreeError(
            f"workspace switch command failed ({proc.returncode}): {command}\n{stderr or stdout}"
        )
    return payload


def maybe_open_workspace(target: Path, args: argparse.Namespace) -> dict[str, Any] | None:
    if not getattr(args, "open_workspace", False):
        return None
    return run_workspace_switch(
        target,
        mode=getattr(args, "workspace_mode", "new-window"),
        dry_run=getattr(args, "dry_run", False),
    )


def session_switch_payload(target: Path, *, ctx: RepoContext | None = None, meta: dict[str, Any] | None = None) -> dict[str, Any]:
    runtime = detect_agent_runtime()
    script = script_path()
    target_text = str(target.resolve())
    verify_command = f"python3 {shlex.quote(str(script))} session-check --expected {shlex.quote(target_text)}"
    shell_command = f"cd {shlex.quote(target_text)}"
    tool_call: dict[str, Any] = {
        "platform": runtime.name,
        "shell_tool": runtime.shell_tool,
        "shell_param": runtime.shell_param,
        "shell_value": target_text,
    }
    if runtime.shell_param == "cd":
        tool_call["shell_command"] = shell_command
    file_tools = {
        "policy": runtime.file_tool_policy,
        "root": target_text,
        "note": runtime.file_tool_note,
    }
    verify = {
        "command": verify_command,
        "shell_tool": runtime.shell_tool,
        "shell_param": runtime.shell_param,
        "shell_value": target_text,
    }
    payload: dict[str, Any] = {
        "must_switch_session": True,
        "runtime": runtime_as_dict(runtime),
        "workdir": target_text,
        "tool_call": tool_call,
        "file_tools": file_tools,
        "verify": verify,
        "shell_command": shell_command,
        "verify_command": verify_command,
        "agent_directive": {
            "bind_session_before_any_edits": True,
            "do_not_continue_in_main_worktree": str(ctx.main_worktree.resolve()) if ctx is not None else None,
            "next_shell_call_must_set": {
                runtime.shell_param: target_text,
            },
            "cursor_file_tools_must_use_absolute_paths_under": target_text,
        },
    }
    if meta:
        payload["worktree"] = meta
        if meta.get("state_file"):
            payload["session_state_file"] = meta["state_file"]
    ws = workspace_switch_payload(target, mode="new-window")
    if ws.get("recommended_command"):
        payload["workspace_switch"] = ws
        payload["agent_directive"]["open_cursor_workspace_before_edits"] = True
        payload["agent_directive"]["recommended_workspace_command"] = ws["recommended_command"]
    return payload


def session_switch_output(target: Path, *, ctx: RepoContext | None = None, meta: dict[str, Any] | None = None) -> dict[str, Any]:
    return {"session_switch": session_switch_payload(target, ctx=ctx, meta=meta)}


def print_session_switch(target: Path, *, ctx: RepoContext | None = None, meta: dict[str, Any] | None = None) -> None:
    payload = session_switch_payload(target, ctx=ctx, meta=meta)
    runtime = payload["runtime"]
    workdir = payload["workdir"]
    print(f"session-platform: {runtime['name']}")
    print(f"session-workdir: {workdir}")
    print(f"session-shell-tool: {runtime['shell_tool']}")
    print(f"session-shell-param: {runtime['shell_param']}={workdir}")
    print(f"session-switch: {runtime['apply'].replace('<target>', workdir)}")
    print(f"session-file-tools: {payload['file_tools']['policy']} — {payload['file_tools']['note']}")
    print(f"session-shell: {payload['shell_command']}")
    print(f"session-verify: {payload['verify_command']}")
    if runtime["shell_param"] != "cd":
        print(
            f"session-verify-tool: run session-verify with {runtime['shell_param']}={workdir} "
            f"on {runtime['shell_tool']}"
        )
    ws = payload.get("workspace_switch")
    if ws:
        print(f"session-workspace-switch-required: {ws['required_for_zero_pollution']}")
        if ws.get("recommended_command"):
            print(f"session-workspace-open: {ws['recommended_command']}")
        print(f"session-workspace-after: {ws['after_open']}")


def emit_worktree_result(
    target: Path,
    *,
    ctx: RepoContext,
    meta: dict[str, Any],
    json_output: bool,
    session_switch: bool,
    workspace_open: dict[str, Any] | None = None,
) -> None:
    if json_output:
        data: dict[str, Any] = {
            "worktree": str(target),
            "cd": f"cd {shlex.quote(str(target))}",
            "worktree_meta": meta,
        }
        if workspace_open is not None:
            data["workspace_open"] = workspace_open
        if session_switch:
            data.update(session_switch_output(target, ctx=ctx, meta=meta))
        print(json.dumps(data, indent=2, sort_keys=True))
        return
    print(f"worktree: {target}")
    print(f"base: {meta.get('base')}")
    if meta.get("branch"):
        print(f"branch: {meta['branch']}")
    print(f"cd {shlex.quote(str(target))}")
    if session_switch:
        print_session_switch(target, ctx=ctx, meta=meta)


def add_worktree(args: argparse.Namespace) -> None:
    ctx = repo_context(args.repo)
    if getattr(args, "slug", None):
        target = default_worktree_path(ctx, args.slug)
    elif args.path:
        target = resolve_path_arg(args.path)
    else:
        raise WtreeError("provide --path, --slug, or use create <slug>")

    base = resolve_default_base(ctx, args.base, allow_head=getattr(args, "allow_head_base", False))

    branch = args.branch
    if getattr(args, "auto_branch", False) and not branch and not args.detach:
        branch = default_branch_name(ctx, args.slug or target.name)

    if args.branch and args.detach:
        raise WtreeError("--branch and --detach are mutually exclusive")

    if getattr(args, "command", "add") == "create":
        expected_target = _managed_default_worktree_path(ctx, branch) if branch else None
        if (
            expected_target is None
            or expected_target != target.resolve()
            or not str(branch).startswith("chore/")
        ):
            raise WtreeError(
                f"create branch {branch!r} is incompatible with managed target {target}; "
                "omit --branch to use the default managed branch"
            )

    registered = next((wt for wt in ctx.worktrees if wt.path.resolve() == target.resolve()), None)
    if getattr(args, "command", "add") == "create" and (target.exists() or registered is not None):
        raise WtreeError(
            f"refusing to adopt existing create target: {target}; "
            "use switch for an existing registered worktree"
        )

    if target.exists():
        if registered is not None:
            if not args.no_repair:
                repair_submodules(target, force=args.force)
            state_file = write_session_state(
                target,
                base=base,
                branch=branch or (registered.branch.removeprefix("refs/heads/") if registered.branch else None),
                detached=registered.detached,
                main_worktree=ctx.main_worktree,
                source="add-existing",
            )
            meta = {
                "base": base,
                "branch": branch or (registered.branch.removeprefix("refs/heads/") if registered.branch else None),
                "detached": registered.detached,
                "reused_existing_worktree": True,
                "state_file": str(state_file),
            }
            workspace_open = maybe_open_workspace(target, args)
            emit_worktree_result(
                target,
                ctx=ctx,
                meta=meta,
                json_output=args.json,
                session_switch=not args.no_session_switch,
                workspace_open=workspace_open,
            )
            return
        raise WtreeError(f"refusing to overwrite existing path: {target}")

    with repo_lock(ctx):
        if args.detach:
            git(ctx.root, "worktree", "add", "--detach", str(target), base)
        elif branch:
            if ref_exists(ctx.root, f"refs/heads/{branch}"):
                if getattr(args, "reuse_branch", False):
                    git(ctx.root, "worktree", "add", str(target), branch)
                else:
                    existing = branch_has_worktree(ctx, branch)
                    if existing is not None:
                        raise WtreeError(
                            f"branch {branch} is already checked out at {existing}; "
                            "use switch instead of add/create"
                        )
                    raise WtreeError(
                        f"branch {branch} already exists locally; refusing to attach it to a fresh worktree. "
                        "Use switch, pick a new branch name, or pass --reuse-branch intentionally."
                    )
            else:
                git(ctx.root, "worktree", "add", "-b", branch, str(target), base)
        else:
            git(ctx.root, "worktree", "add", "--detach", str(target), base)

        if not args.no_submodules:
            repair_submodules_locked(ctx, target, force=args.force)
        if getattr(args, "command", "add") == "create":
            try:
                state_file = write_session_state(
                    target,
                    base=base,
                    branch=branch,
                    detached=args.detach,
                    main_worktree=ctx.main_worktree,
                    source="create",
                )
                created = Worktree(path=target, branch=f"refs/heads/{branch}")
                entry = managed_entry_from_session_state(ctx, created)
                if entry is None:
                    raise WtreeError(f"created worktree does not satisfy managed ownership rules: {target}")
                entries = load_managed_registry(ctx)
                entries[entry.branch] = entry
                write_managed_registry(ctx, entries)
            except (OSError, WtreeError) as transaction_error:
                rollback_errors: list[str] = []
                try:
                    rollback_ctx = repo_context(ctx.root)
                    _remove_worktree_locked(
                        rollback_ctx,
                        target,
                        force=False,
                        expected=snapshot_for_worktree(rollback_ctx, target),
                    )
                except WtreeError as rollback_error:
                    rollback_errors.append(str(rollback_error))
                try:
                    git(ctx.root, "branch", "-d", branch)
                except WtreeError as rollback_error:
                    rollback_errors.append(str(rollback_error))
                details = f"; rollback failed: {'; '.join(rollback_errors)}" if rollback_errors else ""
                raise WtreeError(f"failed to persist managed create state: {transaction_error}{details}") from transaction_error
        else:
            state_file = write_session_state(
                target,
                base=base,
                branch=branch,
                detached=args.detach,
                main_worktree=ctx.main_worktree,
                source=getattr(args, "command", "add"),
            )
    meta = {
        "base": base,
        "branch": branch,
        "detached": args.detach,
        "state_file": str(state_file),
    }
    workspace_open = maybe_open_workspace(target, args)
    emit_worktree_result(
        target,
        ctx=ctx,
        meta=meta,
        json_output=args.json,
        session_switch=not args.no_session_switch,
        workspace_open=workspace_open,
    )


def create_worktree(args: argparse.Namespace) -> None:
    args.slug = args.name
    args.auto_branch = True
    args.reuse_branch = False
    args.allow_head_base = False
    if not args.base:
        args.base = None
    add_worktree(args)


def find_worktree(ctx: RepoContext, *, path: str | None = None, branch: str | None = None) -> Path:
    if path:
        requested = Path(path).expanduser()
        if not requested.is_absolute():
            requested = (Path.cwd() / requested).resolve()
        else:
            requested = requested.resolve()
        for wt in ctx.worktrees:
            if wt.path.resolve() == requested:
                return wt.path
        raise WtreeError(f"not a registered worktree: {requested}")
    if branch:
        ref = branch if branch.startswith("refs/") else f"refs/heads/{branch}"
        matches = [wt.path for wt in ctx.worktrees if wt.branch == ref]
        if not matches:
            raise WtreeError(f"no registered worktree for branch {branch}; use add first")
        if len(matches) > 1:
            listed = ", ".join(str(path) for path in matches)
            raise WtreeError(f"branch {branch} matched multiple worktrees: {listed}")
        return matches[0]
    raise WtreeError("provide --path or --branch")


def switch_worktree(args: argparse.Namespace) -> None:
    ctx = repo_context(args.repo)
    target = find_worktree(ctx, path=args.path, branch=args.branch)
    if not args.no_repair:
        repair_submodules(target, force=args.force)
    wt = next(item for item in ctx.worktrees if item.path.resolve() == target.resolve())
    branch = wt.branch.removeprefix("refs/heads/") if wt.branch else None
    state_file = write_session_state(
        target,
        base="existing-worktree",
        branch=branch,
        detached=wt.detached,
        main_worktree=ctx.main_worktree,
        source="switch",
    )
    meta = {
        "base": "existing-worktree",
        "branch": branch,
        "detached": wt.detached,
        "state_file": str(state_file),
    }
    workspace_open = maybe_open_workspace(target, args)
    emit_worktree_result(
        target,
        ctx=ctx,
        meta=meta,
        json_output=args.json,
        session_switch=not args.no_session_switch,
        workspace_open=workspace_open,
    )


def remove_submodule_before_super_remove(ctx: RepoContext, worktree: Path, submodule_path: str, force: bool) -> None:
    target = worktree / submodule_path
    if not target.exists() and not target.is_symlink():
        return
    if target.is_symlink():
        if force:
            target.unlink()
            return
        raise WtreeError(f"refusing to remove symlink submodule path without --force: {target}")
    if is_empty_dir(target):
        target.rmdir()
        return
    if repo_toplevel_if_exact(target) is None:
        raise WtreeError(f"refusing to remove non-git submodule path: {target}")
    expected = gitlink_sha(worktree, submodule_path)
    shared_with_canonical = False
    if expected is not None:
        canonical_pair = existing_canonical_submodule(ctx, submodule_path)
        if canonical_pair is not None:
            _, canonical_common_dir = canonical_pair
            shared_with_canonical = abs_git_path(target, "--git-common-dir") == canonical_common_dir
    if not force:
        if is_dirty_repo(target):
            raise WtreeError(f"refusing to remove dirty submodule worktree: {target}")
        if not shared_with_canonical:
            problems = unpushed_local_refs(target)
            if problems:
                raise WtreeError(f"refusing to remove submodule with local-only refs: {target}: {'; '.join(problems)}")
    if expected is not None:
        canonical, _ = ensure_canonical_submodule(ctx, submodule_path, expected)
        nested_remove = run(
            [
                "git",
                "-C",
                str(canonical),
                "worktree",
                "remove",
                *(["--force"] if force else []),
                str(target),
            ],
            check=False,
        )
        if nested_remove.returncode != 0:
            details = (
                nested_remove.stderr
                or nested_remove.stdout
                or "git worktree remove refused"
            ).strip()
            raise WtreeError(
                f"nested submodule worktree removal refused: {target}: {details}"
            )
        nested_ctx = repo_context(canonical)
        if any(wt.path.resolve() == target.resolve() for wt in nested_ctx.worktrees):
            raise WtreeError(
                f"nested submodule worktree removal was not verified: {target}"
            )
    deinit = run(
        [
            "git",
            "-C",
            str(worktree),
            "submodule",
            "deinit",
            *(["-f"] if force else []),
            "--",
            submodule_path,
        ],
        check=False,
    )
    if not force and deinit.returncode != 0:
        details = (deinit.stderr or deinit.stdout or "git submodule deinit refused").strip()
        raise WtreeError(f"refusing to remove submodule worktree cleanly: {target}: {details}")
    if not force and expected is not None:
        target.mkdir(parents=True, exist_ok=True)
    elif target.exists():
        remove_empty_dir(target)


def _remove_worktree_locked(
    ctx: RepoContext,
    target: Path,
    *,
    force: bool = False,
    expected: WorktreeSnapshot,
) -> None:
    refreshed = repo_context(ctx.root)
    current = snapshot_for_worktree(refreshed, target)
    if current != expected:
        raise WtreeError(
            f"worktree identity changed before removal: expected {expected!r}, current {current!r}"
        )
    registered = current.path
    if registered == refreshed.main_worktree.resolve():
        raise WtreeError(f"refusing to remove main worktree: {registered}")
    if not force and is_dirty_repo(registered):
        raise WtreeError(f"refusing to remove dirty worktree without --force: {registered}")
    paths = submodule_paths(target)
    for submodule_path in paths:
        remove_submodule_before_super_remove(ctx, target, submodule_path, force)
    cargo_reclaim_before_remove([target])
    command = ["worktree", "remove"]
    if force:
        command.append("--force")
    command.append(str(target))
    try:
        git(ctx.root, *command)
    except WtreeError as remove_error:
        if not force and target.exists():
            rollback_errors: list[str] = []
            for submodule_path in paths:
                try:
                    ensure_shared_submodule(ctx, target, submodule_path, force=False)
                except (OSError, WtreeError) as exc:
                    rollback_errors.append(f"{submodule_path}: {exc}")
            if rollback_errors:
                raise WtreeError(
                    f"{remove_error}; submodule rollback also failed: {'; '.join(rollback_errors)}"
                ) from remove_error
        raise


def remove_worktree(args: argparse.Namespace) -> None:
    ctx = repo_context(args.repo)
    target = find_worktree(ctx, path=args.path, branch=args.branch)
    expected = snapshot_for_worktree(ctx, target)
    if target.resolve() == ctx.main_worktree.resolve():
        raise WtreeError(f"refusing to remove main worktree: {target}")
    if not args.force and is_dirty_repo(target):
        raise WtreeError(f"refusing to remove dirty worktree without --force: {target}")

    with repo_lock(ctx):
        _remove_worktree_locked(ctx, target, force=args.force, expected=expected)
    print(f"removed: {target}")


def _cleanup_item(
    item: dict[str, Any],
    *,
    state: str,
    reason: str | None = None,
    detail: str | None = None,
    candidate: bool = True,
) -> dict[str, Any]:
    return {
        "item_type": item["item_type"],
        "path": item.get("path"),
        "branch": item.get("branch"),
        "head": item.get("head"),
        "ownership_source": item.get("ownership_source"),
        "state": state,
        "reason": reason,
        "detail": detail,
        "candidate": candidate,
    }


def _repository_item(*, state: str, reason: str, detail: str) -> dict[str, Any]:
    return {
        "item_type": "repository",
        "path": None,
        "branch": None,
        "head": None,
        "ownership_source": None,
        "state": state,
        "reason": reason,
        "detail": detail,
        "candidate": False,
    }


def _cleanup_metrics(
    candidate_items: list[dict[str, Any]],
    cleaned: list[dict[str, Any]],
    preserved: list[dict[str, Any]],
    failures: list[dict[str, Any]],
    item_type: str,
) -> dict[str, int]:
    return {
        "candidate": sum(item["item_type"] == item_type for item in candidate_items),
        "cleaned": sum(item["item_type"] == item_type and item.get("candidate", True) for item in cleaned),
        "preserved": sum(item["item_type"] == item_type and item.get("candidate", True) for item in preserved),
        "failed": sum(item["item_type"] == item_type and item.get("candidate", True) for item in failures),
    }


def _cleanup_result(
    ctx: RepoContext,
    *,
    origin_main: str | None,
    fetched_at: str | None,
    candidates: list[dict[str, Any]],
    cleaned: list[dict[str, Any]],
    preserved: list[dict[str, Any]],
    failures: list[dict[str, Any]],
) -> dict[str, Any]:
    sort_key = lambda item: (
        item["item_type"],
        item.get("path") or "",
        item.get("branch") or "",
        item.get("reason") or "",
    )
    return {
        "repo": str(ctx.main_worktree.resolve()),
        "common_dir": str(ctx.common_dir.resolve()),
        "origin_main": origin_main,
        "fetched_at": fetched_at,
        "worktrees": _cleanup_metrics(candidates, cleaned, preserved, failures, "worktree"),
        "branches": _cleanup_metrics(candidates, cleaned, preserved, failures, "branch"),
        "cleaned": sorted(cleaned, key=sort_key),
        "preserved": sorted(preserved, key=sort_key),
        "failures": sorted(failures, key=sort_key),
    }


def _branch_checked_out(ctx: RepoContext, branch: str) -> Path | None:
    return branch_has_worktree(ctx, branch)


def _is_ancestor(repo: Path, ancestor: str, descendant: str) -> bool:
    proc = run(
        ["git", "-C", str(repo), "merge-base", "--is-ancestor", ancestor, descendant],
        check=False,
    )
    return proc.returncode == 0


def _path_is_active(worktree: Path, active_paths: set[Path]) -> bool:
    root = _normalized_process_path(worktree)
    for path in active_paths:
        normalized = _normalized_process_path(path)
        try:
            normalized.relative_to(root)
            return True
        except ValueError:
            continue
    return False


def _submodule_cleanup_reason(ctx: RepoContext, worktree: Path) -> str | None:
    for submodule_path in submodule_paths(worktree):
        target = worktree / submodule_path
        try:
            expected = gitlink_sha(worktree, submodule_path)
            if expected is None or repo_toplevel_if_exact(target) is None:
                return f"submodule {submodule_path!r} is not initialized consistently"
            actual = git(target, "rev-parse", "HEAD")
            if actual != expected or is_dirty_repo(target):
                return f"submodule {submodule_path!r} is dirty or at the wrong commit"
            canonical = existing_canonical_submodule(ctx, submodule_path)
            if canonical is None:
                return f"submodule {submodule_path!r} has no canonical shared worktree"
            _, canonical_common_dir = canonical
            layout = submodule_layout(target, canonical_common_dir)
            if layout.get("kind") != "shared":
                return f"submodule {submodule_path!r} is not using the shared layout"
        except (OSError, WtreeError) as exc:
            return f"cannot verify submodule {submodule_path!r}: {exc}"
    return None


def _worktree_safety_reason(
    ctx: RepoContext,
    wt: Worktree,
    item: dict[str, Any],
    origin_main: str,
    active_paths: set[Path],
    active_errors: list[str],
) -> tuple[str | None, str | None]:
    worktree = wt.path.resolve()
    expected_branch = item.get("branch")
    expected_ref = f"refs/heads/{expected_branch}" if expected_branch else None
    if wt.locked:
        return "worktree-locked", "Git marks the worktree locked"
    if wt.prunable:
        return "worktree-prunable", "Git marks the worktree prunable"
    if not worktree.exists() or worktree.is_symlink():
        return "worktree-identity-changed", "registered worktree path is missing or is a symlink"
    if wt.bare or wt.detached or wt.branch != expected_ref or wt.head != item.get("head"):
        return "worktree-identity-changed", "worktree branch or HEAD changed during cleanup"
    if _path_is_active(worktree, {Path.cwd()}):
        return "worktree-active", "the cleanup process is running from this worktree"
    if _path_is_active(worktree, active_paths):
        return "worktree-active", "a live process is using this worktree"
    if active_errors:
        return "worktree-active-state-uncertain", "; ".join(active_errors)
    operation = git_operation_reason(worktree)
    if operation:
        return "worktree-git-operation-in-progress", f"Git operation in progress: {operation}"
    submodule_reason = _submodule_cleanup_reason(ctx, worktree)
    if submodule_reason:
        return "worktree-dirty-submodule", submodule_reason
    status_proc = run(
        [
            "git",
            "-C",
            str(worktree),
            "status",
            "--porcelain=v2",
            "--untracked-files=all",
        ],
        check=False,
    )
    if status_proc.returncode != 0:
        return "worktree-identity-changed", (status_proc.stderr or status_proc.stdout or "git status failed").strip()
    if status_proc.stdout.strip():
        return "worktree-dirty", "worktree has staged, unstaged, untracked, or submodule changes"
    if not wt.head or not _is_ancestor(ctx.root, wt.head, origin_main):
        return "worktree-unmerged-head", "worktree HEAD is not an ancestor of fresh origin/main"
    branch_head = _local_branch_head(ctx, expected_branch)
    if branch_head != wt.head:
        return "worktree-identity-changed", "local branch tip no longer matches the worktree HEAD"
    return None, None


def _preserve_worktree_and_branch(
    item: dict[str, Any],
    branch_item: dict[str, Any],
    *,
    reason: str,
    detail: str,
    preserved: list[dict[str, Any]],
) -> None:
    preserved.append(_cleanup_item(item, state="preserved", reason=reason, detail=detail))
    preserved.append(
        _cleanup_item(
            branch_item,
            state="preserved",
            reason="branch-checked-out",
            detail="the managed worktree was preserved, so its branch remains checked out",
        )
    )


def _normalized_cleanup_path(value: Any, *, field: str) -> str:
    if not isinstance(value, str) or not value:
        raise WtreeError(f"{field} must be a non-empty absolute path")
    path = Path(value).expanduser()
    normalized = Path(os.path.normpath(str(path)))
    if not path.is_absolute() or path != normalized:
        raise WtreeError(f"{field} must be a normalized absolute path")
    return str(path)


def _normalized_cleanup_targets(items: Any) -> list[dict[str, str | None]]:
    if not isinstance(items, list):
        raise WtreeError("expected cleanup targets must be a JSON array")
    targets: list[dict[str, str | None]] = []
    identities: set[tuple[str, str | None, str, str]] = set()
    for item in items:
        if not isinstance(item, dict):
            raise WtreeError("expected cleanup target must be an object")
        item_type = item.get("item_type")
        if item_type not in {"worktree", "branch"}:
            raise WtreeError("expected cleanup target type is invalid")
        branch = item.get("branch")
        head = item.get("head")
        if not isinstance(branch, str) or not branch:
            raise WtreeError("expected cleanup target branch is invalid")
        if not isinstance(head, str) or re.fullmatch(r"[0-9a-fA-F]{40,64}", head) is None:
            raise WtreeError("expected cleanup target HEAD is invalid")
        path_value = item.get("path")
        if path_value is None:
            if item_type != "branch":
                raise WtreeError("expected cleanup worktree target path is invalid")
            path = None
        else:
            path = _normalized_cleanup_path(path_value, field="expected cleanup target path")
        identity = (item_type, path, branch, head)
        if identity in identities:
            raise WtreeError("expected cleanup target list contains a duplicate")
        identities.add(identity)
        targets.append(
            {
                "item_type": item_type,
                "path": path,
                "branch": branch,
                "head": head,
            }
        )
    return sorted(
        targets,
        key=lambda item: (
            item["item_type"] or "",
            item["path"] or "",
            item["branch"] or "",
            item["head"] or "",
        ),
    )


def _discard_remaining_cleanup_target(
    remaining_targets: list[dict[str, str | None]],
    item: dict[str, Any],
) -> None:
    target = _normalized_cleanup_targets([item])[0]
    if target in remaining_targets:
        remaining_targets.remove(target)
        return
    if target["item_type"] == "branch":
        matching = [
            remaining
            for remaining in remaining_targets
            if remaining["item_type"] == "branch"
            and remaining["branch"] == target["branch"]
            and remaining["head"] == target["head"]
        ]
        if len(matching) == 1:
            remaining_targets.remove(matching[0])
            return
    raise WtreeError(f"completed cleanup target was not expected: {target!r}")


def _mark_worktree_target_removed(
    remaining_targets: list[dict[str, str | None]],
    worktree_item: dict[str, Any],
    branch_item: dict[str, Any],
) -> None:
    _discard_remaining_cleanup_target(remaining_targets, worktree_item)
    branch_target = _normalized_cleanup_targets([branch_item])[0]
    branch_index = remaining_targets.index(branch_target)
    remaining_targets[branch_index] = {**branch_target, "path": None}


def _plan_inventory_matches_remaining_targets(
    ctx: RepoContext,
    code_root: Path,
    remaining_targets: list[dict[str, str | None]] | None,
    *,
    detail: str,
    candidates: list[dict[str, Any]],
    cleaned: list[dict[str, Any]],
    preserved: list[dict[str, Any]],
    failures: list[dict[str, Any]],
    origin_main: str | None,
    fetched_at: str | None,
) -> dict[str, Any] | None:
    if remaining_targets is None:
        return None
    refreshed_ctx = repo_context(ctx.root)
    inventory = managed_inventory(refreshed_ctx, code_root)
    if _normalized_cleanup_targets(inventory["managed"]) == _normalized_cleanup_targets(remaining_targets):
        return None
    failures.append(
        _repository_item(
            state="failed",
            reason="repo-plan-mismatch",
            detail=detail,
        )
    )
    preserved.extend(
        _cleanup_item(
            item,
            state="preserved",
            reason="repo-plan-mismatch",
            detail=detail,
        )
        for item in inventory["managed"]
    )
    return _cleanup_result(
        refreshed_ctx,
        origin_main=origin_main,
        fetched_at=fetched_at,
        candidates=candidates,
        cleaned=cleaned,
        preserved=preserved,
        failures=failures,
    )


def cleanup_merged_worktrees(
    ctx: RepoContext,
    code_root: Path,
    *,
    expected_common_dir: Path | None = None,
    expected_targets: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    code_root = code_root.expanduser().resolve()
    if (expected_common_dir is None) != (expected_targets is None):
        raise WtreeError("expected common directory and cleanup targets must be supplied together")
    planned_common_dir: Path | None = None
    planned_targets: list[dict[str, str | None]] | None = None
    if expected_common_dir is not None and expected_targets is not None:
        planned_common_dir = Path(
            _normalized_cleanup_path(
                str(expected_common_dir),
                field="expected Git common directory",
            )
        )
        planned_targets = _normalized_cleanup_targets(expected_targets)
    cleaned: list[dict[str, Any]] = []
    preserved: list[dict[str, Any]] = []
    failures: list[dict[str, Any]] = []
    candidates: list[dict[str, Any]] = []
    origin_main: str | None = None
    fetched_at: str | None = None
    remaining_planned_targets = list(planned_targets) if planned_targets is not None else None

    with repo_lock(ctx):
        locked_ctx = repo_context(ctx.root)
        if (
            locked_ctx.common_dir.resolve() != ctx.common_dir.resolve()
            or locked_ctx.main_worktree.resolve() != ctx.main_worktree.resolve()
        ):
            failures.append(
                _repository_item(
                    state="failed",
                    reason="repo-identity-changed",
                    detail="repository common directory or primary worktree changed before cleanup",
                )
            )
            return _cleanup_result(
                locked_ctx,
                origin_main=None,
                fetched_at=None,
                candidates=[],
                cleaned=cleaned,
                preserved=preserved,
                failures=failures,
            )
        if (
            planned_common_dir is not None
            and locked_ctx.common_dir.resolve() != planned_common_dir.resolve()
        ):
            failures.append(
                _repository_item(
                    state="failed",
                    reason="repo-identity-changed",
                    detail="Git common directory no longer matches the cleanup plan",
                )
            )
            return _cleanup_result(
                locked_ctx,
                origin_main=None,
                fetched_at=None,
                candidates=[],
                cleaned=cleaned,
                preserved=preserved,
                failures=failures,
            )
        if not _path_below(locked_ctx.main_worktree, code_root):
            failures.append(
                _repository_item(
                    state="failed",
                    reason="repo-identity-changed",
                    detail=f"primary worktree is outside code root {code_root}",
                )
            )
            return _cleanup_result(
                locked_ctx,
                origin_main=None,
                fetched_at=None,
                candidates=[],
                cleaned=cleaned,
                preserved=preserved,
                failures=failures,
            )

        initial_inventory = managed_inventory(locked_ctx, code_root)
        candidates = list(initial_inventory["managed"])
        if (
            planned_targets is not None
            and _normalized_cleanup_targets(candidates) != planned_targets
        ):
            failures.append(
                _repository_item(
                    state="failed",
                    reason="repo-plan-mismatch",
                    detail="managed cleanup targets changed after planning",
                )
            )
            return _cleanup_result(
                locked_ctx,
                origin_main=None,
                fetched_at=None,
                candidates=candidates,
                cleaned=cleaned,
                preserved=preserved,
                failures=failures,
            )
        preserved.extend(
            _cleanup_item(item, state="preserved", reason=item["reason"], detail=item["detail"], candidate=False)
            for item in initial_inventory["preserved"]
            if item.get("path") != str(locked_ctx.main_worktree.resolve())
        )
        failures.extend(
            _cleanup_item(item, state="failed", reason=item["reason"], detail=item["detail"], candidate=False)
            for item in initial_inventory["failures"]
        )

        remote = run(
            ["git", "-C", str(locked_ctx.root), "remote", "get-url", "origin"],
            check=False,
        )
        if remote.returncode != 0:
            reason = "repo-origin-missing"
            detail = (remote.stderr or remote.stdout or "origin remote is missing").strip()
        else:
            try:
                origin_main = fetch_exact_origin_main(locked_ctx)
                fetched_at = datetime.now(timezone.utc).isoformat()
                reason = ""
                detail = ""
            except _CleanupBlocked as exc:
                reason = exc.reason
                detail = exc.detail
        if reason:
            failures.append(_repository_item(state="failed", reason=reason, detail=detail))
            preserved.extend(
                _cleanup_item(item, state="preserved", reason=reason, detail=detail)
                for item in candidates
            )
            return _cleanup_result(
                locked_ctx,
                origin_main=None,
                fetched_at=None,
                candidates=candidates,
                cleaned=cleaned,
                preserved=preserved,
                failures=failures,
            )
        assert origin_main is not None

        refreshed_ctx = repo_context(locked_ctx.root)
        if (
            refreshed_ctx.common_dir.resolve() != locked_ctx.common_dir.resolve()
            or refreshed_ctx.main_worktree.resolve() != locked_ctx.main_worktree.resolve()
        ):
            failures.append(
                _repository_item(
                    state="failed",
                    reason="repo-identity-changed",
                    detail="repository identity changed during fresh fetch",
                )
            )
            preserved.extend(
                _cleanup_item(
                    item,
                    state="preserved",
                    reason="repo-identity-changed",
                    detail="repository identity changed during fresh fetch",
                )
                for item in candidates
            )
            return _cleanup_result(
                refreshed_ctx,
                origin_main=origin_main,
                fetched_at=fetched_at,
                candidates=candidates,
                cleaned=cleaned,
                preserved=preserved,
                failures=failures,
            )

        inventory = managed_inventory(refreshed_ctx, code_root)
        candidates = list(inventory["managed"])
        if (
            planned_targets is not None
            and _normalized_cleanup_targets(candidates) != planned_targets
        ):
            failures.append(
                _repository_item(
                    state="failed",
                    reason="repo-plan-mismatch",
                    detail="managed cleanup targets changed during fresh fetch",
                )
            )
            return _cleanup_result(
                refreshed_ctx,
                origin_main=origin_main,
                fetched_at=fetched_at,
                candidates=candidates,
                cleaned=cleaned,
                preserved=preserved,
                failures=failures,
            )
        worktree_items = {
            item["branch"]: item for item in candidates if item["item_type"] == "worktree" and item.get("branch")
        }
        branch_items = {
            item["branch"]: item for item in candidates if item["item_type"] == "branch" and item.get("branch")
        }
        active_paths, active_errors = detect_active_worktree_paths()
        registry = load_managed_registry(refreshed_ctx)
        removed_branches: set[str] = set()

        for branch in sorted(worktree_items):
            item = worktree_items[branch]
            branch_item = branch_items[branch]
            current_ctx = repo_context(refreshed_ctx.root)
            matches = [wt for wt in current_ctx.worktrees if wt.path.resolve() == Path(item["path"]).resolve()]
            if len(matches) != 1:
                _preserve_worktree_and_branch(
                    item,
                    branch_item,
                    reason="worktree-identity-changed",
                    detail="worktree registration changed during cleanup",
                    preserved=preserved,
                )
                continue
            wt = matches[0]
            safety_reason, safety_detail = _worktree_safety_reason(
                current_ctx,
                wt,
                item,
                origin_main,
                active_paths,
                active_errors,
            )
            if safety_reason:
                _preserve_worktree_and_branch(
                    item,
                    branch_item,
                    reason=safety_reason,
                    detail=safety_detail or safety_reason,
                    preserved=preserved,
                )
                continue

            entry = registry.get(branch)
            if entry is None:
                migrated, owner_reason, owner_detail = _session_ownership(current_ctx, wt, code_root)
                if migrated is None:
                    _preserve_worktree_and_branch(
                        item,
                        branch_item,
                        reason=owner_reason,
                        detail=owner_detail,
                        preserved=preserved,
                    )
                    continue
                try:
                    registry[branch] = migrated
                    write_managed_registry(current_ctx, registry)
                except (OSError, WtreeError) as exc:
                    _preserve_worktree_and_branch(
                        item,
                        branch_item,
                        reason="worktree-owner-record-invalid",
                        detail=f"cannot persist legacy ownership migration: {exc}",
                        preserved=preserved,
                    )
                    continue
            elif (
                entry.state != "active"
                or entry.worktree.resolve() != wt.path.resolve()
                or entry.base != "origin/main"
            ):
                _preserve_worktree_and_branch(
                    item,
                    branch_item,
                    reason="worktree-owner-record-mismatch",
                    detail="managed registry changed during cleanup",
                    preserved=preserved,
                )
                continue

            final_active_paths, final_active_errors = detect_active_worktree_paths()
            current_ctx = repo_context(refreshed_ctx.root)
            current_matches = [current for current in current_ctx.worktrees if current.path.resolve() == wt.path.resolve()]
            if len(current_matches) != 1:
                _preserve_worktree_and_branch(
                    item,
                    branch_item,
                    reason="worktree-identity-changed",
                    detail="worktree registration changed before removal",
                    preserved=preserved,
                )
                continue
            final_reason, final_detail = _worktree_safety_reason(
                current_ctx,
                current_matches[0],
                item,
                origin_main,
                final_active_paths,
                final_active_errors,
            )
            if final_reason:
                _preserve_worktree_and_branch(
                    item,
                    branch_item,
                    reason=final_reason,
                    detail=final_detail or final_reason,
                    preserved=preserved,
                )
                continue
            mismatch = _plan_inventory_matches_remaining_targets(
                current_ctx,
                code_root,
                remaining_planned_targets,
                detail="managed cleanup targets changed before worktree removal",
                candidates=candidates,
                cleaned=cleaned,
                preserved=preserved,
                failures=failures,
                origin_main=origin_main,
                fetched_at=fetched_at,
            )
            if mismatch is not None:
                return mismatch
            expected_snapshot = worktree_snapshot(current_ctx, current_matches[0])
            try:
                _remove_worktree_locked(
                    current_ctx,
                    wt.path,
                    force=False,
                    expected=expected_snapshot,
                )
            except (OSError, WtreeError) as exc:
                failures.append(
                    _cleanup_item(
                        item,
                        state="failed",
                        reason="worktree-remove-refused",
                        detail=str(exc),
                    )
                )
                preserved.append(
                    _cleanup_item(
                        branch_item,
                        state="preserved",
                        reason="branch-checked-out",
                        detail="worktree removal failed, so the branch is preserved",
                    )
                )
                continue
            post_remove_ctx = repo_context(refreshed_ctx.root)
            if any(current.path.resolve() == wt.path.resolve() for current in post_remove_ctx.worktrees):
                failures.append(
                    _cleanup_item(
                        item,
                        state="failed",
                        reason="worktree-remove-refused",
                        detail="Git still registers the worktree after removal",
                    )
                )
                preserved.append(
                    _cleanup_item(
                        branch_item,
                        state="preserved",
                        reason="branch-checked-out",
                        detail="worktree removal was not verified, so the branch is preserved",
                    )
                )
                continue
            cleaned.append(_cleanup_item(item, state="cleaned"))
            if remaining_planned_targets is not None:
                _mark_worktree_target_removed(remaining_planned_targets, item, branch_item)
            registry[branch] = ManagedWorktree(
                branch=registry[branch].branch,
                main_worktree=registry[branch].main_worktree,
                worktree=registry[branch].worktree,
                base=registry[branch].base,
                created_at=registry[branch].created_at,
                state="worktree-removed",
            )
            try:
                write_managed_registry(post_remove_ctx, registry)
            except (OSError, WtreeError) as exc:
                failures.append(
                    _cleanup_item(
                        branch_item,
                        state="failed",
                        reason="branch-delete-refused",
                        detail=f"cannot persist worktree-removed ownership state: {exc}",
                    )
                )
                continue
            removed_branches.add(branch)

        invalid_orphan_branches = {
            branch
            for branch, entry in registry.items()
            if entry.state == "worktree-removed"
            and branch in branch_items
            and entry.base != "origin/main"
        }
        for branch in sorted(invalid_orphan_branches):
            preserved.append(
                _cleanup_item(
                    branch_items[branch],
                    state="preserved",
                    reason="branch-owner-unproven",
                    detail="managed registry base changed and is not origin/main",
                )
            )
        orphan_branches = {
            branch
            for branch, entry in registry.items()
            if entry.state == "worktree-removed"
            and branch in branch_items
            and entry.base == "origin/main"
        }
        for branch in sorted(removed_branches | orphan_branches):
            item = branch_items[branch]
            branch_ctx = repo_context(refreshed_ctx.root)
            if branch in {"main", "master"}:
                preserved.append(
                    _cleanup_item(item, state="preserved", reason="branch-protected", detail="protected branch")
                )
                continue
            checked_out = _branch_checked_out(branch_ctx, branch)
            if checked_out is not None:
                preserved.append(
                    _cleanup_item(
                        item,
                        state="preserved",
                        reason="branch-checked-out",
                        detail=f"branch remains checked out at {checked_out}",
                    )
                )
                continue
            current_head = _local_branch_head(branch_ctx, branch)
            expected_head = item.get("head")
            if current_head is None or expected_head is None or current_head != expected_head:
                preserved.append(
                    _cleanup_item(
                        item,
                        state="preserved",
                        reason="branch-identity-changed",
                        detail="local branch tip changed or disappeared during cleanup",
                    )
                )
                continue
            if not _is_ancestor(branch_ctx.root, current_head, origin_main):
                preserved.append(
                    _cleanup_item(
                        item,
                        state="preserved",
                        reason="branch-unmerged",
                        detail="local branch tip is not an ancestor of fresh origin/main",
                    )
                )
                continue
            mismatch = _plan_inventory_matches_remaining_targets(
                branch_ctx,
                code_root,
                remaining_planned_targets,
                detail="managed cleanup targets changed before branch deletion",
                candidates=candidates,
                cleaned=cleaned,
                preserved=preserved,
                failures=failures,
                origin_main=origin_main,
                fetched_at=fetched_at,
            )
            if mismatch is not None:
                return mismatch
            delete = run(
                ["git", "-C", str(branch_ctx.root), "branch", "-d", "--", branch],
                check=False,
            )
            if delete.returncode != 0:
                failures.append(
                    _cleanup_item(
                        item,
                        state="failed",
                        reason="branch-delete-refused",
                        detail=(delete.stderr or delete.stdout or "git branch -d refused").strip(),
                    )
                )
                continue
            if _local_branch_head(branch_ctx, branch) is not None:
                failures.append(
                    _cleanup_item(
                        item,
                        state="failed",
                        reason="branch-delete-refused",
                        detail="local branch still exists after git branch -d",
                    )
                )
                continue
            cleaned.append(_cleanup_item(item, state="cleaned"))
            if remaining_planned_targets is not None:
                _discard_remaining_cleanup_target(remaining_planned_targets, item)
            registry.pop(branch, None)
            try:
                write_managed_registry(branch_ctx, registry)
            except (OSError, WtreeError) as exc:
                failures.append(
                    _repository_item(
                        state="failed",
                        reason="branch-delete-refused",
                        detail=f"branch was deleted but registry retirement failed: {exc}",
                    )
                )

    return _cleanup_result(
        ctx,
        origin_main=origin_main,
        fetched_at=fetched_at,
        candidates=candidates,
        cleaned=cleaned,
        preserved=preserved,
        failures=failures,
    )


def cleanup_merged_cmd(args: argparse.Namespace) -> None:
    expected_common_dir_value = getattr(args, "expected_common_dir", None)
    expected_targets_value = getattr(args, "expected_targets_json", None)
    if (expected_common_dir_value is None) != (expected_targets_value is None):
        raise WtreeError("expected common directory and cleanup targets must be supplied together")
    expected_common_dir = None
    expected_targets = None
    if expected_common_dir_value is not None and expected_targets_value is not None:
        expected_common_dir = Path(expected_common_dir_value)
        try:
            expected_targets = json.loads(expected_targets_value)
        except json.JSONDecodeError as exc:
            raise WtreeError("expected cleanup targets are not valid JSON") from exc
    payload = cleanup_merged_worktrees(
        repo_context(args.repo),
        Path(args.code_root),
        expected_common_dir=expected_common_dir,
        expected_targets=expected_targets,
    )
    print(json.dumps(payload, indent=2, sort_keys=True))


def status_for_worktree(ctx: RepoContext, wt: Worktree) -> dict[str, Any]:
    entry: dict[str, Any] = {
        "path": str(wt.path),
        "head": wt.head,
        "branch": wt.branch,
        "detached": wt.detached,
        "main": wt.path.resolve() == ctx.main_worktree.resolve(),
        "dirty": False,
        "submodules": [],
    }
    if wt.path.exists():
        entry["dirty"] = is_dirty_repo(wt.path)
    for submodule_path in submodule_paths(wt.path):
        expected = gitlink_sha(wt.path, submodule_path)
        sub_entry: dict[str, Any] = {"path": submodule_path, "expected": expected}
        if expected is None:
            sub_entry["layout"] = "not-recorded"
            entry["submodules"].append(sub_entry)
            continue
        try:
            canonical_pair = existing_canonical_submodule(ctx, submodule_path)
            if canonical_pair is None:
                sub_entry["layout"] = "canonical-missing"
                entry["submodules"].append(sub_entry)
                continue
            canonical, canonical_common_dir = canonical_pair
            layout = submodule_layout(wt.path / submodule_path, canonical_common_dir)
            sub_entry["layout"] = "canonical" if entry["main"] and layout["kind"] == "shared" else layout["kind"]
            sub_entry["head"] = layout.get("head")
            sub_entry["common_dir"] = layout.get("common_dir")
            sub_entry["canonical"] = str(canonical)
            if repo_toplevel_if_exact(wt.path / submodule_path) is not None:
                sub_entry["dirty"] = is_dirty_repo(wt.path / submodule_path)
        except WtreeError as exc:
            sub_entry["layout"] = "error"
            sub_entry["error"] = str(exc)
        entry["submodules"].append(sub_entry)
    return entry


def status(args: argparse.Namespace) -> None:
    ctx = repo_context(args.repo)
    data = {
        "repo": str(ctx.root),
        "main_worktree": str(ctx.main_worktree),
        "common_dir": str(ctx.common_dir),
        "worktrees": [status_for_worktree(ctx, wt) for wt in ctx.worktrees],
    }
    if args.json:
        print(json.dumps(data, indent=2, sort_keys=True))
        return
    print(f"repo: {data['repo']}")
    print(f"main: {data['main_worktree']}")
    for wt in data["worktrees"]:
        label = "main" if wt["main"] else (wt["branch"] or "detached")
        dirty = " dirty" if wt["dirty"] else ""
        print(f"- {wt['path']} [{label}]{dirty}")
        for sub in wt["submodules"]:
            head = f" head={sub.get('head', '')[:12]}" if sub.get("head") else ""
            expected = f" expected={sub.get('expected', '')[:12]}" if sub.get("expected") else ""
            dirty_sub = " dirty" if sub.get("dirty") else ""
            extra = f" error={sub['error']}" if sub.get("error") else ""
            print(f"  - {sub['path']}: {sub['layout']}{expected}{head}{dirty_sub}{extra}")


def managed_status(args: argparse.Namespace) -> None:
    payload = managed_inventory(repo_context(resolve_path_arg(args.repo)), resolve_path_arg(args.code_root))
    print(json.dumps(payload, indent=2, sort_keys=True))


def reconcile_registry(args: argparse.Namespace) -> None:
    ctx = repo_context(resolve_path_arg(args.repo))
    with repo_lock(ctx):
        ctx = repo_context(ctx.root)
        registry = load_managed_registry(ctx)
        paths = {wt.path.resolve() for wt in ctx.worktrees}
        branches = {wt.branch for wt in ctx.worktrees}
        refs = set(git(ctx.root, "for-each-ref", "--format=%(refname)", "refs/heads/").splitlines())
        retired = []
        preserved = []
        for branch, entry in sorted(registry.items()):
            ref = f"refs/heads/{branch}"
            if entry.worktree in paths or ref in branches:
                reason = "git-registration-present"
            elif ref in refs:
                reason = "local-branch-present"
            else:
                try:
                    entry.worktree.lstat()
                    reason = "worktree-path-present"
                except FileNotFoundError:
                    reason = ""
                except OSError:
                    reason = "worktree-path-uncertain"
            item = {"branch": branch, "path": str(entry.worktree)}
            if reason:
                preserved.append({**item, "reason": reason})
            else:
                retired.append(item)
        backup = None
        if args.apply and retired:
            source = managed_registry_path(ctx)
            fd, name = tempfile.mkstemp(prefix="wtree-managed.backup-", suffix=".json", dir=ctx.common_dir)
            backup = Path(name)
            with os.fdopen(fd, "wb") as stream:
                stream.write(source.read_bytes())
                stream.flush()
                os.fsync(stream.fileno())
            for item in retired:
                del registry[item["branch"]]
            write_managed_registry(ctx, registry)
        print(json.dumps({
            "repo": str(ctx.main_worktree), "apply": args.apply,
            "retired" if args.apply else "would_retire": retired,
            "preserved": preserved, "backup": str(backup) if backup else None,
        }, indent=2, sort_keys=True))


def repair_cmd(args: argparse.Namespace) -> None:
    worktree = Path(args.worktree or Path.cwd()).expanduser()
    if not worktree.is_absolute():
        worktree = (Path.cwd() / worktree).resolve()
    else:
        worktree = worktree.resolve()
    results = repair_submodules(worktree, force=args.force)
    print(json.dumps({"worktree": str(repo_root(worktree)), "submodules": results}, indent=2, sort_keys=True))


def session_check(args: argparse.Namespace) -> None:
    expected = Path(args.expected).expanduser()
    if not expected.is_absolute():
        expected = (Path.cwd() / expected).resolve()
    else:
        expected = expected.resolve()
    current = Path.cwd().resolve()
    try:
        matches = current.samefile(expected)
    except OSError:
        matches = False  # Missing or inaccessible paths cannot prove the binding.
    if not matches:
        runtime = detect_agent_runtime()
        hint = ""
        if runtime.shell_param != "cd":
            hint = (
                f" Hint: on {runtime.name}, run this via {runtime.shell_tool} with "
                f"{runtime.shell_param}={expected} — a child process cannot change the agent's default cwd."
            )
        raise WtreeError(f"session cwd is {current}, expected {expected}.{hint}")
    runtime = detect_agent_runtime()
    data = {
        "ok": True,
        "runtime": runtime_as_dict(runtime),
        "cwd": str(current),
        "expected": str(expected),
        "file_tools": {
            "policy": runtime.file_tool_policy,
            "root": str(expected),
        },
    }
    if args.json:
        print(json.dumps(data, indent=2, sort_keys=True))
    else:
        print(f"session-check: ok platform={runtime.name} cwd={current}")


def print_script_path(_args: argparse.Namespace) -> None:
    print(script_path())


def write_file(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def init_test_repo(path: Path) -> None:
    run(["git", "init", "-b", "main", str(path)])
    git(path, "config", "user.email", "codex@example.invalid")
    git(path, "config", "user.name", "Codex Test")


def assert_condition(condition: bool, message: str) -> None:
    if not condition:
        raise WtreeError(f"selftest assertion failed: {message}")


@contextlib.contextmanager
def _patch_env(key: str, value: str | None) -> Iterator[None]:
    old = os.environ.get(key)
    if value is None:
        os.environ.pop(key, None)
    else:
        os.environ[key] = value
    try:
        yield
    finally:
        if old is None:
            os.environ.pop(key, None)
        else:
            os.environ[key] = old


def _detect_runtime_with_env(env_overlay: dict[str, str]) -> AgentRuntime:
    keys = (
        "CURSOR_AGENT",
        "CURSOR_INVOKED_AS",
        "CURSOR_TRACE_ID",
        "CURSOR_WORKSPACE_ID",
        "CODEX_THREAD_ID",
        "CODEX_CI",
        "CODEX_MANAGED_BY_NPM",
        "CODEX_SANDBOX",
        "CLAUDECODE",
        "CLAUDE_CODE",
        "CLAUDE_SESSION_ID",
    )
    with contextlib.ExitStack() as stack:
        for key in keys:
            stack.enter_context(_patch_env(key, None))
        for key, value in env_overlay.items():
            stack.enter_context(_patch_env(key, value))
        return detect_agent_runtime()


def selftest(_args: argparse.Namespace) -> None:
    with tempfile.TemporaryDirectory(prefix="wtree-selftest-") as tmp:
        base = Path(tmp)
        sub = base / "submodule-source"
        super_repo = base / "super"
        add_wt = base / "add-wt"
        empty_wt = base / "empty-wt"
        independent_wt = base / "independent-wt"

        init_test_repo(sub)
        write_file(sub / "README.md", "submodule\n")
        git(sub, "add", "README.md")
        git(sub, "commit", "-m", "init submodule")

        init_test_repo(super_repo)
        write_file(super_repo / "README.md", "super\n")
        git(super_repo, "add", "README.md")
        git(super_repo, "commit", "-m", "init super")
        run(
            [
                "git",
                "-C",
                str(super_repo),
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                str(sub),
                "deps/shared",
            ]
        )
        git(super_repo, "commit", "-am", "add submodule")

        script = Path(__file__).resolve()
        run([sys.executable, str(script), "add", "--repo", str(super_repo), "--path", str(add_wt), "--detach", "--base", "main"])
        create_wt = base / "super-wt-feature-x"
        run(
            [
                sys.executable,
                str(script),
                "create",
                "--repo",
                str(super_repo),
                "feature-x",
                "--base",
                "main",
                "--no-open-workspace",
            ]
        )
        create_status = json.loads(run([sys.executable, str(script), "status", "--repo", str(super_repo), "--json"]).stdout)
        create_entry = next(item for item in create_status["worktrees"] if item["path"] == str(create_wt.resolve()))
        assert_condition(create_entry["branch"] == "refs/heads/chore/feature-x", "create should use a preflight-legal chore branch")
        create_state = abs_git_path(create_wt, "--git-dir") / SESSION_STATE_FILE
        assert_condition(create_state.exists(), "create should write session state in the worktree git dir")
        assert_condition(
            not (create_wt / LEGACY_SESSION_STATE_FILE).exists(),
            "create should not write session state in the worktree root",
        )
        status_data = json.loads(
            run([sys.executable, str(script), "status", "--repo", str(super_repo), "--json"]).stdout
        )
        add_status = next(item for item in status_data["worktrees"] if item["path"] == str(add_wt.resolve()))
        assert_condition(add_status["submodules"][0]["layout"] == "shared", "add should create shared submodule layout")
        switch_json = json.loads(
            run(
                [sys.executable, str(script), "switch", "--repo", str(super_repo), "--path", str(add_wt), "--json"],
            ).stdout
        )
        switch_payload = switch_json["session_switch"]
        legacy_state = add_wt / LEGACY_SESSION_STATE_FILE
        legacy_state.write_text(
            json.dumps(
                {
                    "workdir": str(add_wt.resolve()),
                    "base": "legacy",
                    "branch": None,
                    "detached": True,
                    "main_worktree": str(super_repo.resolve()),
                    "source": "switch",
                    "bound_at": datetime.now(timezone.utc).isoformat(),
                }
            ),
            encoding="utf-8",
        )
        run(
            [sys.executable, str(script), "switch", "--repo", str(super_repo), "--path", str(add_wt), "--json"]
        )
        assert_condition(not legacy_state.exists(), "switch should remove matching legacy session state")
        legacy_state.write_text(
            json.dumps(
                {
                    "workdir": str(create_wt.resolve()),
                    "base": "legacy",
                    "branch": None,
                    "detached": True,
                    "main_worktree": str(super_repo.resolve()),
                    "source": "switch",
                    "bound_at": datetime.now(timezone.utc).isoformat(),
                }
            ),
            encoding="utf-8",
        )
        run(
            [sys.executable, str(script), "switch", "--repo", str(super_repo), "--path", str(add_wt), "--json"]
        )
        assert_condition(legacy_state.exists(), "switch should preserve non-matching legacy session state")
        legacy_state.unlink()
        assert_condition(switch_payload["must_switch_session"] is True, "switch json should require session switch")
        assert_condition(
            switch_payload["tool_call"]["shell_value"] == str(add_wt.resolve()),
            "switch json should point at the new worktree",
        )
        run([sys.executable, str(script), "session-check", "--expected", str(add_wt)], cwd=add_wt)
        runtime_cases = [
            ({"CURSOR_AGENT": "1", "CURSOR_INVOKED_AS": "agent"}, "cursor", "working_directory"),
            ({"CODEX_THREAD_ID": "test"}, "codex", "workdir"),
            ({"CLAUDECODE": "1"}, "claude-code", "cwd"),
        ]
        for env_overlay, expected_name, expected_param in runtime_cases:
            detected = _detect_runtime_with_env(env_overlay)
            assert_condition(detected.name == expected_name, f"runtime detect for {expected_name}")
            assert_condition(detected.shell_param == expected_param, f"shell param for {expected_name}")

        assert_condition(
            switch_payload["agent_directive"]["bind_session_before_any_edits"] is True,
            "switch json should require session binding before edits",
        )
        assert_condition(
            "workspace_switch" in switch_payload,
            "cursor switch json should include workspace_switch guidance",
        )
        run([sys.executable, str(script), "remove", "--repo", str(super_repo), "--path", str(create_wt), "--force"])
        run([sys.executable, str(script), "remove", "--repo", str(super_repo), "--path", str(add_wt), "--force"])
        assert_condition(not add_wt.exists(), "remove should delete add-created worktree")

        git(super_repo, "worktree", "add", "--detach", str(empty_wt), "HEAD")
        before = json.loads(run([sys.executable, str(script), "status", "--repo", str(super_repo), "--json"]).stdout)
        before_layout = next(item for item in before["worktrees"] if item["path"] == str(empty_wt.resolve()))["submodules"][0]["layout"]
        assert_condition(before_layout == "empty", "plain git worktree should leave an empty submodule dir")
        run([sys.executable, str(script), "repair-submodules", "--worktree", str(empty_wt)])
        after = json.loads(run([sys.executable, str(script), "status", "--repo", str(super_repo), "--json"]).stdout)
        after_layout = next(item for item in after["worktrees"] if item["path"] == str(empty_wt.resolve()))["submodules"][0]["layout"]
        assert_condition(after_layout == "shared", "repair should convert empty submodule dir to shared layout")
        run([sys.executable, str(script), "remove", "--repo", str(super_repo), "--path", str(empty_wt)])

        git(super_repo, "worktree", "add", "--detach", str(independent_wt), "HEAD")
        run(
            [
                "git",
                "-C",
                str(independent_wt),
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
                "deps/shared",
            ]
        )
        independent_before = json.loads(run([sys.executable, str(script), "status", "--repo", str(super_repo), "--json"]).stdout)
        independent_layout = next(item for item in independent_before["worktrees"] if item["path"] == str(independent_wt.resolve()))["submodules"][0]["layout"]
        assert_condition(independent_layout == "independent", "plain submodule update should create independent layout")
        run([sys.executable, str(script), "repair-submodules", "--worktree", str(independent_wt)])
        independent_after = json.loads(run([sys.executable, str(script), "status", "--repo", str(super_repo), "--json"]).stdout)
        repaired_layout = next(item for item in independent_after["worktrees"] if item["path"] == str(independent_wt.resolve()))["submodules"][0]["layout"]
        assert_condition(repaired_layout == "shared", "repair should convert independent layout to shared layout")
        run([sys.executable, str(script), "remove", "--repo", str(super_repo), "--path", str(independent_wt), "--force"])

    print("selftest: PASS")


def open_workspace_cmd(args: argparse.Namespace) -> None:
    target = resolve_path_arg(args.worktree)
    result = run_workspace_switch(
        target,
        mode=args.workspace_mode,
        dry_run=args.dry_run,
    )
    if args.json:
        print(json.dumps(result, indent=2, sort_keys=True))
        return
    print(f"workspace-open: {result['command']}")
    print(f"executed: {result.get('executed', False)}")
    if result.get("dry_run"):
        print("dry_run: true")


def add_workspace_flags(parser: argparse.ArgumentParser, *, default_open: bool) -> None:
    parser.add_argument(
        "--open-workspace",
        action=argparse.BooleanOptionalAction,
        default=default_open,
        help="Launch Cursor with the worktree as workspace root (required for zero pollution on Cursor)",
    )
    parser.add_argument(
        "--workspace-mode",
        choices=["new-window", "reuse-window"],
        default="new-window",
        help="new-window opens a clean Cursor window; reuse-window reloads the active window",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="With --open-workspace, print the launch command without starting Cursor",
    )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Manage git worktrees with shared submodule worktrees.")
    sub = parser.add_subparsers(dest="command", required=True)

    status_p = sub.add_parser("status", help="List worktrees and submodule layouts")
    status_p.add_argument("--repo", default=".", help="Path inside the superproject repository")
    status_p.add_argument("--json", action="store_true", help="Emit JSON")
    status_p.set_defaults(func=status)

    managed_status_p = sub.add_parser("managed-status", help="Inventory wts-managed cleanup candidates")
    managed_status_p.add_argument("--repo", required=True, help="Path inside the superproject repository")
    managed_status_p.add_argument("--code-root", required=True, help="Root that may contain managed worktrees")
    managed_status_p.add_argument("--json", action="store_true", required=True, help="Emit JSON")
    managed_status_p.set_defaults(func=managed_status)

    reconcile_p = sub.add_parser("reconcile-registry", help="Retire records only when worktree, registration and local branch are absent")
    reconcile_p.add_argument("--repo", required=True, help="Path inside the superproject repository")
    reconcile_p.add_argument("--apply", action="store_true", help="Back up and update the registry (default: dry run)")
    reconcile_p.add_argument("--json", action="store_true", required=True, help="Emit JSON")
    reconcile_p.set_defaults(func=reconcile_registry)

    cleanup_p = sub.add_parser("cleanup-merged", help="Safely remove merged wts-managed worktrees")
    cleanup_p.add_argument("--repo", required=True, help="Path inside the superproject repository")
    cleanup_p.add_argument("--code-root", required=True, help="Root that may contain managed worktrees")
    cleanup_p.add_argument("--expected-common-dir", help=argparse.SUPPRESS)
    cleanup_p.add_argument("--expected-targets-json", help=argparse.SUPPRESS)
    cleanup_p.add_argument("--json", action="store_true", required=True, help="Emit JSON")
    cleanup_p.set_defaults(func=cleanup_merged_cmd)

    add_p = sub.add_parser("add", help="Create a worktree and shared submodule worktrees")
    add_p.add_argument("--repo", default=".", help="Path inside the superproject repository")
    add_p.add_argument("--path", help="New superproject worktree path")
    add_p.add_argument("--slug", help="Short name; default path ../<repo>-wt-<slug> when --path is omitted")
    add_p.add_argument("--branch", help="Create a fresh local branch at --base (default with create)")
    add_p.add_argument("--base", help="Base revision (default: origin/main after fetch)")
    add_p.add_argument("--detach", action="store_true", help="Create a detached superproject worktree")
    add_p.add_argument("--reuse-branch", action="store_true", help="Attach an existing local branch instead of requiring a fresh branch at --base")
    add_p.add_argument("--allow-head-base", action="store_true", help="Escape hatch: use HEAD when --base is omitted and origin/main is unavailable")
    add_p.add_argument("--auto-branch", action="store_true", help="When --branch is omitted, use chore/<slug>")
    add_p.add_argument("--no-submodules", action="store_true", help="Skip submodule repair/init")
    add_p.add_argument("--no-repair", action="store_true", help="When reusing an existing worktree path, skip submodule repair")
    add_p.add_argument("--no-session-switch", action="store_true", help="Do not emit mandatory session switch instructions")
    add_p.add_argument("--json", action="store_true", help="Emit session switch payload as JSON")
    add_p.add_argument("--force", action="store_true", help="Replace broken submodule symlinks or dirty layouts")
    add_workspace_flags(add_p, default_open=False)
    add_p.set_defaults(func=add_worktree, command="add")

    create_p = sub.add_parser(
        "create",
        help="Create an isolated worktree from origin/main at ../<repo>-wt-<name> and bind the session",
    )
    create_p.add_argument("name", help="Worktree slug or full <repo>-wt-<slug> name")
    create_p.add_argument("--repo", default=".", help="Path inside the superproject repository")
    create_p.add_argument("--branch", help="Branch name (default: chore/<slug>; path stays ../<repo>-wt-<slug>)")
    create_p.add_argument("--base", help="Override base revision (default: origin/main after fetch)")
    create_p.add_argument("--no-submodules", action="store_true", help="Skip submodule repair/init")
    create_p.add_argument("--no-session-switch", action="store_true", help="Do not emit mandatory session switch instructions")
    create_p.add_argument("--json", action="store_true", help="Emit session switch payload as JSON")
    create_p.add_argument("--force", action="store_true", help="Replace broken submodule symlinks or dirty layouts")
    add_workspace_flags(create_p, default_open=True)
    create_p.set_defaults(
        func=create_worktree,
        command="create",
        detach=False,
        reuse_branch=False,
        allow_head_base=False,
        auto_branch=True,
        no_repair=False,
    )

    switch_p = sub.add_parser("switch", help="Print the cd command for an existing worktree")
    switch_p.add_argument("--repo", default=".", help="Path inside the superproject repository")
    target = switch_p.add_mutually_exclusive_group(required=True)
    target.add_argument("--path", help="Registered worktree path")
    target.add_argument("--branch", help="Registered worktree branch")
    switch_p.add_argument("--no-repair", action="store_true", help="Do not repair submodules before printing")
    switch_p.add_argument("--no-session-switch", action="store_true", help="Do not emit mandatory session switch instructions")
    switch_p.add_argument("--json", action="store_true", help="Emit session switch payload as JSON")
    switch_p.add_argument("--force", action="store_true", help="Forwarded to submodule repair")
    add_workspace_flags(switch_p, default_open=False)
    switch_p.set_defaults(func=switch_worktree)

    open_p = sub.add_parser("open-workspace", help="Open a worktree folder in Cursor as the workspace root")
    open_p.add_argument("--worktree", required=True, help="Registered worktree path")
    open_p.add_argument("--json", action="store_true", help="Emit JSON")
    add_workspace_flags(open_p, default_open=True)
    open_p.set_defaults(func=open_workspace_cmd)

    remove_p = sub.add_parser("remove", help="Remove a worktree after removing its submodule worktrees")
    remove_p.add_argument("--repo", default=".", help="Path inside the superproject repository")
    target = remove_p.add_mutually_exclusive_group(required=True)
    target.add_argument("--path", help="Registered worktree path")
    target.add_argument("--branch", help="Registered worktree branch")
    remove_p.add_argument("--force", action="store_true", help="Allow removal of dirty worktrees")
    remove_p.set_defaults(func=remove_worktree)

    repair_p = sub.add_parser("repair-submodules", help="Reconcile an existing worktree to the shared submodule layout")
    repair_p.add_argument("--worktree", default=".", help="Path inside the target superproject worktree")
    repair_p.add_argument("--force", action="store_true", help="Replace broken symlinks or dirty layouts")
    repair_p.set_defaults(func=repair_cmd)

    session_p = sub.add_parser("session-check", help="Verify the current process cwd is the selected worktree")
    session_p.add_argument("--expected", required=True, help="Expected worktree root")
    session_p.add_argument("--json", action="store_true", help="Emit JSON")
    session_p.set_defaults(func=session_check)

    script_p = sub.add_parser("script-path", help="Print the absolute path to this helper script")
    script_p.set_defaults(func=print_script_path)

    selftest_p = sub.add_parser("selftest", help="Run local deterministic integration tests")
    selftest_p.set_defaults(func=selftest)

    return parser


def main() -> int:
    parser = build_parser()
    args = parser.parse_args()
    try:
        args.func(args)
        return 0
    except WtreeError as exc:
        print(f"wtree: error: {exc}", file=sys.stderr)
        return 2
    except KeyboardInterrupt:
        print("wtree: interrupted", file=sys.stderr)
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
