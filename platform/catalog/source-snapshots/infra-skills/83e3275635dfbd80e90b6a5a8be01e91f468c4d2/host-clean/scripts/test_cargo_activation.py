import copy
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from cargo_boundary import activation, artifact, implementation, install, launcher, loader, state
from cargo_boundary.dispatch import binary_digest
from test_cargo_boundary import VOLUME, CONTAINER


SCRIPTS = Path(__file__).resolve().parent


class CandidateFixture(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.home = Path(temporary.name).resolve()
        self.root = self.home / state.STATE_RELATIVE
        native_cargo = Path.home() / ".cargo/bin/cargo"
        native_rustup = Path.home() / ".cargo/bin/rustup"
        if not native_cargo.is_file() or not native_rustup.is_file():
            self.skipTest("native Rust toolchain unavailable")
        self.config_plan = install.build_config_plan(self.home)
        install.apply_config(self.config_plan, approval=self.config_plan.plan_id)
        binary_dir = self.home / ".cargo/bin"
        binary_dir.mkdir()
        (binary_dir / "cargo").symlink_to(native_cargo)
        (binary_dir / "rustup").symlink_to(native_rustup)
        native = Path(subprocess.check_output([str(native_rustup), "which", "cargo"], text=True).strip()).resolve()
        source = implementation.snapshot(SCRIPTS)
        self.runtime = implementation.stage_runtime(self.home, SCRIPTS, expected_digest=source.digest)
        python = Path(sys.executable).resolve()
        self.core = {"schema": 1, "home": str(self.home), "runtime_digest": source.digest,
                     "config_plan_id": self.config_plan.plan_id,
                     "volume": {"volume_uuid": VOLUME, "container_uuid": CONTAINER},
                     "python": {"path": str(python), "sha256": binary_digest(python)},
                     "toolchains": {"launcher_sha256": binary_digest(native_rustup),
                                    "binaries": [[str(native), binary_digest(native)]]}}


class ActivationFixture(CandidateFixture):
    def setUp(self):
        super().setUp()
        self.launcher_plan = launcher.build_launcher_plan(self.home, self.core)
        launcher.publish_launcher(self.launcher_plan, approval=self.launcher_plan.plan_id)
        receipts = self.root / "qualification"
        receipts.mkdir(mode=0o700)
        self.policy = self.qualify(self.core)
        patcher = patch.object(activation, "verify_volume")
        self.volume = patcher.start()
        self.addCleanup(patcher.stop)
        self.plan = activation.build_activation_plan(self.home, self.policy)

    def qualify(self, core):
        # Synthetic receipts test protocol binding, not actual product acceptance.
        receipts = {}
        for check in loader.REQUIRED_RECEIPTS:
            value = {"schema": 1, "check": check, "binding_id": artifact.payload_digest(core),
                     "result": "passed", "observations": {"fixture_only": True}}
            receipt_id = artifact.payload_digest(value)
            path = self.root / "qualification" / (receipt_id + ".json")
            if not path.exists():
                install.atomic_file(path, install.encoded(value), 0o600, {"kind": "absent"})
            receipts[check] = receipt_id
        return {"core": copy.deepcopy(core), "receipts": receipts}

    def activate(self):
        return activation.activate_runtime(self.plan, approval=self.plan.plan_id)


class ActivationTests(ActivationFixture):
    def test_build_cache_activation_does_not_require_or_touch_download_migration(self):
        inputs = []
        for directory in (self.home / ".cargo/registry", self.home / ".cargo/git", self.home / ".rustup"):
            directory.mkdir()
            marker = directory / "operator-input"
            marker.write_bytes(b"preserve-existing-input")
            inputs.append((marker, marker.stat().st_ino, marker.read_bytes()))
        policy = copy.deepcopy(self.policy)
        policy["receipts"].pop("download-cache-migration", None)
        plan = activation.build_activation_plan(self.home, policy)
        self.assertEqual(activation.activate_runtime(plan, approval=plan.plan_id)["status"], "active")
        self.assertEqual(loader.load_installed(self.home).state_root, self.root)
        for marker, inode, raw in inputs:
            self.assertEqual((marker.stat().st_ino, marker.read_bytes()), (inode, raw))

    def test_build_cache_scope_still_requires_pressure_and_lifetime_qualification(self):
        for check in ("cache-pressure", "workspace-lifecycle"):
            policy = copy.deepcopy(self.policy)
            policy["receipts"].pop(check)
            with self.subTest(check=check), self.assertRaisesRegex(state.BoundaryError, "qualification-incomplete"):
                activation.build_activation_plan(self.home, policy)
        self.assertFalse((self.root / "installation.json").exists())

    def test_read_only_plan_and_wrong_approval_do_not_activate(self):
        path = self.root / "installation.json"
        self.assertFalse(path.exists())
        with self.assertRaisesRegex(state.BoundaryError, "approval-mismatch"):
            activation.activate_runtime(self.plan, approval="wrong")
        self.assertFalse(path.exists())

    def test_active_policy_loads_and_retry_keeps_generation(self):
        result = self.activate()
        self.assertEqual(result["status"], "active")
        policy = loader.load_installed(self.home, runtime_root=self.runtime)
        self.assertEqual(policy.state_root, self.root)
        self.assertEqual(policy.volume_uuid, VOLUME)
        self.assertEqual(self.activate(), result)
        with self.assertRaisesRegex(state.BoundaryError, "already-started"):
            activation.build_activation_plan(self.home, self.policy)

    def test_installed_entry_runs_from_snapshot_in_isolated_python(self):
        self.activate()
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(("CARGO_", "HOST_CLEAN_CARGO_", "RUSTC", "RUSTDOC", "RUSTFLAGS"))}
        env["PYTHONPATH"] = "/ignored/untrusted/path"
        result = subprocess.run([sys.executable, "-I", "-B", str(self.runtime / "cargo-entry.py"), "--version"],
                                cwd=self.home, env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(result.stdout.startswith("cargo "))
        artifact.verify_artifact(self.runtime, self.core["runtime_digest"])

    def test_entry_refuses_nonisolated_python_and_never_falls_back(self):
        result = subprocess.run([sys.executable, "-B", str(self.runtime / "cargo-entry.py"), "--version"],
                                capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("isolated-runtime-required", result.stderr)
        self.assertEqual(result.stdout, "")
        result = subprocess.run([sys.executable, "-I", "-B", str(self.runtime / "cargo-entry.py"), "--version"],
                                capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")

    def test_interrupted_activation_refuses_loading_and_recovers_same_generation(self):
        real_write = activation.atomic_file

        def interrupt(path, raw, *args):
            real_write(path, raw, *args)
            if json.loads(raw)["status"] == "activating":
                raise OSError("simulated interruption")

        with patch.object(activation, "atomic_file", interrupt):
            with self.assertRaises(OSError):
                self.activate()
        saved = loader.read_state(self.root / "installation.json")
        self.assertEqual(saved["status"], "activating")
        with self.assertRaisesRegex(state.BoundaryError, "not-active"):
            loader.load_installed(self.home)
        with self.assertRaisesRegex(state.BoundaryError, "after-activation"):
            install.rollback_config(self.config_plan, approval=self.config_plan.plan_id)
        recovered = activation.resume_activation_plan(self.home, approval=self.plan.plan_id)
        result = activation.activate_runtime(recovered, approval=recovered.plan_id)
        self.assertEqual(result["generation"], saved["generation"])

    def test_missing_failed_or_rebound_receipts_are_rejected(self):
        missing = copy.deepcopy(self.policy)
        missing["receipts"].pop(next(iter(loader.REQUIRED_RECEIPTS)))
        with self.assertRaisesRegex(state.BoundaryError, "qualification-incomplete"):
            activation.build_activation_plan(self.home, missing)
        name, old_hash = next(iter(self.policy["receipts"].items()))
        old = loader.read_state(self.root / "qualification" / (old_hash + ".json"))
        for changed in (dict(old, result="failed"), dict(old, binding_id="0" * 64)):
            receipt_id = artifact.payload_digest(changed)
            install.atomic_file(self.root / "qualification" / (receipt_id + ".json"),
                                install.encoded(changed), 0o600, {"kind": "absent"})
            policy = copy.deepcopy(self.policy)
            policy["receipts"][name] = receipt_id
            with self.assertRaisesRegex(state.BoundaryError, "qualification-mismatch"):
                activation.build_activation_plan(self.home, policy)
        self.assertFalse((self.root / "installation.json").exists())

    def test_receipt_changed_after_approval_refuses_zero_activation_writes(self):
        receipt_id = next(iter(self.policy["receipts"].values()))
        path = self.root / "qualification" / (receipt_id + ".json")
        value = loader.read_state(path)
        value["observations"]["changed"] = True
        path.write_text(json.dumps(value))
        with self.assertRaisesRegex(state.BoundaryError, "qualification-mismatch"):
            self.activate()
        self.assertFalse((self.root / "installation.json").exists())

    def test_unknown_active_json_is_not_a_valid_installation(self):
        path = self.root / "installation.json"
        install.atomic_file(path, b'{"schema":1,"status":"active"}', 0o600, {"kind": "absent"})
        with self.assertRaisesRegex(state.BoundaryError, "not-active"):
            loader.load_installed(self.home)
        with self.assertRaises(state.BoundaryError):
            self.activate()

    def test_activation_code_drift_invalidates_approval(self):
        with patch.object(activation, "implementation_digest", return_value="0" * 64):
            with self.assertRaisesRegex(state.BoundaryError, "implementation-changed"):
                self.activate()
        self.assertFalse((self.root / "installation.json").exists())

    def test_activation_dependency_drift_invalidates_approval(self):
        real_state = activation.file_state

        def changed(path):
            observed, raw = real_state(path)
            if path.name == "targets.py":
                observed = dict(observed, sha256="0" * 64)
            return observed, raw

        with patch.object(activation, "file_state", changed):
            with self.assertRaisesRegex(state.BoundaryError, "implementation-changed"):
                self.activate()
        self.assertFalse((self.root / "installation.json").exists())

    def test_plan_does_not_follow_later_caller_policy_edits(self):
        before = self.plan.plan_id
        self.policy["core"]["home"] = "/changed"
        self.plan.policy["core"]["home"] = "/also-changed"
        self.assertEqual(self.plan.plan_id, before)
        self.assertEqual(self.activate()["plan_id"], before)

    def test_ambiguous_installation_status_is_refused(self):
        self.activate()
        path = self.root / "installation.json"
        original = path.read_bytes()
        path.write_bytes(b'{"status":"activating",' + original[1:])
        with self.assertRaisesRegex(state.BoundaryError, "invalid-state"):
            loader.load_installed(self.home)
        with self.assertRaisesRegex(state.BoundaryError, "invalid-state"):
            activation.resume_activation_plan(self.home, approval=self.plan.plan_id)
        self.assertEqual(path.read_bytes(), b'{"status":"activating",' + original[1:])

    def test_competing_activation_lock_blocks_writes(self):
        with install.install_lock(self.root, allow_activation=True):
            with self.assertRaises(BlockingIOError):
                self.activate()
        self.assertFalse((self.root / "installation.json").exists())
        self.assertEqual(self.activate()["status"], "active")

    def test_interruption_after_active_write_is_idempotent(self):
        real_write = activation.atomic_file

        def interrupt(path, raw, *args):
            real_write(path, raw, *args)
            if json.loads(raw)["status"] == "active":
                raise OSError("simulated interruption after commit")

        with patch.object(activation, "atomic_file", interrupt):
            with self.assertRaises(OSError):
                self.activate()
        saved = loader.read_state(self.root / "installation.json")
        self.assertEqual(saved["status"], "active")
        recovered = activation.resume_activation_plan(self.home, approval=self.plan.plan_id)
        result = activation.activate_runtime(recovered, approval=recovered.plan_id)
        self.assertEqual(result["generation"], saved["generation"])
        self.assertEqual(loader.load_installed(self.home).state_root, self.root)

    def test_runtime_and_config_drift_refuse_loading(self):
        self.activate()
        config = self.home / ".cargo/config.toml"
        original = config.read_bytes()
        config.write_bytes(original + b"# later edit\n")
        with self.assertRaisesRegex(state.BoundaryError, "config-drift"):
            loader.load_installed(self.home)
        config.write_bytes(original)
        changed = self.runtime / "cargo_boundary/invocation.py"
        changed.write_text("modified-runtime")
        with self.assertRaisesRegex(state.BoundaryError, "content-mismatch"):
            loader.load_installed(self.home)

    def test_old_runtime_entry_and_incorrect_interpreter_refuse(self):
        self.activate()
        with self.assertRaisesRegex(state.BoundaryError, "not-current"):
            loader.load_installed(self.home, runtime_root=self.runtime.parent / ("0" * 64))
        with patch.object(loader.sys, "executable", "/usr/bin/false"):
            with self.assertRaisesRegex(state.BoundaryError, "interpreter-changed"):
                loader.load_installed(self.home)

    def test_unavailable_volume_blocks_activation(self):
        self.volume.side_effect = state.BoundaryError("volume-unavailable")
        with self.assertRaisesRegex(state.BoundaryError, "volume-unavailable"):
            self.activate()
        self.assertFalse((self.root / "installation.json").exists())

    def test_unknown_policy_fields_and_paths_are_refused(self):
        for key, value in (("home", "/"), ("runtime_digest", "../elsewhere"), ("unexpected", "field")):
            core = dict(self.core, **{key: value})
            with self.subTest(key=key), self.assertRaises(state.BoundaryError):
                loader.validate_core(self.home, core)


if __name__ == "__main__":
    unittest.main()
