"""Initial installer-owned workspace provisioning, never runtime repair.

The invocation entry resolves native Cargo using the dispatch policy checks.
Policy qualification remains the final installer's responsibility.
This stage has no public CLI and refuses activation. A durable intent precedes
all workspace writes; incomplete attempts are preserved, not automatically adopted.
"""

from __future__ import annotations

from dataclasses import dataclass, replace
import json
import os
from pathlib import Path
from typing import Callable

from . import targets
from .dispatch import DispatchPolicy, InvocationContext, resolve_context
from .install import atomic_file, desired_state, digest, encoded, file_state, install_lock
from .state import BoundaryError, WorkspaceState, canonical_uuid, open_directory, private_directory, private_file, workspace_identity


def implementation_digest() -> str:
    files = {}
    for name in ("cargo_boundary/provision.py", "cargo_boundary/install.py", "cargo_boundary/state.py",
                 "cargo_boundary/targets.py", "cargo_boundary/configuration.py", "cargo_boundary/dispatch.py",
                 "cargo_boundary/invocation.py", "cargo_boundary/runtime.py",
                 "go_boundary/model.py", "go_boundary/probe.py"):
        observed, raw = file_state(Path(__file__).parent.parent / name)
        if raw is None:
            raise BoundaryError("workspace-provision-source-unavailable")
        files[name] = observed["sha256"]
    return digest(encoded(files))


def directory_identity(path: Path, *, private: bool = False) -> tuple[int, int]:
    descriptor = open_directory(path)
    try:
        if private:
            private_directory(descriptor)
        info = os.fstat(descriptor)
        return info.st_dev, info.st_ino
    finally:
        os.close(descriptor)


def workspace_layout(state_root: Path, mount: Path, container_uuid: str, identity: dict) -> dict:
    entry = WorkspaceState(state_root, identity).path
    output = targets.TargetStore(mount, container_uuid, identity).parent
    result = {name: list(directory_identity(path, private=True))
              for name, path in (("state", entry), ("tasks", entry / "tasks"), ("output", output))}
    for name, path in (("activity", entry / "activity.lock"), ("journal", entry / "journal.lock"),
                       ("state-owner", entry / "workspace.json"), ("output-owner", output / "workspace.json")):
        parent = open_directory(path.parent)
        descriptor = -1
        try:
            descriptor = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
            private_file(descriptor)
            info = os.fstat(descriptor)
            result[name] = [info.st_dev, info.st_ino]
        finally:
            if descriptor >= 0:
                os.close(descriptor)
            os.close(parent)
    return result


@dataclass(frozen=True)
class WorkspacePlan:
    state_root: Path
    mount: Path
    workspace: Path
    volume_uuid: str
    container_uuid: str
    identity_json: str
    directories: tuple[tuple[int, int], ...]
    implementation: str
    resolution_digest: str | None = None

    @property
    def identity(self) -> dict:
        return json.loads(self.identity_json)

    @property
    def entry(self) -> Path:
        return self.state_root / "workspaces" / self.identity["workspace_id"]

    @property
    def target_parent(self) -> Path:
        return targets.TargetStore(self.mount, self.container_uuid, self.identity).parent

    @property
    def journal(self) -> Path:
        return self.state_root / "workspace-provisions" / (self.identity["workspace_id"] + ".json")

    def payload(self) -> dict:
        return {"schema": 1, "stage_kind": "initial-workspace-only", "state_root": str(self.state_root),
                "mount": str(self.mount), "identity": self.identity, "container_uuid": self.container_uuid,
                "directories": self.directories, "implementation_digest": self.implementation,
                "resolution_digest": self.resolution_digest}

    @property
    def plan_id(self) -> str:
        return digest(encoded(self.payload()))


def build_workspace_plan(state_root: Path, mount: Path, workspace: Path,
                         volume_uuid: str, container_uuid: str) -> WorkspacePlan:
    """Read-only plan; state root and its stable installer lock must already exist."""
    return _build_workspace_plan(state_root, mount, workspace, volume_uuid, container_uuid)


