"""Plan and apply a transactional DevCache quota migration."""

from __future__ import annotations

import hashlib
import json
import os
import re
import secrets
import subprocess
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Callable, Optional

from .implementation import implementation_digest
from .install import (
    InstallError,
    _atomic_symlink,
    _install_lock,
    _run_checked,
    apply_install,
    build_install_plan,
)
from .keychain import KeychainError, add_generic_password, read_generic_password
from .manifest import atomic_write_json, load_manifest
from .model import (
    KEYCHAIN_SERVICE,
    LEGACY_QUOTA_BYTES,
    MOUNT_PATH,
    QUOTA_BYTES,
    SCHEMA_VERSION,
    VOLUME_NAME,
    guard_paths,
    migration_journal_path,
    manifest_path,
)
from .probe import probe_apfs, probe_volume


Run = Callable[..., subprocess.CompletedProcess]
KeychainRead = Callable[..., Optional[str]]
KeychainWrite = Callable[..., None]


@dataclass(frozen=True)
class MigrationPlan:
    plan_id: str
    status: str
    home: str
    container_reference: str
    container_uuid: str
    source_volume_uuid: str
    source_quota_bytes: int
    target_quota_bytes: int
    source_mount_path: str
    migration_volume_name: str
    migration_mount_path: str
    manifest_path: str
    implementation_digest: str
    blockers: tuple[str, ...]
    actions: tuple[str, ...]

    def to_dict(self) -> dict:
        payload = asdict(self)
        payload["blockers"] = list(self.blockers)
        payload["actions"] = list(self.actions)
        return payload


def _fingerprint(payload: dict[str, object]) -> str:
    encoded = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode()
    return hashlib.sha256(encoded).hexdigest()[:20]


def _text(value: object) -> str:
    if isinstance(value, bytes):
        return value.decode(errors="replace")
    return str(value or "")


def _migration_name(plan_id: str) -> str:
    return f"DevCache-migration-{plan_id[:10]}"


def _migration_marker_name(plan_id: str) -> str:
    return f".host-clean-migration-{plan_id}"


def _active_processes(*, run: Run) -> list[str]:
    completed = run(
        ["/bin/ps", "-axo", "pid=,command="],
        capture_output=True,
        check=False,
        text=True,
    )
    if completed.returncode != 0:
        return ["process inventory unavailable"]
    found = []
    pattern = re.compile(r"(?:^|[ /])(go|cargo|rustc|compile|link|cgo)(?:$|[ /])", re.I)
    for line in _text(completed.stdout).splitlines():
        lower = line.lower()
        if "host_clean.py go migrate" in lower or "host_clean.py go plan" in lower:
            continue
        if pattern.search(line):
            found.append(line.strip())
    return found


def _open_files(path: Path, *, run: Run) -> list[str]:
    completed = run(
        ["/usr/sbin/lsof", "+D", str(path)],
        capture_output=True,
        check=False,
        text=True,
    )
    if completed.returncode not in (0, 1):
        return ["open-file inventory unavailable"]
    lines = [line for line in _text(completed.stdout).splitlines() if line.strip()]
    return lines[1:] if lines and lines[0].startswith("COMMAND") else lines


def _named_volume(apfs: dict[str, object], name: str, container_reference: str) -> dict:
    matches = []
    for container in apfs.get("containers") or []:
        if container.get("container_reference") != container_reference:
            continue
        for volume in container.get("volumes") or []:
            if volume.get("volume_name") == name:
                matches.append(volume)
    if len(matches) != 1:
        raise InstallError(f"expected exactly one {name} volume, found {len(matches)}")
    return matches[0]


def _load_manifest_for_migration(home: Path) -> dict:
    if not manifest_path(home).is_file():
        raise InstallError("a managed DevCache manifest is required before migration")
    return load_manifest(home)


def _cargo_transition_blocker(home: Path) -> str | None:
    # Existing Cargo generations bind both volume UUID and physical ownership.
    # No coordinated Go/Cargo transition is implemented yet: never orphan them.
    cargo_root = home / "Library/Application Support/host-clean/cargo-boundary"
    if any(os.path.lexists(cargo_root / name) for name in ("installation.json", "workspaces", "workspace-provisions")):
        return "managed Cargo requires a verified volume transition before DevCache migration"
    return None


