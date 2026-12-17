"""Constants and immutable results for the Go cache boundary."""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path


SCHEMA_VERSION = 1
VOLUME_NAME = "DevCache"
MOUNT_PATH = Path("/Volumes/DevCache")
QUOTA_BYTES = 96 * 1024**3
LEGACY_QUOTA_BYTES = 64 * 1024**3
MANIFEST_RELATIVE = Path("Library/Application Support/dev-rules/go-cache-boundary.json")
JOURNAL_RELATIVE = Path("Library/Application Support/host-clean/go-boundary-install.json")
MIGRATION_JOURNAL_RELATIVE = Path("Library/Application Support/host-clean/go-boundary-migration.json")
INSTALL_LOCK_RELATIVE = Path("Library/Application Support/host-clean/go-boundary-install.lock")
RUNTIME_RELATIVE = Path("Library/Application Support/host-clean/go-boundary-runtime")
GUARD_RELATIVE = Path("Library/Caches/dev-go")
LAUNCH_AGENT_LABEL = "local.host-clean.devcache-mount"
KEYCHAIN_SERVICE = "local.host-clean.devcache"


@dataclass(frozen=True)
class CheckResult:
    installed: bool
    ok: bool
    problems: tuple[str, ...]
    observed: dict[str, object] | None = None


def manifest_path(home: Path) -> Path:
    return home / MANIFEST_RELATIVE


def journal_path(home: Path) -> Path:
    return home / JOURNAL_RELATIVE


def migration_journal_path(home: Path) -> Path:
    return home / MIGRATION_JOURNAL_RELATIVE


def install_lock_path(home: Path) -> Path:
    return home / INSTALL_LOCK_RELATIVE


def runtime_path(home: Path, digest: str) -> Path:
    return home / RUNTIME_RELATIVE / digest


def guard_paths(home: Path) -> dict[str, str]:
    root = home / GUARD_RELATIVE
    return {name: str(root / name) for name in ("build", "mod", "tmp")}


def launch_agent_path(home: Path) -> Path:
    return home / "Library" / "LaunchAgents" / f"{LAUNCH_AGENT_LABEL}.plist"
