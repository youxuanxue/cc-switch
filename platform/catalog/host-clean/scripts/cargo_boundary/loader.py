"""Installed policy loading and entry orchestration from the immutable runtime."""

from __future__ import annotations

from dataclasses import replace
import os
from pathlib import Path
import subprocess
import sys

from go_boundary.model import MOUNT_PATH
from .admission import prepare_workspace, validate_ledger, validate_ready_entry, verify_workspace_layout
from .artifact import payload_digest, private_digest, valid_digest, verify_artifact
from .configuration import ConfigPolicy, read_config
from .dispatch import DispatchPolicy, QualityTool, Toolchains, binary_digest, dispatch
from .invocation import QUALITY_COMPONENTS
from .entry import verify_launcher
from .state import BoundaryError, STATE_RELATIVE, canonical_uuid, open_directory, private_directory, read_json


REQUIRED_RECEIPTS = frozenset({
    "toolchain-capabilities", "entry-inventory", "workspace-lifecycle", "release-owners",
    "cache-pressure", "helper-handoff", "python-runtime",
})
CORE_KEYS = {"schema", "home", "runtime_digest", "config_plan_id", "volume", "toolchains", "python"}


def read_state(path: Path) -> dict:
    directory = open_directory(path.parent)
    try:
        private_directory(directory)
        return read_json(directory, path.name)
    finally:
        os.close(directory)


def validate_core(home: Path, core: dict) -> None:
    if (not isinstance(core, dict) or set(core) != CORE_KEYS or type(core["schema"]) is not int or core["schema"] != 1
            or core["home"] != str(home) or not home.is_absolute() or home.resolve(strict=True) != home
            or not valid_digest(core["runtime_digest"]) or not valid_digest(core["config_plan_id"])):
        raise BoundaryError("cargo-policy-invalid")
    volume, toolchains, python = core["volume"], core["toolchains"], core["python"]
    if (not isinstance(volume, dict) or set(volume) != {"volume_uuid", "container_uuid"}
            or any(canonical_uuid(value) != value for value in volume.values())
            or not isinstance(toolchains, dict) or set(toolchains) != {"launcher_sha256", "binaries"}
            or not valid_digest(toolchains["launcher_sha256"])
            or not isinstance(toolchains["binaries"], list) or not toolchains["binaries"]
            or not isinstance(python, dict) or set(python) != {"path", "sha256"}
            or not valid_digest(python["sha256"])):
        raise BoundaryError("cargo-policy-invalid")
    seen = set()
    for binding in toolchains["binaries"]:
        if (not isinstance(binding, list) or len(binding) != 2 or not isinstance(binding[0], str)
                or not valid_digest(binding[1]) or binding[0] in seen):
            raise BoundaryError("cargo-policy-invalid")
        binary = Path(binding[0])
        if not binary.is_absolute() or binary.name != "cargo" or binary.resolve(strict=True) != binary:
            raise BoundaryError("cargo-policy-invalid")
        seen.add(binding[0])
    if not isinstance(python["path"], str):
        raise BoundaryError("cargo-policy-invalid")
    interpreter = Path(python["path"])
    if not interpreter.is_absolute() or interpreter.resolve(strict=True) != interpreter:
        raise BoundaryError("cargo-policy-invalid")


def verify_receipts(root: Path, policy: dict) -> dict:
    if not isinstance(policy, dict) or set(policy) != {"core", "receipts"}:
        raise BoundaryError("cargo-policy-invalid")
    receipts = policy["receipts"]
    if not isinstance(receipts, dict) or set(receipts) != REQUIRED_RECEIPTS:
        raise BoundaryError("cargo-qualification-incomplete")
    binding = payload_digest(policy["core"])
    observations = {}
    for check, expected in receipts.items():
        if not valid_digest(expected):
            raise BoundaryError("cargo-qualification-invalid")
        receipt = read_state(root / "qualification" / (expected + ".json"))
        if (payload_digest(receipt) != expected
                or set(receipt) != {"schema", "check", "binding_id", "result", "observations"}
                or type(receipt["schema"]) is not int or receipt["schema"] != 1
                or receipt["check"] != check or receipt["binding_id"] != binding
                or receipt["result"] != "passed" or not isinstance(receipt["observations"], dict)
                or not receipt["observations"]):
            raise BoundaryError("cargo-qualification-mismatch")
        observations[check] = receipt["observations"]
    return observations


