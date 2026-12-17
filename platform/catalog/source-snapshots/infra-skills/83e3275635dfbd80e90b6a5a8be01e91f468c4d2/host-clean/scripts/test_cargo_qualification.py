import copy
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

from cargo_boundary import activation, artifact, install, loader, qualification, state
from test_cargo_activation import ActivationFixture


class QualificationTests(ActivationFixture):
    def snapshot(self):
        return {str(path.relative_to(self.home)): path.read_bytes()
                for path in self.home.rglob("*") if path.is_file() and not path.is_symlink()}

    def test_real_probes_produce_bound_receipts_without_installation_writes(self):
        before = self.snapshot()
        receipts = qualification.qualify_capabilities(self.home, self.core)
        self.assertEqual(set(receipts), {"python-runtime", "toolchain-capabilities"})
        self.assertEqual(receipts["python-runtime"]["observations"]["checks"],
                         dict.fromkeys(qualification.PYTHON_CHECKS, True))
        observed = receipts["toolchain-capabilities"]["observations"]["toolchains"]
        self.assertEqual(len(observed), len(self.core["toolchains"]["binaries"]))
        for item, binding in zip(observed, self.core["toolchains"]["binaries"]):
            self.assertEqual([item["cargo"], item["cargo_sha256"]], binding)
            self.assertEqual(item["checks"], dict.fromkeys(qualification.TOOLCHAIN_CHECKS, True))
        self.assertEqual(self.snapshot(), before)
        for check, value in receipts.items():
            self.assertEqual(value["binding_id"], artifact.payload_digest(self.core))
            self.assertEqual(value["result"], "passed")
            receipt_id = artifact.payload_digest(value)
            install.atomic_file(self.root / "qualification" / (receipt_id + ".json"),
                                install.encoded(value), 0o600, {"kind": "absent"})
            self.policy["receipts"][check] = receipt_id
        loader.verify_receipts(self.root, self.policy)
        # Other categories remain synthetic in this protocol fixture, not product qualification.
        self.plan = activation.build_activation_plan(self.home, self.policy)
        self.assertEqual(self.activate()["status"], "active")
        self.assertEqual(loader.load_installed(self.home).state_root, self.root)

    def test_two_real_receipts_alone_cannot_qualify_installation(self):
        policy = dict(core=self.core, receipts={"python-runtime": "0" * 64, "toolchain-capabilities": "1" * 64})
        with self.assertRaisesRegex(state.BoundaryError, "qualification-incomplete"):
            loader.verify_receipts(self.root, policy)

    def test_precheck_drift_never_launches_probe(self):
        changed = copy.deepcopy(self.core)
        changed["toolchains"]["binaries"][0][1] = "0" * 64
        with patch.object(qualification, "_run") as run:
            with self.assertRaisesRegex(state.BoundaryError, "native-toolchain-changed"):
                qualification.qualify_capabilities(self.home, changed)
        run.assert_not_called()

    def test_failed_probe_does_not_return_or_publish_partial_receipts(self):
        before = self.snapshot()
        with patch.object(qualification, "probe_toolchain", side_effect=state.BoundaryError("probe-failed")):
            with self.assertRaisesRegex(state.BoundaryError, "probe-failed"):
                qualification.qualify_capabilities(self.home, self.core)
        self.assertEqual(self.snapshot(), before)

    def test_source_drift_after_checks_discards_evidence(self):
        before = self.snapshot()
        with patch.object(qualification, "implementation_digest", side_effect=["0" * 64, "1" * 64]):
            with self.assertRaisesRegex(state.BoundaryError, "implementation-drift"):
                qualification.qualify_capabilities(self.home, self.core)
        self.assertEqual(self.snapshot(), before)

    def test_probe_does_not_inherit_caller_overrides_or_credentials(self):
        env = {"CARGO_TARGET_DIR": "/unsafe", "CARGO_HOME": "/unsafe", "RUSTFLAGS": "unsafe",
               "CARGO_REGISTRIES_PRIVATE_TOKEN": "secret-do-not-leak", "PYTHONPATH": "/unsafe"}
        seen = []
        run = qualification._run

        def inspect(command, **kwargs):
            seen.append(kwargs["env"])
            return run(command, **kwargs)

        with patch.dict(os.environ, env), patch.object(qualification, "_run", inspect):
            receipts = qualification.qualify_capabilities(self.home, self.core)
        self.assertTrue(seen)
        self.assertTrue(all("secret-do-not-leak" not in str(item) and "/unsafe" not in str(item) for item in seen))
        self.assertNotIn("secret-do-not-leak", json.dumps(receipts))

    def test_cargo_ignoring_include_fails_capability_check(self):
        fake = subprocess.CompletedProcess([], 0, b'{"target_directory":"/unbounded/target"}', b"")
        with tempfile.TemporaryDirectory() as temporary, patch.object(qualification, "_run", return_value=fake):
            cargo, digest = self.core["toolchains"]["binaries"][0]
            with self.assertRaisesRegex(state.BoundaryError, "include-ignored"):
                qualification.probe_toolchain(Path(cargo), digest, Path(temporary).resolve())

    def test_cargo_false_success_on_unmanaged_build_is_rejected(self):
        run = qualification._run

        def ignored_guard(command, **kwargs):
            if command[1] == "build":
                return subprocess.CompletedProcess(command, 0, b"", b"")
            return run(command, **kwargs)

        with tempfile.TemporaryDirectory() as temporary, patch.object(qualification, "_run", ignored_guard):
            cargo, digest = self.core["toolchains"]["binaries"][0]
            with self.assertRaisesRegex(state.BoundaryError, "native-refusal-failed"):
                qualification.probe_toolchain(Path(cargo), digest, Path(temporary).resolve())

    def test_python_failure_does_not_expose_native_stderr(self):
        failed = subprocess.CompletedProcess([], 1, b"", b"secret-native-diagnostic")
        with patch.object(qualification, "_run", return_value=failed):
            with self.assertRaisesRegex(state.BoundaryError, "^cargo-qualification-python-failed$"):
                qualification.probe_python(Path(sys.executable), self.runtime, self.core["runtime_digest"], self.home)

    def test_unrelated_native_failure_is_not_guard_evidence(self):
        run = qualification._run

        def compiler_failure(command, **kwargs):
            if command[1] == "build":
                return subprocess.CompletedProcess(command, 101, b"", b"compiler could not start")
            return run(command, **kwargs)

        with tempfile.TemporaryDirectory() as temporary, patch.object(qualification, "_run", compiler_failure):
            cargo, digest = self.core["toolchains"]["binaries"][0]
            with self.assertRaisesRegex(state.BoundaryError, "native-refusal-failed"):
                qualification.probe_toolchain(Path(cargo), digest, Path(temporary).resolve())


class ProbeProcessTests(unittest.TestCase):
    def test_timeout_stops_owned_process_group_and_returns_safe_reason(self):
        with tempfile.TemporaryDirectory() as temporary:
            cwd = Path(temporary).resolve()
            script = ('import pathlib, subprocess, sys, time; '
                      'child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"]); '
                      'pathlib.Path("child.pid").write_text(str(child.pid)); time.sleep(60)')
            started = time.monotonic()
            with self.assertRaisesRegex(state.BoundaryError, "^cargo-qualification-timeout$"):
                qualification._run([sys.executable, "-c", script],
                                   cwd=cwd, env=qualification._environment(cwd), timeout=1)
            self.assertLess(time.monotonic() - started, 10)
            child = int((cwd / "child.pid").read_text())
            result = subprocess.run(["/bin/ps", "-o", "stat=", "-p", str(child)], capture_output=True, text=True)
            self.assertTrue(not result.stdout.strip() or result.stdout.strip().startswith("Z"), result.stdout)


if __name__ == "__main__":
    unittest.main()
