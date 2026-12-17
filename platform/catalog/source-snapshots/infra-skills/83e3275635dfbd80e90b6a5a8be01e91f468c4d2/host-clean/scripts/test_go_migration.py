from __future__ import annotations

import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from go_boundary.migration import MigrationPlan, _assert_target_volume, build_migration_plan, apply_migration
from go_boundary.install import InstallError
from go_boundary.manifest import atomic_write_json
from go_boundary.model import (
    KEYCHAIN_SERVICE,
    LEGACY_QUOTA_BYTES,
    QUOTA_BYTES,
    SCHEMA_VERSION,
    guard_paths,
    manifest_path,
)


class MigrationPlanTests(unittest.TestCase):
    def _manifest(self, home: Path) -> None:
        atomic_write_json(
            manifest_path(home),
            {
                "schema_version": SCHEMA_VERSION,
                "container_reference": "disk3",
                "container_uuid": "container-uuid",
                "volume_uuid": "old-volume",
                "volume_name": "DevCache",
                "mount_path": "/Volumes/DevCache",
                "quota_bytes": LEGACY_QUOTA_BYTES,
                "reserve_bytes": 0,
                "guard_paths": guard_paths(home),
                "real_go_binary": "/usr/bin/go",
                "shim_path": str(home / ".local/bin/go"),
                "shim_target": str(home / "runtime/go-shim"),
                "runtime_path": str(home / "runtime"),
                "implementation_digest": "0" * 64,
                "launch_agent_path": str(home / "agent.plist"),
                "keychain_service": KEYCHAIN_SERVICE,
                "keychain_account": "container-uuid",
                "python_binary": "/usr/bin/python3",
            },
        )

    def test_plan_binds_legacy_source_and_96_gib_target(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            home = Path(raw)
            self._manifest(home)
            with patch("go_boundary.migration.implementation_digest", return_value="1" * 64), \
                patch("go_boundary.migration.probe_volume", return_value={
                    "volume_uuid": "old-volume",
                    "volume_name": "DevCache",
                    "mounted": True,
                    "mount_path": "/Volumes/DevCache",
                    "encrypted": True,
                    "locked": False,
                    "quota_bytes": LEGACY_QUOTA_BYTES,
                }), \
                patch("go_boundary.migration.probe_apfs", return_value={
                    "containers": [{
                        "container_reference": "disk3",
                        "container_uuid": "container-uuid",
                        "volumes": [{"volume_name": "DevCache", "volume_uuid": "old-volume"}],
                    }]
                }), \
                patch("go_boundary.migration._active_processes", return_value=[]), \
                patch("go_boundary.migration._open_files", return_value=[]):
                plan = build_migration_plan(
                    home=home,
                    host_clean_script=Path("/tmp/host_clean.py"),
                    require_macos=False,
                )
            self.assertEqual(plan.status, "ready")
            self.assertEqual(plan.source_quota_bytes, LEGACY_QUOTA_BYTES)
            self.assertEqual(plan.target_quota_bytes, QUOTA_BYTES)
            self.assertIn("create encrypted APFS volume", plan.actions[0])

    def test_plan_blocks_on_active_build_and_open_files(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            home = Path(raw)
            self._manifest(home)
            with patch("go_boundary.migration.implementation_digest", return_value="1" * 64), \
                patch("go_boundary.migration.probe_volume", return_value={
                    "volume_uuid": "old-volume", "volume_name": "DevCache",
                    "mounted": True, "mount_path": "/Volumes/DevCache",
                    "encrypted": True, "locked": False,
                    "quota_bytes": LEGACY_QUOTA_BYTES,
                }), \
                patch("go_boundary.migration.probe_apfs", return_value={"containers": []}), \
                patch("go_boundary.migration._active_processes", return_value=["cargo build"]), \
                patch("go_boundary.migration._open_files", return_value=["go cache"]):
                plan = build_migration_plan(
                    home=home,
                    host_clean_script=Path("/tmp/host_clean.py"),
                    require_macos=False,
                )
            self.assertEqual(plan.status, "blocked")
            self.assertIn("active Go/Cargo build process detected", plan.blockers)
            self.assertIn("DevCache has open files", plan.blockers)

    def test_plan_does_not_adopt_unrelated_migration_volume(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            home = Path(raw)
            self._manifest(home)
            with patch("go_boundary.migration.implementation_digest", return_value="1" * 64), \
                patch("go_boundary.migration.probe_volume", return_value={
                    "volume_uuid": "old-volume", "volume_name": "DevCache",
                    "mounted": True, "mount_path": "/Volumes/DevCache",
                    "encrypted": True, "locked": False,
                    "quota_bytes": LEGACY_QUOTA_BYTES,
                }), \
                patch("go_boundary.migration.probe_apfs", return_value={
                    "containers": [{
                        "container_reference": "disk3",
                        "container_uuid": "container-uuid",
                        "volumes": [
                            {"volume_name": "DevCache", "volume_uuid": "old-volume"},
                            {"volume_name": "DevCache-migration-foreign", "volume_uuid": "foreign"},
                        ],
                    }]
                }), \
                patch("go_boundary.migration._active_processes", return_value=[]), \
                patch("go_boundary.migration._open_files", return_value=[]):
                plan = build_migration_plan(
                    home=home,
                    host_clean_script=Path("/tmp/host_clean.py"),
                    require_macos=False,
                )
            self.assertTrue(plan.migration_volume_name.startswith("DevCache-migration-"))
            self.assertNotEqual(plan.migration_volume_name, "DevCache-migration-foreign")

    def test_managed_cargo_blocks_migration_before_keychain_or_disk_mutation(self):
        with tempfile.TemporaryDirectory() as raw:
            home = Path(raw).resolve()
            self._manifest(home)
            cargo = home / 'Library/Application Support/host-clean/cargo-boundary'
            cargo.mkdir(mode=0o700, parents=True)
            (cargo / 'installation.json').write_text('{"status":"active"}')
            with patch('go_boundary.migration.implementation_digest', return_value='1' * 64), \
                    patch('go_boundary.migration.probe_volume', return_value={
                        'volume_uuid': 'old-volume', 'volume_name': 'DevCache',
                        'mounted': True, 'mount_path': '/Volumes/DevCache',
                        'encrypted': True, 'locked': False, 'quota_bytes': LEGACY_QUOTA_BYTES}), \
                    patch('go_boundary.migration.probe_apfs', return_value={'containers': []}), \
                    patch('go_boundary.migration._active_processes', return_value=[]), \
                    patch('go_boundary.migration._open_files', return_value=[]):
                plan = build_migration_plan(home=home, host_clean_script=Path('/tmp/host_clean.py'), require_macos=False)
            self.assertEqual(plan.status, 'blocked')
            self.assertEqual(plan.blockers, ('managed Cargo requires a verified volume transition before DevCache migration',))
            with patch('go_boundary.migration._install_lock') as mutation:
                with self.assertRaisesRegex(InstallError, 'blocked'):
                    apply_migration(plan, approval=plan.plan_id, host_clean_script=Path('/tmp/host_clean.py'))
                mutation.assert_not_called()
            self.assertEqual((cargo / 'installation.json').read_text(), '{"status":"active"}')

    def test_target_validation_requires_encryption_and_bound_quota(self) -> None:
        plan = MigrationPlan(
            plan_id="plan",
            status="ready",
            home="/tmp/home",
            container_reference="disk3",
            container_uuid="container",
            source_volume_uuid="old",
            source_quota_bytes=LEGACY_QUOTA_BYTES,
            target_quota_bytes=QUOTA_BYTES,
            source_mount_path="/Volumes/DevCache",
            migration_volume_name="DevCache-migration-plan",
            migration_mount_path="/Volumes/DevCache-migration-plan",
            manifest_path="/tmp/manifest",
            implementation_digest="1" * 64,
            blockers=(),
            actions=(),
        )
        with self.assertRaises(InstallError):
            _assert_target_volume(
                plan,
                {
                    "container_reference": "disk3",
                    "encrypted": False,
                    "locked": False,
                    "mounted": True,
                    "mount_path": "/Volumes/DevCache-migration-plan",
                    "quota_bytes": QUOTA_BYTES,
                },
                Path("/Volumes/DevCache-migration-plan"),
            )


if __name__ == "__main__":
    unittest.main()
