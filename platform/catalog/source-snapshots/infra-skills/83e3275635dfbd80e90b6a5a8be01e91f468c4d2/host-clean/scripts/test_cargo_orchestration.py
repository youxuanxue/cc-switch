import copy
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch

from cargo_boundary import (
    activation,
    artifact,
    cli,
    entry,
    implementation,
    install,
    launcher,
    loader,
    orchestration,
    qualification,
    state,
)
from test_cargo_activation import ActivationFixture


VOLUME_UUID = "674c8f12-fd5c-4158-8f86-5f75cf25b2cb"
CONTAINER_UUID = "5bcfa91c-cb5d-44b5-b231-0b15000e9f4d"


class OrchestrationTests(ActivationFixture):
    def setUp(self):
        super().setUp()
        self.clean_temp = tempfile.TemporaryDirectory()
        self.clean_home = Path(self.clean_temp.name).resolve()
        (self.clean_home / ".cargo").mkdir(mode=0o700)
        (self.clean_home / ".local/bin").mkdir(parents=True, mode=0o700)
        (self.clean_home / ".cargo/config.toml").write_text("[net]\ngit-fetch-with-cli = true\n", encoding="utf-8")
        native_cargo = Path.home() / ".cargo/bin/cargo"
        native_rustup = Path.home() / ".cargo/bin/rustup"
        bin_dir = self.clean_home / ".cargo/bin"
        bin_dir.mkdir(mode=0o700)
        (bin_dir / "cargo").symlink_to(native_cargo)
        (bin_dir / "rustup").symlink_to(native_rustup)
        self.project = self.clean_home / "project"
        self.project.mkdir(mode=0o700)
        self.volume_dict = {"volume_uuid": VOLUME_UUID, "container_uuid": CONTAINER_UUID}
        self.scripts_root = Path(__file__).parent.resolve()

    def tearDown(self):
        super().tearDown()
        self.clean_temp.cleanup()

    def test_build_core_assembles_valid_core(self):
        core = orchestration.build_core(
            self.clean_home,
            self.scripts_root,
            volume=self.volume_dict,
            toolchains=self.core["toolchains"],
            python_path=Path(self.core["python"]["path"]),
        )
        self.assertEqual(core["home"], str(self.clean_home))
        self.assertEqual(core["volume"], self.volume_dict)
        loader.validate_core(self.clean_home, core)

    def test_qualify_all_produces_all_seven_receipts(self):
        patcher = patch.object(qualification, "probe_cache_pressure", return_value={"volume": {}, "quota_verified": True})
        patcher.start()
        self.addCleanup(patcher.stop)

        core = orchestration.build_core(
            self.clean_home,
            self.scripts_root,
            volume=self.volume_dict,
            toolchains=self.core["toolchains"],
            python_path=Path(self.core["python"]["path"]),
        )
        implementation.stage_runtime(self.clean_home, self.scripts_root, expected_digest=core["runtime_digest"])
        receipts = qualification.qualify_all(
            self.clean_home,
            core,
            projects=[self.project],
            mount=self.home / "volume",
            verify=False,
        )
        self.assertEqual(set(receipts), loader.REQUIRED_RECEIPTS)
        for check, receipt in receipts.items():
            self.assertEqual(receipt["check"], check)
            self.assertEqual(receipt["result"], "passed")
            self.assertEqual(receipt["binding_id"], artifact.payload_digest(core))

    def test_build_install_plan_produces_deterministic_plan_id(self):
        patcher = patch.object(qualification, "probe_cache_pressure", return_value={"volume": {}, "quota_verified": True})
        patcher.start()
        self.addCleanup(patcher.stop)

        plan = orchestration.build_install_plan(
            self.clean_home,
            projects=[self.project],
            scripts_root=self.scripts_root,
            mount=self.home / "volume",
            volume=self.volume_dict,
            toolchains=self.core["toolchains"],
            python_path=Path(self.core["python"]["path"]),
        )
        self.assertIsNotNone(plan.plan_id)
        self.assertEqual(len(plan.plan_id), 64)
        self.assertEqual(plan.payload()["plan_id"], plan.plan_id)

    def test_apply_install_plan_requires_exact_approval_match(self):
        patcher = patch.object(qualification, "probe_cache_pressure", return_value={"volume": {}, "quota_verified": True})
        patcher.start()
        self.addCleanup(patcher.stop)

        plan = orchestration.build_install_plan(
            self.clean_home,
            projects=[self.project],
            scripts_root=self.scripts_root,
            mount=self.home / "volume",
            volume=self.volume_dict,
            toolchains=self.core["toolchains"],
            python_path=Path(self.core["python"]["path"]),
        )
        with self.assertRaisesRegex(state.BoundaryError, "cargo-install-approval-mismatch"):
            orchestration.apply_install_plan(plan, approval="wrong_token")

    def test_end_to_end_installation_and_clean_uninstall(self):
        patcher = patch.object(qualification, "probe_cache_pressure", return_value={"volume": {}, "quota_verified": True})
        patcher.start()
        self.addCleanup(patcher.stop)

        plan = orchestration.build_install_plan(
            self.clean_home,
            projects=[self.project],
            scripts_root=self.scripts_root,
            mount=self.home / "volume",
            volume=self.volume_dict,
            toolchains=self.core["toolchains"],
            python_path=Path(self.core["python"]["path"]),
        )
        result = orchestration.apply_install_plan(plan, approval=plan.plan_id)
        self.assertEqual(result["status"], "installed")
        self.assertEqual(result["plan_id"], plan.plan_id)

        # Verify active loading works
        policy = loader.load_installed(self.clean_home)
        self.assertEqual(policy.state_root, self.clean_home / state.STATE_RELATIVE)

        # Verify launcher is linked
        self.assertTrue((self.clean_home / ".local/bin/cargo").is_symlink())

        # Test clean uninstall
        uninst = orchestration.uninstall(self.clean_home, approval=plan.plan_id)
        self.assertEqual(uninst["status"], "uninstalled")
        self.assertFalse((self.clean_home / ".local/bin/cargo").exists())


class CliTests(unittest.TestCase):
    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory()
        self.home = Path(self.temp_dir.name).resolve()
        (self.home / ".cargo").mkdir(parents=True)
        (self.home / ".local/bin").mkdir(parents=True)

    def tearDown(self):
        self.temp_dir.cleanup()

    def test_cli_plan_without_projects_reports_blocked(self):
        with patch("sys.stdout"):
            code = cli.main(["plan", "--home", str(self.home)])
            self.assertEqual(code, 0)

    def test_cli_install_rejects_missing_approval(self):
        with self.assertRaises(SystemExit):
            cli.main(["install", "--home", str(self.home)])


if __name__ == "__main__":
    unittest.main()
