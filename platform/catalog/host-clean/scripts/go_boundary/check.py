"""Strict verification of an installed Go cache boundary."""

from __future__ import annotations

import os
from pathlib import Path
from typing import Callable

from .implementation import implementation_digest
from .launchagent import render_mount_plist
from .manifest import ManifestError, load_manifest
from .model import (
    KEYCHAIN_SERVICE,
    LAUNCH_AGENT_LABEL,
    MOUNT_PATH,
    QUOTA_BYTES,
    VOLUME_NAME,
    CheckResult,
    guard_paths,
    lint_guard_path,
    lint_target_path,
    manifest_path,
    runtime_path,
)
from .probe import probe_apfs, probe_time_machine_excluded, probe_volume, volume_container


GoEnv = Callable[[str, str], str]
VolumeProbe = Callable[[str], dict[str, object]]
ApfsProbe = Callable[[], dict[str, object]]
ExclusionProbe = Callable[[str], bool]


def _target(path: Path) -> Path:
    return Path(os.path.realpath(path))


def check_boundary(
    *,
    home: Path,
    volume_probe: VolumeProbe = probe_volume,
    go_env: GoEnv | None = None,
    expected_mount_path: Path | None = None,
    apfs_probe: ApfsProbe = probe_apfs,
    time_machine_excluded: ExclusionProbe = probe_time_machine_excluded,
) -> CheckResult:
    expected_mount_path = MOUNT_PATH if expected_mount_path is None else expected_mount_path
    path = manifest_path(home)
    if not path.is_file():
        return CheckResult(installed=False, ok=True, problems=())
    try:
        manifest = load_manifest(home)
    except ManifestError as exc:
        return CheckResult(installed=True, ok=False, problems=(str(exc),))

    problems: list[str] = []
    observed = volume_probe(str(manifest["volume_uuid"]))
    container = volume_container(apfs_probe(), str(manifest["volume_uuid"]))
    if container.get("container_uuid") != manifest["container_uuid"]:
        problems.append("container_uuid drift")
    expected_scalar = {
        "volume_uuid": str(manifest["volume_uuid"]),
        "volume_name": VOLUME_NAME,
        "quota_bytes": QUOTA_BYTES,
        "reserve_bytes": 0,
        "mount_path": str(expected_mount_path),
    }
    for name, expected in expected_scalar.items():
        if observed.get(name) != expected:
            problems.append(f"{name} drift")
    if observed.get("locked"):
        problems.append("volume locked")
    if not observed.get("mounted"):
        problems.append("volume not mounted")
    if manifest.get("mount_path") != str(expected_mount_path):
        problems.append("manifest mount_path drift")
    if manifest.get("volume_name") != VOLUME_NAME:
        problems.append("manifest volume_name drift")
    if manifest.get("quota_bytes") != QUOTA_BYTES or manifest.get("reserve_bytes") != 0:
        problems.append("manifest quota drift")
    if manifest.get("keychain_service") != KEYCHAIN_SERVICE:
        problems.append("manifest Keychain service drift")
    allowed_accounts = {
        str(manifest.get("container_uuid") or ""),
        str(manifest.get("volume_uuid") or ""),
    }
    if manifest.get("keychain_account") not in allowed_accounts:
        problems.append("manifest Keychain account drift")

    identity = expected_mount_path / f".host-clean-go-{manifest['volume_uuid']}"
    identity_valid = not identity.is_symlink() and identity.is_dir()
    if not identity_valid:
        problems.append("cache identity root missing or unsafe")
    expected_guards = guard_paths(home)
    manifest_guards = manifest["guard_paths"]
    for name in ("build", "mod", "tmp"):
        expected_guard = Path(expected_guards[name])
        expected_target = identity / name
        if manifest_guards.get(name) != str(expected_guard):
            problems.append(f"guard {name} path drift")
            continue
        if not expected_guard.is_symlink():
            problems.append(f"guard {name} missing")
            continue
        if expected_target.is_symlink() or not expected_target.is_dir():
            problems.append(f"guard {name} target missing or unsafe")
            continue
        if _target(expected_guard) != expected_target.resolve():
            problems.append(f"guard {name} target drift")

    # The golangci-lint guard is verified like the dev-go guards, so a bare
    # hand-made symlink cannot pass as a managed binding. Its target sits at the
    # mount root, where recover_build_cache clears it under quota pressure.
    #
    # Verified only once a manifest declares the guard. An installation written
    # before the guard existed is not drifted, and treating it as such would
    # make the shim refuse every Go command (runtime._prepared raises on any
    # problem) until the owner re-applies. A fresh apply writes both keys, so
    # the binding becomes verified exactly when it becomes real.
    expected_lint_guard = lint_guard_path(home)
    expected_lint_target = lint_target_path(expected_mount_path)
    declares_lint_guard = {"lint_guard_path", "lint_target_path"} & set(manifest)
    if not declares_lint_guard:
        pass
    elif manifest.get("lint_guard_path") != str(expected_lint_guard):
        problems.append("lint guard path drift")
    elif manifest.get("lint_target_path") != str(expected_lint_target):
        problems.append("lint guard target path drift")
    elif not expected_lint_guard.is_symlink():
        problems.append("lint guard missing")
    elif expected_lint_target.is_symlink() or not expected_lint_target.is_dir():
        problems.append("lint guard target missing or unsafe")
    elif _target(expected_lint_guard) != expected_lint_target.resolve():
        problems.append("lint guard target drift")

    real_go = str(manifest["real_go_binary"])
    real_path = Path(real_go)
    expected_runtime = runtime_path(home, str(manifest["implementation_digest"]))
    expected_shim_target = expected_runtime / "go-shim"
    if (
        manifest.get("runtime_path") != str(expected_runtime)
        or expected_runtime.is_symlink()
        or not expected_runtime.is_dir()
    ):
        problems.append("runtime ownership drift")
    try:
        current_digest = implementation_digest(expected_runtime / "host_clean.py")
    except (OSError, ValueError):
        problems.append("installed runtime unavailable")
    else:
        if manifest["implementation_digest"] != current_digest:
            problems.append("installed runtime drift")
    if (
        not real_path.is_absolute()
        or not real_path.is_file()
        or not os.access(real_path, os.X_OK)
        or _target(real_path) == _target(expected_shim_target)
    ):
        problems.append("real Go binary unavailable")
    python_binary = Path(str(manifest["python_binary"]))
    if (
        not python_binary.is_absolute()
        or not python_binary.is_file()
        or not os.access(python_binary, os.X_OK)
    ):
        problems.append("LaunchAgent Python unavailable")
    if go_env is not None and "real Go binary unavailable" not in problems:
        for name, expected in {
            "GOCACHE": expected_guards["build"],
            "GOMODCACHE": expected_guards["mod"],
            "GOTMPDIR": expected_guards["tmp"],
        }.items():
            if go_env(real_go, name) != expected:
                problems.append(f"{name} drift")
        if go_env(real_go, "GOFLAGS").split().count("-trimpath") != 1:
            problems.append("GOFLAGS must contain exactly one -trimpath")

    shim = Path(str(manifest["shim_path"]))
    shim_target = Path(str(manifest["shim_target"]))
    if shim != home / ".local/bin/go" or shim_target != expected_shim_target:
        problems.append("go shim ownership drift")
    if not shim.is_symlink() or _target(shim) != _target(expected_shim_target):
        problems.append("go shim drift")
    agent = Path(str(manifest["launch_agent_path"]))
    expected_agent = home / "Library/LaunchAgents" / f"{LAUNCH_AGENT_LABEL}.plist"
    if agent != expected_agent:
        problems.append("mount LaunchAgent path drift")
    if agent.is_symlink():
        problems.append("mount LaunchAgent drift")
    elif not agent.is_file():
        problems.append("mount LaunchAgent missing")
    else:
        try:
            agent_text = agent.read_text(encoding="utf-8")
        except OSError:
            agent_text = ""
        expected_agent_text = render_mount_plist(
            python=str(python_binary),
            host_clean=str(expected_runtime / "host_clean.py"),
            home=str(home),
        )
        if agent_text != expected_agent_text:
            problems.append("mount LaunchAgent drift")
    spotlight_marker = expected_mount_path / ".metadata_never_index"
    if spotlight_marker.is_symlink() or not spotlight_marker.is_file():
        problems.append("Spotlight exclusion missing")
    if not time_machine_excluded(str(expected_mount_path)):
        problems.append("Time Machine exclusion missing")

    return CheckResult(
        installed=True,
        ok=not problems,
        problems=tuple(problems),
        observed=observed,
    )
