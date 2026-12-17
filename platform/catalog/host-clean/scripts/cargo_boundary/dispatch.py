"""Transparent native-Cargo dispatch for an installer-qualified policy.

This module is not an installer. Policy objects are supplied by the
immutable runtime loader, never obtained from cwd, PATH or caller environment.
"""

from __future__ import annotations

from dataclasses import dataclass, field
import hashlib
import os
from pathlib import Path
import subprocess
from typing import Callable

from .configuration import ConfigPolicy
from .invocation import QUALITY_COMPONENTS, Invocation, classify, resolve_workspace
from .runtime import run_task
from .state import BoundaryError, WorkspaceState, workspace_identity
from .targets import TargetStore


def binary_digest(path: Path) -> str:
    try:
        with path.open("rb") as stream:
            digest = hashlib.sha256()
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(chunk)
        return digest.hexdigest()
    except OSError as exc:
        raise BoundaryError("native-toolchain-unavailable") from exc


@dataclass(frozen=True)
class Toolchains:
    launcher: Path
    rustup: Path
    launcher_digest: str
    qualified_binaries: tuple[tuple[str, str], ...]

    def check(self, selector: str | None, cwd: Path, env: dict[str, str]) -> tuple[str, str]:
        if (not self.launcher.is_absolute() or not self.rustup.is_absolute()
                or self.launcher.resolve(strict=True) != self.rustup.resolve(strict=True)
                or binary_digest(self.rustup) != self.launcher_digest):
            raise BoundaryError("native-launcher-changed")
        command = [str(self.rustup), "which", "cargo"]
        if selector:
            command += ["--toolchain", selector[1:]]
        try:
            result = subprocess.run(command, cwd=cwd, env=env, capture_output=True,
                                    text=True, timeout=15, check=False)
            if result.returncode != 0:
                raise BoundaryError("native-toolchain-unavailable")
            binary = Path(result.stdout.strip())
            if not binary.is_absolute() or binary.name != "cargo":
                raise BoundaryError("native-toolchain-unavailable")
            binding = (str(binary.resolve(strict=True)), binary_digest(binary))
            if binding not in self.qualified_binaries:
                raise BoundaryError("native-toolchain-not-qualified")
            return binding
        except (OSError, subprocess.SubprocessError) as exc:
            raise BoundaryError("native-toolchain-unavailable") from exc


@dataclass(frozen=True)
class QualityTool:
    cargo: str
    command: str
    binaries: tuple[tuple[str, str], ...]

    def check(self) -> None:
        expected_names = QUALITY_COMPONENTS[self.command]
        if tuple(Path(path).name for path, _ in self.binaries) != expected_names:
            raise BoundaryError("cargo-quality-component-invalid")
        for path, digest in self.binaries:
            binary = Path(path)
            if (binary.parent != Path(self.cargo).parent or binary.resolve(strict=True) != binary
                    or binary_digest(binary) != digest):
                raise BoundaryError("cargo-quality-component-changed")

    def execution(self, invocation: Invocation, env: dict[str, str]) -> tuple[list[str], dict[str, str]]:
        arguments = invocation.arguments
        start = 1 if invocation.toolchain else 0
        # Cargo plugins receive their command name before Cargo's global flags.
        command = [self.binaries[0][0], self.command,
                   *arguments[start:invocation.command_index], *arguments[invocation.command_index + 1:]]
        child = dict(env, CARGO=self.cargo, RUSTC=str(Path(self.cargo).parent / "rustc"))
        if self.command == "fmt":
            child["RUSTFMT"] = str(Path(self.cargo).parent / "rustfmt")
        return command, child


@dataclass(frozen=True)
class DispatchPolicy:
    configs: ConfigPolicy
    toolchains: Toolchains
    state_root: Path
    mount: Path
    volume_uuid: str
    container_uuid: str
    quality_tools: tuple[QualityTool, ...] = ()


def check_compatibility_target(workspace: Path, target: Path) -> None:
    link = workspace / "target"
    if os.path.lexists(link) and (not link.is_symlink() or os.readlink(link) != str(target)):
        raise BoundaryError("legacy-or-foreign-target-preserved")


