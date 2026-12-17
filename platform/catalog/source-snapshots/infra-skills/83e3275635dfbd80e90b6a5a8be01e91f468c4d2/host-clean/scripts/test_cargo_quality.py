"""Real formatter/linter behavior through installed policy and the task owner."""
import dataclasses
from pathlib import Path
import unittest
from unittest.mock import patch

from cargo_boundary import dispatch, invocation, loader, qualification, repair, state, targets
from test_cargo_repair import RepairFixture


class QualityArgumentTests(unittest.TestCase):
    def test_clippy_accepts_lint_levels_but_rejects_compiler_outputs(self):
        for arguments in (["-D", "warnings"], ["-Dclippy::eq_op", "--allow=dead_code"],
                          ["--force-warn", "clippy::all", "--cap-lints=warn"]):
            parsed = invocation.classify(["clippy", "--", *arguments])
            self.assertEqual(parsed.command, "clippy")
        for arguments in (["-o", "/outside"], ["--out-dir=/outside"], ["--emit=llvm-ir"],
                          ["-C", "incremental=/outside"], ["@flags"], ["-D"], ["-D", "--out-dir"]):
            with self.subTest(arguments=arguments), self.assertRaisesRegex(state.BoundaryError, "compiler-argument"):
                invocation.classify(["clippy", "--", *arguments])
        for command in ("fmt", "clippy"):
            with self.subTest(command=command), self.assertRaisesRegex(state.BoundaryError, "output-or-config"):
                invocation.classify([command, "--config=build.target-dir='/outside'"])
        with self.assertRaisesRegex(state.BoundaryError, "argument-separator"):
            invocation.classify(["fmt", "--", "--config-path", "/outside"])

    def test_component_receipt_must_attest_success_and_known_cargo(self):
        core = {"toolchains": {"binaries": [["/native/cargo", "a" * 64]]}}
        self.assertEqual(loader.qualified_quality_tools(core, {"toolchains": [{"cargo": "/native/cargo"}]}), ())
        components = dict.fromkeys(set().union(*invocation.QUALITY_COMPONENTS.values()), "b" * 64)
        item = {"cargo": "/native/cargo", "cargo_sha256": "a" * 64, "quality_tools": components}
        with self.assertRaisesRegex(state.BoundaryError, "receipt-invalid"):
            loader.qualified_quality_tools(core, {"toolchains": [item]})
        item.update(cargo="/foreign/cargo", checks={"fmt": True, "clippy": True})
        with self.assertRaisesRegex(state.BoundaryError, "receipt-invalid"):
            loader.qualified_quality_tools(core, {"toolchains": [item]})


