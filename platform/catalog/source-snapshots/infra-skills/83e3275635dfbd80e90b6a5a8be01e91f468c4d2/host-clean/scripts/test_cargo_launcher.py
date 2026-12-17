import os
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

from cargo_boundary import entry, install, launcher, loader, state
from test_cargo_activation import ActivationFixture, CandidateFixture


class LauncherTests(CandidateFixture):
    def setUp(self):
        super().setUp()
        self.plan = launcher.build_launcher_plan(self.home, self.core)
        self.alias = self.home / ".local/bin/cargo"
        self.artifact = entry.target(self.home, self.plan.plan_id)

    def publish(self):
        return launcher.publish_launcher(self.plan, approval=self.plan.plan_id)

    def test_plan_wrong_approval_and_late_foreign_alias_do_not_write(self):
        with self.assertRaisesRegex(state.BoundaryError, "approval-mismatch"):
            launcher.publish_launcher(self.plan, approval="wrong")
        self.assertFalse((self.root / entry.JOURNAL).exists())
        self.alias.parent.mkdir(parents=True)
        self.alias.write_text("operator-owned")
        with self.assertRaisesRegex(state.BoundaryError, "foreign-entry"):
            self.publish()
        self.assertEqual(self.alias.read_text(), "operator-owned")
        self.assertFalse((self.root / entry.JOURNAL).exists())

    def test_publication_is_idempotent_and_preserves_rustup(self):
        original = os.readlink(self.home / ".cargo/bin/cargo")
        result = self.publish()
        self.assertEqual(result["status"], "linked")
        self.assertEqual(os.readlink(self.alias), str(self.artifact))
        self.assertEqual(self.artifact.read_bytes(), entry.script(self.home, self.core))
        self.assertEqual(self.publish(), result)
        self.assertEqual(os.readlink(self.home / ".cargo/bin/cargo"), original)
        self.assertFalse((self.root / "installation.json").exists())

    def interrupted_publication(self, stage):
        real_write = launcher._write

        def interrupt(plan, current, before):
            real_write(plan, current, before)
            if current == stage:
                raise OSError("simulated interruption")

        with patch.object(launcher, "_write", interrupt):
            with self.assertRaises(OSError):
                self.publish()
        with self.assertRaisesRegex(state.BoundaryError, "already-started"):
            launcher.build_launcher_plan(self.home, self.core)
        recovered = launcher.resume_launcher_plan(self.home, approval=self.plan.plan_id)
        self.assertEqual(launcher.publish_launcher(recovered, approval=recovered.plan_id)["status"], "linked")
        entry.verify_launcher(self.home, self.core)
        self.assertEqual(os.readlink(self.alias), str(self.artifact))

    def test_prepared_interruption_recovers_original_plan(self):
        self.interrupted_publication("prepared")

    def test_staged_interruption_recovers_original_plan(self):
        self.interrupted_publication("staged")

    def test_linked_interruption_recovers_original_plan(self):
        self.interrupted_publication("linked")

    def test_source_drift_invalidates_old_approval(self):
        with patch.object(launcher, "implementation_digest", return_value="0" * 64):
            with self.assertRaisesRegex(state.BoundaryError, "implementation-changed"):
                self.publish()
        self.assertFalse((self.root / entry.JOURNAL).exists())

    def test_lost_stable_lock_is_not_recreated(self):
        self.publish()
        (self.root / "config-install.lock").unlink()
        with self.assertRaisesRegex(state.BoundaryError, "lock-missing"):
            self.publish()
        self.assertFalse((self.root / "config-install.lock").exists())
        self.assertEqual(os.readlink(self.alias), str(self.artifact))

    def test_changed_script_is_preserved_and_not_repaired(self):
        self.publish()
        self.artifact.write_text("operator edit")
        with self.assertRaisesRegex(state.BoundaryError, "artifact-drift"):
            self.publish()
        self.assertEqual(self.artifact.read_text(), "operator edit")

    def test_config_rollback_requires_launcher_rollback_first(self):
        self.publish()
        with self.assertRaisesRegex(state.BoundaryError, "requires-launcher-rollback"):
            install.rollback_config(self.config_plan, approval=self.config_plan.plan_id)
        self.assertEqual(launcher.rollback_launcher(self.plan, approval=self.plan.plan_id), {"status": "rolled-back"})
        self.assertFalse(os.path.lexists(self.alias))
        self.assertEqual(self.artifact.read_bytes(), entry.script(self.home, self.core))
        self.assertEqual(install.rollback_config(self.config_plan, approval=self.config_plan.plan_id)["status"], "rolled-back")

    def test_interrupted_unlink_resumes_rollback_not_publication(self):
        self.publish()
        real_unlink = launcher.os.unlink

        def interrupt(name, **kwargs):
            real_unlink(name, **kwargs)
            if name == "cargo":
                raise OSError("simulated interruption")

        with patch.object(launcher.os, "unlink", interrupt):
            with self.assertRaises(OSError):
                launcher.rollback_launcher(self.plan, approval=self.plan.plan_id)
        self.assertEqual(entry.read_record(self.home)["stage"], "rolling-back")
        with self.assertRaisesRegex(state.BoundaryError, "rollback-in-progress"):
            self.publish()
        self.assertEqual(launcher.rollback_launcher(self.plan, approval=self.plan.plan_id), {"status": "rolled-back"})
        self.assertFalse(os.path.lexists(self.alias))


class ActiveLauncherTests(ActivationFixture):
    def shell(self, command):
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(("CARGO_", "HOST_CLEAN_CARGO_", "RUSTC", "RUSTDOC", "RUSTFLAGS"))}
        env["PATH"] = str(self.home / ".local/bin") + ":" + env.get("PATH", "")
        return subprocess.run(["/bin/sh", "-c", command], cwd=self.home, env=env, capture_output=True, text=True)

    def test_plain_cargo_selects_entry_and_never_falls_back_when_inactive(self):
        self.assertEqual(self.shell("command -v cargo").stdout.strip(), str(self.home / ".local/bin/cargo"))
        refused = self.shell("cargo --version")
        self.assertNotEqual(refused.returncode, 0)
        self.assertEqual(refused.stdout, "")
        self.activate()
        result = self.shell("cargo --version")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(result.stdout.startswith("cargo "))

    def test_plain_cargo_preserves_quoted_arguments_and_rejects_overrides(self):
        self.activate()
        result = self.shell("cargo build --target-dir 'a path with spaces'")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("host-clean cargo:", result.stderr)
        self.assertFalse((self.home / "a path with spaces").exists())

    def test_active_entry_drift_prevents_load_and_bootstrap_rollback(self):
        self.activate()
        with self.assertRaisesRegex(state.BoundaryError, "after-activation"):
            launcher.rollback_launcher(self.launcher_plan, approval=self.launcher_plan.plan_id)
        alias = self.home / ".local/bin/cargo"
        alias.unlink()
        alias.symlink_to(self.home / ".cargo/bin/cargo")
        with self.assertRaisesRegex(state.BoundaryError, "foreign-entry"):
            loader.load_installed(self.home)


if __name__ == "__main__":
    unittest.main()
