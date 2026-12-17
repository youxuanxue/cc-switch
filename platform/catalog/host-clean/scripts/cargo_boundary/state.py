"""Cache-external workspace locks and durable task records.

Only an approved installer may provision this layout. Runtime never recreates
missing state: losing the journal must not make a running workspace reclaimable.
"""

from __future__ import annotations

from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import uuid


STATE_RELATIVE = Path("Library/Application Support/host-clean/cargo-boundary")
SCHEMA = 1
MAX_STATE_BYTES = 65536


class BoundaryError(RuntimeError):
    """Stable, non-secret failure reason suitable for CLI output."""


def canonical_uuid(value: object) -> str:
    try:
        result = str(uuid.UUID(value)) if isinstance(value, str) else ""
    except ValueError:
        result = ""
    if not result:
        raise BoundaryError("invalid-identity")
    return result


def boot_identity() -> str:
    try:
        result = subprocess.run(
            ["/usr/sbin/sysctl", "-n", "kern.bootsessionuuid"],
            capture_output=True, text=True, check=True, timeout=5,
        )
        return canonical_uuid(result.stdout.strip())
    except (OSError, subprocess.SubprocessError, BoundaryError) as exc:
        raise BoundaryError("boot-identity-unavailable") from exc


def workspace_identity(workspace: Path, volume_uuid: str) -> dict:
    canonical = str(workspace.resolve(strict=True))
    return {
        "schema": SCHEMA,
        "workspace": canonical,
        "workspace_id": hashlib.sha256(os.fsencode(canonical)).hexdigest(),
        "volume_uuid": canonical_uuid(volume_uuid),
    }


def open_directory(path: Path) -> int:
    """Walk every component without following symlinks, including ancestors."""
    if not path.is_absolute() or ".." in path.parts:
        raise BoundaryError("noncanonical-path")
    descriptor = os.open("/", os.O_RDONLY | os.O_DIRECTORY)
    try:
        for component in path.parts[1:]:
            child = os.open(component, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW,
                            dir_fd=descriptor)
            os.close(descriptor)
            descriptor = child
        return descriptor
    except BaseException:
        os.close(descriptor)
        raise


def verify_workspace_source(identity: dict) -> None:
    """Require a real source directory for task admission.

    Missing source is not kept forever: reclaim deletes owned outputs, and repair
    retires the registration by default. Redirected or unreadable sources stay
    fail-closed so outputs are not deleted under uncertainty.
    """
    try:
        descriptor = open_directory(Path(identity["workspace"]))
    except FileNotFoundError:
        raise BoundaryError("workspace-source-missing") from None
    except OSError:
        raise BoundaryError("workspace-source-unavailable") from None
    os.close(descriptor)


def private_file(descriptor: int) -> None:
    info = os.fstat(descriptor)
    if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
            or info.st_mode & 0o077 or info.st_nlink != 1):
        raise BoundaryError("unsafe-state-file")


def private_directory(descriptor: int) -> None:
    info = os.fstat(descriptor)
    if info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise BoundaryError("unsafe-state-directory")


def _unique_object(pairs: list[tuple[str, object]]) -> dict:
    value = {}
    for key, item in pairs:
        if key in value:
            raise ValueError("duplicate-state-key")
        value[key] = item
    return value


def _invalid_constant(_value: str) -> None:
    raise ValueError("nonfinite-state-number")


def read_json(directory: int, name: str) -> dict:
    descriptor = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
    try:
        private_file(descriptor)
        if os.fstat(descriptor).st_size > MAX_STATE_BYTES:
            raise BoundaryError("state-too-large")
        with os.fdopen(descriptor, "rb", closefd=False) as stream:
            raw = stream.read(MAX_STATE_BYTES + 1)
        if len(raw) > MAX_STATE_BYTES:
            raise BoundaryError("state-too-large")
        value = json.loads(raw, object_pairs_hook=_unique_object, parse_constant=_invalid_constant)
        if not isinstance(value, dict):
            raise BoundaryError("invalid-state")
        return value
    except (ValueError, UnicodeError, RecursionError) as exc:
        raise BoundaryError("invalid-state") from exc
    finally:
        os.close(descriptor)


def same_inode(descriptor: int, directory: int, name: str) -> bool:
    current = os.stat(name, dir_fd=directory, follow_symlinks=False)
    held = os.fstat(descriptor)
    return (current.st_dev, current.st_ino) == (held.st_dev, held.st_ino)


