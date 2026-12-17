"""Disposable test runs on the existing, verified DevCache volume."""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import shutil
import signal
import stat
import subprocess
import sys
import uuid

from cargo_boundary.targets import verify_volume
from go_boundary.manifest import load_manifest


MIN_FREE_BYTES = 1024**3
LEASE_MARKER = b"host-clean-test-run-v1\n"


def workspace_root() -> Path:
    manifest = load_manifest(Path.home())
    mount = Path(manifest['mount_path'])
    verify_volume(mount, manifest['volume_uuid'], manifest['container_uuid'])
    root = mount / 'test-runs'
    root.mkdir(mode=0o700, exist_ok=True)
    verify_volume(mount, manifest['volume_uuid'], manifest['container_uuid'])
    info = root.lstat()
    if (not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid()
            or info.st_dev != mount.stat().st_dev or info.st_mode & 0o077):
        raise RuntimeError('test workspace root is not a private directory on DevCache')
    return root


def in_use(path: Path) -> bool:
    # A dead parent can leave PostgreSQL/Chromium alive. A free lease alone
    # cannot prove that the directory is unused. Unknown lsof results preserve it.
    from cargo_boundary.unix import resolve_lsof

    lsof = resolve_lsof()
    if lsof is None:
        return True
    try:
        result = subprocess.run([lsof, '-nP', '-t', '+D', str(path)],
                                capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return True
    pids = set(result.stdout.split()) - {str(os.getpid())}
    return bool(pids) or result.returncode not in (0, 1) or bool(result.stderr.strip())


def remove_idle_directory(path: Path) -> bool:
    """Reclaim a caller-owned test directory only after its processes stop."""
    if path.is_symlink() or not path.is_dir() or in_use(path):
        return False
    shutil.rmtree(path)
    return True


@contextmanager
def _locked_root(root: Path):
    fd = os.open(root / '.lock', os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(fd)


def _remove_if_idle(path: Path) -> bool:
    if path.is_symlink() or not path.is_dir():
        return False
    try:
        fd = os.open(path / '.lease', os.O_RDWR | os.O_NOFOLLOW)
    except OSError:
        return False
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            return False
        if os.read(fd, len(LEASE_MARKER) + 1) != LEASE_MARKER:
            return False
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return False
        return remove_idle_directory(path)
    finally:
        os.close(fd)


def clean() -> dict:
    root = workspace_root()
    removed, preserved = [], []
    with _locked_root(root):
        for path in sorted(root.glob('run-*')):
            if len(path.name) != 36 or any(c not in '0123456789abcdef' for c in path.name[4:]):
                continue
            (removed if _remove_if_idle(path) else preserved).append(path.name)
    return {'removed': removed, 'preserved': preserved}


@contextmanager
def workspace():
    root = workspace_root()
    with _locked_root(root):
        if shutil.disk_usage(root).free < MIN_FREE_BYTES:
            raise RuntimeError('DevCache has less than 1 GiB free; clean inactive caches before testing')
        path = root / ('run-' + uuid.uuid4().hex)
        path.mkdir(mode=0o700)
        fd = os.open(path / '.lease', os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
        os.write(fd, LEASE_MARKER)
        fcntl.flock(fd, fcntl.LOCK_EX)
    try:
        yield path
    finally:
        with _locked_root(root):
            os.close(fd)
            if not _remove_if_idle(path):
                raise RuntimeError(f'test directory may still be in use: {path}; preserved for host-clean temp clean')


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('run', 'clean'))
    parser.add_argument('command', nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)
    if args.action == 'clean':
        if args.command:
            parser.error('clean takes no command')
        print(json.dumps(clean()))
        return 0
    command = args.command[1:] if args.command[:1] == ['--'] else args.command
    if not command:
        parser.error('run requires a command after --')
    with workspace() as path:
        environment = {**os.environ, 'TMPDIR': str(path), 'TMP': str(path), 'TEMP': str(path),
                       'HOST_CLEAN_TEMP_DIR': str(path)}
        child = subprocess.Popen(command, env=environment, start_new_session=True)
        previous = {}
        def interrupt(signum, _frame):
            raise KeyboardInterrupt
        for signum in (signal.SIGINT, signal.SIGTERM):
            previous[signum] = signal.signal(signum, interrupt)
        try:
            return child.wait()
        finally:
            if child.poll() is None:
                os.killpg(child.pid, signal.SIGTERM)
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    os.killpg(child.pid, signal.SIGKILL)
                    child.wait()
            for signum, handler in previous.items():
                signal.signal(signum, handler)


if __name__ == '__main__':
    try:
        raise SystemExit(main())
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f'host-clean temp: {error}', file=sys.stderr)
        raise SystemExit(1)
