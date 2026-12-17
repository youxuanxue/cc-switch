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
