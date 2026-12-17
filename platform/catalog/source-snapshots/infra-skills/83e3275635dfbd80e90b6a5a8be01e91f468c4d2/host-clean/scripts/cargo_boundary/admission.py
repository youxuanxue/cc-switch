"""First-use workspace admission under an already qualified active installation."""

from __future__ import annotations

import os
from typing import Callable

from .dispatch import DispatchPolicy, InvocationContext, resolve_context
from .install import atomic_file, desired_state, digest, encoded, install_lock
from .provision import _build_workspace_plan, _initialize_workspace, workspace_layout
from .state import BoundaryError, MAX_STATE_BYTES, WorkspaceState, open_directory, private_directory, read_json, verify_workspace_source, workspace_identity
from .targets import TargetStore


def validate_ledger(policy: DispatchPolicy, entries: object, *, allow_stale_volume: bool = False) -> None:
    if not isinstance(entries, dict):
        raise BoundaryError("workspace-ledger-invalid")
    for key, entry in entries.items():
        if (not isinstance(entry, dict) or set(entry) != {"identity", "stage"}
                or entry["stage"] not in {"preparing", "ready"} or not isinstance(entry["identity"], dict)):
            raise BoundaryError("workspace-ledger-invalid")
        identity = entry["identity"]
        WorkspaceState(policy.state_root, identity)
        if key != identity["workspace_id"] or (not allow_stale_volume and identity["volume_uuid"] != policy.volume_uuid):
            raise BoundaryError("workspace-ledger-identity-changed")


def workspace_health(policy: DispatchPolicy, entries: dict) -> list[dict]:
    """Derive diagnostics from the same owner used by admission; never repair here."""
    validate_ledger(policy, entries, allow_stale_volume=True)
    result = []
    for key, entry in sorted(entries.items()):
        try:
            require_ready(policy, entry, entry["identity"])
            reason = None
        except (BoundaryError, OSError) as exc:
            reason = str(exc) if isinstance(exc, BoundaryError) else "workspace-state-unavailable"
        result.append({"workspace_id": key, "workspace": entry["identity"]["workspace"],
                       "status": "blocked" if reason else "ready", "reason": reason})
    return result


def validate_ready_entry(policy: DispatchPolicy, entry: dict, identity: dict) -> None:
    if entry != {"identity": identity, "stage": "ready"}:
        raise BoundaryError("workspace-initialization-incomplete")
    if identity["volume_uuid"] != policy.volume_uuid:
        raise BoundaryError("workspace-volume-changed")


def require_ready(policy: DispatchPolicy, entry: dict, identity: dict) -> None:
    validate_ready_entry(policy, entry, identity)
    verify_workspace(policy, identity)


def verify_workspace_layout(policy: DispatchPolicy, identity: dict) -> None:
    verify_workspace_source(identity)
    parent = open_directory(policy.state_root / "workspace-provisions")
    try:
        private_directory(parent)
        journal = read_json(parent, identity["workspace_id"] + ".json")
    finally:
        os.close(parent)
    plan = journal.get("plan")
    if (set(journal) != {"schema", "plan_id", "plan", "stage", "layout"}
            or type(journal["schema"]) is not int or journal["schema"] != 1
            or journal["stage"] != "ready" or not isinstance(plan, dict)
            or journal["plan_id"] != digest(encoded(plan)) or plan.get("identity") != identity
            or plan.get("state_root") != str(policy.state_root) or plan.get("mount") != str(policy.mount)
            or plan.get("container_uuid") != policy.container_uuid
            or type(plan.get("schema")) is not int or plan["schema"] != 1
            or plan.get("stage_kind") != "initial-workspace-only"):
        raise BoundaryError("workspace-provision-journal-not-ready")
    if journal["layout"] != workspace_layout(policy.state_root, policy.mount, policy.container_uuid, identity):
        raise BoundaryError("workspace-layout-replaced")


def verify_workspace(policy: DispatchPolicy, identity: dict) -> None:
    verify_workspace_layout(policy, identity)
    with WorkspaceState(policy.state_root, identity) as owned, owned.activity(blocking=False):
        owned.records()
        with TargetStore(policy.mount, policy.container_uuid, identity)._open():
            pass


def collect_workspaces(policy: DispatchPolicy) -> dict:
    """Import only verified preactivation provisioning, never filesystem guesses."""
    path = policy.state_root / "workspace-provisions"
    if not os.path.lexists(path):
        if os.path.lexists(policy.state_root / "workspaces"):
            raise BoundaryError("workspace-provision-journal-missing")
        return {}
    parent = open_directory(path)
    try:
        private_directory(parent)
        entries = {}
        for name in sorted(os.listdir(parent)):
            journal = read_json(parent, name)
            plan = journal.get("plan")
            identity = plan.get("identity") if isinstance(plan, dict) else None
            if not isinstance(identity, dict) or name != identity.get("workspace_id", "") + ".json":
                raise BoundaryError("workspace-provision-journal-invalid")
            entries[identity["workspace_id"]] = {"identity": identity, "stage": "ready"}
        validate_ledger(policy, entries)
        for entry in entries.values():
            verify_workspace(policy, entry["identity"])
        return entries
    finally:
        os.close(parent)


def _save(policy: DispatchPolicy, previous: dict, current: dict) -> None:
    raw = encoded(current)
    if len(raw) > MAX_STATE_BYTES:
        raise BoundaryError("workspace-ledger-capacity-exceeded")
    atomic_file(policy.state_root / "installation.json", raw, 0o600, desired_state(encoded(previous)))


def prepare_workspace(policy: DispatchPolicy, context: InvocationContext,
                      current_installation: Callable[[], dict]) -> None:
    """Called only by the installed entry; no caller-created policy admission."""
    if context.workspace is None:
        return
    identity = workspace_identity(context.workspace, policy.volume_uuid)
    key = identity["workspace_id"]

    def existing(installed):
        entry = installed["workspaces"].get(key)
        if entry is None:
            return False
        require_ready(policy, entry, identity)
        return True

    initial = current_installation()
    if initial["workspaces"].get(key, {}).get("stage") == "ready" and existing(initial):
        return
    with install_lock(policy.state_root, allow_activation=True, require_existing=True):
        installed = current_installation()
        if existing(installed):
            return
        fresh = resolve_context(policy, list(context.invocation.arguments), cwd=context.cwd, env=context.env)
        if fresh != context:
            raise BoundaryError("workspace-provision-resolution-changed")
        plan = _build_workspace_plan(policy.state_root, policy.mount, context.workspace,
                                     policy.volume_uuid, policy.container_uuid, active=True)
        entries = dict(installed["workspaces"], **{key: {"identity": identity, "stage": "preparing"}})
        reserved = dict(installed, workspaces=entries)
        _save(policy, installed, reserved)

        def revalidate():
            if current_installation() != reserved:
                raise BoundaryError("workspace-installation-changed")
            fresh = resolve_context(policy, list(context.invocation.arguments), cwd=context.cwd, env=context.env)
            if fresh != context:
                raise BoundaryError("workspace-provision-resolution-changed")

        _initialize_workspace(plan, revalidate=revalidate)
        revalidate()
        ready = dict(entries, **{key: {"identity": identity, "stage": "ready"}})
        _save(policy, reserved, dict(reserved, workspaces=ready))
