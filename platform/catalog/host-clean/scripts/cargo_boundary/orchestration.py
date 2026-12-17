"""Installer orchestration: qualification receipts, staged deployment and activation."""

from __future__ import annotations

from dataclasses import dataclass
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

from go_boundary.model import MOUNT_PATH, QUOTA_BYTES
from go_boundary.probe import probe_volume, probe_apfs, volume_container
from .activation import ActivationPlan, activate_runtime, build_activation_plan
from .artifact import payload_digest
from .dispatch import binary_digest
from .implementation import snapshot, stage_runtime
from .install import ConfigPlan, apply_config, atomic_file, build_config_plan, encoded, file_state, install_lock, resume_config_plan, rollback_config
from .launcher import LauncherPlan, build_launcher_plan, publish_launcher, resume_launcher_plan, rollback_launcher
from .loader import activation_id, load_installed, read_state, validate_core, verify_policy
from .qualification import qualify_all
from .state import BoundaryError, STATE_RELATIVE, canonical_uuid, open_directory, private_directory, read_json


@dataclass(frozen=True)
class InstallPlan:
    home: Path
    core: dict
    config_plan: ConfigPlan
    launcher_plan: LauncherPlan
    policy: dict
    activation_plan: ActivationPlan
    receipts: dict[str, dict]
    projects: tuple[Path, ...]
    scripts_root: Path
    # Detected but deliberately not enrolled; preserved on the host untouched.
    unqualified_toolchains: tuple[tuple[str, str], ...] = ()

    @property
    def plan_id(self) -> str:
        return self.activation_plan.plan_id

    def payload(self) -> dict:
        return {
            "schema": 1,
            "plan_id": self.plan_id,
            "home": str(self.home),
            "core": self.core,
            "projects": [str(path) for path in self.projects],
            "receipt_ids": {check: payload_digest(rec) for check, rec in sorted(self.receipts.items())},
            "config_plan_id": self.config_plan.plan_id,
            "launcher_plan_id": self.launcher_plan.plan_id,
            "unqualified_toolchains": [list(value) for value in self.unqualified_toolchains],
        }


def detect_toolchains(home: Path) -> dict:
    cargo = home / ".cargo/bin/cargo"
    rustup = home / ".cargo/bin/rustup"
    if not cargo.exists() or not rustup.exists():
        raise BoundaryError("cargo-native-toolchain-missing")
    if cargo.resolve(strict=True) != rustup.resolve(strict=True):
        raise BoundaryError("cargo-launcher-unrecognized")
    launcher_sha256 = binary_digest(rustup)

    binaries = []
    seen = set()
    toolchain_dir = home / ".rustup/toolchains"
    if toolchain_dir.is_dir():
        for entry in sorted(toolchain_dir.iterdir()):
            candidate = entry / "bin/cargo"
            if candidate.is_file():
                resolved = candidate.resolve(strict=True)
                if resolved.name == "cargo" and str(resolved) not in seen:
                    binaries.append([str(resolved), binary_digest(resolved)])
                    seen.add(str(resolved))

    if not binaries:
        which = shutil.which("rustup")
        if which:
            try:
                res = subprocess.run([which, "which", "cargo"], capture_output=True, text=True, check=False)
                if res.returncode == 0 and res.stdout.strip():
                    candidate = Path(res.stdout.strip()).resolve(strict=True)
                    if candidate.name == "cargo":
                        binaries.append([str(candidate), binary_digest(candidate)])
            except (subprocess.SubprocessError, OSError):
                pass

    if not binaries:
        raise BoundaryError("cargo-toolchain-binary-unresolved")
    return {
        "launcher_sha256": launcher_sha256,
        "binaries": binaries,
    }


def detect_volume(mount: Path | None = None) -> dict:
    mount_path = mount if mount is not None else MOUNT_PATH
    observed = probe_volume(str(mount_path))
    owner = volume_container(probe_apfs(), str(observed.get("volume_uuid", "")))
    vol_uuid = str(observed.get("volume_uuid", ""))
    cont_uuid = str(owner.get("container_uuid", ""))
    if not vol_uuid or not cont_uuid:
        raise BoundaryError("cache-volume-unavailable-or-changed")
    return {
        "volume_uuid": canonical_uuid(vol_uuid),
        "container_uuid": canonical_uuid(cont_uuid),
    }


