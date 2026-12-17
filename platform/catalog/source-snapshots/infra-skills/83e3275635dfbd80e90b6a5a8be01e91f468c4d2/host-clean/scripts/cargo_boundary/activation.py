"""Initial runtime activation protocol. No public install or repair endpoint yet.

Qualification receipts must be produced by the final installer/owner checks.
This module validates their binding and persistence, not the product behavior
that those checks attest to. Fixture receipts are never production qualification.
"""

from __future__ import annotations

from dataclasses import dataclass
import json
import os
from pathlib import Path
import uuid

from .artifact import RUNTIME_FILES, payload_digest
from .admission import collect_workspaces, validate_ledger
from .install import atomic_file, encoded, file_state, install_lock
from .loader import activation_id, load_installed, read_state, verify_policy
from .state import BoundaryError, MAX_STATE_BYTES, STATE_RELATIVE, canonical_uuid
from .targets import verify_volume


@dataclass(frozen=True)
class ActivationPlan:
    home: Path
    policy_json: str
    implementation_digest: str

    @property
    def policy(self) -> dict:
        return json.loads(self.policy_json)

    @property
    def plan_id(self) -> str:
        return activation_id(self.policy, self.implementation_digest)


def implementation_digest() -> str:
    hashes = {}
    for name in (*RUNTIME_FILES, "cargo_boundary/activation.py", "cargo_boundary/install.py"):
        observed, raw = file_state(Path(__file__).parent.parent / name)
        if raw is None:
            raise BoundaryError("cargo-activation-source-unavailable")
        hashes[name] = observed["sha256"]
    return payload_digest(hashes)


def _verify(plan: ActivationPlan) -> None:
    if plan.implementation_digest != implementation_digest():
        raise BoundaryError("cargo-activation-implementation-changed")
    policy = verify_policy(plan.home, plan.policy)
    verify_volume(policy.mount, policy.volume_uuid, policy.container_uuid)


def build_activation_plan(home: Path, policy: dict) -> ActivationPlan:
    home = home.expanduser().resolve(strict=True)
    if os.path.lexists(home / STATE_RELATIVE / "installation.json"):
        raise BoundaryError("cargo-activation-already-started")
    plan = ActivationPlan(home, encoded(policy).decode(), implementation_digest())
    _verify(plan)
    return plan


def activate_runtime(plan: ActivationPlan, *, approval: str) -> dict:
    if approval != plan.plan_id:
        raise BoundaryError("cargo-activation-approval-mismatch")
    _verify(plan)
    root = plan.home / STATE_RELATIVE
    path = root / "installation.json"
    with install_lock(root, allow_activation=True):
        _verify(plan)
        if os.path.lexists(path):
            value = read_state(path)
            generation = value.get("generation")
            canonical_uuid(generation)
            expected = {"schema": 1, "status": value.get("status"), "generation": generation,
                        "plan_id": plan.plan_id, "activation_digest": plan.implementation_digest, "policy": plan.policy,
                        "workspaces": value.get("workspaces")}
            if type(value.get("schema")) is not int or value != expected or value["status"] not in {"activating", "active"}:
                raise BoundaryError("cargo-activation-state-mismatch")
            if value["status"] == "active":
                load_installed(plan.home)
                return {"status": "active", "generation": generation, "plan_id": plan.plan_id}
        else:
            workspaces = collect_workspaces(verify_policy(plan.home, plan.policy))
            value = {"schema": 1, "status": "activating", "generation": str(uuid.uuid4()),
                     "plan_id": plan.plan_id, "activation_digest": plan.implementation_digest, "policy": plan.policy,
                     "workspaces": workspaces}
            if len(encoded(value)) > MAX_STATE_BYTES:
                raise BoundaryError("workspace-ledger-capacity-exceeded")
            atomic_file(path, encoded(value), 0o600, {"kind": "absent"})
        # Once this marker is durable, bootstrap configuration rollback is closed.
        _verify(plan)
        policy = verify_policy(plan.home, plan.policy)
        validate_ledger(policy, value["workspaces"])
        if collect_workspaces(policy) != value["workspaces"]:
            raise BoundaryError("workspace-provision-changed-during-activation")
        expected_state = file_state(path)[0]
        if read_state(path) != value:
            raise BoundaryError("cargo-activation-state-mismatch")
        value = dict(value, status="active")
        atomic_file(path, encoded(value), 0o600, expected_state)
        load_installed(plan.home)
        return {"status": "active", "generation": value["generation"], "plan_id": plan.plan_id}


def resume_activation_plan(home: Path, *, approval: str) -> ActivationPlan:
    home = home.expanduser().resolve(strict=True)
    value = read_state(home / STATE_RELATIVE / "installation.json")
    if (set(value) != {"schema", "status", "generation", "plan_id", "activation_digest", "policy", "workspaces"}
            or type(value["schema"]) is not int or value["schema"] != 1
            or value["status"] not in {"activating", "active"}):
        raise BoundaryError("cargo-activation-state-mismatch")
    canonical_uuid(value["generation"])
    plan = ActivationPlan(home, encoded(value["policy"]).decode(), value["activation_digest"])
    if approval != plan.plan_id or value["plan_id"] != plan.plan_id:
        raise BoundaryError("cargo-activation-approval-mismatch")
    _verify(plan)
    return plan
