"""Descriptor-relative output operations below a verified, installer-owned root."""

from __future__ import annotations

from contextlib import contextmanager
import os
from pathlib import Path
import stat

from go_boundary.probe import probe_apfs, probe_volume, volume_container
from go_boundary.model import QUOTA_BYTES

from .state import BoundaryError, open_directory, private_directory, read_json, same_inode


def verify_volume(mount: Path, volume_uuid: str, container_uuid: str) -> None:
    observed = probe_volume(str(mount))
    owner = volume_container(probe_apfs(), str(observed.get("volume_uuid", "")))
    if (str(observed.get("volume_uuid", "")).lower() != volume_uuid.lower()
            or str(owner.get("container_uuid", "")).lower() != container_uuid.lower()
            or observed.get("mount_path") != str(mount)
            or observed.get("mounted") is not True or observed.get("locked") is not False
            or observed.get("encrypted") is not True
            or observed.get("quota_bytes") != QUOTA_BYTES or observed.get("reserve_bytes") != 0):
        raise BoundaryError("cache-volume-unavailable-or-changed")


class TargetStore:
    def __init__(self, mount: Path, container_uuid: str, identity: dict):
        self.mount = mount
        self.container_uuid = container_uuid
        self.identity = identity
        self.parent = mount / "cargo" / "targets" / identity["workspace_id"]
        self.target = self.parent / "target"

    @contextmanager
    def _open(self):
        verify_volume(self.mount, self.identity["volume_uuid"], self.container_uuid)
        descriptor = open_directory(self.parent)
        mount_fd = -1
        try:
            private_directory(descriptor)
            mount_fd = open_directory(self.mount)
            if os.fstat(descriptor).st_dev != os.fstat(mount_fd).st_dev:
                raise BoundaryError("target-device-changed")
            if read_json(descriptor, "workspace.json") != self.identity:
                raise BoundaryError("target-identity-changed")
            # Verify again after opening: never mkdir a missing mount path.
            verify_volume(self.mount, self.identity["volume_uuid"], self.container_uuid)
            yield descriptor
        finally:
            if mount_fd >= 0:
                os.close(mount_fd)
            os.close(descriptor)

    def prepare(self) -> Path:
        """Caller holds activity SH and has already published its task record."""
        with self._open() as parent:
            try:
                os.mkdir("target", 0o700, dir_fd=parent)
                os.fsync(parent)
            except FileExistsError:
                pass
            target = os.open("target", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
            try:
                private_directory(target)
                if os.fstat(target).st_dev != os.fstat(parent).st_dev:
                    raise BoundaryError("target-device-changed")
            finally:
                os.close(target)
        return self.target

    def remove(self) -> bool:
        """Internal only; caller holds activity EX and has reconciled the journal."""
        with self._open() as parent:
            try:
                descriptor = os.open("target", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW,
                                     dir_fd=parent)
            except FileNotFoundError:
                return False
            try:
                private_directory(descriptor)
                device = os.fstat(parent).st_dev
                self._validate_tree(descriptor, device)
                self._empty(descriptor, device)
                if not same_inode(descriptor, parent, "target"):
                    raise BoundaryError("target-replaced")
                os.rmdir("target", dir_fd=parent)
                os.fsync(parent)
                return True
            finally:
                os.close(descriptor)

    @classmethod
    def _validate_tree(cls, directory: int, device: int) -> None:
        if os.fstat(directory).st_dev != device:
            raise BoundaryError("nested-mount-preserved")
        for name in os.listdir(directory):
            info = os.stat(name, dir_fd=directory, follow_symlinks=False)
            if stat.S_ISDIR(info.st_mode):
                child = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=directory)
                try:
                    cls._validate_tree(child, device)
                finally:
                    os.close(child)
            elif not (stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode)):
                raise BoundaryError("unknown-target-entry-preserved")

    @classmethod
    def _empty(cls, directory: int, device: int) -> None:
        if os.fstat(directory).st_dev != device:
            raise BoundaryError("nested-mount-preserved")
        for name in os.listdir(directory):
            info = os.stat(name, dir_fd=directory, follow_symlinks=False)
            if stat.S_ISDIR(info.st_mode):
                child = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=directory)
                try:
                    cls._empty(child, device)
                    if not same_inode(child, directory, name):
                        raise BoundaryError("target-entry-replaced")
                    os.rmdir(name, dir_fd=directory)
                finally:
                    os.close(child)
            elif stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
                os.unlink(name, dir_fd=directory)
            else:
                raise BoundaryError("unknown-target-entry-preserved")