def build_migration_plan(
    *,
    home: Path,
    host_clean_script: Path,
    run: Run = subprocess.run,
    require_macos: bool = True,
) -> MigrationPlan:
    if require_macos and os.uname().sysname.lower() != "darwin":
        raise InstallError("DevCache migration requires macOS")
    home = home.expanduser().resolve()
    host_clean_script = host_clean_script.resolve()
    source_digest = implementation_digest(host_clean_script)
    manifest = _load_manifest_for_migration(home)
    source_uuid = str(manifest["volume_uuid"])
    source_mount = Path(str(manifest["mount_path"]))
    container_reference = str(manifest["container_reference"])
    container_uuid = str(manifest["container_uuid"])
    observed = probe_volume(source_uuid, run=run)
    inventory = probe_apfs(run=run)
    recovery_target = any(
        str(volume.get("volume_name") or "") == VOLUME_NAME
        and str(volume.get("volume_uuid") or "") != source_uuid
        and int(volume.get("quota_bytes") or 0) == QUOTA_BYTES
        for container in inventory.get("containers") or []
        if container.get("container_reference") == container_reference
        for volume in container.get("volumes") or []
    )
    blockers: list[str] = []
    cargo_blocker = _cargo_transition_blocker(home)
    if cargo_blocker:
        blockers.append(cargo_blocker)
    source_name = str(observed.get("volume_name") or "")
    if source_name != VOLUME_NAME and not source_name.startswith("DevCache-old-"):
        blockers.append("source volume name drift")
    actual_source_mount = str(observed.get("mount_path") or "")
    old_mount_prefix = "/Volumes/DevCache-old-"
    if not recovery_target and (
        actual_source_mount != str(source_mount)
        and not actual_source_mount.startswith(old_mount_prefix)
    ) or not observed.get("mounted"):
        if not recovery_target:
            blockers.append("source volume is not mounted at the managed or rollback path")
    if not recovery_target and (not observed.get("encrypted") or observed.get("locked")):
        blockers.append("source volume is not an unlocked encrypted volume")
    source_quota = int(observed.get("quota_bytes") or 0)
    if source_quota != LEGACY_QUOTA_BYTES:
        blockers.append(f"source quota is {source_quota}, expected legacy {LEGACY_QUOTA_BYTES}")
    if int(manifest.get("quota_bytes") or 0) != LEGACY_QUOTA_BYTES:
        blockers.append("manifest is not the legacy 64 GiB boundary")
    if QUOTA_BYTES <= source_quota:
        blockers.append("target quota is not larger than source quota")

    active = _active_processes(run=run)
    if active:
        blockers.append("active Go/Cargo build process detected")
    open_files = _open_files(Path(actual_source_mount or source_mount), run=run)
    if open_files:
        blockers.append("DevCache has open files")

    target = {
        "schema_version": SCHEMA_VERSION,
        "container_reference": container_reference,
        "container_uuid": container_uuid,
        "source_volume_uuid": source_uuid,
        "source_quota_bytes": source_quota,
        "target_quota_bytes": QUOTA_BYTES,
        "source_mount_path": str(source_mount),
        "implementation_digest": source_digest,
    }
    plan_id = _fingerprint(target)
    migration_name = _migration_name(plan_id)
    if recovery_target:
        migration_name = VOLUME_NAME
    migration_mount = Path("/Volumes") / migration_name
    target_exists = False
    for container in inventory.get("containers") or []:
        if container.get("container_reference") != container_reference:
            continue
        for volume in container.get("volumes") or []:
            if volume.get("volume_name") == migration_name:
                target_exists = True
    if migration_mount.exists() and not target_exists:
        blockers.append("migration mount path already exists")
    status = "blocked" if blockers else "ready"
    return MigrationPlan(
        plan_id=plan_id,
        status=status,
        home=str(home),
        container_reference=container_reference,
        container_uuid=container_uuid,
        source_volume_uuid=source_uuid,
        source_quota_bytes=source_quota,
        target_quota_bytes=QUOTA_BYTES,
        source_mount_path=str(source_mount),
        migration_volume_name=migration_name,
        migration_mount_path=str(migration_mount),
        manifest_path=str(manifest_path(home)),
        implementation_digest=source_digest,
        blockers=tuple(blockers),
        actions=(
            f"create encrypted APFS volume {migration_name} with quota {QUOTA_BYTES}",
            f"copy {source_mount} to {migration_mount}",
            "verify the copied cache and identity roots before cutover",
            "rename the old volume for rollback and mount the new volume as DevCache",
            "update guards, manifest, Go runtime, LaunchAgent, Spotlight and Time Machine exclusion",
            "retain the old encrypted volume unmounted for rollback",
        ),
    )


def _assert_target_volume(plan: MigrationPlan, observed: dict[str, object], mount_path: Path) -> None:
    expected = {
        "container_reference": plan.container_reference,
        "encrypted": True,
        "locked": False,
        "mounted": True,
        "mount_path": str(mount_path),
        "quota_bytes": plan.target_quota_bytes,
    }
    if any(observed.get(key) != value for key, value in expected.items()):
        raise InstallError("migration target is not the approved encrypted 96 GiB volume")