class QualityRepairTests(RepairFixture):
    def receipts(self, home, core, projects, **kwargs):
        receipts = super().receipts(home, core, projects, **kwargs)
        receipts.update(qualification.qualify_capabilities(home, core, verify=False))
        return receipts

    def quality_call(self, *args, env=None):
        current = loader.read_state(self.root / "installation.json")
        runtime = self.root / "runtimes" / current["policy"]["core"]["runtime_digest"]
        return loader.run_installed(self.home, list(args), runtime_root=runtime,
                                    cwd=self.home, env=self.env if env is None else env)

    def test_installed_fmt_clippy_test_survive_repair_without_path_plugins_or_output_spill(self):
        # Historical evidence enables existing builds, but cannot enable plugins.
        with self.assertRaisesRegex(state.BoundaryError, "quality-command-not-qualified"):
            self.quality_call("fmt", "--manifest-path", str(self.workspace / "Cargo.toml"))
        (self.workspace / "target").symlink_to(self.output / "target")
        locks = {str(p): repair.fingerprint(p) for p in self.owner.glob("*.lock")}
        p = self.make_plan()
        self.apply(p)
        manifest = ["--manifest-path", str(self.workspace / "Cargo.toml")]
        selector = "+" + Path(self.core["toolchains"]["binaries"][0][0]).parents[1].name
        rogue = self.home / "rogue-path"
        rogue.mkdir()
        marker = self.home / "rogue-ran"
        for name in ("cargo", "cargo-fmt", "cargo-clippy", "rustc", "rustfmt", "clippy-driver"):
            path = rogue / name
            path.write_text('#!/bin/sh\ntouch "' + str(marker) + '"\nexit 97\n')
            path.chmod(0o700)
        env = dict(self.env, PATH=str(rogue) + ":" + self.env["PATH"])
        source = self.workspace / "src/main.rs"
        original = source.read_bytes()
        self.assertNotEqual(self.quality_call(selector, "fmt", "--check", *manifest, env=env), 0)
        self.assertEqual(source.read_bytes(), original)
        self.assertEqual(self.quality_call("fmt", *manifest, env=env), 0)
        self.assertEqual(self.quality_call(selector, "--quiet", "fmt", "--check", *manifest, env=env), 0)
        self.assertEqual(self.quality_call(selector, "clippy", *manifest, "--", "-D", "warnings", env=env), 0)
        source.write_text('fn main() { let _ = 1_i32 == 1_i32; }\n')
        self.assertNotEqual(self.quality_call("clippy", *manifest, "--", "-D", "clippy::eq_op", env=env), 0)
        source.write_bytes(original)
        self.assertEqual(self.quality_call("test", "--offline", *manifest), 0)
        self.assertFalse(marker.exists())
        self.assertEqual((self.workspace / "target").resolve(), self.output / "target")
        self.assertFalse((self.home / "target").exists())
        self.assertEqual({str(p): repair.fingerprint(p) for p in self.owner.glob("*.lock")}, locks)
        with state.WorkspaceState(self.root, self.identity) as owned:
            self.assertEqual(owned.records(), [])
        # A second same-volume update must work after a completed repair journal.
        next_plan = self.make_plan()
        self.assertEqual(self.apply(next_plan)["status"], "repaired")
        self.assertEqual(self.quality_call("fmt", *manifest), 0)
        self.assertEqual(self.quality_call("clippy", *manifest, "--", "-D", "warnings"), 0)

    def test_changed_components_refuse_before_apply_and_before_task_spawn(self):
        p = self.make_plan()
        real_digest = dispatch.binary_digest
        def drift(path):
            return "0" * 64 if path.name == "rustfmt" else real_digest(path)
        with patch.object(dispatch, "binary_digest", drift):
            with self.assertRaisesRegex(state.BoundaryError, "quality-component-changed"):
                self.apply(p)
        self.assertEqual(loader.read_state(self.root / "installation.json"), self.before)
        self.apply(p)
        policy = loader.load_installed(self.home)
        fmt = next(tool for tool in policy.quality_tools if tool.command == "fmt")
        context = dispatch.resolve_context(policy, ["fmt"], cwd=self.workspace, env=self.env)
        with patch.object(dispatch, "binary_digest", drift):
            with self.assertRaisesRegex(state.BoundaryError, "quality-component-changed"):
                context.revalidate(policy)
        bad = dataclasses.replace(fmt, binaries=((str(self.home / "cargo-fmt"), "0" * 64), *fmt.binaries[1:]))
        with self.assertRaisesRegex(state.BoundaryError, "quality-component-changed"):
            bad.check()
        # Drift between resolution and acquiring the activity lease cannot spawn a task.
        real_task = dispatch.run_task
        def changed(*args, **kwargs):
            with patch.object(dispatch, "binary_digest", drift):
                return real_task(*args, **kwargs)
        with patch.object(dispatch, "run_task", changed), \
                patch.object(state.WorkspaceState, "start", side_effect=AssertionError("premature task mutation")):
            with self.assertRaisesRegex(state.BoundaryError, "quality-component-changed"):
                dispatch.dispatch(policy, ["fmt"], cwd=self.workspace, env=self.env)
        with state.WorkspaceState(self.root, self.identity) as owned:
            self.assertEqual(owned.records(), [])
        self.assertFalse((self.output / "target").exists())

    def test_component_overrides_and_unavailable_volume_preserve_workspace(self):
        self.apply(self.make_plan())
        # Informational component calls do not need workspace outputs or the volume.
        with patch.object(targets, "verify_volume", side_effect=state.BoundaryError("volume-unavailable")):
            for command in (["help", "fmt"], ["clippy", "--version"]):
                self.assertEqual(self.quality_call(*command), 0)
        before = (self.workspace / "src/main.rs").read_bytes()
        for name in ("CARGO", "RUSTFMT", "CLIPPY_ARGS", "CLIPPY_CONF_DIR"):
            with self.subTest(name=name), self.assertRaisesRegex(state.BoundaryError, "environment-override"):
                self.quality_call("fmt", "--manifest-path", str(self.workspace / "Cargo.toml"),
                                  env=dict(self.env, **{name: "/outside"}))
        with patch.object(targets, "verify_volume", side_effect=state.BoundaryError("volume-unavailable")):
            with self.assertRaisesRegex(state.BoundaryError, "volume-unavailable"):
                self.quality_call("fmt", "--manifest-path", str(self.workspace / "Cargo.toml"))
        self.assertEqual((self.workspace / "src/main.rs").read_bytes(), before)
        self.assertFalse((self.output / "target").exists())


if __name__ == "__main__":
    unittest.main()