def _build_workspace_plan(state_root: Path, mount: Path, workspace: Path,
                          volume_uuid: str, container_uuid: str, *, active: bool = False) -> WorkspacePlan:
    for path in (state_root, mount, workspace):
        if not path.is_absolute() or path.resolve(strict=True) != path:
            raise BoundaryError("workspace-provision-noncanonical-path")
    paths = (state_root, mount, workspace)
    if any(first.is_relative_to(second) for i, first in enumerate(paths)
           for j, second in enumerate(paths) if i != j):
        raise BoundaryError("workspace-provision-overlapping-roots")
    if not active and os.path.lexists(state_root / "installation.json"):
        raise BoundaryError("workspace-provision-after-activation-refused")
    volume_uuid, container_uuid = canonical_uuid(volume_uuid), canonical_uuid(container_uuid)
    targets.verify_volume(mount, volume_uuid, container_uuid)
    directories = (directory_identity(state_root, private=True), directory_identity(mount),
                   directory_identity(workspace))
    descriptor = os.open(state_root / "config-install.lock", os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        private_file(descriptor)
        info = os.fstat(descriptor)
        directories += ((info.st_dev, info.st_ino),)
    finally:
        os.close(descriptor)
    plan = WorkspacePlan(state_root, mount, workspace, volume_uuid, container_uuid,
                         encoded(workspace_identity(workspace, volume_uuid)).decode(),
                         directories, implementation_digest())
    for path in (workspace / "target", plan.entry, plan.target_parent, plan.journal):
        if os.path.lexists(path):
            raise BoundaryError("workspace-provision-existing-state-preserved")
    for path in (state_root / "workspaces", state_root / "workspace-provisions",
                 mount / "cargo", mount / "cargo/targets"):
        if os.path.lexists(path):
            observed = directory_identity(path, private=True)
            parent_device = directories[1 if path.is_relative_to(mount) else 0][0]
            if observed[0] != parent_device:
                raise BoundaryError("workspace-provision-device-changed")
    return plan


def _new_tree(root: Path, parts: tuple[str, ...], expected: tuple[int, int], *, exclusive_leaf: bool = True) -> None:
    """Never create the anchor itself, especially an unavailable mount point."""
    descriptor = open_directory(root)
    try:
        info = os.fstat(descriptor)
        if (info.st_dev, info.st_ino) != expected:
            raise BoundaryError("workspace-provision-anchor-changed")
        for index, name in enumerate(parts):
            try:
                os.mkdir(name, 0o700, dir_fd=descriptor)
                os.fsync(descriptor)
            except FileExistsError:
                if index == len(parts) - 1 and exclusive_leaf:
                    raise BoundaryError("workspace-provision-existing-state-preserved")
            child = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=descriptor)
            os.close(descriptor)
            descriptor = child
            private_directory(descriptor)
            if os.fstat(descriptor).st_dev != expected[0]:
                raise BoundaryError("workspace-provision-device-changed")
    finally:
        os.close(descriptor)


def _resolution_digest(policy: DispatchPolicy, context: InvocationContext, caller_env: dict[str, str]) -> str:
    if context.workspace is None:
        raise BoundaryError("workspace-provision-requires-workspace-command")
    return digest(encoded({
        "arguments": context.invocation.arguments, "cwd": str(context.cwd),
        "workspace": str(context.workspace), "caller_env": caller_env, "child_env": context.env,
        "configs": context.config_snapshot, "toolchain": context.toolchain_binding,
        "launcher": str(policy.toolchains.launcher), "rustup": str(policy.toolchains.rustup),
        "launcher_digest": policy.toolchains.launcher_digest,
        "state_root": str(policy.state_root), "mount": str(policy.mount),
        "volume_uuid": canonical_uuid(policy.volume_uuid), "container_uuid": canonical_uuid(policy.container_uuid),
    }))


def build_invocation_plan(policy: DispatchPolicy, arguments: list[str], *, cwd: Path,
                          env: dict[str, str]) -> WorkspacePlan:
    """Resolve with native Cargo, retaining only a digest of invocation/config/env."""
    context = resolve_context(policy, arguments, cwd=cwd, env=env)
    binding = _resolution_digest(policy, context, env)
    plan = build_workspace_plan(policy.state_root, policy.mount, context.workspace,
                                policy.volume_uuid, policy.container_uuid)
    return replace(plan, resolution_digest=binding)


