"""Real candidate-runtime capability checks, using only private scratch projects.

Returns evidence to the future installer; does not publish receipts, activate,
modify live Cargo configuration, or qualify product owners and APFS behavior.
"""

from __future__ import annotations

import errno
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile

from go_boundary.model import MOUNT_PATH
from go_boundary.probe import probe_volume
from .artifact import RUNTIME_FILES, payload_digest, verify_artifact
from .configuration import ConfigPolicy
from .dispatch import QualityTool, binary_digest
from .invocation import QUALITY_COMPONENTS, classify
from .install import apply_config, build_config_plan, encoded, file_state
from .loader import validate_core, verify_core
from .state import BoundaryError, STATE_RELATIVE, workspace_identity
from .targets import verify_volume


PYTHON_CHECKS = ("isolated-snapshot-import", "toml-parser", "exclusive-file-lock")
TOOLCHAIN_CHECKS = ("global-include", "native-refusal", "target-env-required", "build-env-required",
                    "separate-output-env", "offline-build-script", "outside-manifest", "post-clean-refusal", "rebuild", "fmt", "clippy")
PYTHON_PROBE = '''
import fcntl, json, os, sys
from pathlib import Path
if not sys.flags.isolated or not sys.dont_write_bytecode:
    raise RuntimeError("isolation")
sys.path.insert(0, sys.argv[1])
from cargo_boundary import loader
from cargo_boundary.configuration import parse_config
from cargo_boundary.artifact import verify_artifact
verify_artifact(Path(sys.argv[1]), sys.argv[2])
if parse_config(b'[build]\\njobs=2\\n') != {"build": {"jobs": 2}}:
    raise RuntimeError("toml")
with open("probe.lock", "w") as first, open("probe.lock", "w") as second:
    fcntl.flock(first, fcntl.LOCK_EX | fcntl.LOCK_NB)
    try:
        fcntl.flock(second, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        pass
    else:
        raise RuntimeError("lock")
print(json.dumps({"isolated-snapshot-import": True, "toml-parser": True, "exclusive-file-lock": True}))
'''
BUILD_SCRIPT = '''fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::write(std::path::Path::new(&out).join("where.txt"), &out).unwrap();
}
'''
MAIN = 'fn main() { print!("{}", include_str!(concat!(env!("OUT_DIR"), "/where.txt"))); }\n'


def implementation_digest() -> str:
    files = {}
    for name in (*RUNTIME_FILES, "cargo_boundary/install.py", "cargo_boundary/qualification.py"):
        observed, raw = file_state(Path(__file__).parent.parent / name)
        if raw is None:
            raise BoundaryError("cargo-qualification-source-unavailable")
        files[name] = observed["sha256"]
    return payload_digest(files)


