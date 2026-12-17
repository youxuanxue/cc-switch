import dataclasses
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from cargo_boundary import configuration, dispatch, invocation, plan, state, targets
from test_cargo_boundary import BOOT, CONTAINER, VOLUME, fixture


class ConfigFixture(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.state_root, self.identity, self.store = fixture(self.root)
        self.workspace = Path(self.identity["workspace"])
        self.cargo_home = self.root / "cargo-home"
        self.cargo_home.mkdir()
        self.global_config = self.cargo_home / "config.toml"
        self.include = self.state_root / "cargo-default.toml"
        self.blocked = self.state_root / "blocked"
        self.blocked.write_text("host-clean default refusal\n")
        self.blocked.chmod(0o600)
        self.include.write_text('[build]\ntarget-dir=' + json.dumps(str(self.blocked / "target"))
                                + '\nbuild-dir=' + json.dumps(str(self.blocked / "target")) + '\n')
        self.global_config.write_text("include = [" + json.dumps(str(self.include)) + "]\n")
        self.configs = configuration.ConfigPolicy(self.cargo_home, self.global_config, self.include, self.blocked)
        self.env = {key: value for key, value in os.environ.items()
                    if key not in configuration.ENVIRONMENT_OVERRIDES
                    and not key.startswith(("CARGO_", "HOST_CLEAN_CARGO_"))}
        self.env["CARGO_HOME"] = str(self.cargo_home)

    def project_config(self, content):
        directory = self.workspace / ".cargo"
        directory.mkdir(exist_ok=True)
        path = directory / "config.toml"
        path.write_text(content)
        return path


class ConfigurationTests(ConfigFixture):
    def test_builtin_aliases_preserve_arguments_and_help_cannot_launch_plugin(self):
        for alias, command in invocation.BUILTIN_ALIASES.items():
            parsed = invocation.classify([alias, "--offline"])
            self.assertEqual(parsed.command, command)
            self.assertEqual(parsed.arguments, (alias, "--offline"))
        self.assertEqual(invocation.classify(["help", "build"]).mode, "read-only")
        for arguments in (["help", "tauri"], ["help", "custom"], ["help", "build", "custom"]):
            with self.subTest(arguments=arguments), self.assertRaises(state.BoundaryError):
                invocation.classify(arguments)

    def test_defaults_and_existing_registry_and_linker_settings_are_preserved(self):
        with self.global_config.open("a") as stream:
            stream.write('[net]\noffline = true\n[source.crates-io]\nregistry = "https://example.invalid"\n')
        self.project_config('[target.aarch64-unknown-linux-gnu]\nlinker="aarch64-linux-gnu-gcc"\nar="ar"\n')
        original = self.global_config.read_bytes()
        snapshot = self.configs.check(self.workspace, self.env)
        self.assertEqual(self.global_config.read_bytes(), original)
        self.assertEqual(snapshot[str(self.include)], configuration.read_config(self.include)[0]["sha256"])
        self.assertNotIn("example.invalid", json.dumps(snapshot))

    def test_env_table_is_detected_by_readiness_and_refused_by_dispatch(self):
        path = self.project_config('[env]\nCARGO_TARGET_DIR={value="secret-output",force=true}\n')
        self.assertIn("env", plan.inspect_config(path)["review_keys"])
        with self.assertRaisesRegex(state.BoundaryError, "config-override"):
            self.configs.check(self.workspace, self.env)

    def test_linker_only_readiness_agrees_with_runtime_without_authorizing_install(self):
        path = self.project_config(
            '[target.aarch64-unknown-linux-gnu]\nlinker="private-linker"\nar="private-ar"\n'
        )
        before = path.read_bytes()
        self.configs.check(self.workspace, self.env)
        report = plan.build_plan(self.root, [self.workspace], {})
        self.assertEqual(plan.inspect_config(path)["review_keys"], [])
        self.assertNotIn("cargo-config-needs-review", report["blockers"])
        self.assertEqual(report["blockers"], ["shared-devcache-unverified"])
        self.assertFalse(report["apply_available"])
        self.assertIsNone(report["plan_id"])
        self.assertNotIn("private-linker", json.dumps(report))
        self.assertEqual(path.read_bytes(), before)

    def test_target_commands_and_invalid_tables_remain_blocked_by_both_checks(self):
        for content in (
            '[target.aarch64-unknown-linux-gnu]\nrunner="private-command"\n',
            '[target.aarch64-unknown-linux-gnu]\nrustflags=["private-flag"]\n',
            '[target.aarch64-unknown-linux-gnu]\nfuture-command="private-command"\n',
            'target="private-invalid-table"\n',
            '[target]\naarch64-unknown-linux-gnu="private-invalid-settings"\n',
        ):
            with self.subTest(content=content):
                path = self.project_config(content)
                report = plan.inspect_config(path)
                self.assertIn("target", report["review_keys"])
                self.assertNotIn("private-", json.dumps(report))
                with self.assertRaisesRegex(state.BoundaryError, "target-command-not-qualified"):
                    self.configs.check(self.workspace, self.env)

    def test_persistent_output_command_and_include_overrides_are_refused(self):
        for content in ('[build]\ntarget-dir="/outside"\n', '[build]\nbuild-dir="/outside"\n',
                        '[build]\nrustc="/wrapper"\n', '[build]\nrustdocflags=["--output=/outside"]\n',
                        '[build]\nartifact-dir="/outside"\n', '[build]\nfuture-output="/outside"\n',
                        'include=["unreviewed.toml"]\n', '[alias]\nx="!unreviewed"\n',
                        '[target.aarch64-apple-darwin]\nrunner="detached-script"\n',
                        '[unstable]\nfoo=true\n'):
            self.project_config(content)
            with self.subTest(content=content), self.assertRaises(state.BoundaryError):
                self.configs.check(self.workspace, self.env)

    def test_env_output_alias_flags_and_nested_tokens_are_refused(self):
        for name in (*configuration.ENVIRONMENT_OVERRIDES, "CARGO_ALIAS_X", "CARGO_TARGET_A_RUNNER",
                     "CARGO_UNSTABLE_BUILD_DIR", "HOST_CLEAN_CARGO_TASK", "CARGO_HOME"):
            with self.subTest(name=name), self.assertRaises(state.BoundaryError):
                self.configs.check(self.workspace, dict(self.env, **{name: "outside"}))

    def test_missing_or_directory_sentinel_cannot_be_repaired_at_runtime(self):
        self.blocked.unlink()
        with self.assertRaises(OSError):
            self.configs.check(self.workspace, self.env)
        self.blocked.mkdir()
        with self.assertRaises(state.BoundaryError):
            self.configs.check(self.workspace, self.env)
        self.assertEqual(list(self.blocked.iterdir()), [])

    def test_shadow_global_config_and_changed_include_are_refused(self):
        shadow = self.cargo_home / "config"
        shadow.write_text("")
        with self.assertRaisesRegex(state.BoundaryError, "ambiguous-global"):
            self.configs.check(self.workspace, self.env)
        shadow.unlink()
        self.include.write_text('[build]\ntarget-dir="/outside"\n')
        with self.assertRaisesRegex(state.BoundaryError, "managed-default-changed"):
            self.configs.check(self.workspace, self.env)

    def test_outside_cwd_still_checks_workspace_conflicts(self):
        self.project_config('[build]\ntarget-dir="/outside"\n')
        self.configs.check(self.root, self.env)
        with self.assertRaises(state.BoundaryError):
            self.configs.check(self.root, self.env, workspace=self.workspace)

    def test_linked_config_and_unknown_parser_fail_closed(self):
        self.project_config("").unlink()
        (self.workspace / ".cargo/config.toml").symlink_to(self.include)
        with self.assertRaises(state.BoundaryError):
            self.configs.check(self.workspace, self.env)
        with patch.object(configuration, "tomllib", None):
            with self.assertRaisesRegex(state.BoundaryError, "toml-parser-unavailable"):
                self.configs.check(self.root, self.env)


class NativeDispatchTests(ConfigFixture):
    def setUp(self):
        super().setUp()
        cargo = Path.home() / ".cargo/bin/cargo"
        rustup = Path.home() / ".cargo/bin/rustup"
        if not cargo.is_file() or not rustup.is_file():
            self.skipTest("native Rust toolchain unavailable")
        result = subprocess.run([str(rustup), "which", "cargo"], cwd=self.root, env=self.env,
                                capture_output=True, text=True, check=True)
        binary = Path(result.stdout.strip()).resolve()
        self.toolchains = dispatch.Toolchains(cargo, rustup, dispatch.binary_digest(rustup),
                                             ((str(binary), dispatch.binary_digest(binary)),))
        self.policy = dispatch.DispatchPolicy(self.configs, self.toolchains, self.state_root,
                                              self.store.mount, VOLUME, CONTAINER)
        (self.workspace / "src").mkdir()
        (self.workspace / "src/main.rs").write_text('fn main() { println!("bounded"); }\n')
        (self.workspace / "Cargo.toml").write_text('[package]\nname="dispatch-test"\nversion="0.1.0"\nedition="2021"\n')
        self.manifest = str(self.workspace / "Cargo.toml")
        patcher = patch.object(targets, "verify_volume")
        self.volume = patcher.start()
        self.addCleanup(patcher.stop)
        patcher = patch.object(state, "boot_identity", return_value=BOOT)
        patcher.start()
        self.addCleanup(patcher.stop)

    def call(self, *arguments, cwd=None, env=None):
        return dispatch.dispatch(self.policy, list(arguments), cwd=cwd or self.root,
                                 env=self.env if env is None else env)

    def test_real_build_clean_rebuild_does_not_remove_boundary(self):
        arguments = ["--offline", "--manifest-path", self.manifest]
        self.assertEqual(self.call("b", *arguments), 0)
        binary = self.store.target / "debug/dispatch-test"
        self.assertEqual(subprocess.check_output([str(binary)], text=True).strip(), "bounded")
        self.assertFalse((self.workspace / "target").exists())
        self.assertEqual(self.call("clean", *arguments), 0)
        self.assertFalse(binary.exists())
        self.assertEqual(self.call("build", *arguments), 0)
        self.assertEqual(subprocess.check_output([str(binary)], text=True).strip(), "bounded")
        with state.WorkspaceState(self.state_root, self.identity) as owned:
            self.assertEqual(owned.records(), [])

    def test_raw_cargo_remains_blocked_after_native_clean(self):
        command = [str(self.toolchains.launcher), "build", "--offline", "--manifest-path", self.manifest]
        failed = subprocess.run(command, cwd=self.root, env=self.env, capture_output=True)
        self.assertNotEqual(failed.returncode, 0)
        self.assertEqual(self.call("clean", "--manifest-path", self.manifest), 0)
        failed = subprocess.run(command, cwd=self.root, env=self.env, capture_output=True)
        self.assertNotEqual(failed.returncode, 0)
        self.assertFalse((self.workspace / "target").exists())
        self.assertTrue(self.blocked.is_file())

    def test_cargo_clean_package_selection_not_broadened_to_all_outputs(self):
        self.assertEqual(self.call("build", "--manifest-path", self.manifest), 0)
        keep = self.store.target / "operator-marker"
        keep.write_text("not-selected-by-cargo")
        self.assertEqual(self.call("clean", "--package", "dispatch-test", "--manifest-path", self.manifest), 0)
        self.assertEqual(keep.read_text(), "not-selected-by-cargo")
        self.assertFalse((self.store.target / "debug/dispatch-test").exists())

    def test_clean_busy_and_orphan_are_refused_before_native_deletion(self):
        self.assertEqual(self.call("build", "--manifest-path", self.manifest), 0)
        with state.WorkspaceState(self.state_root, self.identity) as owned:
            with owned.activity():
                with self.assertRaisesRegex(state.BoundaryError, "workspace-busy"):
                    self.call("clean", "--manifest-path", self.manifest)
                owned.start()
            with self.assertRaisesRegex(state.BoundaryError, "unfinished-task"):
                self.call("clean", "--manifest-path", self.manifest)
        self.assertEqual(subprocess.check_output([str(self.store.target / "debug/dispatch-test")], text=True).strip(), "bounded")

    def test_conflicting_target_and_nested_clean_do_not_mutate(self):
        legacy = self.workspace / "target"
        legacy.mkdir()
        (legacy / "keep").write_text("keep")
        with self.assertRaisesRegex(state.BoundaryError, "foreign-target-preserved"):
            self.call("build", "--manifest-path", self.manifest)
        self.assertEqual((legacy / "keep").read_text(), "keep")
        with self.assertRaisesRegex(state.BoundaryError, "nested-task"):
            self.call("clean", env=dict(self.env, HOST_CLEAN_CARGO_TASK="not-a-lock"))

    def test_config_changed_after_prepare_prevents_spawn_and_retires_record(self):
        real_prepare = targets.TargetStore.prepare

        def change(store):
            result = real_prepare(store)
            with self.global_config.open("a") as stream:
                stream.write("\n[net]\noffline=true\n")
            return result

        with patch.object(targets.TargetStore, "prepare", change):
            with self.assertRaisesRegex(state.BoundaryError, "config-changed-during-prepare"):
                self.call("build", "--manifest-path", self.manifest)
        with state.WorkspaceState(self.state_root, self.identity) as owned:
            self.assertEqual(owned.records(), [])
        self.assertFalse((self.store.target / "debug/dispatch-test").exists())

    def test_unqualified_toolchain_refuses_before_workspace_output(self):
        unknown = dataclasses.replace(self.toolchains, qualified_binaries=())
        self.policy = dataclasses.replace(self.policy, toolchains=unknown)
        with self.assertRaisesRegex(state.BoundaryError, "toolchain-not-qualified"):
            self.call("build", "--manifest-path", self.manifest)
        self.assertFalse(self.store.target.exists())

    def test_explicit_native_toolchain_selector_is_preserved(self):
        binary = Path(self.toolchains.qualified_binaries[0][0])
        selector = "+" + binary.parents[1].name
        self.assertEqual(self.call(selector, "build", "--offline", "--manifest-path", self.manifest), 0)
        self.assertEqual(subprocess.check_output([str(self.store.target / "debug/dispatch-test")], text=True).strip(), "bounded")

    def test_missing_volume_preserves_source_and_does_not_fall_back(self):
        self.volume.side_effect = state.BoundaryError("cache-volume-unavailable-or-changed")
        with self.assertRaisesRegex(state.BoundaryError, "volume-unavailable"):
            self.call("build", "--manifest-path", self.manifest)
        self.assertFalse((self.workspace / "target").exists())
        (self.workspace / "src/main.rs").write_text("editing-still-works")
        self.assertEqual((self.workspace / "src/main.rs").read_text(), "editing-still-works")

    def test_doc_open_is_refused_as_detached_consumer(self):
        with self.assertRaisesRegex(state.BoundaryError, "detached-doc"):
            self.call("doc", "--open", "--manifest-path", self.manifest)

    def test_version_is_available_without_mount_or_workspace_state(self):
        self.volume.side_effect = state.BoundaryError("offline")
        self.policy = dataclasses.replace(self.policy, state_root=self.root / "missing-state")
        self.assertEqual(self.call("--version"), 0)
        self.volume.assert_not_called()
        self.assertFalse(self.store.target.exists())


if __name__ == "__main__":
    unittest.main()