def select_toolchains(detected: dict, selectors: list[str] | None) -> tuple[dict, list[list[str]]]:
    """Narrow detected toolchains to an explicit request, as repair already does.

    A fresh install otherwise has to qualify every toolchain under
    ~/.rustup/toolchains, so one old toolchain that predates a required cargo
    feature blocks the whole boundary. Repair keeps such toolchains out of the
    policy as unqualified rather than failing; selection gives the fresh path
    the same option. Without selectors every detected toolchain is qualified,
    preserving the previous default.
    """
    binaries = detected["binaries"]
    if not selectors:
        return detected, []
    wanted = {str(value) for value in selectors}
    matched: dict[str, list[str]] = {}
    for binding in binaries:
        path = Path(binding[0])
        # Accept either the resolved cargo path or the rustup toolchain name,
        # which is the directory holding bin/cargo.
        names = {binding[0], path.parent.parent.name}
        for selector in wanted & names:
            matched[selector] = binding
    missing = sorted(wanted - set(matched))
    if missing:
        raise BoundaryError("cargo-toolchain-selection-unavailable")
    selected = [binding for binding in binaries if binding in matched.values()]
    unqualified = [binding for binding in binaries if binding not in matched.values()]
    return dict(detected, binaries=selected), unqualified


def build_core(home: Path, scripts_root: Path, *, volume: dict | None = None,
               toolchains: dict | None = None, python_path: Path | str | None = None,
               config_plan: ConfigPlan | None = None) -> dict:
    home = home.expanduser().resolve(strict=True)
    scripts_root = scripts_root.resolve(strict=True)
    vol = volume if volume is not None else detect_volume()
    tc = toolchains if toolchains is not None else detect_toolchains(home)
    py = Path(python_path).resolve(strict=True) if python_path is not None else Path(sys.executable).resolve(strict=True)
    runtime_snap = snapshot(scripts_root)
    cfg_plan = config_plan if config_plan is not None else build_config_plan(home)
    core = {
        "schema": 1,
        "home": str(home),
        "runtime_digest": runtime_snap.digest,
        "config_plan_id": cfg_plan.plan_id,
        "volume": vol,
        "toolchains": tc,
        "python": {"path": str(py), "sha256": binary_digest(py)},
    }
    validate_core(home, core)
    return core


def build_install_plan(home: Path, projects: list[Path] | None = None,
                       scripts_root: Path | None = None, mount: Path | None = None,
                       volume: dict | None = None, toolchains: dict | None = None,
                       python_path: Path | str | None = None,
                       toolchain_selectors: list[str] | None = None) -> InstallPlan:
    home = home.expanduser().resolve(strict=True)
    scripts = scripts_root if scripts_root is not None else (Path(__file__).parent.parent).resolve(strict=True)
    roots = tuple(sorted({p.expanduser().resolve(strict=True) for p in (projects or [])}))
    if os.path.lexists(home / STATE_RELATIVE / 'installation.json'):
        from .repair import build_repair_plan
        return build_repair_plan(home, list(roots), scripts_root=scripts, mount=mount or MOUNT_PATH,
                                 volume=volume, toolchains=toolchains)
    unqualified: list[list[str]] = []
    if toolchain_selectors:
        detected = toolchains if toolchains is not None else detect_toolchains(home)
        toolchains, unqualified = select_toolchains(detected, toolchain_selectors)
    config_plan = build_config_plan(home)
    core = build_core(home, scripts, volume=volume, toolchains=toolchains, python_path=python_path, config_plan=config_plan)
    receipts = qualify_all(home, core, list(roots), mount=mount, verify=False)
    policy = {
        "core": core,
        "receipts": {check: payload_digest(receipt) for check, receipt in receipts.items()},
    }
    from .launcher import implementation_digest as launcher_digest
    from .activation import implementation_digest as activation_digest
    launcher_plan = LauncherPlan(home, encoded({"core": core, "implementation_digest": launcher_digest()}).decode())
    activation_plan = ActivationPlan(home, encoded(policy).decode(), activation_digest())
    return InstallPlan(home, core, config_plan, launcher_plan, policy, activation_plan, receipts, roots, scripts,
                       tuple(tuple(value) for value in unqualified))