class WorkspaceState:
    def __init__(self, state_root: Path, identity: dict):
        self.identity = dict(identity)
        # Reject callers trying to choose a state subdirectory via workspace_id.
        workspace = identity.get("workspace")
        if not isinstance(workspace, str) or not Path(workspace).is_absolute():
            raise BoundaryError("invalid-workspace-identity")
        expected_id = hashlib.sha256(os.fsencode(workspace)).hexdigest()
        if (identity != {"schema": SCHEMA, "workspace": workspace,
                         "workspace_id": expected_id,
                         "volume_uuid": canonical_uuid(identity.get("volume_uuid"))}
                or str(Path(workspace)) != workspace or ".." in Path(workspace).parts):
            raise BoundaryError("invalid-workspace-identity")
        self.path = state_root / "workspaces" / expected_id
        self.root = -1

    def __enter__(self):
        self.root = open_directory(self.path)
        try:
            self.validate()
        except BaseException:
            os.close(self.root)
            self.root = -1
            raise
        return self

    def __exit__(self, *_args):
        os.close(self.root)
        self.root = -1

    def validate(self) -> None:
        private_directory(self.root)
        current = open_directory(self.path)
        try:
            opened, held = os.fstat(current), os.fstat(self.root)
            if (opened.st_dev, opened.st_ino) != (held.st_dev, held.st_ino):
                raise BoundaryError("workspace-state-replaced")
        finally:
            os.close(current)
        if read_json(self.root, "workspace.json") != self.identity:
            raise BoundaryError("workspace-identity-changed")

    @contextmanager
    def _lock(self, name: str, *, exclusive: bool, blocking: bool = True):
        self.validate()
        descriptor = os.open(name, os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=self.root)
        try:
            private_file(descriptor)
            flags = fcntl.LOCK_EX if exclusive else fcntl.LOCK_SH
            fcntl.flock(descriptor, flags | (0 if blocking else fcntl.LOCK_NB))
            self.validate()
            if not same_inode(descriptor, self.root, name):
                raise BoundaryError("workspace-lock-replaced")
            yield descriptor
        finally:
            # Close only; LOCK_UN would also unlock inherited child descriptors.
            os.close(descriptor)

    @contextmanager
    def activity(self, *, exclusive: bool = False, blocking: bool = True):
        with self._lock("activity.lock", exclusive=exclusive, blocking=blocking) as descriptor:
            yield descriptor

    @contextmanager
    def _records(self):
        with self._lock("journal.lock", exclusive=True):
            descriptor = os.open("tasks", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=self.root)
            try:
                private_directory(descriptor)
                if os.fstat(descriptor).st_dev != os.fstat(self.root).st_dev:
                    raise BoundaryError("task-storage-device-changed")
                yield descriptor
            finally:
                os.close(descriptor)

    def _read_records(self, directory: int) -> list[dict]:
        records = []
        for name in sorted(os.listdir(directory)):
            value = read_json(directory, name)
            task = canonical_uuid(value.get("task"))
            boot = canonical_uuid(value.get("boot"))
            if (name != task + ".json" or value != dict(self.identity, task=task, boot=boot)):
                raise BoundaryError("task-record-identity-changed")
            records.append(value)
        return records

    def records(self) -> list[dict]:
        with self._records() as directory:
            return self._read_records(directory)

    def start(self) -> dict:
        """Caller holds activity SH; record is durable before handing out paths."""
        with self._records() as directory:
            self._read_records(directory)
            record = dict(self.identity, task=str(uuid.uuid4()), boot=boot_identity())
            temporary = ".starting-" + record["task"]
            descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
                                 0o600, dir_fd=directory)
            # Interrupted writes deliberately remain uncertain, never empty state.
            with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
                json.dump(record, stream, sort_keys=True)
                stream.flush()
                os.fsync(stream.fileno())
            os.rename(temporary, record["task"] + ".json", src_dir_fd=directory, dst_dir_fd=directory)
            os.fsync(directory)
            return record

    def retire(self, record: dict) -> None:
        with self._records() as directory:
            self._read_records(directory)
            name = canonical_uuid(record.get("task")) + ".json"
            if read_json(directory, name) != record:
                raise BoundaryError("task-record-changed")
            os.unlink(name, dir_fd=directory)
            os.fsync(directory)

    def reconcile(self) -> bool:
        """Caller holds activity EX. Only a trusted new boot retires orphans."""
        current = boot_identity()
        with self._records() as directory:
            records = self._read_records(directory)
            for record in records:
                if record["boot"] != current:
                    os.unlink(record["task"] + ".json", dir_fd=directory)
            os.fsync(directory)
            return not any(record["boot"] == current for record in records)
