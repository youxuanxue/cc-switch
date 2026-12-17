"""Validated, atomic local state for an installed Go cache boundary."""

from __future__ import annotations

import json
import os
import re
import tempfile
from pathlib import Path
from typing import Any

from .model import SCHEMA_VERSION, manifest_path


class ManifestError(RuntimeError):
    pass


REQUIRED_KEYS = {
    "schema_version",
    "container_reference",
    "container_uuid",
    "volume_uuid",
    "volume_name",
    "mount_path",
    "quota_bytes",
    "reserve_bytes",
    "guard_paths",
    "real_go_binary",
    "shim_path",
    "shim_target",
    "runtime_path",
    "implementation_digest",
    "launch_agent_path",
    "keychain_service",
    "keychain_account",
    "python_binary",
}


def validate_manifest(payload: object) -> dict[str, Any]:
    if not isinstance(payload, dict):
        raise ManifestError("manifest must be a JSON object")
    missing = sorted(REQUIRED_KEYS - payload.keys())
    if missing:
        raise ManifestError(f"manifest missing keys: {', '.join(missing)}")
    if payload.get("schema_version") != SCHEMA_VERSION:
        raise ManifestError("unsupported manifest schema")
    guards = payload.get("guard_paths")
    if not isinstance(guards, dict) or set(guards) != {"build", "mod", "tmp"}:
        raise ManifestError("manifest guard_paths must contain build, mod, and tmp")
    source_digest = payload.get("implementation_digest")
    if not isinstance(source_digest, str) or re.fullmatch(r"[0-9a-f]{64}", source_digest) is None:
        raise ManifestError("manifest implementation_digest is invalid")
    return payload


def load_manifest(home: Path) -> dict[str, Any]:
    path = manifest_path(home)
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ManifestError(f"cannot read manifest: {exc}") from exc
    return validate_manifest(payload)


def atomic_write_json(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, ensure_ascii=True, indent=2, sort_keys=True)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(temporary, 0o600)
        os.replace(temporary, path)
    finally:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass
