"""Go shim runtime, cold caches, and bounded cache-full recovery."""

from __future__ import annotations

import fcntl
import os
import re
import shutil
import subprocess
import time
import uuid
from contextlib import contextmanager
from pathlib import Path
from typing import Callable, Iterator

from .check import check_boundary
from .flags import merge_trimpath
from .manifest import load_manifest
from .mount import ensure_mounted
from .probe import probe_apfs, probe_time_machine_excluded, probe_volume


Run = Callable[..., subprocess.CompletedProcess]
RECOVERY_THRESHOLD_BYTES = 256 * 1024**2


class RuntimeErrorBoundary(RuntimeError):
    pass


def activity_lock_path(home: Path) -> Path:
    return home / "Library/Caches/dev-go/activity.lock"


class ActivityLock:
    def __init__(self, path: Path) -> None:
        self.path = path
        self.path.parent.mkdir(parents=True, exist_ok=True)

    @contextmanager
    def shared(self) -> Iterator[None]:
        with self.path.open("a+") as handle:
            fcntl.flock(handle.fileno(), fcntl.LOCK_SH)
            try:
                yield
            finally:
                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)

    @contextmanager
    def exclusive(self, timeout_seconds: float) -> Iterator[None]:
        deadline = time.monotonic() + timeout_seconds
        with self.path.open("a+") as handle:
            while True:
                try:
                    fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError as exc:
                    if time.monotonic() >= deadline:
                        raise RuntimeErrorBoundary(
                            "shared cache recovery blocked by an active managed Go command"
                        ) from exc
                    time.sleep(0.05)
            try:
                yield
            finally:
                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)


def _go_env(real_go: str, name: str, *, run: Run, env: dict[str, str]) -> str:
    query = env.copy()
    query.pop(name, None)
    query.pop("GOTOOLCHAIN", None)
    completed = run(
        [real_go, "env", name],
        env=query,
        capture_output=True,
        check=False,
        text=True,
    )
    if completed.returncode != 0:
        return ""
    stdout = completed.stdout or ""
    if isinstance(stdout, bytes):
        stdout = stdout.decode(errors="replace")
    return stdout.strip()


def _cache_env(manifest: dict) -> dict[str, str]:
    guards = manifest["guard_paths"]
    return {
        "GOCACHE": str(guards["build"]),
        "GOMODCACHE": str(guards["mod"]),
        "GOTMPDIR": str(guards["tmp"]),
    }


def _nearest_go_mod(cwd: str) -> Path | None:
    current = Path(cwd).resolve()
    for directory in (current, *current.parents):
        candidate = directory / "go.mod"
        if candidate.is_file() and not candidate.is_symlink():
            return candidate
    return None


def _go_mod_toolchain(path: Path) -> str:
    go_version = ""
    toolchain = ""
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as exc:
        raise RuntimeErrorBoundary(f"cannot read nearest go.mod: {exc}") from exc
    for raw in lines:
        fields = raw.split("//", 1)[0].split()
        if len(fields) != 2:
            continue
        if fields[0] == "go":
            go_version = fields[1]
        elif fields[0] == "toolchain":
            toolchain = fields[1]
    if toolchain and toolchain != "default":
        if re.fullmatch(r"go1\.\d+(?:\.\d+)?(?:rc\d+|beta\d+)?", toolchain) is None:
            raise RuntimeErrorBoundary(f"invalid toolchain directive in {path}")
        if re.fullmatch(r"go1\.\d+", toolchain):
            toolchain += ".0"
        return toolchain
    if re.fullmatch(r"1\.\d+(?:\.\d+)?(?:rc\d+|beta\d+)?", go_version) is None:
        raise RuntimeErrorBoundary(f"nearest go.mod has no valid Go version: {path}")
    if re.fullmatch(r"1\.\d+", go_version):
        go_version += ".0"
    return f"go{go_version}"


def _exact_toolchain(real_go: str, cwd: str, *, run: Run, env: dict[str, str]) -> str:
    go_mod = _nearest_go_mod(cwd)
    if go_mod is not None:
        return _go_mod_toolchain(go_mod)
    query = env.copy()
    query.pop("GOTOOLCHAIN", None)
    version = _go_env(real_go, "GOVERSION", run=run, env=query)
    if re.fullmatch(r"go1\.\d+(?:\.\d+)?(?:rc\d+|beta\d+)?", version) is None:
        raise RuntimeErrorBoundary("cannot resolve the real Go toolchain version")
    if re.fullmatch(r"go1\.\d+", version):
        version += ".0"
    return version


def _identity_root(manifest: dict) -> Path:
    return Path(manifest["mount_path"]) / f".host-clean-go-{manifest['volume_uuid']}"


@contextmanager
def cold_workspace(manifest: dict) -> Iterator[dict[str, str]]:
    tasks = _identity_root(manifest) / "tasks"
    tasks.mkdir(parents=True, exist_ok=True)
    task = tasks / f"cold-{os.getpid()}-{uuid.uuid4().hex}"
    paths = {name: task / name for name in ("build", "mod", "tmp")}
    for path in paths.values():
        path.mkdir(parents=True)
    try:
        yield {key: str(paths[name]) for key, name in {
            "GOCACHE": "build",
            "GOMODCACHE": "mod",
            "GOTMPDIR": "tmp",
        }.items()}
    finally:
        shutil.rmtree(task)
        try:
            tasks.rmdir()
        except OSError:
            pass