def apply_install_plan(plan: InstallPlan, *, approval: str) -> dict:
    from .repair import RepairPlan, apply_repair_plan
    if isinstance(plan, RepairPlan):
        return apply_repair_plan(plan, approval=approval)
    if approval != plan.plan_id:
        raise BoundaryError("cargo-install-approval-mismatch")
    root = plan.home / STATE_RELATIVE
    if (root / "installation.json").exists():
        current = read_state(root / "installation.json")
        if current.get("status") == "active" and current.get("plan_id") == plan.plan_id:
            return {"status": "active", "plan_id": plan.plan_id, "generation": current["generation"]}
        raise BoundaryError("cargo-install-already-active")

    # 1. Apply config plan
    apply_config(plan.config_plan, approval=plan.config_plan.plan_id)

    try:
        # 2. Stage runtime
        stage_runtime(plan.home, plan.scripts_root, expected_digest=plan.core["runtime_digest"])

        # 3. Publish launcher
        publish_launcher(plan.launcher_plan, approval=plan.launcher_plan.plan_id)

        # 4. Write qualification receipts
        qual_dir = root / "qualification"
        qual_dir.mkdir(mode=0o700, exist_ok=True)
        for check, receipt in plan.receipts.items():
            receipt_id = payload_digest(receipt)
            path = qual_dir / (receipt_id + ".json")
            if not path.exists():
                atomic_file(path, encoded(receipt), 0o600, {"kind": "absent"})

        # 5. Activate runtime
        result = activate_runtime(plan.activation_plan, approval=plan.activation_plan.plan_id)
        return {"status": "installed", "plan_id": plan.plan_id, "generation": result["generation"]}
    except Exception:
        # Safe rollback on unexpected interruption
        try:
            rollback_launcher(plan.launcher_plan, approval=plan.launcher_plan.plan_id)
        except Exception:
            pass
        try:
            rollback_config(plan.config_plan, approval=plan.config_plan.plan_id)
        except Exception:
            pass
        raise


def uninstall(home: Path, *, approval: str) -> dict:
    home = home.expanduser().resolve(strict=True)
    root = home / STATE_RELATIVE
    inst_path = root / "installation.json"
    if not inst_path.exists():
        return {"status": "not_installed"}
    installed = read_state(inst_path)
    repair_journal = root / 'repair.json'
    if os.path.lexists(repair_journal) and read_state(repair_journal).get('stage') not in {'complete', 'rolled-back'}:
        raise BoundaryError('cargo-repair-pending-use-resume-or-rollback')
    if approval != installed.get("plan_id"):
        raise BoundaryError("cargo-uninstall-approval-mismatch")
    
    # Check active workspaces
    workspaces_dir = root / "workspaces"
    if workspaces_dir.exists():
        for ws_name in os.listdir(workspaces_dir):
            lock_file = workspaces_dir / ws_name / "activity.lock"
            if lock_file.exists():
                fd = os.open(lock_file, os.O_RDWR | os.O_NOFOLLOW)
                try:
                    import fcntl
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    raise BoundaryError("active-workspace-tasks-running")
                finally:
                    os.close(fd)
    
    # 1. Deactivate installation.json to permit rollback of launcher and config
    inst_path.unlink()

    # Rollback refuses on digest drift (the recorded implementation no longer
    # matches these sources). Deactivation already happened, so report what was
    # left behind instead of claiming a clean uninstall: a silent failure here
    # strands the launcher symlink and the managed include, leaving cargo
    # unusable while the caller sees success.
    retained: dict[str, str] = {}

    # 2. Roll back launcher entry
    try:
        from .entry import read_record
        launcher_rec = read_record(home)
        l_plan = resume_launcher_plan(home, approval=launcher_rec["plan_id"])
        rollback_launcher(l_plan, approval=l_plan.plan_id)
    except (OSError, BoundaryError, ValueError, KeyError, TypeError) as exc:
        retained["launcher"] = str(exc) if isinstance(exc, BoundaryError) else "cargo-uninstall-launcher-rollback-failed"

    # 3. Roll back configuration
    try:
        config_plan_id = installed["policy"]["core"]["config_plan_id"]
        c_plan = resume_config_plan(home, approval=config_plan_id)
        rollback_config(c_plan, approval=c_plan.plan_id)
    except (OSError, BoundaryError, ValueError, KeyError, TypeError) as exc:
        retained["configuration"] = str(exc) if isinstance(exc, BoundaryError) else "cargo-uninstall-config-rollback-failed"

    if retained:
        return {"status": "deactivated", "retained": retained,
                "hint": "cargo-uninstall-incomplete-manual-review-required"}
    return {"status": "uninstalled"}
