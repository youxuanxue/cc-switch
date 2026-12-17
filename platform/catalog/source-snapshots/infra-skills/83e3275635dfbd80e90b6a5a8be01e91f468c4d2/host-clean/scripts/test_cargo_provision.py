import dataclasses
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from cargo_boundary import configuration, dispatch, install, provision, state, targets
from test_cargo_boundary import BOOT, CONTAINER, VOLUME


class WorkspaceProvisionFixture(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.home = self.root / "home"
        self.home.mkdir(mode=0o700)
        self.mount = self.root / "volume"
        self.mount.mkdir(mode=0o700)
        self.workspace = self.home / "source"
        self.workspace.mkdir()
        self.state_root = self.home / state.STATE_RELATIVE
        self.config = install.build_config_plan(self.home)
        install.apply_config(self.config, approval=self.config.plan_id)
        patcher = patch.object(targets, "verify_volume")
        self.volume = patcher.start()
        self.addCleanup(patcher.stop)
        patcher = patch.object(state, "boot_identity", return_value=BOOT)
        patcher.start()
        self.addCleanup(patcher.stop)

    def plan(self):
        return provision.build_workspace_plan(self.state_root, self.mount, self.workspace, VOLUME, CONTAINER)

    def snapshot(self):
        return {str(path.relative_to(self.root)): (path.lstat().st_ino, path.lstat().st_mode,
                                                  path.read_bytes() if path.is_file() else None)
                for path in self.root.rglob("*")}


class WorkspaceProvisionTests(WorkspaceProvisionFixture):
    def test_read_only_plan_and_wrong_approval_do_not_write(self):
        before = self.snapshot()
        plan = self.plan()
        self.assertEqual(plan, self.plan())
        with self.assertRaisesRegex(state.BoundaryError, "approval-mismatch"):
            provision.apply_workspace(plan, approval="wrong")
        self.assertEqual(self.snapshot(), before)

    def test_provisioned_state_supports_real_dispatch_build_clean_rebuild(self):
        cargo, rustup = Path.home() / ".cargo/bin/cargo", Path.home() / ".cargo/bin/rustup"
        if not cargo.is_file() or not rustup.is_file():
            self.skipTest("native Rust toolchain unavailable")
        env = {key: value for key, value in os.environ.items()
               if key not in configuration.ENVIRONMENT_OVERRIDES
               and not key.startswith(("CARGO_", "HOST_CLEAN_CARGO_"))}
        env["CARGO_HOME"] = str(self.home / ".cargo")
        binary = Path(subprocess.check_output([str(rustup), "which", "cargo"], env=env,
                                             cwd=self.workspace, text=True).strip()).resolve()
        (self.workspace / "src").mkdir()
        (self.workspace / "src/main.rs").write_text('fn main() { println!("provisioned"); }\n')
        (self.workspace / "Cargo.toml").write_text('[package]\nname="provision-test"\nversion="0.1.0"\nedition="2021"\n')
        plan = self.plan()
        result = provision.apply_workspace(plan, approval=plan.plan_id)
        self.assertEqual(result["status"], "provisioned")
        self.assertFalse((plan.target_parent / "target").exists())
        policy = dispatch.DispatchPolicy(
            configuration.ConfigPolicy(self.home / ".cargo", self.config.config,
                                       self.state_root / "cargo-default.toml", self.state_root / "blocked"),
            dispatch.Toolchains(cargo, rustup, dispatch.binary_digest(rustup),
                                ((str(binary), dispatch.binary_digest(binary)),)),
            self.state_root, self.mount, VOLUME, CONTAINER)
        lock_inode = (plan.entry / "activity.lock").stat().st_ino
        for command in ("build", "clean", "build"):
            self.assertEqual(dispatch.dispatch(policy, [command, "--offline", "--manifest-path", "source/Cargo.toml"],
                                               cwd=self.home, env=env), 0)
        self.assertEqual(subprocess.check_output([str(plan.target_parent / "target/debug/provision-test")],
                                                text=True).strip(), "provisioned")
        self.assertEqual((plan.entry / "activity.lock").stat().st_ino, lock_inode)
        with state.WorkspaceState(self.state_root, plan.identity) as owned:
            self.assertEqual(owned.records(), [])
        self.assertFalse((self.workspace / "target").exists())

    def test_plan_drift_and_implementation_drift_refuse_without_writes(self):
        plan = self.plan()
        changed = dataclasses.replace(plan, implementation="0" * 64)
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "plan-changed"):
            provision.apply_workspace(changed, approval=changed.plan_id)
        self.assertEqual(self.snapshot(), before)
        self.workspace.rename(self.home / "old-source")
        self.workspace.mkdir()
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "plan-changed"):
            provision.apply_workspace(plan, approval=plan.plan_id)
        self.assertEqual(self.snapshot(), before)

    def test_foreign_target_is_preserved(self):
        plan = self.plan()
        (self.workspace / "target").mkdir()
        (self.workspace / "target/keep").write_text("operator-output")
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "existing-state-preserved"):
            provision.apply_workspace(plan, approval=plan.plan_id)
        self.assertEqual(self.snapshot(), before)

    def test_late_ownership_directory_is_preserved(self):
        plan = self.plan()
        plan.target_parent.mkdir(parents=True, mode=0o700)
        (plan.target_parent / "keep").write_text("foreign")
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "existing-state-preserved"):
            provision.apply_workspace(plan, approval=plan.plan_id)
        self.assertEqual(self.snapshot(), before)

    def test_changed_intent_is_not_overwritten_as_ready(self):
        plan = self.plan()
        original = provision.atomic_file

        def change_intent(path, *args):
            original(path, *args)
            if path == plan.entry / "workspace.json":
                plan.journal.write_text("operator-change")

        with patch.object(provision, "atomic_file", side_effect=change_intent):
            with self.assertRaisesRegex(state.BoundaryError, "file-drift"):
                provision.apply_workspace(plan, approval=plan.plan_id)
        self.assertEqual(plan.journal.read_text(), "operator-change")

    def test_replaced_installer_lock_invalidates_plan(self):
        plan = self.plan()
        lock = self.state_root / "config-install.lock"
        lock.rename(self.state_root / "held-old-lock")
        lock.touch(mode=0o600)
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "plan-changed"):
            provision.apply_workspace(plan, approval=plan.plan_id)
        self.assertEqual(self.snapshot(), before)

    def test_linked_ancestor_and_target_parent_are_not_adopted(self):
        plan = self.plan()
        outside = self.root / "outside"
        outside.mkdir()
        (self.mount / "cargo").symlink_to(outside)
        with self.assertRaises((state.BoundaryError, OSError)):
            provision.apply_workspace(plan, approval=plan.plan_id)
        self.assertEqual(list(outside.iterdir()), [])
        self.assertFalse(plan.entry.exists())

    def test_volume_failure_before_apply_does_not_write(self):
        plan = self.plan()
        self.volume.side_effect = state.BoundaryError("offline")
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "offline"):
            provision.apply_workspace(plan, approval=plan.plan_id)
        self.assertEqual(self.snapshot(), before)

    def test_overlapping_cache_state_and_source_roots_are_refused(self):
        before = self.snapshot()
        for state_root, mount, workspace in (
            (self.state_root, self.state_root, self.workspace),
            (self.state_root, self.home, self.workspace),
            (self.state_root, self.mount, self.home),
        ):
            with self.subTest(mount=mount, workspace=workspace):
                with self.assertRaisesRegex(state.BoundaryError, "overlapping-roots"):
                    provision.build_workspace_plan(state_root, mount, workspace, VOLUME, CONTAINER)
        self.assertEqual(self.snapshot(), before)

    def test_missing_mount_after_intent_is_not_recreated(self):
        plan = self.plan()
        original = provision.atomic_file

        def detach(path, *args):
            original(path, *args)
            if path == plan.journal:
                self.mount.rename(self.root / "detached-volume")

        with patch.object(provision, "atomic_file", side_effect=detach):
            with self.assertRaises(OSError):
                provision.apply_workspace(plan, approval=plan.plan_id)
        self.assertFalse(self.mount.exists())
        self.assertFalse(plan.entry.exists())
        self.assertEqual(list((self.root / "detached-volume").iterdir()), [])

    def test_interrupted_writes_never_adopt_partial_state_on_retry(self):
        plan = self.plan()
        original = provision.atomic_file

        def interrupt(path, *args):
            original(path, *args)
            if path == plan.target_parent / "workspace.json":
                raise OSError("interrupted")

        with patch.object(provision, "atomic_file", side_effect=interrupt):
            with self.assertRaisesRegex(OSError, "interrupted"):
                provision.apply_workspace(plan, approval=plan.plan_id)
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "existing-state-preserved"):
            provision.apply_workspace(plan, approval=plan.plan_id)
        with self.assertRaisesRegex(state.BoundaryError, "existing-state-preserved"):
            self.plan()
        self.assertEqual(self.snapshot(), before)
        self.assertFalse(plan.entry.exists())

    def test_completed_state_cannot_recreate_deleted_locks_or_records(self):
        plan = self.plan()
        provision.apply_workspace(plan, approval=plan.plan_id)
        (plan.entry / "tasks").rmdir()
        (plan.entry / "activity.lock").unlink()
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "existing-state-preserved"):
            provision.apply_workspace(plan, approval=plan.plan_id)
        with self.assertRaisesRegex(state.BoundaryError, "existing-state-preserved"):
            self.plan()
        self.assertEqual(self.snapshot(), before)

    def test_install_lock_and_activation_gate_prevent_writes(self):
        plan = self.plan()
        before = self.snapshot()
        with install.install_lock(self.state_root), self.assertRaises(BlockingIOError):
            provision.apply_workspace(plan, approval=plan.plan_id)
        self.assertEqual(self.snapshot(), before)
        (self.state_root / "installation.json").write_text("unknown-marker")
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "after-activation-refused"):
            provision.apply_workspace(plan, approval=plan.plan_id)
        self.assertEqual(self.snapshot(), before)

    def test_missing_install_lock_is_not_recreated_with_provisioning_footprint(self):
        plan = self.plan()
        provision.apply_workspace(plan, approval=plan.plan_id)
        lock = self.state_root / "config-install.lock"
        lock.unlink()
        with self.assertRaisesRegex(state.BoundaryError, "lock-missing"), install.install_lock(self.state_root):
            self.fail("lost installer lock was recreated")
        self.assertFalse(lock.exists())

    def test_existing_only_install_lock_never_creates_root_or_lock(self):
        missing = self.root / "missing-state"
        before = self.snapshot()
        with self.assertRaises(OSError), install.install_lock(missing, require_existing=True):
            self.fail("missing state was recreated")
        self.assertEqual(self.snapshot(), before)
        missing.mkdir(mode=0o700)
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "lock-missing"):
            with install.install_lock(missing, require_existing=True):
                self.fail("missing lock was recreated")
        self.assertEqual(self.snapshot(), before)

    def test_second_workspace_keeps_existing_task_and_lock_identity(self):
        first = self.plan()
        provision.apply_workspace(first, approval=first.plan_id)
        self.workspace = self.home / "second-source"
        self.workspace.mkdir()
        with state.WorkspaceState(self.state_root, first.identity) as owned, owned.activity():
            record = owned.start()
            inode = (first.entry / "activity.lock").stat().st_ino
            second = self.plan()
            provision.apply_workspace(second, approval=second.plan_id)
            self.assertEqual(owned.records(), [record])
            self.assertEqual((first.entry / "activity.lock").stat().st_ino, inode)
            with state.WorkspaceState(self.state_root, second.identity) as other, other.activity():
                self.assertEqual(other.records(), [])
                self.assertNotEqual(other.path, owned.path)


