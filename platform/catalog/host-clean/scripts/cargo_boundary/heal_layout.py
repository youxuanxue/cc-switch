"""Heal provision-journal layout when only st_dev drifted (same inodes).

APFS remount / volume UUID churn can change device ids while inodes stay
stable. Admission then raises workspace-layout-replaced even though the
workspace is still the same objects. This module rewrites the journal layout
under plan_id approval when every layout entry matches on inode.
"""

from __future__ import annotations

from dataclasses import dataclass
import json
import os
from pathlib import Path
from typing import Any

from .admission import verify_workspace
from .artifact import payload_digest
from .install import atomic_file, encoded, file_state, install_lock
from .loader import load_installation, read_state
from .provision import workspace_layout
from .state import (
    BoundaryError,
    STATE_RELATIVE,
    open_directory,
    private_directory,
    read_json,
    verify_workspace_source,
)


def layout_inode_compatible(stored: object, current: object) -> bool:
    if not isinstance(stored, dict) or not isinstance(current, dict):
        return False
    if set(stored) != set(current):
        return False
    for key in stored:
        a, b = stored[key], current[key]
        if not (isinstance(a, list) and isinstance(b, list) and len(a) == 2 and len(b) == 2):
            return False
        if type(a[1]) is not int or type(b[1]) is not int or a[1] != b[1]:
            return False
    return True


def _match_projects(installed: dict, projects: list[Path]) -> list[str]:
    if not projects:
        return sorted(installed["workspaces"])
    roots = sorted({str(p.expanduser().resolve(strict=True)) for p in projects})
    selected: list[str] = []
    for requested in roots:
        matches = [
            key for key, entry in installed["workspaces"].items()
            if entry["identity"]["workspace"] in (requested, str(Path(requested) / "src-tauri"))
        ]
        if len(matches) != 1:
            raise BoundaryError("cargo-heal-layout-project-not-registered")
        selected.append(matches[0])
    return sorted(set(selected))


@dataclass(frozen=True)
class HealLayoutPlan:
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
            "plan_kind": "cargo-heal-layout",
            "plan_id": self.plan_id,
            "workspaces": list(d["workspaces"]),
            "effects": list(d["effects"]),
        }


def build_heal_layout_plan(home: Path, projects: list[Path] | None = None) -> HealLayoutPlan:
    home = home.expanduser().resolve(strict=True)
    policy, installed = load_installation(home)
    keys = _match_projects(installed, list(projects or []))
    workspaces: list[dict[str, Any]] = []
    for key in keys:
        identity = installed["workspaces"][key]["identity"]
        journal_path = policy.state_root / "workspace-provisions" / (key + ".json")
        parent = open_directory(policy.state_root / "workspace-provisions")
        try:
            private_directory(parent)
            journal = read_json(parent, key + ".json")
        finally:
            os.close(parent)
        current = workspace_layout(policy.state_root, policy.mount, policy.container_uuid, identity)
        stored = journal.get("layout")
        if stored == current:
            workspaces.append({
                "workspace_id": key,
                "workspace": identity["workspace"],
                "action": "preserve",
                "reason": "layout-already-current",
            })
            continue
        if not layout_inode_compatible(stored, current):
            workspaces.append({
                "workspace_id": key,
                "workspace": identity["workspace"],
                "action": "refuse",
                "reason": "layout-inode-mismatch",
            })
            continue
        workspaces.append({
            "workspace_id": key,
            "workspace": identity["workspace"],
            "action": "heal",
            "reason": "device-only-drift",
            "layout_before": stored,
            "layout_after": current,
            "journal_fingerprint": file_state(journal_path)[0],
        })
    if not any(item["action"] == "heal" for item in workspaces):
        refuse = [item for item in workspaces if item["action"] == "refuse"]
        if refuse:
            raise BoundaryError("cargo-heal-layout-inode-mismatch")
        raise BoundaryError("cargo-heal-layout-nothing-to-do")
    data = {
        "schema": 1,
        "kind": "cargo-heal-layout",
        "home": str(home),
        "mount": str(policy.mount),
        "container_uuid": policy.container_uuid,
        "workspaces": workspaces,
        "effects": ["rewrite-provision-journal-layout-device-only"],
    }
    return HealLayoutPlan(home, json.dumps(data, sort_keys=True, ensure_ascii=True))


def apply_heal_layout_plan(plan: HealLayoutPlan, *, approval: str) -> dict[str, Any]:
    if approval != plan.plan_id:
        raise BoundaryError("cargo-heal-layout-approval-mismatch")
    # Revalidate in place by workspace_id. Do not re-resolve project paths:
    # a missing source must raise workspace-source-missing, not FileNotFoundError.
    root = plan.home / STATE_RELATIVE
    results: list[dict[str, Any]] = []
    with install_lock(root, allow_activation=True, require_existing=True):
        policy, installed = load_installation(plan.home)
        for item in plan.data["workspaces"]:
            if item["action"] != "heal":
                results.append({**item, "status": item["action"]})
                continue
            key = item["workspace_id"]
            entry = installed["workspaces"].get(key)
            if entry is None:
                raise BoundaryError("cargo-heal-layout-plan-changed")
            identity = entry["identity"]
            if identity.get("workspace") != item["workspace"]:
                raise BoundaryError("cargo-heal-layout-plan-changed")
            # Refuse before mutating the journal: source must still resolve and
            # the live layout must still match the approved after-image.
            verify_workspace_source(identity)
            live = workspace_layout(
                policy.state_root, policy.mount, policy.container_uuid, identity
            )
            if live != item["layout_after"]:
                raise BoundaryError("cargo-heal-layout-plan-changed")
            journal_path = root / "workspace-provisions" / (key + ".json")
            expected = item["journal_fingerprint"]
            journal = read_state(journal_path)
            if journal.get("layout") != item["layout_before"]:
                raise BoundaryError("cargo-heal-layout-journal-changed")
            if not layout_inode_compatible(item["layout_before"], live):
                raise BoundaryError("cargo-heal-layout-inode-mismatch")
            updated = dict(journal, layout=item["layout_after"])
            atomic_file(journal_path, encoded(updated), 0o600, expected)
            verify_workspace(policy, identity)
            results.append({
                "workspace_id": key,
                "workspace": item["workspace"],
                "status": "healed",
            })
    return {"status": "applied", "plan_id": plan.plan_id, "results": results}