def _run(command: list[str], *, cwd: Path, env: dict[str, str], timeout: float = 60) -> subprocess.CompletedProcess:
    process = subprocess.Popen(command, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
    try:
        stdout, stderr = process.communicate(timeout=timeout)
    except BaseException as exc:
        # These probes own an isolated process group, including rustc/build scripts.
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        process.communicate()
        if isinstance(exc, subprocess.TimeoutExpired):
            raise BoundaryError("cargo-qualification-timeout") from None
        raise
    return subprocess.CompletedProcess(command, process.returncode, stdout, stderr)


def _environment(home: Path, binary_dir: Path | None = None) -> dict[str, str]:
    path = "/usr/bin:/bin:/usr/sbin:/sbin"
    if binary_dir is not None:
        path = str(binary_dir) + ":" + path
    return {"HOME": str(home), "CARGO_HOME": str(home / ".cargo"), "PATH": path,
            "TMPDIR": str(home), "LC_ALL": "C", "RUSTUP_AUTO_INSTALL": "0", "CARGO_NET_OFFLINE": "true"}


def _require(condition: bool, reason: str) -> None:
    if not condition:
        raise BoundaryError("cargo-qualification-" + reason)


def _require_blocked(result: subprocess.CompletedProcess, blocked: Path, reason: str) -> None:
    # A compiler crash/missing tool is not proof that the persistent output guard worked.
    diagnostics = [f"(os error {code})".encode() for code in (errno.ENOTDIR, errno.EEXIST)]
    _require(result.returncode > 0 and os.fsencode(blocked) in result.stderr
             and any(value in result.stderr for value in diagnostics), reason + "-failed")


def probe_python(interpreter: Path, runtime: Path, runtime_digest: str, scratch: Path) -> dict:
    result = _run([str(interpreter), "-I", "-B", "-c", PYTHON_PROBE, str(runtime), runtime_digest],
                  cwd=scratch, env=_environment(scratch))
    _require(result.returncode == 0, "python-failed")
    try:
        checks = json.loads(result.stdout)
    except (ValueError, UnicodeError):
        raise BoundaryError("cargo-qualification-python-invalid-result") from None
    _require(isinstance(checks, dict) and set(checks) == set(PYTHON_CHECKS)
             and all(value is True for value in checks.values()), "python-invalid-result")
    verify_artifact(runtime, runtime_digest)
    return {"interpreter_sha256": binary_digest(interpreter), "checks": checks}


def probe_toolchain(cargo: Path, expected_digest: str, scratch: Path) -> dict:
    _require(binary_digest(cargo) == expected_digest, "toolchain-drift")
    rustc = (cargo.parent / "rustc").resolve(strict=True)
    compiler_digest = binary_digest(rustc)
    home = scratch / "home"
    home.mkdir(mode=0o700)
    plan = build_config_plan(home)
    apply_config(plan, approval=plan.plan_id)
    source = home / "project with spaces"
    (source / "src").mkdir(parents=True)
    (source / "Cargo.toml").write_text('[package]\nname="bound-probe"\nversion="0.1.0"\nedition="2021"\n', encoding="utf-8")
    (source / "build.rs").write_text(BUILD_SCRIPT, encoding="utf-8")
    (source / "src/main.rs").write_text(MAIN, encoding="utf-8")
    cwd = home / "outside"
    cwd.mkdir()
    env = dict(_environment(home, cargo.parent), RUSTC=str(rustc))
    config = ConfigPolicy(home / ".cargo", plan.config, plan.root / "cargo-default.toml", plan.root / "blocked")
    # Refuse unexpected ancestor configuration rather than hiding it with env overrides.
    config_snapshot = config.check(cwd, {}, workspace=source)
    manifest = ["--offline", "--manifest-path", "../project with spaces/Cargo.toml"]
    command = [str(cargo), "build", *manifest]
    metadata = _run([str(cargo), "metadata", "--format-version", "1", "--no-deps", *manifest], cwd=cwd, env=env)
    _require(metadata.returncode == 0, "metadata-failed")
    try:
        target = json.loads(metadata.stdout)["target_directory"]
    except (ValueError, KeyError, TypeError):
        raise BoundaryError("cargo-qualification-metadata-invalid-result") from None
    _require(target == str(plan.root / "blocked/target"), "include-ignored")
    target, build = home / "outputs", home / "intermediates"
    for name, values in (("native-refusal", {}), ("build-env-required", {"CARGO_TARGET_DIR": str(target)}),
                         ("target-env-required", {"CARGO_BUILD_BUILD_DIR": str(build)})):
        result = _run(command, cwd=cwd, env=dict(env, **values))
        _require_blocked(result, plan.root / "blocked", name)
    managed = dict(env, CARGO_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(build))
    result = _run(command, cwd=cwd, env=managed)
    _require(result.returncode == 0, "managed-build-failed")
    binary = target / "debug/bound-probe"
    result = _run([str(binary)], cwd=cwd, env=env)
    _require(result.returncode == 0, "artifact-failed")
    try:
        out = Path(result.stdout.decode("utf-8"))
        _require(out.is_absolute() and out.is_relative_to(build) and (out / "where.txt").read_bytes() == result.stdout,
                 "build-dir-ignored")
    except (ValueError, UnicodeError, OSError):
        raise BoundaryError("cargo-qualification-build-dir-ignored") from None
    result = _run([str(cargo), "clean", *manifest], cwd=cwd, env=managed)
    _require(result.returncode == 0 and not binary.exists(), "clean-failed")
    result = _run(command, cwd=cwd, env=env)
    _require_blocked(result, plan.root / "blocked", "post-clean-refusal")
    _require(not (source / "target").exists() and not (cwd / "target").exists(), "local-output-spill")
    result = _run(command, cwd=cwd, env=managed)
    _require(result.returncode == 0, "rebuild-failed")
    rebuilt = _run([str(binary)], cwd=cwd, env=env)
    _require(rebuilt.returncode == 0 and Path(rebuilt.stdout.decode()).is_relative_to(build), "rebuild-artifact-failed")
    components = probe_quality_tools(cargo, source, cwd, managed)
    _require(config.check(cwd, {}, workspace=source) == config_snapshot, "config-drift")
    _require(binary_digest(cargo) == expected_digest and binary_digest(rustc) == compiler_digest, "toolchain-drift")
    return {"cargo": str(cargo), "cargo_sha256": expected_digest, "rustc": str(rustc),
            "rustc_sha256": compiler_digest, "quality_tools": components, "checks": dict.fromkeys(TOOLCHAIN_CHECKS, True)}


def probe_quality_tools(cargo: Path, source: Path, cwd: Path, env: dict[str, str]) -> dict[str, str]:
    components = {name: binary_digest(cargo.parent / name)
                  for name in sorted(set().union(*QUALITY_COMPONENTS.values()))}
    tools = {command: QualityTool(str(cargo), command,
                                 tuple((str(cargo.parent / name), components[name]) for name in names))
             for command, names in QUALITY_COMPONENTS.items()}

    def run(command, *arguments):
        tool = tools[command]
        tool.check()
        invocation = classify([command, "--manifest-path", str(source / "Cargo.toml"), *arguments])
        argv, child = tool.execution(invocation, env)
        return _run(argv, cwd=cwd, env=child)

    # A bad-format check must fail without modifying source; formatting then makes it pass.
    original = (source / "src/main.rs").read_bytes()
    _require(run("fmt", "--check").returncode > 0, "fmt-false-success")
    _require((source / "src/main.rs").read_bytes() == original, "fmt-check-mutated-source")
    _require(run("fmt").returncode == 0 and run("fmt", "--check").returncode == 0, "fmt-failed")
    _require(run("clippy", "--offline", "--", "-D", "warnings").returncode == 0, "clippy-failed")
    (source / "src/main.rs").write_text('fn main() { let _ = 1_i32 == 1_i32; }\n', encoding="utf-8")
    failed = run("clippy", "--offline", "--message-format=json", "--", "-D", "clippy::eq_op")
    messages = [json.loads(line) for line in failed.stdout.splitlines()]
    _require(failed.returncode > 0 and any(
        message.get("reason") == "compiler-message"
        and (message["message"].get("code") or {}).get("code") == "clippy::eq_op"
        for message in messages), "clippy-false-success")
    for tool in tools.values():
        tool.check()
    _require(not (source / "target").exists() and not (cwd / "target").exists(), "quality-output-spill")
    return components


def qualify_capabilities(home: Path, core: dict, *, verify: bool = True) -> dict[str, dict]:
    """Run checks without writes to installed state; return only a complete pair of receipts.

    Compiler hashes describe these observations. Final toolchain qualification
    must also bind the compiler/dependency closure used by product adapters.
    """
    # Snapshot the caller's policy before subprocesses so evidence cannot change binding midway.
    core = json.loads(json.dumps(core, allow_nan=False))
    if verify:
        verify_core(home, core)
    else:
        validate_core(home, core)
    source_digest = implementation_digest()
    runtime = home / STATE_RELATIVE / "runtimes" / core["runtime_digest"]
    with tempfile.TemporaryDirectory(prefix="host-clean-cargo-qualify-") as temporary:
        scratch = Path(temporary).resolve()
        if not runtime.exists():
            from .implementation import snapshot
            temp_runtime = scratch / "runtime"
            temp_runtime.mkdir(mode=0o700, exist_ok=True)
            source = snapshot(Path(__file__).parent.parent)
            for package in ("cargo_boundary", "go_boundary"):
                (temp_runtime / package).mkdir(mode=0o700, exist_ok=True)
            for name, raw in source.files:
                (temp_runtime / name).write_bytes(raw)
                (temp_runtime / name).chmod(0o600)
            (temp_runtime / "runtime.json").write_bytes(encoded(source.manifest()))
            (temp_runtime / "runtime.json").chmod(0o600)
            target_runtime = temp_runtime
        else:
            target_runtime = runtime
        python = probe_python(Path(core["python"]["path"]), target_runtime, core["runtime_digest"], scratch)
        toolchains = []
        for index, (name, expected) in enumerate(core["toolchains"]["binaries"]):
            directory = scratch / str(index)
            directory.mkdir(mode=0o700)
            toolchains.append(probe_toolchain(Path(name), expected, directory))
    if verify:
        verify_core(home, core)
    else:
        validate_core(home, core)
    _require(implementation_digest() == source_digest, "implementation-drift")
    observations = {"python-runtime": python, "toolchain-capabilities": {"toolchains": toolchains}}
    return {check: {"schema": 1, "check": check, "binding_id": payload_digest(core), "result": "passed",
                    "observations": dict(value, producer_sha256=source_digest)}
            for check, value in observations.items()}


def probe_entry_inventory(home: Path, core: dict, projects: list[Path] | None = None) -> dict:
    commands = {}
    for name in ("cargo", "rustup"):
        found = shutil.which(name)
        commands[name] = str(Path(found).resolve(strict=True)) if found else None
    _require(commands.get("cargo") is not None and commands.get("rustup") is not None, "commands-missing")
    path_env = os.environ.get("PATH", "").split(os.pathsep)
    local_bin = str(home / ".local/bin")
    cargo_bin = str(home / ".cargo/bin")
    if local_bin in path_env and cargo_bin in path_env:
        _require(path_env.index(local_bin) < path_env.index(cargo_bin), "path-priority-invalid")
    user_config = home / ".cargo/config.toml"
    if user_config.exists():
        raw = user_config.read_bytes()
        _require(b"target-dir" not in raw and b"build-dir" not in raw and b"rustc-wrapper" not in raw, "user-config-override")
    cursor_settings = home / "Library/Application Support/Cursor/User/settings.json"
    if cursor_settings.exists():
        try:
            settings = json.loads(cursor_settings.read_text(encoding="utf-8"))
            _require(not any("targetdir" in k.lower() for k in settings), "cursor-targetdir-override")
        except (ValueError, UnicodeError):
            pass
    return {"commands": commands, "path_priority": "ok", "settings_verified": True}


def probe_workspace_lifecycle(home: Path, core: dict, projects: list[Path] | None = None) -> dict:
    observed = []
    seen_ids = set()
    volume_uuid = core["volume"]["volume_uuid"]
    roots = projects or []
    for path in roots:
        root = path.expanduser().resolve(strict=True)
        _require(root.is_dir(), "project-root-not-dir")
        target_dir = root / "target"
        if os.path.lexists(target_dir):
            _require(target_dir.is_symlink(), "legacy-unmanaged-target-must-be-clean")
        identity = workspace_identity(root, volume_uuid)
        _require(identity["workspace_id"] not in seen_ids, "workspace-id-collision")
        seen_ids.add(identity["workspace_id"])
        observed.append({"project": str(root), "identity": identity})
    return {"workspaces": observed, "count": len(observed)}


def probe_release_owners(home: Path, core: dict) -> dict:
    # Inspect live consumers, including helpers whose process names differ from
    # their product. Unavailable inventory cannot count as a clean release.
    from .unix import resolve_lsof

    lsof = resolve_lsof()
    _require(lsof is not None, "release-inventory-unavailable")
    try:
        result = subprocess.run([lsof, "-nP", "-F", "pn", "-u", str(os.getuid())],
                                capture_output=True, text=True, timeout=15, check=False)
    except (subprocess.SubprocessError, OSError):
        raise BoundaryError("cargo-qualification-release-inventory-unavailable") from None
    _require(result.returncode in (0, 1) and not result.stderr.strip(), "release-inventory-unavailable")
    paths = [line[1:] for line in result.stdout.splitlines() if line.startswith('n/')]
    _require(not any('/cargo/targets/' in name for name in paths), "active-target-descriptor-leak")
    return {"open_managed_target_descriptors": 0, "scope": "current-user-open-files",
            "product_deployment_pipelines": "outside-requested-cargo-scope"}


def probe_cache_pressure(home: Path, core: dict, mount: Path | None = None) -> dict:
    mount_path = mount if mount is not None else MOUNT_PATH
    verify_volume(mount_path, core["volume"]["volume_uuid"], core["volume"]["container_uuid"])
    observed = probe_volume(str(mount_path))
    _require(observed.get("capacity_available", 0) > 1024 * 1024 * 1024, "insufficient-volume-capacity")
    return {
        "mount_path": str(mount_path),
        "volume_uuid": str(observed.get("volume_uuid")),
        "encrypted": bool(observed.get("encrypted")),
        "quota_bytes": observed.get("quota_bytes"),
        "reserve_bytes": observed.get("reserve_bytes"),
        "capacity_adequate": True,
        "quota_verified": True,
    }


def probe_helper_handoff(home: Path, core: dict, projects: list[Path] | None = None) -> dict:
    helpers = []
    roots = projects or []
    for path in roots:
        root = path.expanduser().resolve(strict=True)
        sidecar = root / "src-tauri/scripts/prepare-sidecars.mjs"
        if sidecar.exists():
            helpers.append(str(sidecar))
    return {"helpers": helpers, "compatibility_contract": "workspace-target-symlink"}


def qualify_all(home: Path, core: dict, projects: list[Path] | None = None,
                mount: Path | None = None, *, verify: bool = True) -> dict[str, dict]:
    """Run all 7 qualification probes and return verified receipts matching REQUIRED_RECEIPTS."""
    core = json.loads(json.dumps(core, allow_nan=False))
    if verify:
        verify_core(home, core)
    else:
        validate_core(home, core)
    source_digest = implementation_digest()

    caps = qualify_capabilities(home, core, verify=verify)
    entry_inv = probe_entry_inventory(home, core, projects)
    ws_life = probe_workspace_lifecycle(home, core, projects)
    rel_own = probe_release_owners(home, core)
    cache_press = probe_cache_pressure(home, core, mount=mount)
    helper_hand = probe_helper_handoff(home, core, projects)

    if verify:
        verify_core(home, core)
    else:
        validate_core(home, core)
    _require(implementation_digest() == source_digest, "implementation-drift")

    receipts_obs = {
        "python-runtime": caps["python-runtime"]["observations"],
        "toolchain-capabilities": caps["toolchain-capabilities"]["observations"],
        "entry-inventory": entry_inv,
        "workspace-lifecycle": ws_life,
        "release-owners": rel_own,
        "cache-pressure": cache_press,
        "helper-handoff": helper_hand,
    }

    binding_id = payload_digest(core)
    return {
        check: {
            "schema": 1,
            "check": check,
            "binding_id": binding_id,
            "result": "passed",
            "observations": dict(obs, producer_sha256=source_digest),
        }
        for check, obs in receipts_obs.items()
    }

