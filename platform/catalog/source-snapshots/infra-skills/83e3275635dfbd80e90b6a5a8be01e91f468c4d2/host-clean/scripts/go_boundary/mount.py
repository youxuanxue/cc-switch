"""Fail-closed DevCache mount using a Keychain-held passphrase."""

from __future__ import annotations

import subprocess
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Optional

from .keychain import KeychainError, read_generic_password
from .manifest import load_manifest
from .probe import probe_volume


Run = Callable[..., subprocess.CompletedProcess]
Probe = Callable[[str], dict[str, object]]
KeychainRead = Callable[..., Optional[str]]


@dataclass(frozen=True)
class MountResult:
    ok: bool
    noop: bool
    problem: str = ""


def _identity_matches(observed: dict[str, object], manifest: dict) -> bool:
    return bool(
        observed.get("volume_uuid") == manifest["volume_uuid"]
        and observed.get("volume_name") == manifest["volume_name"]
        and observed.get("encrypted")
        and observed.get("quota_bytes") == manifest["quota_bytes"]
        and observed.get("reserve_bytes") == manifest["reserve_bytes"]
    )


def _read_passphrase(manifest: dict, *, keychain_read: KeychainRead) -> bytes:
    try:
        value = keychain_read(
            account=str(manifest["keychain_account"]),
            service=str(manifest["keychain_service"]),
        )
    except (KeychainError, UnicodeError):
        return b""
    if value is None or len(value) < 32:
        return b""
    return value.encode("utf-8", errors="strict")


def ensure_mounted(
    manifest: dict,
    *,
    run: Run = subprocess.run,
    probe: Probe = probe_volume,
    sleep: Callable[[float], None] = time.sleep,
    keychain_read: KeychainRead = read_generic_password,
) -> MountResult:
    reference = str(manifest["volume_uuid"])
    observed = probe(reference)
    if not _identity_matches(observed, manifest):
        return MountResult(False, False, "volume identity or quota mismatch")
    if observed.get("mounted") and observed.get("mount_path") == manifest["mount_path"]:
        return MountResult(True, True)

    if observed.get("locked"):
        passphrase = _read_passphrase(manifest, keychain_read=keychain_read)
        if not passphrase:
            return MountResult(False, False, "Keychain passphrase unavailable")
        completed = run(
            [
                "/usr/sbin/diskutil",
                "apfs",
                "unlockVolume",
                reference,
                "-stdinpassphrase",
            ],
            input=passphrase + b"\n",
            capture_output=True,
            check=False,
        )
        if completed.returncode != 0:
            return MountResult(False, False, "volume unlock failed")
    else:
        completed = run(
            ["/usr/sbin/diskutil", "mount", reference],
            capture_output=True,
            check=False,
        )
        if completed.returncode != 0:
            return MountResult(False, False, "volume mount failed")

    for _ in range(20):
        refreshed = probe(reference)
        if not _identity_matches(refreshed, manifest):
            return MountResult(False, False, "volume identity changed after mount")
        if refreshed.get("mounted") and refreshed.get("mount_path") == manifest["mount_path"]:
            return MountResult(True, False)
        sleep(0.1)
    return MountResult(False, False, "volume did not mount at the expected path")


def mount_for_home(home: Path, **kwargs) -> MountResult:
    return ensure_mounted(load_manifest(home), **kwargs)
