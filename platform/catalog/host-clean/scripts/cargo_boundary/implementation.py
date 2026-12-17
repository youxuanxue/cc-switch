"""Content-addressed Cargo runtime staging, without installing a launcher.

Only the dispatch dependency closure is copied. No checkout, credential helper,
Go mutation runtime or test code becomes part of the Cargo runtime artifact.
"""

from __future__ import annotations

from dataclasses import dataclass, field
import os
from pathlib import Path
import uuid

from .install import atomic_file, digest, encoded, ensure_directory, file_state, install_lock
from .state import BoundaryError, STATE_RELATIVE, open_directory
from .artifact import RUNTIME_FILES, verify_artifact


@dataclass(frozen=True)
class RuntimeSnapshot:
    files: tuple[tuple[str, bytes], ...] = field(repr=False)

    def manifest(self) -> dict:
        return {"schema": 1, "files": {name: digest(raw) for name, raw in self.files}}

    @property
    def digest(self) -> str:
        return digest(encoded(self.manifest()))


def snapshot(scripts_root: Path) -> RuntimeSnapshot:
    contents = []
    for name in RUNTIME_FILES:
        observed, raw = file_state(scripts_root / name)
        if raw is None or observed["kind"] != "file":
            raise BoundaryError("cargo-runtime-source-unavailable")
        contents.append((name, raw))
    return RuntimeSnapshot(tuple(contents))


def verify_runtime(path: Path, expected: RuntimeSnapshot) -> None:
    if verify_artifact(path, expected.digest) != expected.manifest():
        raise BoundaryError("cargo-runtime-manifest-mismatch")


def stage_runtime(home: Path, scripts_root: Path, *, expected_digest: str) -> Path:
    if snapshot(scripts_root).digest != expected_digest:
        raise BoundaryError("cargo-runtime-source-drift")
    root = home.expanduser().resolve(strict=True) / STATE_RELATIVE
    with install_lock(root):
        return stage_runtime_locked(home, scripts_root, expected_digest=expected_digest)


def stage_runtime_locked(home: Path, scripts_root: Path, *, expected_digest: str) -> Path:
    """Installer internal: caller owns the stable installation lock."""
    source = snapshot(scripts_root)
    if source.digest != expected_digest:
        raise BoundaryError("cargo-runtime-source-drift")
    root = home.expanduser().resolve(strict=True) / STATE_RELATIVE
    parent = root / "runtimes"
    destination = parent / source.digest
    ensure_directory(parent)
    if os.path.lexists(destination):
        verify_runtime(destination, source)
        return destination
    temporary = parent / (".staging-" + str(uuid.uuid4()))
    temporary.mkdir(mode=0o700)
    # Incomplete staging directories remain private and inert on failure.
    # Never delete an unknown directory to make a retry appear successful.
    for package in ("cargo_boundary", "go_boundary"):
        ensure_directory(temporary / package)
    for name, raw in source.files:
        atomic_file(temporary / name, raw, 0o600, {"kind": "absent"})
    atomic_file(temporary / "runtime.json", encoded(source.manifest()), 0o600, {"kind": "absent"})
    verify_runtime(temporary, source)
    if snapshot(scripts_root) != source:
        raise BoundaryError("cargo-runtime-source-drift")
    parent_fd = open_directory(parent)
    try:
        if os.path.lexists(destination):
            raise BoundaryError("cargo-runtime-destination-appeared")
        os.rename(temporary.name, destination.name, src_dir_fd=parent_fd, dst_dir_fd=parent_fd)
        os.fsync(parent_fd)
    finally:
        os.close(parent_fd)
    verify_runtime(destination, source)
    return destination
