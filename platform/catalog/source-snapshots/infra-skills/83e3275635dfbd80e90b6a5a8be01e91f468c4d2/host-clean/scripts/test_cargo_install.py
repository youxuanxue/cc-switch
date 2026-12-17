import json
import multiprocessing
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from cargo_boundary import configuration, implementation, install, state
from cargo_boundary.dispatch import binary_digest
from test_cargo_boundary import BOOT, CONTAINER, VOLUME, fixture


SCRIPTS = Path(__file__).resolve().parent


def lock_worker(root, ready, release):
    with install.install_lock(root):
        ready.set()
        if not release.wait(15):
            raise TimeoutError("test lock release timed out")


class ConfigInstallTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.home = Path(temporary.name).resolve()
        (self.home / ".cargo").mkdir(mode=0o755)
        self.config = self.home / ".cargo/config.toml"
        self.original = b'# Keep this comment\n[net]\noffline=true\n[registries.example]\ntoken="SECRET_TOKEN"\n'
        self.config.write_bytes(self.original)
        self.config.chmod(0o644)
        self.plan = install.build_config_plan(self.home)

    def apply(self):
        return install.apply_config(self.plan, approval=self.plan.plan_id)

    def rollback(self):
        return install.rollback_config(self.plan, approval=self.plan.plan_id)

    def test_read_only_plan_and_wrong_approval_do_not_create_state(self):
        self.assertFalse(self.plan.root.exists())
        self.assertNotIn("SECRET_TOKEN", json.dumps(self.plan.payload()))
        with self.assertRaisesRegex(state.BoundaryError, "approval-mismatch"):
            install.apply_config(self.plan, approval="wrong")
        self.assertEqual(self.config.read_bytes(), self.original)
        self.assertFalse(self.plan.root.exists())

    def test_apply_preserves_original_bytes_and_mode_then_rolls_back_exactly(self):
        result = self.apply()
        self.assertEqual(result["status"], "configured")
        self.assertFalse(result["installation_active"])
        self.assertTrue(self.config.read_bytes().endswith(self.original))
        self.assertEqual(stat.S_IMODE(self.config.stat().st_mode), 0o644)
        parsed = configuration.parse_config(self.config.read_bytes())
        self.assertEqual(parsed["net"], {"offline": True})
        self.assertEqual(parsed["registries"]["example"]["token"], "SECRET_TOKEN")
        for name in ("before.bin", "after.bin", "journal.json"):
            self.assertEqual(stat.S_IMODE((self.plan.root / install.TRANSACTION / name).stat().st_mode), 0o600)
        journal = (self.plan.root / install.TRANSACTION / "journal.json").read_text()
        self.assertNotIn("SECRET_TOKEN", journal)
        self.assertEqual(self.apply(), result)
        self.assertEqual(self.rollback()["status"], "rolled-back")
        self.assertEqual(self.config.read_bytes(), self.original)
        self.assertEqual(self.rollback()["status"], "rolled-back")
        with self.assertRaisesRegex(state.BoundaryError, "rollback-in-progress-or-complete"):
            self.apply()

    def test_absent_config_and_legacy_config_filename_are_supported(self):
        self.config.unlink()
        self.plan = install.build_config_plan(self.home)
        self.apply()
        self.rollback()
        self.assertFalse(self.config.exists())
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp).resolve()
            (home / ".cargo").mkdir()
            legacy = home / ".cargo/config"
            legacy.write_bytes(b"[net]\noffline=true\n")
            plan = install.build_config_plan(home)
            self.assertEqual(plan.config, legacy)
            install.apply_config(plan, approval=plan.plan_id)
            self.assertFalse((home / ".cargo/config.toml").exists())
            install.rollback_config(plan, approval=plan.plan_id)
            self.assertEqual(legacy.read_bytes(), b"[net]\noffline=true\n")

    def test_preapproval_drift_is_refused_without_state_writes(self):
        self.config.write_bytes(self.original + b"# operator edit\n")
        with self.assertRaisesRegex(state.BoundaryError, "plan-drift"):
            self.apply()
        self.assertFalse(self.plan.root.exists())
        self.assertTrue(self.config.read_bytes().endswith(b"# operator edit\n"))

    def test_implementation_drift_invalidates_old_approval_before_writes(self):
        with patch.object(install, "stage_implementation_digest", return_value="0" * 64):
            with self.assertRaisesRegex(state.BoundaryError, "implementation-changed"):
                self.apply()
        self.assertFalse(self.plan.root.exists())
        self.assertEqual(self.config.read_bytes(), self.original)

    def test_operator_edits_are_preserved_on_resume_and_rollback(self):
        self.apply()
        changed = self.config.read_bytes() + b"# operator edit after install\n"
        self.config.write_bytes(changed)
        for operation in (self.apply, self.rollback):
            with self.assertRaisesRegex(state.BoundaryError, "file-drift"):
                operation()
        self.assertEqual(self.config.read_bytes(), changed)

    def test_activation_marker_blocks_config_rollback(self):
        self.apply()
        current = self.config.read_bytes()
        (self.plan.root / "installation.json").write_text('{"status":"active"}')
        with self.assertRaisesRegex(state.BoundaryError, "after-activation-refused"):
            self.rollback()
        self.assertEqual(self.config.read_bytes(), current)

    def test_interruption_after_each_live_file_write_resumes(self):
        for filename in ("blocked", "cargo-default.toml", "config.toml"):
            with self.subTest(filename=filename), tempfile.TemporaryDirectory() as tmp:
                home = Path(tmp).resolve()
                plan = install.build_config_plan(home)
                real_write = install.atomic_file

                def interrupted(path, *args):
                    real_write(path, *args)
                    if path.name == filename:
                        raise OSError("simulated power interruption")

                with patch.object(install, "atomic_file", interrupted):
                    with self.assertRaises(OSError):
                        install.apply_config(plan, approval=plan.plan_id)
                recovered = install.resume_config_plan(home, approval=plan.plan_id)
                self.assertEqual(recovered, plan)
                result = install.apply_config(recovered, approval=plan.plan_id)
                self.assertEqual(result["status"], "configured")
                self.assertEqual(install.file_state(plan.config)[0], plan.desired)

    def test_interrupted_rollback_can_finish_but_cannot_resume_install(self):
        self.apply()
        real_write = install.atomic_file

        def interrupted(path, *args):
            real_write(path, *args)
            if path == self.config:
                raise OSError("simulated rollback interruption")

        with patch.object(install, "atomic_file", interrupted):
            with self.assertRaises(OSError):
                self.rollback()
        with self.assertRaisesRegex(state.BoundaryError, "rollback-in-progress-or-complete"):
            self.apply()
        self.assertEqual(self.rollback()["status"], "rolled-back")
        self.assertEqual(self.config.read_bytes(), self.original)

    def test_backup_corruption_prevents_rollback_without_overwriting_config(self):
        self.apply()
        before = self.config.read_bytes()
        (self.plan.root / install.TRANSACTION / "before.bin").write_bytes(b"wrong backup")
        with self.assertRaisesRegex(state.BoundaryError, "backup-mismatch"):
            self.rollback()
        self.assertEqual(self.config.read_bytes(), before)

    def test_unowned_sentinel_and_unknown_journal_are_not_adopted(self):
        install.ensure_directory(self.plan.root)
        sentinel = self.plan.root / "blocked"
        sentinel.write_bytes(b"foreign")
        with self.assertRaisesRegex(state.BoundaryError, "already-present"):
            install.build_config_plan(self.home)
        sentinel.unlink()
        install.ensure_directory(self.plan.root / install.TRANSACTION)
        with self.assertRaisesRegex(state.BoundaryError, "lock-missing"):
            self.apply()
        self.assertEqual(self.config.read_bytes(), self.original)

    def test_missing_stable_lock_is_not_recreated_after_installation_started(self):
        self.apply()
        lock = self.plan.root / "config-install.lock"
        lock.unlink()
        before = self.config.read_bytes()
        with self.assertRaisesRegex(state.BoundaryError, "lock-missing"):
            self.apply()
        self.assertFalse(lock.exists())
        self.assertEqual(self.config.read_bytes(), before)

    def test_deleted_completed_config_is_not_silently_reinstalled(self):
        self.apply()
        self.config.unlink()
        for operation in (self.apply, self.rollback):
            with self.assertRaisesRegex(state.BoundaryError, "file-drift"):
                operation()
        self.assertFalse(self.config.exists())

    def test_recovery_rejects_rebound_paths_and_wrong_approval(self):
        self.apply()
        with self.assertRaisesRegex(state.BoundaryError, "approval-mismatch"):
            install.resume_config_plan(self.home, approval="wrong")
        journal = self.plan.root / install.TRANSACTION / "journal.json"
        value = json.loads(journal.read_text())
        value["plan"]["config"] = str(self.home / "other")
        journal.write_text(json.dumps(value))
        with self.assertRaisesRegex(state.BoundaryError, "plan-invalid"):
            install.resume_config_plan(self.home, approval=self.plan.plan_id)

    def test_symlink_hardlink_and_group_writable_config_are_refused(self):
        os.link(self.config, self.home / "hardlink")
        with self.assertRaisesRegex(state.BoundaryError, "unsafe-file"):
            install.build_config_plan(self.home)
        (self.home / "hardlink").unlink()
        self.config.chmod(0o666)
        with self.assertRaisesRegex(state.BoundaryError, "unsafe-file"):
            install.build_config_plan(self.home)
        self.config.chmod(0o644)
        moved = self.home / "original"
        self.config.rename(moved)
        self.config.symlink_to(moved)
        with self.assertRaises(state.BoundaryError):
            install.build_config_plan(self.home)

    def test_conflicting_include_and_env_not_silently_rewritten(self):
        for raw in (b'include=["other.toml"]\n', b'[env]\nCARGO_TARGET_DIR="other"\n'):
            self.config.write_bytes(raw)
            with self.assertRaisesRegex(state.BoundaryError, "existing-override"):
                install.build_config_plan(self.home)
            self.assertEqual(self.config.read_bytes(), raw)

    def test_concurrent_installer_fails_without_modifying_configuration(self):
        context = multiprocessing.get_context("spawn")
        ready, release = context.Event(), context.Event()
        process = context.Process(target=lock_worker, args=(self.plan.root, ready, release))
        process.start()
        try:
            self.assertTrue(ready.wait(10))
            with self.assertRaises(BlockingIOError):
                self.apply()
            self.assertEqual(self.config.read_bytes(), self.original)
        finally:
            release.set()
            process.join(15)
        self.assertEqual(process.exitcode, 0)


class RuntimeSnapshotTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.home = Path(temporary.name).resolve()
        self.source = implementation.snapshot(SCRIPTS)

    def stage(self):
        return implementation.stage_runtime(self.home, SCRIPTS, expected_digest=self.source.digest)

    def test_staged_runtime_imports_without_checkout_or_go_mutation_runtime(self):
        path = self.stage()
        result = subprocess.run([sys.executable, "-I", "-B", "-c",
            "import sys;sys.path.insert(0,sys.argv[1]);"
            "from cargo_boundary.invocation import classify;"
            "from cargo_boundary.dispatch import dispatch;"
            "print(classify(['b']).command)", str(path)], cwd=self.home,
            capture_output=True, text=True, check=True)
        self.assertEqual(result.stdout.strip(), "build")
        implementation.verify_runtime(path, self.source)
        self.assertEqual(self.stage(), path)
        self.assertFalse((path / "go_boundary/install.py").exists())

    def test_source_drift_before_staging_does_not_create_state(self):
        with self.assertRaisesRegex(state.BoundaryError, "source-drift"):
            implementation.stage_runtime(self.home, SCRIPTS, expected_digest="0" * 64)
        self.assertFalse((self.home / state.STATE_RELATIVE).exists())

    def test_runtime_content_drift_is_not_overwritten(self):
        path = self.stage()
        changed = path / "cargo_boundary/invocation.py"
        changed.write_text("operator edit")
        with self.assertRaisesRegex(state.BoundaryError, "content-mismatch"):
            self.stage()
        self.assertEqual(changed.read_text(), "operator edit")

    def test_extra_runtime_code_is_rejected(self):
        path = self.stage()
        (path / "cargo_boundary/extra.py").write_text("unexpected")
        with self.assertRaisesRegex(state.BoundaryError, "unexpected-content"):
            self.stage()

    def test_partial_staging_never_becomes_active_and_retry_uses_new_directory(self):
        real_write = implementation.atomic_file

        def interrupted(path, *args):
            real_write(path, *args)
            if path.name == "dispatch.py":
                raise OSError("simulated interruption")

        with patch.object(implementation, "atomic_file", interrupted):
            with self.assertRaises(OSError):
                self.stage()
        staged = self.stage()
        self.assertEqual(staged.name, self.source.digest)
        implementation.verify_runtime(staged, self.source)
        self.assertEqual(len(list(staged.parent.glob(".staging-*"))), 1)

    def test_configured_snapshot_runs_native_cargo_without_checkout(self):
        cargo = Path.home() / ".cargo/bin/cargo"
        rustup = Path.home() / ".cargo/bin/rustup"
        if not cargo.is_file() or not rustup.is_file():
            self.skipTest("native Rust toolchain unavailable")
        native = Path(subprocess.check_output([str(rustup), "which", "cargo"], text=True).strip()).resolve()
        plan = install.build_config_plan(self.home)
        install.apply_config(plan, approval=plan.plan_id)
        copied = self.stage()
        fixture_root = self.home / "fixture"
        fixture_root.mkdir()
        state_root, identity, store = fixture(fixture_root)
        workspace = Path(identity["workspace"])
        (workspace / "src").mkdir()
        (workspace / "Cargo.toml").write_text('[package]\nname="staged-runtime"\nversion="0.1.0"\nedition="2021"\n')
        (workspace / "src/main.rs").write_text('fn main() { println!("snapshot-runtime"); }\n')
        binding = {"home": str(self.home), "config": str(plan.config), "config_root": str(plan.root),
                   "state_root": str(state_root), "volume": str(store.mount), "workspace": str(workspace),
                   "cargo": str(cargo), "rustup": str(rustup), "launcher_digest": binary_digest(rustup),
                   "native": str(native), "native_digest": binary_digest(native)}
        script = """
import json, os, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from cargo_boundary import state, targets
from cargo_boundary.configuration import ConfigPolicy
from cargo_boundary.dispatch import DispatchPolicy, Toolchains, dispatch
value = json.loads(sys.argv[2])
root = Path(value['config_root'])
configs = ConfigPolicy(Path(value['home']) / '.cargo', Path(value['config']), root / 'cargo-default.toml', root / 'blocked')
toolchains = Toolchains(Path(value['cargo']), Path(value['rustup']), value['launcher_digest'],
                       ((value['native'], value['native_digest']),))
policy = DispatchPolicy(configs, toolchains, Path(value['state_root']), Path(value['volume']), sys.argv[3], sys.argv[4])
# Only APFS and kernel boot probes are injected for this disposable integration.
targets.verify_volume = lambda *args: None
state.boot_identity = lambda: sys.argv[5]
env = {key: val for key, val in os.environ.items()
       if not key.startswith(('CARGO_', 'HOST_CLEAN_CARGO_', 'RUSTC', 'RUSTDOC', 'RUSTFLAGS'))}
raise SystemExit(dispatch(policy, ['build', '--offline', '--manifest-path', value['workspace'] + '/Cargo.toml'],
                          cwd=Path(value['home']), env=env))
"""
        result = subprocess.run([sys.executable, "-I", "-B", "-c", script, str(copied), json.dumps(binding),
                                 VOLUME, CONTAINER, BOOT], cwd=self.home, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        binary = store.target / "debug/staged-runtime"
        self.assertEqual(subprocess.check_output([str(binary)], text=True).strip(), "snapshot-runtime")
        self.assertFalse((workspace / "target").exists())
        implementation.verify_runtime(copied, self.source)


if __name__ == "__main__":
    unittest.main()