def _copy_cache(
    source: Path, destination: Path, *, migration_marker: str, run: Run
) -> None:
    excludes = [
        "--exclude=.Spotlight-V100",
        "--exclude=.Trashes",
        "--exclude=.fseventsd",
        f"--exclude={migration_marker}",
    ]
    _run_checked(
        run,
        ["/usr/bin/rsync", "-aH", "--delete", *excludes, f"{source}/", f"{destination}/"],
        capture_output=True,
    )
    _run_checked(
        run,
        ["/usr/bin/rsync", "-aHn", "--delete", *excludes, f"{source}/", f"{destination}/"],
        capture_output=True,
    )


def apply_migration(
    plan: MigrationPlan,
    *,
    approval: str,
    host_clean_script: Path,
    run: Run = subprocess.run,
    password_factory: Callable[[], str] = lambda: secrets.token_urlsafe(48),
    keychain_read: KeychainRead = read_generic_password,
    keychain_write: KeychainWrite = add_generic_password,
) -> dict[str, object]:
    if approval != plan.plan_id:
        raise InstallError("approval token does not match the resolved migration plan")
    if plan.status != "ready":
        raise InstallError("migration plan is blocked; resolve its blockers first")
    home = Path(plan.home)
    with _install_lock(home):
        live = build_migration_plan(
            home=home,
            host_clean_script=host_clean_script,
            run=run,
            require_macos=False,
        )
        if live.to_dict() != plan.to_dict():
            raise InstallError("migration target changed after approval; generate a new plan")
        manifest = _load_manifest_for_migration(home)
        try:
            old_passphrase = keychain_read(
                account=str(manifest["keychain_account"]),
                service=str(manifest["keychain_service"]),
            )
        except (KeychainError, UnicodeError) as exc:
            raise InstallError(f"cannot read source DevCache Keychain passphrase: {exc}") from exc
        if not old_passphrase or len(old_passphrase) < 32:
            raise InstallError("source DevCache Keychain passphrase is unavailable")

        target_inventory = probe_apfs(run=run)
        target_existing = any(
            volume.get("volume_name") == plan.migration_volume_name
            for container in target_inventory.get("containers") or []
            if container.get("container_reference") == plan.container_reference
            for volume in container.get("volumes") or []
        )
        new_passphrase = password_factory()
        if len(new_passphrase) < 32:
            raise InstallError("generated migration passphrase is unexpectedly short")
        if not target_existing:
            add_args = [
                "/usr/sbin/diskutil", "apfs", "addVolume", plan.container_reference,
                "APFS", plan.migration_volume_name, "-stdinpassphrase", "-quota",
                str(plan.target_quota_bytes),
            ]
            _run_checked(run, add_args, input=(new_passphrase + "\n").encode(), capture_output=True)
        try:
            volume = _named_volume(
                probe_apfs(run=run), plan.migration_volume_name, plan.container_reference
            )
            new_uuid = str(volume["volume_uuid"])
            new_observed = probe_volume(new_uuid, run=run)
            if not new_observed.get("mounted"):
                _run_checked(run, ["/usr/sbin/diskutil", "mount", new_uuid], capture_output=True)
                new_observed = probe_volume(new_uuid, run=run)
            new_mount = Path(str(new_observed.get("mount_path") or plan.migration_mount_path))
            _assert_target_volume(plan, new_observed, Path(plan.migration_mount_path))
            if new_mount != Path(plan.migration_mount_path):
                raise InstallError(f"migration volume mounted at unexpected path {new_mount}")
            migration_marker = new_mount / _migration_marker_name(plan.plan_id)
            if target_existing:
                if migration_marker.is_symlink() or not migration_marker.is_file():
                    raise InstallError("existing migration volume is not owned by the approved plan")
                if migration_marker.read_text(encoding="ascii") != f"{plan.plan_id}\n":
                    raise InstallError("existing migration volume ownership marker does not match")
            else:
                migration_marker.write_text(f"{plan.plan_id}\n", encoding="ascii")
                migration_marker.chmod(0o600)
            mount_identity_root = Path(str(new_observed.get("mount_path") or new_mount))
            if not (
                (mount_identity_root / f".host-clean-go-{plan.source_volume_uuid}").is_dir()
                or (mount_identity_root / f".host-clean-go-{new_uuid}").is_dir()
            ):
                keychain_write(
                    account=new_uuid,
                    service=KEYCHAIN_SERVICE,
                    password=new_passphrase,
                )
            source_observed = probe_volume(plan.source_volume_uuid, run=run)
            source = Path(str(source_observed.get("mount_path") or plan.source_mount_path))
            if _open_files(source, run=run):
                raise InstallError("DevCache became busy before migration copy")
            copied_identity = new_mount / f".host-clean-go-{plan.source_volume_uuid}"
            existing_identity = new_mount / f".host-clean-go-{new_uuid}"
            if not copied_identity.is_dir() and not existing_identity.is_dir():
                _copy_cache(
                    source,
                    new_mount,
                    migration_marker=migration_marker.name,
                    run=run,
                )
            old_identity = new_mount / f".host-clean-go-{plan.source_volume_uuid}"
            new_identity = new_mount / f".host-clean-go-{new_uuid}"
            if old_identity.exists() or old_identity.is_symlink():
                old_identity.rename(new_identity)
            elif not new_identity.is_dir():
                raise InstallError("copied Go identity root is missing")

            cargo_blocker = _cargo_transition_blocker(home)
            if cargo_blocker:
                raise InstallError(cargo_blocker)
            old_name = f"DevCache-old-{plan.source_volume_uuid[:10]}"
            if str(source_observed.get("volume_name") or "") == VOLUME_NAME:
                _run_checked(run, ["/usr/sbin/diskutil", "renameVolume", plan.source_volume_uuid, old_name], capture_output=True)
            source_observed = probe_volume(plan.source_volume_uuid, run=run)
            if source_observed.get("mounted"):
                _run_checked(run, ["/usr/sbin/diskutil", "unmount", plan.source_volume_uuid], capture_output=True)
            if str(new_observed.get("volume_name") or "") != VOLUME_NAME:
                if new_observed.get("mounted"):
                    _run_checked(run, ["/usr/sbin/diskutil", "renameVolume", new_uuid, VOLUME_NAME], capture_output=True)
                else:
                    _run_checked(run, ["/usr/sbin/diskutil", "mount", new_uuid], capture_output=True)
                    _run_checked(run, ["/usr/sbin/diskutil", "renameVolume", new_uuid, VOLUME_NAME], capture_output=True)
            elif not new_observed.get("mounted"):
                _run_checked(run, ["/usr/sbin/diskutil", "mount", new_uuid], capture_output=True)
            final_observed = probe_volume(new_uuid, run=run)
            _assert_target_volume(plan, final_observed, MOUNT_PATH)

            identity = MOUNT_PATH / f".host-clean-go-{new_uuid}"
            for name, raw_guard in guard_paths(home).items():
                guard = Path(raw_guard)
                old_identity = Path(plan.source_mount_path) / f".host-clean-go-{plan.source_volume_uuid}" / name
                current_target = Path(os.path.realpath(guard)) if guard.is_symlink() else None
                if guard.is_symlink() and current_target in {identity.resolve() / name, old_identity}:
                    _atomic_symlink(guard, identity / name)
                else:
                    raise InstallError(f"foreign Go guard exists: {guard}")
            migrated_manifest = dict(manifest)
            migrated_manifest.update(
                {
                    "volume_uuid": new_uuid,
                    "volume_name": VOLUME_NAME,
                    "mount_path": str(MOUNT_PATH),
                    "quota_bytes": plan.target_quota_bytes,
                    "keychain_account": new_uuid,
                    "keychain_service": KEYCHAIN_SERVICE,
                }
            )
            atomic_write_json(manifest_path(home), migrated_manifest)
        except Exception:
            # The old volume remains available under its rollback name. Leave the
            # new volume intact for an approved resume rather than guessing at cleanup.
            raise

    install_plan = build_install_plan(
        home=home,
        host_clean_script=host_clean_script,
        run=run,
        require_macos=False,
        mount_path=MOUNT_PATH,
    )
    if install_plan.status == "installed":
        install_result = {
            "volume_uuid": load_manifest(home)["volume_uuid"],
            "quota_bytes": install_plan.quota_bytes,
        }
    else:
        install_result = apply_install(
            install_plan,
            approval=install_plan.plan_id,
            host_clean_script=host_clean_script,
            run=run,
            password_factory=password_factory,
            keychain_read=keychain_read,
            keychain_write=keychain_write,
        )
    atomic_write_json(
        migration_journal_path(home),
        {
            "schema_version": SCHEMA_VERSION,
            "stage": "complete",
            "plan_id": plan.plan_id,
            "source_volume_uuid": plan.source_volume_uuid,
            "new_volume_uuid": install_result.get("volume_uuid"),
            "source_quota_bytes": plan.source_quota_bytes,
            "target_quota_bytes": plan.target_quota_bytes,
        },
    )
    return {
        "status": "migrated",
        "plan_id": plan.plan_id,
        "volume_uuid": install_result.get("volume_uuid"),
        "quota_bytes": plan.target_quota_bytes,
        "rollback_volume_uuid": plan.source_volume_uuid,
        "rollback_mount": f"/Volumes/DevCache-old-{plan.source_volume_uuid[:10]}",
    }
