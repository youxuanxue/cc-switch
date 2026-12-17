"""Read-only Cargo installation readiness; evidence is never apply authorization."""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path

try:
    import tomllib
except ImportError:  # The installed system Python may predate Python 3.11.
    tomllib = None

from go_boundary.manifest import load_manifest
from go_boundary.model import MOUNT_PATH, QUOTA_BYTES, manifest_path

from .state import BoundaryError, STATE_RELATIVE
from .targets import verify_volume
from .configuration import ENVIRONMENT_OVERRIDES, read_config as _file, review_keys


MANIFEST_NAME = "installation.json"
OVERRIDE_NAMES = ENVIRONMENT_OVERRIDES | {"CARGO_HOME"}


def inspect_config(path: Path) -> dict:
    result, raw = _file(path)
    if raw is None:
        return result
    if tomllib is None:
        return dict(result, status="toml-parser-unavailable")
    try:
        value = tomllib.loads(raw.decode("utf-8"))
        keys = review_keys(value)
        return dict(result, status="parsed", review_keys=sorted(keys), values_omitted=True)
    except (ValueError, UnicodeError, BoundaryError):
        return dict(result, status="unparsed-preserve")


def _target_bytes(path: Path) -> int:
    """Prefer du(1); fall back to a Python walk when du is unavailable."""
    import subprocess

    try:
        out = subprocess.check_output(["du", "-sk", str(path)], text=True)
        return int(out.split()[0]) * 1024
    except (OSError, subprocess.CalledProcessError, ValueError, IndexError):
        from .gc import _dir_bytes

        return _dir_bytes(path)


def _cargo_gc_doctor(home: Path, health: list[dict], mount: Path, installed: dict) -> dict:
    """Read-only GC + layout snapshot for doctor; never apply."""
    from .gc import scan_gc_summary

    summary = scan_gc_summary(home, include_idle_trim=True)
    blocked_workspaces = [
        {
            "workspace_id": item.get("workspace_id"),
            "workspace": item.get("workspace"),
            "reason": item.get("reason"),
        }
        for item in health
        if item.get("status") == "blocked" and item.get("reason")
    ]
    registered_bytes = 0
    targets: list[dict] = []
    for key, entry in sorted(installed.get("workspaces", {}).items()):
        identity = entry["identity"]
        output = mount / "cargo" / "targets" / key
        size = _target_bytes(output) if output.exists() else 0
        registered_bytes += size
        targets.append({
            "workspace_id": key,
            "workspace": identity.get("workspace"),
            "bytes": size,
        })
    targets.sort(key=lambda row: row["bytes"], reverse=True)
    from .gc import scan_layout_bypass

    bypass = scan_layout_bypass(mount, installed)
    return {
        **summary,
        "registered_count": len(installed.get("workspaces", {})),
        "registered_bytes": registered_bytes,
        "blocked_workspaces": blocked_workspaces,
        "largest_targets": targets[:8],
        "layout_bypass": bypass,
    }


def _interpreter_mismatch_report(payload: dict) -> dict | None:
    """Doctor ran under a different Python than the bound launcher; install may still be fine."""
    policy = payload.get("policy")
    if not isinstance(policy, dict):
        return None
    core = policy.get("core")
    if not isinstance(core, dict):
        return None
    python = core.get("python")
    if not isinstance(python, dict) or not isinstance(python.get("path"), str):
        return None
    expected = python["path"]
    try:
        observed = str(Path(sys.executable).resolve())
    except OSError:
        observed = sys.executable
    try:
        expected_resolved = str(Path(expected).resolve())
    except OSError:
        expected_resolved = expected
    if observed == expected_resolved:
        return None
    return {
        "status": "uncertain",
        "problems": ["cargo-doctor-wrong-interpreter"],
        "gc": None,
        "expected_interpreter": expected,
        "observed_interpreter": observed,
        "hint": f"re-run: {expected} <host-clean>/scripts/host_clean.py doctor",
    }