def _unmanaged_go_processes(*, run: Run) -> list[str]:
    completed = run(
        ["/bin/ps", "-axo", "pid=,comm=,args="],
        capture_output=True,
        check=False,
        text=True,
        errors="replace",
    )
    if completed.returncode != 0:
        raise RuntimeErrorBoundary("cannot prove that Go compilation is idle")
    lines = []
    for raw in (completed.stdout or "").splitlines():
        fields = raw.strip().split(None, 2)
        if len(fields) < 2:
            continue
        try:
            pid = int(fields[0])
        except ValueError:
            continue
        if pid == os.getpid():
            continue
        command = Path(fields[1]).name
        if command in {"go", "compile", "link", "cgo"}:
            lines.append(raw.strip())
    return lines


def _clear_directory(directory: Path, *, required_parent: Path) -> None:
    if directory.is_symlink() or not directory.is_dir():
        raise RuntimeErrorBoundary(f"cache recovery target is not a real directory: {directory}")
    resolved = directory.resolve()
    parent = required_parent.resolve()
    if resolved.parent != parent:
        raise RuntimeErrorBoundary(f"cache recovery target escaped identity root: {directory}")
    for child in directory.iterdir():
        if child.is_symlink() or child.is_file():
            child.unlink()
        elif child.is_dir():
            shutil.rmtree(child)
        else:
            raise RuntimeErrorBoundary(f"unsupported cache entry: {child}")


def recover_build_cache(
    manifest: dict, *, home: Path | None = None, run: Run = subprocess.run
) -> None:
    identity = _identity_root(manifest)
    build = identity / "build"
    tasks = identity / "tasks"
    mount_path = Path(manifest.get("mount_path", ""))
    devcache_lint = mount_path / "golangci-lint" if mount_path.is_absolute() else None
    lock = ActivityLock(activity_lock_path(home or Path.home()))
    with lock.exclusive(timeout_seconds=60):
        active = _unmanaged_go_processes(run=run)
        if active:
            raise RuntimeErrorBoundary("unmanaged Go compilation is active; cache preserved")
        if tasks.is_dir() and not tasks.is_symlink():
            _clear_directory(tasks, required_parent=identity)
        _clear_directory(build, required_parent=identity)
        if devcache_lint is not None and devcache_lint.is_dir() and not devcache_lint.is_symlink():
            _clear_directory(devcache_lint, required_parent=mount_path)


def _remaining_bytes(observed: dict[str, object]) -> int:
    quota = int(observed.get("quota_bytes") or 0)
    used = int(observed.get("capacity_in_use") or 0)
    return max(0, quota - used) if quota else int(observed.get("capacity_available") or 0)


def _prepared(
    home: Path,
    *,
    run: Run,
    probe: Callable[[str], dict[str, object]],
    cwd: str,
) -> tuple[dict, dict[str, str]]:
    manifest = load_manifest(home)
    mounted = ensure_mounted(manifest, run=run, probe=probe)
    if not mounted.ok:
        raise RuntimeErrorBoundary(mounted.problem)
    base_env = os.environ.copy()

    def go_env(real_go: str, name: str) -> str:
        return _go_env(real_go, name, run=run, env=base_env)

    checked = check_boundary(
        home=home,
        volume_probe=probe,
        go_env=go_env,
        apfs_probe=lambda: probe_apfs(run=run),
        time_machine_excluded=lambda path: probe_time_machine_excluded(path, run=run),
    )
    if not checked.ok:
        raise RuntimeErrorBoundary("Go cache boundary drift: " + ", ".join(checked.problems))
    env = base_env.copy()
    env.update(_cache_env(manifest))
    current_flags = env.get("GOFLAGS")
    if current_flags is None:
        current_flags = _go_env(manifest["real_go_binary"], "GOFLAGS", run=run, env=env)
    env["GOFLAGS"] = merge_trimpath(current_flags)
    env["GOTOOLCHAIN"] = _exact_toolchain(
        str(manifest["real_go_binary"]),
        cwd,
        run=run,
        env=env,
    )
    return manifest, env


def run_go(
    home: Path,
    args: list[str],
    *,
    run: Run = subprocess.run,
    probe: Callable[[str], dict[str, object]] | None = None,
    cwd: str | None = None,
) -> int:
    actual_probe = probe or (lambda reference: probe_volume(reference, run=run))
    actual_cwd = cwd or os.getcwd()
    manifest, env = _prepared(home, run=run, probe=actual_probe, cwd=actual_cwd)
    real_go = str(manifest["real_go_binary"])
    lock = ActivityLock(activity_lock_path(home))
    with lock.shared():
        completed = run([real_go, *args], cwd=actual_cwd, env=env, check=False)
    if completed.returncode == 0:
        return 0
    observed = actual_probe(str(manifest["volume_uuid"]))
    if _remaining_bytes(observed) > RECOVERY_THRESHOLD_BYTES:
        return completed.returncode
    recover_build_cache(manifest, home=home, run=run)
    with lock.shared():
        retried = run([real_go, *args], cwd=actual_cwd, env=env, check=False)
    return retried.returncode


def run_cold(
    home: Path,
    args: list[str],
    *,
    run: Run = subprocess.run,
    probe: Callable[[str], dict[str, object]] | None = None,
    cwd: str | None = None,
) -> int:
    actual_probe = probe or (lambda reference: probe_volume(reference, run=run))
    actual_cwd = cwd or os.getcwd()
    manifest, env = _prepared(home, run=run, probe=actual_probe, cwd=actual_cwd)
    lock = ActivityLock(activity_lock_path(home))
    with cold_workspace(manifest) as cache_env:
        env.update(cache_env)
        with lock.shared():
            completed = run(
                [str(manifest["real_go_binary"]), *args],
                cwd=actual_cwd,
                env=env,
                check=False,
            )
    return completed.returncode