@dataclass(frozen=True)
class InvocationContext:
    invocation: Invocation = field(repr=False)
    cwd: Path
    workspace: Path | None
    env: dict[str, str] = field(repr=False)
    config_snapshot: dict[str, str] = field(repr=False)
    toolchain_binding: tuple[str, str]
    quality_tool: QualityTool | None = None

    def revalidate(self, policy: DispatchPolicy) -> None:
        if policy.configs.check(self.cwd, self.env, workspace=self.workspace) != self.config_snapshot:
            raise BoundaryError("cargo-config-changed-during-prepare")
        if policy.toolchains.check(self.invocation.toolchain, self.cwd, self.env) != self.toolchain_binding:
            raise BoundaryError("native-toolchain-changed-during-prepare")
        if self.quality_tool is not None:
            self.quality_tool.check()


def resolve_context(policy: DispatchPolicy, arguments: list[str], *, cwd: Path,
                    env: dict[str, str]) -> InvocationContext:
    """Shared native resolution for dispatch and installer workspace preparation."""
    invocation = classify(arguments)
    if invocation.command == "doc" and "--open" in arguments:
        raise BoundaryError("detached-doc-consumer-not-qualified")
    policy.configs.check(cwd, env)
    child_env = dict(env, RUSTUP_AUTO_INSTALL="0", CARGO_HOME=str(policy.configs.cargo_home))
    snapshot = policy.configs.check(cwd, child_env)
    binding = policy.toolchains.check(invocation.toolchain, cwd, child_env)
    quality_tool = None
    if invocation.command in QUALITY_COMPONENTS:
        quality_tool = next((tool for tool in policy.quality_tools
                             if tool.cargo == binding[0] and tool.command == invocation.command), None)
        if quality_tool is None:
            raise BoundaryError("cargo-quality-command-not-qualified")
        quality_tool.check()
    if invocation.mode == "read-only":
        return InvocationContext(invocation, cwd, None, child_env, snapshot, binding, quality_tool)
    workspace = resolve_workspace(policy.toolchains.launcher, invocation, cwd=cwd, env=child_env)
    # Resolution does not normally write. Reject configuration changed during it.
    if policy.configs.check(cwd, child_env) != snapshot:
        raise BoundaryError("cargo-config-changed-during-prepare")
    snapshot = policy.configs.check(cwd, child_env, workspace=workspace)
    context = InvocationContext(invocation, cwd, workspace, child_env, snapshot, binding, quality_tool)
    context.revalidate(policy)
    return context


def dispatch(policy: DispatchPolicy, arguments: list[str], *, cwd: Path, env: dict[str, str],
             prepare: Callable[[InvocationContext], None] | None = None,
             validate_installation: Callable[[dict | None], object] | None = None) -> int:
    """Hold output lifetime through native exit for an installer-qualified policy.

    Binary hash membership is not capability or consumer-lifetime qualification.
    Those remain prerequisites supplied by the installed policy loader.
    """
    context = resolve_context(policy, arguments, cwd=cwd, env=env)
    command = [str(policy.toolchains.launcher), *context.invocation.arguments]
    child_env = context.env
    if context.quality_tool is not None:
        command, child_env = context.quality_tool.execution(context.invocation, child_env)
    if context.workspace is None:
        if validate_installation is not None:
            validate_installation(None)
        context.revalidate(policy)
        result = subprocess.run(command, cwd=cwd, env=child_env, check=False)
        return 128 - result.returncode if result.returncode < 0 else result.returncode
    workspace = context.workspace
    identity = workspace_identity(workspace, policy.volume_uuid)
    store = TargetStore(policy.mount, policy.container_uuid, identity)
    check_compatibility_target(workspace, store.target)
    if prepare is not None:
        try:
            prepare(context)
        except BlockingIOError as exc:
            raise BoundaryError("workspace-busy") from exc

    def before_start():
        if validate_installation is not None:
            validate_installation(identity)
        context.revalidate(policy)
        check_compatibility_target(workspace, store.target)
        with store._open():
            pass

    with WorkspaceState(policy.state_root, identity) as state:
        try:
            return run_task(state, store, command, cwd=cwd, env=child_env,
                            before_start=before_start, exclusive=context.invocation.mode == "exclusive")
        except BlockingIOError as exc:
            raise BoundaryError("workspace-busy") from exc
