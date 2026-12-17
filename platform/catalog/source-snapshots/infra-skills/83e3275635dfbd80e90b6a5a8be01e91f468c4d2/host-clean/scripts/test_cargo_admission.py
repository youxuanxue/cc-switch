import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from unittest.mock import patch

from cargo_boundary import admission, activation, artifact, install, loader, provision, state, targets
from test_cargo_activation import ActivationFixture
from test_cargo_boundary import BOOT, VOLUME, CONTAINER


class AdmissionTests(ActivationFixture):
    def setUp(self):
        super().setUp()
        self.mount = self.home / "volume"
        self.mount.mkdir(mode=0o700)
        self.workspace = self.home / "source"
        (self.workspace / "src").mkdir(parents=True)
        (self.workspace / "src/main.rs").write_text('fn main() { println!("automatic"); }\n')
        (self.workspace / "Cargo.toml").write_text('[package]\nname="admission-test"\nversion="0.1.0"\nedition="2021"\n')
        self.env = {key: value for key, value in os.environ.items()
                    if not key.startswith(("CARGO_", "HOST_CLEAN_CARGO_", "RUSTC", "RUSTDOC", "RUSTFLAGS"))}
        self.env["CARGO_HOME"] = str(self.home / ".cargo")
        for patcher in (patch.object(loader, "MOUNT_PATH", self.mount),
                        patch.object(targets, "verify_volume"), patch.object(state, "boot_identity", return_value=BOOT)):
            patcher.start()
            self.addCleanup(patcher.stop)
        self.identity = state.workspace_identity(self.workspace, VOLUME)
        self.key = self.identity["workspace_id"]
        self.store = targets.TargetStore(self.mount, CONTAINER, self.identity)
        self.entry = self.root / "workspaces" / self.key

    def call(self, command="build", workspace=None):
        return loader.run_installed(self.home, [command, "--offline", "--manifest-path",
                                               str((workspace or self.workspace) / "Cargo.toml")],
                                    runtime_root=self.runtime, cwd=self.home, env=self.env)

    def installed(self):
        return loader.read_state(self.root / "installation.json")

    def test_first_build_auto_admits_then_clean_and_rebuild_keep_locks(self):
        self.activate()
        self.assertEqual(self.installed()["workspaces"], {})
        self.assertEqual(self.call(), 0)
        lock = (self.entry / "activity.lock").stat().st_ino
        self.assertEqual(self.installed()["workspaces"][self.key], {"identity": self.identity, "stage": "ready"})
        self.assertEqual(self.call("clean"), 0)
        self.assertEqual(self.call(), 0)
        self.assertEqual((self.entry / "activity.lock").stat().st_ino, lock)
        self.assertEqual(subprocess.check_output([str(self.store.target / "debug/admission-test")], text=True).strip(), "automatic")
        self.assertFalse((self.workspace / "target").exists())
        result = self.activate()
        self.assertEqual(result["generation"], self.installed()["generation"])
        self.assertIn(self.key, self.installed()["workspaces"])

    def test_preactivation_prepared_workspace_is_imported_not_recreated(self):
        plan = provision.build_workspace_plan(self.root, self.mount, self.workspace, VOLUME, CONTAINER)
        provision.apply_workspace(plan, approval=plan.plan_id)
        lock = (self.entry / "activity.lock").stat().st_ino
        self.activate()
        self.assertEqual(self.call(), 0)
        self.assertEqual((self.entry / "activity.lock").stat().st_ino, lock)

    def test_lost_task_storage_is_not_recreated(self):
        self.activate()
        self.assertEqual(self.call(), 0)
        (self.entry / "tasks").rmdir()
        before = (self.root / "installation.json").read_bytes()
        with self.assertRaises(OSError):
            self.call()
        self.assertFalse((self.entry / "tasks").exists())
        self.assertEqual((self.root / "installation.json").read_bytes(), before)

    def test_replaced_tasks_and_locks_cannot_become_empty_task_knowledge(self):
        self.activate()
        self.assertEqual(self.call(), 0)
        (self.entry / "tasks").rename(self.home / "old-tasks")
        (self.entry / "tasks").mkdir(mode=0o700)
        (self.entry / "activity.lock").rename(self.home / "old-lock")
        (self.entry / "activity.lock").touch(mode=0o600)
        before = (self.root / "installation.json").read_bytes()
        with self.assertRaisesRegex(state.BoundaryError, "layout-replaced"):
            self.call()
        self.assertEqual((self.root / "installation.json").read_bytes(), before)

    def test_active_task_record_survives_another_build(self):
        self.activate()
        self.assertEqual(self.call(), 0)
        with state.WorkspaceState(self.root, self.identity) as owned, owned.activity():
            orphan = owned.start()
        self.assertEqual(self.call(), 0)
        with state.WorkspaceState(self.root, self.identity) as owned:
            self.assertEqual(owned.records(), [orphan])
        with self.assertRaisesRegex(state.BoundaryError, "unfinished-task"):
            self.call("clean")

    def test_busy_activity_exclusive_lock_returns_busy_without_waiting(self):
        self.activate()
        self.assertEqual(self.call(), 0)
        with state.WorkspaceState(self.root, self.identity) as owned, owned.activity(exclusive=True):
            with self.assertRaisesRegex(state.BoundaryError, "workspace-busy"):
                self.call("clean")

    def test_entire_workspace_state_loss_is_not_a_new_workspace(self):
        self.activate()
        self.assertEqual(self.call(), 0)
        # Move only test-owned state to simulate loss, retaining it for comparison.
        (self.root / "workspaces").rename(self.home / "lost-workspaces")
        (self.root / "workspace-provisions").rename(self.home / "lost-provisions")
        self.store.parent.rename(self.home / "lost-targets")
        before = (self.root / "installation.json").read_bytes()
        with self.assertRaises(OSError):
            self.call()
        self.assertFalse(self.entry.exists())
        self.assertFalse(self.store.parent.exists())
        self.assertEqual((self.root / "installation.json").read_bytes(), before)

    def test_interrupted_reservation_blocks_only_its_workspace(self):
        self.activate()
        real_save = admission._save

        def interrupt(policy, previous, current):
            real_save(policy, previous, current)
            raise OSError("interrupted reservation")

        with patch.object(admission, "_save", side_effect=interrupt):
            with self.assertRaisesRegex(OSError, "interrupted reservation"):
                self.call()
        self.assertEqual(self.installed()["workspaces"][self.key]["stage"], "preparing")
        with self.assertRaisesRegex(state.BoundaryError, "initialization-incomplete"):
            self.call()
        self.assertFalse(self.entry.exists())
        other = self.home / "other-source"
        shutil.copytree(self.workspace, other)
        self.assertEqual(self.call(workspace=other), 0)
        self.assertEqual(self.installed()["workspaces"][self.key]["stage"], "preparing")

    def test_ready_journal_without_committed_ledger_is_not_adopted(self):
        self.activate()
        real_save = admission._save

        def interrupt(policy, previous, current):
            if current["workspaces"][self.key]["stage"] == "ready":
                raise OSError("interrupted ready")
            real_save(policy, previous, current)

        with patch.object(admission, "_save", side_effect=interrupt):
            with self.assertRaisesRegex(OSError, "interrupted ready"):
                self.call()
        with self.assertRaisesRegex(state.BoundaryError, "initialization-incomplete"):
            self.call()
        self.assertFalse(self.store.target.exists())

    def test_foreign_target_and_unavailable_volume_do_not_register(self):
        self.activate()
        (self.workspace / "target").mkdir()
        (self.workspace / "target/keep").write_text("foreign-output")
        before = (self.root / "installation.json").read_bytes()
        with self.assertRaisesRegex(state.BoundaryError, "foreign-target"):
            self.call()
        self.assertEqual((self.workspace / "target/keep").read_text(), "foreign-output")
        (self.workspace / "target").rename(self.home / "foreign-target")
        with patch.object(targets, "verify_volume", side_effect=state.BoundaryError("offline")):
            with self.assertRaisesRegex(state.BoundaryError, "offline"):
                self.call()
        self.assertEqual((self.root / "installation.json").read_bytes(), before)

    def test_busy_install_lock_does_not_register_or_block_existing_build(self):
        self.activate()
        with install.install_lock(self.root, allow_activation=True):
            with self.assertRaises(state.BoundaryError):
                self.call()
        self.assertEqual(self.installed()["workspaces"], {})
        self.assertEqual(self.call(), 0)
        with install.install_lock(self.root, allow_activation=True):
            self.assertEqual(self.call(), 0)

    def test_ledger_capacity_refuses_before_writes(self):
        self.activate()
        before = (self.root / "installation.json").read_bytes()
        with patch.object(admission, "MAX_STATE_BYTES", len(before)):
            with self.assertRaisesRegex(state.BoundaryError, "capacity-exceeded"):
                self.call()
        self.assertEqual((self.root / "installation.json").read_bytes(), before)
        self.assertFalse(self.entry.exists())

    def test_missing_or_corrupt_installation_cannot_initialize(self):
        self.activate()
        path = self.root / "installation.json"
        path.rename(self.home / "lost-installation")
        with self.assertRaises(OSError):
            self.call()
        self.assertFalse(path.exists())
        path.write_text('{"status":"active"}')
        path.chmod(0o600)
        with self.assertRaises(state.BoundaryError):
            self.call()
        self.assertFalse(self.entry.exists())

    def test_isolated_snapshot_entry_initializes_and_builds_without_checkout(self):
        self.activate()
        script = (
            "import pathlib,runpy,sys; sys.path.insert(0,sys.argv.pop(1)); "
            "from cargo_boundary import loader,targets,state; "
            f"loader.MOUNT_PATH=pathlib.Path({str(self.mount)!r}); "
            "targets.verify_volume=lambda *args:None; "
            f"state.boot_identity=lambda:{BOOT!r}; "
            "sys.argv=sys.argv[1:]; runpy.run_path(sys.argv[0],run_name='__main__')"
        )
        result = subprocess.run([sys.executable, "-I", "-B", "-c", script, str(self.runtime),
                                 str(self.runtime / "cargo-entry.py"), "build", "--offline", "--manifest-path",
                                 str(self.workspace / "Cargo.toml")], cwd=self.home, env=self.env,
                                capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.installed()["workspaces"][self.key]["stage"], "ready")
        self.assertEqual(subprocess.check_output([str(self.store.target / "debug/admission-test")], text=True).strip(), "automatic")
        artifact.verify_artifact(self.runtime, self.core["runtime_digest"])


if __name__ == "__main__":
    import unittest
    unittest.main()