def verify_configuration(home: Path, core: dict) -> ConfigPolicy:
    root = home / STATE_RELATIVE
    journal = read_state(root / "config-install/journal.json")
    saved = journal.get("plan")
    if (journal.get("stage") != "configured" or journal.get("schema") != 1
            or journal.get("plan_id") != core["config_plan_id"] or not isinstance(saved, dict)
            or payload_digest(saved) != core["config_plan_id"] or saved.get("home") != str(home)
            or saved.get("state_root") != str(root)):
        raise BoundaryError("cargo-config-stage-not-qualified")
    name = saved.get("config")
    if name not in {str(home / ".cargo/config"), str(home / ".cargo/config.toml")}:
        raise BoundaryError("cargo-config-stage-not-qualified")
    configs = ConfigPolicy(home / ".cargo", Path(name), root / "cargo-default.toml", root / "blocked")
    observed, _ = read_config(configs.global_config)
    desired = saved.get("desired")
    if (not isinstance(desired, dict) or observed.get("sha256") != desired.get("sha256")
            or private_digest(configs.managed_include) != saved.get("defaults_sha256")
            or private_digest(configs.blocked) != saved.get("sentinel_sha256")):
        raise BoundaryError("cargo-installed-config-drift")
    configs.check(home, {})
    return configs


def verify_policy(home: Path, policy: dict) -> DispatchPolicy:
    if not isinstance(policy, dict) or set(policy) != {"core", "receipts"}:
        raise BoundaryError("cargo-policy-invalid")
    result = verify_core(home, policy["core"])
    observations = verify_receipts(home / STATE_RELATIVE, policy)
    result = replace(result, quality_tools=qualified_quality_tools(policy["core"], observations["toolchain-capabilities"]))
    verify_launcher(home, policy["core"])
    return result


def qualified_quality_tools(core: dict, observations: dict) -> tuple[QualityTool, ...]:
    tools = []
    items = observations.get("toolchains", [])
    if not isinstance(items, list) or any(not isinstance(item, dict) for item in items):
        raise BoundaryError("cargo-quality-receipt-invalid")
    for item in items:
        components = item.get("quality_tools")
        if components is None:
            continue  # Historical receipts do not authorize new commands.
        if ([item.get("cargo"), item.get("cargo_sha256")] not in core["toolchains"]["binaries"]
                or not isinstance(components, dict) or not isinstance(item.get("checks"), dict)
                or set(components) != set().union(*QUALITY_COMPONENTS.values())):
            raise BoundaryError("cargo-quality-receipt-invalid")
        for command, names in QUALITY_COMPONENTS.items():
            if item.get("checks", {}).get(command) is not True or any(not valid_digest(components[name]) for name in names):
                raise BoundaryError("cargo-quality-receipt-invalid")
            tool = QualityTool(item["cargo"], command,
                               tuple((str(Path(item["cargo"]).parent / name), components[name]) for name in names))
            tool.check()
            tools.append(tool)
    return tuple(tools)