class NativeInvocationProvisionTests(WorkspaceProvisionFixture):
    def setUp(self):
        super().setUp()
        cargo, rustup = Path.home() / ".cargo/bin/cargo", Path.home() / ".cargo/bin/rustup"
        if not cargo.is_file() or not rustup.is_file():
            self.skipTest("native Rust toolchain unavailable")
        self.env = {key: value for key, value in os.environ.items()
                    if key not in configuration.ENVIRONMENT_OVERRIDES
                    and not key.startswith(("CARGO_", "HOST_CLEAN_CARGO_"))}
        self.env["CARGO_HOME"] = str(self.home / ".cargo")
        self.env["PROVISION_TEST_SECRET"] = "private-environment-value"
        binary = Path(subprocess.check_output([str(rustup), "which", "cargo"], env=self.env,
                                             cwd=self.workspace, text=True).strip()).resolve()
        self.selector = "+" + binary.parents[1].name
        self.policy = dispatch.DispatchPolicy(
            configuration.ConfigPolicy(self.home / ".cargo", self.config.config,
                                       self.state_root / "cargo-default.toml", self.state_root / "blocked"),
            dispatch.Toolchains(cargo, rustup, dispatch.binary_digest(rustup),
                                ((str(binary), dispatch.binary_digest(binary)),)),
            self.state_root, self.mount, VOLUME, CONTAINER)
        self.member = self.workspace / "member"
        (self.member / "src").mkdir(parents=True)
        (self.member / "src/main.rs").write_text('fn main() { println!("resolved-workspace"); }\n')
        self.manifest = self.member / "Cargo.toml"
        self.manifest.write_text('[package]\nname="resolved-test"\nversion="0.1.0"\nedition="2021"\n')
        (self.workspace / "Cargo.toml").write_text('[workspace]\nmembers=["member"]\nresolver="2"\n')
        self.arguments = [self.selector, "build", "--offline", "--manifest-path", "source/member/Cargo.toml"]

    def invocation_plan(self):
        return provision.build_invocation_plan(self.policy, self.arguments, cwd=self.home, env=self.env)

    def apply(self, plan, **kwargs):
        return provision.apply_invocation_plan(plan, self.policy, self.arguments, cwd=self.home,
                                               env=self.env, approval=kwargs.get("approval", plan.plan_id))

    def test_native_member_resolution_provisions_parent_and_dispatch_builds(self):
        before = self.snapshot()
        plan = self.invocation_plan()
        self.assertEqual(plan.workspace, self.workspace)
        self.assertEqual(self.snapshot(), before)
        self.assertNotIn("private-environment-value", json.dumps(plan.payload()))
        self.assertEqual(self.apply(plan)["plan_id"], plan.plan_id)
        self.assertNotIn("private-environment-value", plan.journal.read_text())
        self.assertEqual(dispatch.dispatch(self.policy, self.arguments, cwd=self.home, env=self.env), 0)
        self.assertEqual(subprocess.check_output([str(plan.target_parent / "target/debug/resolved-test")],
                                                text=True).strip(), "resolved-workspace")
        self.assertFalse((self.member / "target").exists())
        self.assertFalse((self.workspace / "target").exists())

    def test_wrong_approval_does_not_execute_resolution_or_write(self):
        plan = self.invocation_plan()
        before = self.snapshot()
        with patch.object(provision, "resolve_context") as resolve:
            with self.assertRaisesRegex(state.BoundaryError, "approval-mismatch"):
                self.apply(plan, approval="wrong")
            resolve.assert_not_called()
        self.assertEqual(self.snapshot(), before)

    def test_changed_native_workspace_invalidates_old_plan(self):
        plan = self.invocation_plan()
        with self.manifest.open("a") as stream:
            stream.write("\n[workspace]\n")
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "resolution-changed"):
            self.apply(plan)
        self.assertEqual(self.snapshot(), before)
        self.assertEqual(self.invocation_plan().workspace, self.member)

    def test_changed_config_or_environment_refuses_before_writes(self):
        plan = self.invocation_plan()
        self.env["PROVISION_TEST_SECRET"] = "changed-private-value"
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "resolution-changed"):
            self.apply(plan)
        self.assertEqual(self.snapshot(), before)
        plan = self.invocation_plan()
        with self.config.config.open("a") as stream:
            stream.write("\n[net]\noffline=true\n")
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "resolution-changed"):
            self.apply(plan)
        self.assertEqual(self.snapshot(), before)

    def test_changed_arguments_are_bound_without_persisting_values(self):
        plan = self.invocation_plan()
        self.arguments = [self.selector, "run", "--manifest-path", "source/member/Cargo.toml",
                          "--", "private-program-argument"]
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "resolution-changed"):
            self.apply(plan)
        changed = self.invocation_plan()
        self.assertNotEqual(changed.plan_id, plan.plan_id)
        self.assertNotIn("private-program-argument", json.dumps(changed.payload()))
        self.assertEqual(self.snapshot(), before)

    def test_conflicting_config_plugin_override_and_readonly_cannot_provision(self):
        before = self.snapshot()
        for arguments in (["--version"], ["tauri", "build"], ["doc", "--open"],
                          ["build", "--target-dir", "/outside"]):
            with self.subTest(arguments=arguments), self.assertRaises(state.BoundaryError):
                provision.build_invocation_plan(self.policy, arguments, cwd=self.home, env=self.env)
        with self.assertRaises(state.BoundaryError):
            provision.build_invocation_plan(self.policy, self.arguments, cwd=self.home,
                                            env=dict(self.env, CARGO_TARGET_DIR="/outside"))
        self.assertEqual(self.snapshot(), before)
        (self.workspace / ".cargo").mkdir()
        (self.workspace / ".cargo/config.toml").write_text('[build]\ntarget-dir="private-output"\n')
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "config-override"):
            self.invocation_plan()
        self.assertEqual(self.snapshot(), before)

    def test_unqualified_toolchain_fails_before_initialization(self):
        plan = self.invocation_plan()
        self.policy = dataclasses.replace(self.policy, toolchains=dataclasses.replace(
            self.policy.toolchains, qualified_binaries=()))
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "toolchain-not-qualified"):
            self.apply(plan)
        self.assertEqual(self.snapshot(), before)

    def test_config_change_during_initialization_never_publishes_ready(self):
        plan = self.invocation_plan()
        original = provision.atomic_file

        def change(path, *args):
            original(path, *args)
            if path == plan.entry / "workspace.json":
                with self.config.config.open("a") as stream:
                    stream.write("\n[net]\noffline=true\n")

        with patch.object(provision, "atomic_file", side_effect=change):
            with self.assertRaisesRegex(state.BoundaryError, "resolution-changed"):
                self.apply(plan)
        self.assertEqual(json.loads(plan.journal.read_text())["stage"], "preparing")
        self.assertFalse((plan.target_parent / "target").exists())

    def test_bound_plan_cannot_bypass_resolution_via_layout_stage(self):
        plan = self.invocation_plan()
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "use-invocation-entry"):
            provision.apply_workspace(plan, approval=plan.plan_id)
        self.assertEqual(self.snapshot(), before)

    def test_resolution_binding_cannot_be_transplanted_to_another_workspace(self):
        plan = self.invocation_plan()
        foreign = provision.build_workspace_plan(self.state_root, self.mount, self.member, VOLUME, CONTAINER)
        foreign = dataclasses.replace(foreign, resolution_digest=plan.resolution_digest)
        before = self.snapshot()
        with self.assertRaisesRegex(state.BoundaryError, "policy-mismatch"):
            self.apply(foreign)
        self.assertEqual(self.snapshot(), before)


if __name__ == "__main__":
    unittest.main()