def cargo_status(home: Path) -> dict:
    result, raw = _file(home / STATE_RELATIVE / MANIFEST_NAME)
    if result["status"] == "missing":
        return {"status": "not_installed", "problems": [], "gc": None}
    if raw is None:
        return {"status": "uncertain", "problems": ["cargo-installation-state-unreadable"], "gc": None}
    try:
        payload = json.loads(raw)
        if not isinstance(payload, dict) or payload.get("schema") != 1:
            raise ValueError()
    except (ValueError, UnicodeError):
        return {"status": "uncertain", "problems": ["cargo-installation-state-invalid"], "gc": None}
    if payload.get("status") == "uninstalled":
        return {"status": "not_installed", "problems": [], "gc": None}
    if payload.get("status") != "active":
        return {"status": "incomplete", "problems": ["cargo-installation-not-active"], "gc": None}
    mismatch = _interpreter_mismatch_report(payload)
    if mismatch is not None:
        return mismatch
    try:
        from .loader import load_installation
        from .admission import workspace_health
        policy, installed = load_installation(home)
        verify_volume(policy.mount, policy.volume_uuid, policy.container_uuid)
        health = workspace_health(policy, installed['workspaces'])
        blocked = any(item['status'] == 'blocked' for item in health)
        try:
            gc = _cargo_gc_doctor(home, health, policy.mount, installed)
        except (OSError, BoundaryError, ValueError, KeyError, TypeError) as exc:
            gc = {"status": "unavailable", "error": str(exc)}
        return {
            "status": "degraded" if blocked else "ok",
            "problems": ["cargo-workspaces-blocked"] if blocked else [],
            "workspaces": health,
            "plan_id": payload.get("plan_id"),
            "generation": payload.get("generation"),
            "gc": gc,
        }
    except BoundaryError as exc:
        report = {"status": "uncertain", "problems": [str(exc)], "gc": None}
        if str(exc) == "cargo-interpreter-changed":
            # Same path, digest drift — still point at the bound interpreter.
            python = ((payload.get("policy") or {}).get("core") or {}).get("python") or {}
            expected = python.get("path")
            if isinstance(expected, str) and expected:
                report["expected_interpreter"] = expected
                report["observed_interpreter"] = str(Path(sys.executable).resolve())
                report["hint"] = f"re-run: {expected} <host-clean>/scripts/host_clean.py doctor"
        return report
    except Exception:
        return {"status": "uncertain", "problems": ["cargo-installation-verify-failed"], "gc": None}


def build_plan(home: Path, projects: list[Path], env: dict[str, str]) -> dict:
    home = home.expanduser().resolve(strict=True)
    roots = sorted({path.expanduser().resolve(strict=True) for path in projects})
    paths = {home / ".cargo" / name for name in ("config", "config.toml")}
    for root in roots:
        if not root.is_dir():
            raise BoundaryError("project-not-directory")
        for directory in (root, root / "src-tauri", *root.parents):
            paths.update(directory / ".cargo" / name for name in ("config", "config.toml"))
    configs = [inspect_config(path) for path in sorted(paths)]
    overrides = sorted(name for name in env if name in OVERRIDE_NAMES
                       or name.startswith(("CARGO_ALIAS_", "CARGO_TARGET_", "CARGO_UNSTABLE_", "HOST_CLEAN_CARGO_")))
    blockers = []
    if not roots:
        blockers.append("project-scope-empty")
    if overrides:
        blockers.append("caller-environment-needs-review")
    if any(item["status"] not in {"parsed", "missing"} for item in configs):
        blockers.append("cargo-config-uncertain")
    if any(item.get("review_keys") for item in configs):
        blockers.append("cargo-config-needs-review")
    volume = {"status": "unavailable", "mount_path": str(MOUNT_PATH),
              "quota_bytes": QUOTA_BYTES, "reserve_bytes": 0}
    try:
        manifest = load_manifest(home)
        if (manifest["mount_path"] != str(MOUNT_PATH) or manifest["quota_bytes"] != QUOTA_BYTES
                or manifest["reserve_bytes"] != 0):
            raise BoundaryError("go-volume-contract-changed")
        verify_volume(MOUNT_PATH, manifest["volume_uuid"], manifest["container_uuid"])
        volume.update(status="verified", volume_uuid=manifest["volume_uuid"],
                      container_uuid=manifest["container_uuid"])
    except (OSError, ValueError, RuntimeError, KeyError):
        blockers.append("shared-devcache-unverified")
    go_evidence, _raw = _file(manifest_path(home))
    plan = {
        "product": "host-clean", "component": "cargo", "schema": 1,
        "mode": "read-only", "status": "blocked", "plan_kind": "readiness",
        "plan_id": None, "apply_available": False,
        "installation": cargo_status(home), "volume": volume,
        "state_root": str(home / STATE_RELATIVE),
        "blocked_default": str(home / STATE_RELATIVE / "blocked" / "target"),
        "projects": [str(path) for path in roots], "configs": configs,
        "caller_override_names": overrides, "go_manifest_evidence": go_evidence,
        "preserve": [str(home / ".cargo" / name) for name in ("bin", "registry", "git", "credentials.toml")]
                    + [str(home / ".rustup")],
        "blockers": sorted(blockers),
    }
    canonical = json.dumps(plan, sort_keys=True, separators=(",", ":")).encode()
    plan["evidence_id"] = hashlib.sha256(canonical).hexdigest()
    return plan