def apply_invocation_plan(plan: WorkspacePlan, policy: DispatchPolicy, arguments: list[str], *,
                          cwd: Path, env: dict[str, str], approval: str) -> dict:
    """Re-resolve the exact invocation before mutation and before ready publication."""
    # Freeze caller-owned containers across the transaction; never persist values.
    arguments, env = list(arguments), dict(env)

    def revalidate():
        context = resolve_context(policy, arguments, cwd=cwd, env=env)
        if _resolution_digest(policy, context, env) != plan.resolution_digest:
            raise BoundaryError("workspace-provision-resolution-changed")
        if ((plan.state_root, plan.mount, plan.workspace, plan.volume_uuid, plan.container_uuid)
                != (policy.state_root, policy.mount, context.workspace,
                    canonical_uuid(policy.volume_uuid), canonical_uuid(policy.container_uuid))):
            raise BoundaryError("workspace-provision-policy-mismatch")

    if plan.resolution_digest is None:
        raise BoundaryError("workspace-provision-resolution-required")
    return _apply_workspace(plan, approval=approval, revalidate=revalidate)


def apply_workspace(plan: WorkspacePlan, *, approval: str) -> dict:
    """Internal layout stage; invocation-bound plans must use the checked entry."""
    if plan.resolution_digest is not None:
        raise BoundaryError("workspace-provision-use-invocation-entry")
    return _apply_workspace(plan, approval=approval)


def _apply_workspace(plan: WorkspacePlan, *, approval: str, revalidate: Callable[[], None] | None = None) -> dict:
    """Provision once. Even a completed attempt is never used as a repair plan."""
    if approval != plan.plan_id:
        raise BoundaryError("workspace-provision-approval-mismatch")
    if revalidate is not None:
        revalidate()
    current = build_workspace_plan(plan.state_root, plan.mount, plan.workspace,
                                   plan.volume_uuid, plan.container_uuid)
    if replace(current, resolution_digest=plan.resolution_digest) != plan:
        raise BoundaryError("workspace-provision-plan-changed")
    with install_lock(plan.state_root, require_existing=True):
        if revalidate is not None:
            revalidate()
        current = build_workspace_plan(plan.state_root, plan.mount, plan.workspace,
                                       plan.volume_uuid, plan.container_uuid)
        if replace(current, resolution_digest=plan.resolution_digest) != plan:
            raise BoundaryError("workspace-provision-plan-changed")
        _initialize_workspace(plan, revalidate=revalidate)
        return {"status": "provisioned", "plan_id": plan.plan_id, "workspace_id": plan.identity["workspace_id"]}


def _initialize_workspace(plan: WorkspacePlan, *, revalidate: Callable[[], None] | None = None) -> None:
    """Caller owns the existing install lock and has durably reserved this identity."""
    _new_tree(plan.state_root, ("workspace-provisions",), plan.directories[0], exclusive_leaf=False)
    intent = {"schema": 1, "plan_id": plan.plan_id, "plan": plan.payload(), "stage": "preparing"}
    atomic_file(plan.journal, encoded(intent), 0o600, {"kind": "absent"})
    targets.verify_volume(plan.mount, plan.volume_uuid, plan.container_uuid)
    _new_tree(plan.mount, ("cargo", "targets", plan.identity["workspace_id"]), plan.directories[1])
    atomic_file(plan.target_parent / "workspace.json", encoded(plan.identity), 0o600, {"kind": "absent"})
    _new_tree(plan.state_root, ("workspaces", plan.identity["workspace_id"]), plan.directories[0])
    _new_tree(plan.entry, ("tasks",), directory_identity(plan.entry, private=True))
    for name in ("activity.lock", "journal.lock"):
        atomic_file(plan.entry / name, b"", 0o600, {"kind": "absent"})
    atomic_file(plan.entry / "workspace.json", encoded(plan.identity), 0o600, {"kind": "absent"})
    with WorkspaceState(plan.state_root, plan.identity) as owned, owned.activity(exclusive=True, blocking=False):
        if owned.records():
            raise BoundaryError("workspace-provision-unexpected-tasks")
        store = targets.TargetStore(plan.mount, plan.container_uuid, plan.identity)
        with store._open():
            pass
        if directory_identity(plan.workspace) != plan.directories[2] or os.path.lexists(plan.workspace / "target"):
            raise BoundaryError("workspace-provision-source-changed")
        if revalidate is not None:
            revalidate()
        result = dict(intent, stage="ready", layout=workspace_layout(
            plan.state_root, plan.mount, plan.container_uuid, plan.identity))
        atomic_file(plan.journal, encoded(result), 0o600, desired_state(encoded(intent)))