def verify_core(home: Path, core: dict) -> DispatchPolicy:
    """Verify bound inputs independently of not-yet-produced qualification receipts."""
    validate_core(home, core)
    root = home / STATE_RELATIVE
    verify_artifact(root / "runtimes" / core["runtime_digest"], core["runtime_digest"])
    configs = verify_configuration(home, core)
    python = core["python"]
    if (str(Path(sys.executable).resolve()) != python["path"]
            or binary_digest(Path(python["path"])) != python["sha256"]):
        raise BoundaryError("cargo-interpreter-changed")
    toolchains = core["toolchains"]
    for name, expected in toolchains["binaries"]:
        if binary_digest(Path(name)) != expected:
            raise BoundaryError("native-toolchain-changed")
    launcher, rustup = home / ".cargo/bin/cargo", home / ".cargo/bin/rustup"
    if launcher.resolve(strict=True) != rustup.resolve(strict=True) or binary_digest(rustup) != toolchains["launcher_sha256"]:
        raise BoundaryError("native-launcher-changed")
    return DispatchPolicy(configs, Toolchains(launcher, rustup, toolchains["launcher_sha256"],
                                             tuple(tuple(item) for item in toolchains["binaries"])),
                          root, MOUNT_PATH, core["volume"]["volume_uuid"], core["volume"]["container_uuid"])


def load_installation(home: Path, *, runtime_root: Path | None = None) -> tuple[DispatchPolicy, dict]:
    root = home / STATE_RELATIVE
    installed = read_state(root / "installation.json")
    if (set(installed) != {"schema", "status", "generation", "plan_id", "activation_digest", "policy", "workspaces"}
            or type(installed["schema"]) is not int or installed["schema"] != 1
            or installed["status"] != "active"):
        raise BoundaryError("cargo-installation-not-active")
    canonical_uuid(installed["generation"])
    policy = installed["policy"]
    if (not isinstance(policy, dict) or not valid_digest(installed["activation_digest"])
            or activation_id(policy, installed["activation_digest"]) != installed["plan_id"]):
        raise BoundaryError("cargo-installation-plan-mismatch")
    result = verify_policy(home, policy)
    expected_runtime = root / "runtimes" / policy["core"]["runtime_digest"]
    if runtime_root is not None and runtime_root != expected_runtime:
        raise BoundaryError("cargo-entry-runtime-not-current")
    validate_ledger(result, installed["workspaces"], allow_stale_volume=True)
    if read_state(root / "installation.json") != installed:
        raise BoundaryError("cargo-installation-changed-during-load")
    return result, installed


def load_installed(home: Path, *, runtime_root: Path | None = None) -> DispatchPolicy:
    return load_installation(home, runtime_root=runtime_root)[0]


def run_installed(home: Path, arguments: list[str], *, runtime_root: Path, cwd: Path,
                  env: dict[str, str]) -> int:
    policy, installed = load_installation(home, runtime_root=runtime_root)
    binding = {key: value for key, value in installed.items() if key != "workspaces"}

    def current_installation(identity=None):
        current_policy, current = load_installation(home, runtime_root=runtime_root)
        if current_policy != policy or {key: value for key, value in current.items() if key != "workspaces"} != binding:
            raise BoundaryError("cargo-installation-generation-changed")
        if identity is not None:
            validate_ready_entry(policy, current["workspaces"].get(identity["workspace_id"]), identity)
            verify_workspace_layout(policy, identity)
        return current

    return dispatch(policy, arguments, cwd=cwd, env=env,
                    prepare=lambda context: prepare_workspace(policy, context, current_installation),
                    validate_installation=current_installation)


def activation_id(policy: dict, implementation_digest: str) -> str:
    return payload_digest({"policy": policy, "activation_digest": implementation_digest})


def main(runtime_root: Path, arguments: list[str]) -> int:
    try:
        if len(runtime_root.parents) < 6:
            raise BoundaryError("cargo-entry-location-invalid")
        home = runtime_root.parents[5]
        if runtime_root != home / STATE_RELATIVE / "runtimes" / runtime_root.name:
            raise BoundaryError("cargo-entry-location-invalid")
        return run_installed(home, arguments, runtime_root=runtime_root, cwd=Path.cwd(), env=dict(os.environ))
    except (BoundaryError, OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        # Native/config errors can carry secrets; only owner-defined codes are printed.
        reason = str(exc) if isinstance(exc, BoundaryError) else "cargo-installation-unavailable"
        print(f"host-clean cargo: {reason}", file=sys.stderr)
        return 1
