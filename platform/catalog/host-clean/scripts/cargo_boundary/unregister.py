"""Explicit unregister of a still-present Cargo Bound workspace.

Operators can drop DevCache registration + outputs without parking the source
tree (the previous workaround for live-source reclaim).
"""

from __future__ import annotations

from dataclasses import dataclass
import json
import os
from pathlib import Path
from typing import Any

from .artifact import payload_digest
from .install import atomic_file, encoded, file_state, install_lock
from .loader import load_installation
from .repair import _delete_retired_output, _drop_retired_registration
from .state import BoundaryError, STATE_RELATIVE, WorkspaceState


def _match_projects(installed: dict, projects: list[Path]) -> list[tuple[str, dict]]:
    if not projects:
        raise BoundaryError("cargo-unregister-project-required")
    roots = sorted({str(p.expanduser().resolve(strict=True)) for p in projects})
    selected: list[tuple[str, dict]] = []
    for requested in roots:
        matches = [
            (key, entry["identity"])
            for key, entry in installed["workspaces"].items()
            if entry["identity"]["workspace"] in (requested, str(Path(requested) / "src-tauri"))
        ]
        if len(matches) != 1:
            raise BoundaryError("cargo-unregister-project-not-registered")
        selected.append(matches[0])
    # Dedupe by key.
    by_key = {key: identity for key, identity in selected}
    return sorted(by_key.items(), key=lambda item: item[0])


@dataclass(frozen=True)
class UnregisterPlan:
    home: Path
    payload_json: str

    @property
    def data(self) -> dict:
        return json.loads(self.payload_json)

    @property
    def plan_id(self) -> str:
        return payload_digest(self.data)

    def payload(self) -> dict:
        d = self.data
        return {
            "plan_kind": "cargo-unregister",
            "plan_id": self.plan_id,
            "workspaces": list(d["workspaces"]),
            "effects": list(d["effects"]),
            "bytes_estimate": d["bytes_estimate"],
        }


def build_unregister_plan(home: Path, projects: list[Path]) -> UnregisterPlan:
    home = home.expanduser().resolve(strict=True)
    policy, installed = load_installation(home)
    matched = _match_projects(installed, projects)
    workspaces: list[dict[str, Any]] = []
    bytes_estimate = 0
    for key, identity in matched:
        output = policy.mount / "cargo" / "targets" / key
        size = 0
        if output.exists():
            for root, _dirs, files in os.walk(output, followlinks=False):
                for name in files:
                    try:
                        size += (Path(root) / name).stat().st_size
                    except OSError:
                        continue
        bytes_estimate += size
        workspaces.append({
            "workspace_id": key,
            "workspace": identity["workspace"],
            "identity": identity,
            "bytes": size,
            "installation_fingerprint": file_state(home / STATE_RELATIVE / "installation.json")[0],
        })
    data = {
        "schema": 1,
        "kind": "cargo-unregister",
        "home": str(home),
        "mount": str(policy.mount),
        "volume_uuid": policy.volume_uuid,
        "container_uuid": policy.container_uuid,
        "workspaces": workspaces,
        "bytes_estimate": bytes_estimate,
        "effects": [
            "delete-owned-devcache-outputs",
            "drop-workspace-registration",
            "preserve-source-tree",
        ],
    }
    return UnregisterPlan(home, json.dumps(data, sort_keys=True, ensure_ascii=True))


def apply_unregister_plan(plan: UnregisterPlan, *, approval: str) -> dict[str, Any]:
    if approval != plan.plan_id:
        raise BoundaryError("cargo-unregister-approval-mismatch")
    projects = [Path(item["workspace"]) for item in plan.data["workspaces"]]
    fresh = build_unregister_plan(plan.home, projects)
    if fresh.plan_id != plan.plan_id:
        raise BoundaryError("cargo-unregister-plan-changed")

    root = plan.home / STATE_RELATIVE
    results: list[dict[str, Any]] = []
    with install_lock(root, allow_activation=True, require_existing=True):
        policy, installed = load_installation(plan.home)
        expected_install = plan.data["workspaces"][0]["installation_fingerprint"]
        if file_state(root / "installation.json")[0] != expected_install:
            raise BoundaryError("cargo-unregister-installation-changed")
        for item in plan.data["workspaces"]:
            key = item["workspace_id"]
            entry = installed["workspaces"].get(key)
            if entry is None or entry["identity"] != item["identity"]:
                raise BoundaryError("cargo-unregister-workspace-changed")
            identity = entry["identity"]
            try:
                with WorkspaceState(policy.state_root, identity) as owned:
                    with owned.activity(exclusive=True, blocking=False):
                        if not owned.reconcile():
                            results.append({
                                "workspace_id": key,
                                "workspace": identity["workspace"],
                                "status": "unfinished-task",
                            })
                            continue
                        _delete_retired_output(
                            policy.mount,
                            plan.data["volume_uuid"],
                            plan.data["container_uuid"],
                            identity,
                        )
                # Drop registration after output is gone.
                next_install = dict(installed)
                workspaces = dict(installed["workspaces"])
                workspaces.pop(key, None)
                next_install["workspaces"] = workspaces
                atomic_file(
                    root / "installation.json",
                    encoded(next_install),
                    0o600,
                    file_state(root / "installation.json")[0],
                )
                _drop_retired_registration(root, key, plan.plan_id)
                installed = next_install
                results.append({
                    "workspace_id": key,
                    "workspace": identity["workspace"],
                    "status": "unregistered",
                })
            except BlockingIOError:
                results.append({
                    "workspace_id": key,
                    "workspace": identity["workspace"],
                    "status": "busy",
                })
            except BoundaryError as exc:
                results.append({
                    "workspace_id": key,
                    "workspace": identity["workspace"],
                    "status": "failed",
                    "error": str(exc),
                })

    failed = [r for r in results if r.get("status") in {"failed", "busy", "unfinished-task"}]
    return {
        "status": "incomplete" if failed else "applied",
        "plan_id": plan.plan_id,
        "results": results,
    }
