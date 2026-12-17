import io
import json
import multiprocessing
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest.mock import patch

from cargo_boundary import invocation, plan, runtime, state, targets
import host_clean


BOOT = "0213b842-4d09-44de-bda6-666dd4369772"
NEXT_BOOT = "1213b842-4d09-44de-bda6-666dd4369772"
VOLUME = "674c8f12-fd5c-4158-8f86-5f75cf25b2cb"
CONTAINER = "5bcfa91c-cb5d-44b5-b231-0b15000e9f4d"


def write_private(path, value):
    path.write_text(json.dumps(value), encoding="utf-8")
    path.chmod(0o600)


def fixture(root):
    workspace = root / "source"
    workspace.mkdir()
    identity = state.workspace_identity(workspace, VOLUME)
    state_root = root / "state"
    entry = state_root / "workspaces" / identity["workspace_id"]
    entry.mkdir(parents=True, mode=0o700)
    (entry / "tasks").mkdir(mode=0o700)
    write_private(entry / "workspace.json", identity)
    for name in ("activity.lock", "journal.lock"):
        (entry / name).touch(mode=0o600)
    mount = root / "volume"
    output = mount / "cargo" / "targets" / identity["workspace_id"]
    output.mkdir(parents=True, mode=0o700)
    write_private(output / "workspace.json", identity)
    return state_root, identity, targets.TargetStore(mount, CONTAINER, identity)


def wait_for(predicate, timeout=10):
    deadline = time.monotonic() + timeout
    while not predicate():
        if time.monotonic() >= deadline:
            raise AssertionError("condition timed out")
        time.sleep(0.02)


def activity_worker(state_root, identity, ready, release, exclusive=False):
    with state.WorkspaceState(state_root, identity) as owned:
        with owned.activity(exclusive=exclusive):
            ready.set()
            if not release.wait(15):
                raise TimeoutError("test release timed out")


def task_worker(state_root, identity, mount, command, cwd, env):
    with patch.object(state, "boot_identity", return_value=BOOT), patch.object(targets, "verify_volume"):
        with state.WorkspaceState(state_root, identity) as owned:
            code = runtime.run_task(owned, targets.TargetStore(mount, CONTAINER, identity),
                                    command, cwd=cwd, env=env)
    raise SystemExit(code)


class BoundaryFixture(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.state_root, self.identity, self.store = fixture(self.root)
        self.owned = state.WorkspaceState(self.state_root, self.identity).__enter__()
        self.addCleanup(self.owned.__exit__, None, None, None)
        self.boot = patch.object(state, "boot_identity", return_value=BOOT).start()
        self.addCleanup(patch.stopall)
        patch.object(targets, "verify_volume").start()


class StateTests(BoundaryFixture):
    def test_ambiguous_or_nonstandard_json_is_not_trusted(self):
        path = self.owned.path / "workspace.json"
        original = path.read_bytes()
        samples = [b'{"schema":2,' + original[1:], b'{"nested":{"key":1,"key":2}}',
                   b'{"value":NaN}', b'{"value":Infinity}', b'{"value":-Infinity}']
        for raw in samples:
            with self.subTest(raw=raw[:60]):
                path.write_bytes(raw)
                with self.assertRaisesRegex(state.BoundaryError, "invalid-state"):
                    state.read_json(self.owned.root, "workspace.json")
        path.write_bytes(original)
        self.assertEqual(state.read_json(self.owned.root, "workspace.json"), self.identity)

    def test_task_records_are_independent_and_failure_can_retry(self):
        with self.owned.activity():
            first = self.owned.start()
            second = self.owned.start()
            self.owned.retire(second)
            self.assertEqual(self.owned.records(), [first])
        self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "unfinished-task")
        with self.owned.activity():
            self.owned.retire(first)
        self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "already-empty")

    def test_same_boot_orphan_preserved_new_boot_recovers(self):
        with self.owned.activity():
            self.owned.start()
            self.store.prepare()
        self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "unfinished-task")
        self.boot.return_value = NEXT_BOOT
        self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "reclaimed")
        self.assertEqual(self.owned.records(), [])

    def test_corrupt_record_blocks_all_retirement_even_after_reboot(self):
        with self.owned.activity():
            valid = self.owned.start()
        bad = self.owned.path / "tasks" / "broken.json"
        write_private(bad, {"secret": "not-a-record"})
        self.boot.return_value = NEXT_BOOT
        for action in (self.owned.start, lambda: runtime.reclaim_workspace(self.owned, self.store)):
            with self.assertRaises(state.BoundaryError):
                action()
        saved = json.loads((self.owned.path / "tasks" / (valid["task"] + ".json")).read_text())
        self.assertEqual(saved, valid)

    def test_missing_task_storage_is_not_recreated(self):
        (self.owned.path / "tasks").rmdir()
        with self.assertRaises(OSError):
            self.owned.start()
        with self.assertRaises(OSError):
            runtime.reclaim_workspace(self.owned, self.store)
        self.assertFalse((self.owned.path / "tasks").exists())

    def test_linked_record_and_hardlinked_lock_are_rejected(self):
        outside = self.root / "outside.json"
        write_private(outside, {"preserve": True})
        link = self.owned.path / "tasks" / "linked.json"
        link.symlink_to(outside)
        with self.assertRaises(OSError):
            self.owned.start()
        link.unlink()
        os.link(self.owned.path / "activity.lock", self.root / "lock-alias")
        with self.assertRaisesRegex(state.BoundaryError, "unsafe-state-file"):
            with self.owned.activity():
                self.fail("unsafe lock acquired")
        self.assertEqual(json.loads(outside.read_text()), {"preserve": True})

    def test_foreign_workspace_record_is_not_adopted(self):
        with self.owned.activity():
            record = self.owned.start()
        changed = dict(record, workspace="/foreign")
        write_private(self.owned.path / "tasks" / (record["task"] + ".json"), changed)
        with self.assertRaisesRegex(state.BoundaryError, "identity-changed"):
            self.owned.retire(record)

    def test_interrupted_record_publication_stays_uncertain(self):
        with patch.object(state.os, "rename", side_effect=OSError("simulated full disk")):
            with self.assertRaises(OSError):
                self.owned.start()
        with self.assertRaises(state.BoundaryError):
            runtime.reclaim_workspace(self.owned, self.store)

    def test_replaced_state_directory_is_not_trusted(self):
        moved = self.owned.path.with_name("old-state")
        self.owned.path.rename(moved)
        shutil.copytree(moved, self.owned.path)
        with self.assertRaisesRegex(state.BoundaryError, "state-replaced"):
            self.owned.start()

    def test_identity_cannot_escape_state_root(self):
        for value in ("../elsewhere", "x" * 64):
            with self.assertRaises(state.BoundaryError):
                state.WorkspaceState(self.state_root, dict(self.identity, workspace_id=value))


class RuntimeTests(BoundaryFixture):
    def run_command(self, script, after_success=None, env=None):
        return runtime.run_task(self.owned, self.store, [sys.executable, "-c", script],
                                cwd=self.root, env={} if env is None else env,
                                after_success=after_success)

    def test_success_holds_lock_through_copy_and_release_survives_reclaim(self):
        published = self.root / "release"

        def copy(target):
            self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "busy")
            shutil.copyfile(target / "artifact", published)

        result = self.run_command(
            "import os,pathlib; pathlib.Path(os.environ['CARGO_TARGET_DIR'],'artifact').write_text('release')",
            copy,
        )
        self.assertEqual(result, 0)
        self.assertEqual(self.owned.records(), [])
        self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "reclaimed")
        self.assertEqual(published.read_text(), "release")

    def test_compile_failure_and_copy_failure_retire_records(self):
        self.assertEqual(self.run_command("raise SystemExit(23)"), 23)
        self.assertEqual(self.owned.records(), [])

        def failed_copy(_target):
            raise OSError("simulated copy failure")

        with self.assertRaisesRegex(OSError, "copy failure"):
            self.run_command("pass", failed_copy)
        self.assertEqual(self.owned.records(), [])
        self.assertEqual(self.run_command("pass"), 0)

    def test_spawn_failure_does_not_leave_task(self):
        with self.assertRaises(OSError):
            runtime.run_task(self.owned, self.store, [str(self.root / "missing-binary")],
                             cwd=self.root, env={})
        self.assertEqual(self.owned.records(), [])

    def test_overrides_and_nested_task_are_rejected_before_prepare(self):
        for name in (*runtime.OUTPUT_VARIABLES, "HOST_CLEAN_CARGO_TASK"):
            with self.subTest(name=name), self.assertRaises(state.BoundaryError):
                self.run_command("pass", env={name: "unexpected"})
        self.assertEqual(self.owned.records(), [])
        self.assertFalse(self.store.target.exists())

    def test_volume_outage_does_not_create_fallback_or_leave_record(self):
        with patch.object(targets, "verify_volume", side_effect=state.BoundaryError("offline")):
            with self.assertRaisesRegex(state.BoundaryError, "offline"):
                self.run_command("pass")
        self.assertEqual(self.owned.records(), [])
        self.assertFalse(self.store.target.exists())
        self.assertFalse((Path(self.identity["workspace"]) / "target").exists())

    def test_top_level_target_symlink_is_preserved(self):
        outside = self.root / "outside"
        outside.mkdir()
        (outside / "keep").write_text("important")
        self.store.target.symlink_to(outside)
        with self.assertRaises(OSError):
            self.run_command("pass")
        with self.assertRaises(OSError):
            runtime.reclaim_workspace(self.owned, self.store)
        self.assertEqual((outside / "keep").read_text(), "important")

    def test_nested_symlink_unlinked_not_followed_and_lock_survives(self):
        outside = self.root / "outside"
        outside.mkdir()
        (outside / "keep").write_text("important")
        self.store.prepare()
        (self.store.target / "linked").symlink_to(outside)
        before = (self.owned.path / "activity.lock").stat().st_ino
        self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "reclaimed")
        self.assertEqual((outside / "keep").read_text(), "important")
        self.assertEqual((self.owned.path / "activity.lock").stat().st_ino, before)
        self.assertEqual(self.run_command("pass"), 0)

    def test_unknown_output_entry_preserves_tree(self):
        self.store.prepare()
        (self.store.target / "keep").write_text("keep")
        os.mkfifo(self.store.target / "unknown")
        with self.assertRaisesRegex(state.BoundaryError, "unknown-target"):
            runtime.reclaim_workspace(self.owned, self.store)
        self.assertEqual((self.store.target / "keep").read_text(), "keep")

    def test_success_does_not_retire_earlier_orphan(self):
        with self.owned.activity():
            orphan = self.owned.start()
        self.assertEqual(self.run_command("pass"), 0)
        self.assertEqual(self.owned.records(), [orphan])
        self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "unfinished-task")

    def test_signal_exit_preserves_exit_status(self):
        self.assertEqual(self.run_command("import os,signal; os.kill(os.getpid(),signal.SIGTERM)"), 143)
        self.assertEqual(self.owned.records(), [])


class ConcurrencyTests(BoundaryFixture):
    def setUp(self):
        super().setUp()
        self.ctx = multiprocessing.get_context("spawn")

    def holder(self, exclusive=False):
        ready, release = self.ctx.Event(), self.ctx.Event()
        process = self.ctx.Process(target=activity_worker,
                                   args=(self.state_root, self.identity, ready, release, exclusive))
        process.start()
        self.assertTrue(ready.wait(10))
        return process, release

    def test_real_shared_holder_blocks_reclaim(self):
        self.store.prepare()
        process, release = self.holder()
        try:
            self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "busy")
            with self.owned.activity(blocking=False):
                self.assertEqual(self.owned.records(), [])
        finally:
            release.set()
            process.join(10)
        self.assertEqual(process.exitcode, 0)
        self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "reclaimed")

    def test_reclaim_first_blocks_writer(self):
        process, release = self.holder(exclusive=True)
        try:
            with self.assertRaises(BlockingIOError):
                with self.owned.activity(blocking=False):
                    self.fail("writer entered active reclamation")
        finally:
            release.set()
            process.join(10)
        self.assertEqual(process.exitcode, 0)
        with self.owned.activity(blocking=False):
            self.assertEqual(self.owned.records(), [])

    def test_sigint_waits_for_children_then_allows_retry(self):
        marker = self.root / "started"
        script = ("import pathlib,time,signal; "
                  "signal.signal(signal.SIGINT,lambda *_:exit(130)); "
                  "pathlib.Path('started').touch(); time.sleep(30)")
        process = self.ctx.Process(target=task_worker, args=(
            self.state_root, self.identity, self.store.mount,
            [sys.executable, "-c", script], self.root, {},
        ))
        process.start()
        try:
            wait_for(marker.exists)
            self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "busy")
            os.kill(process.pid, signal.SIGINT)
            process.join(15)
            self.assertEqual(process.exitcode, 130)
            self.assertEqual(self.owned.records(), [])
            self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "reclaimed")
            self.assertEqual(runtime.run_task(self.owned, self.store, [sys.executable, "-c", "pass"],
                                              cwd=self.root, env={}), 0)
        finally:
            if process.is_alive():
                process.terminate()
            process.join(15)

    def test_abrupt_owner_death_with_lost_fd_preserves_live_descendant(self):
        ready = self.root / "descendant"
        release = self.root / "release-child"
        done = self.root / "child-done"
        descendant = (
            "import os,pathlib,time; pathlib.Path('descendant').write_text(str(os.getpid())); "
            "\nwhile not pathlib.Path('release-child').exists(): time.sleep(0.02)\n"
            "pathlib.Path('child-done').touch()"
        )
        launcher = ("import subprocess,sys; subprocess.Popen([sys.executable,'-c',"
                    + repr(descendant) + "],close_fds=True)")
        process = self.ctx.Process(target=task_worker, args=(
            self.state_root, self.identity, self.store.mount,
            [sys.executable, "-c", launcher], self.root, {},
        ))
        process.start()
        descendant_pid = None
        try:
            wait_for(lambda: ready.exists() and bool(ready.read_text()))
            descendant_pid = int(ready.read_text())
            # Kill only this test-owned supervisor to exercise an uncatchable exit.
            process.kill()
            process.join(10)
            self.assertEqual(process.exitcode, -signal.SIGKILL)
            os.kill(descendant_pid, 0)
            wait_for(lambda: runtime.reclaim_workspace(self.owned, self.store) == "unfinished-task")
            os.kill(descendant_pid, 0)
            self.assertEqual(len(self.owned.records()), 1)
        finally:
            release.touch()
            if descendant_pid is not None:
                wait_for(done.exists)
                wait_for(lambda: not process_exists(descendant_pid))
            if process.is_alive():
                process.terminate()
            process.join(15)
        self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "unfinished-task")


def process_exists(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False


class NativeCargoTests(BoundaryFixture):
    def test_offline_build_outside_cwd_and_release_survives_reclaim(self):
        cargo = Path.home() / ".cargo/bin/cargo"
        if not cargo.is_file():
            self.skipTest("native Cargo is not installed")
        workspace = Path(self.identity["workspace"])
        (workspace / "src").mkdir()
        (workspace / "src/main.rs").write_text('fn main() { println!("independent-release"); }\n')
        manifest = workspace / "Cargo.toml"
        manifest.write_text('[package]\nname="host-clean-test"\nversion="0.1.0"\nedition="2021"\n')
        cargo_home = self.root / "cargo-home"
        cargo_home.mkdir()
        env = dict(os.environ, CARGO_HOME=str(cargo_home))
        for name in (*runtime.OUTPUT_VARIABLES, "HOST_CLEAN_CARGO_TASK", "RUSTFLAGS",
                     "CARGO_ENCODED_RUSTFLAGS", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"):
            env.pop(name, None)
        published = self.root / "published"

        def copy(target):
            self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "busy")
            shutil.copy2(target / "debug/host-clean-test", published)

        command = [str(cargo), "build", "--offline", "--manifest-path", str(manifest)]
        parsed = invocation.classify(command[1:])
        self.assertEqual(invocation.resolve_workspace(cargo, parsed, cwd=self.root, env=env), workspace)
        self.assertEqual(runtime.run_task(self.owned, self.store, command, cwd=self.root,
                                          env=env, after_success=copy), 0)
        self.assertFalse((workspace / "target").exists())
        self.assertEqual(self.owned.records(), [])
        self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "reclaimed")
        result = subprocess.run([str(published)], capture_output=True, text=True, check=True)
        self.assertEqual(result.stdout.strip(), "independent-release")
        (workspace / "src/main.rs").write_text("deliberately invalid rust\n")
        self.assertNotEqual(runtime.run_task(self.owned, self.store, command, cwd=self.root, env=env), 0)
        self.assertEqual(self.owned.records(), [])
        self.assertEqual(runtime.reclaim_workspace(self.owned, self.store), "reclaimed")


class InvocationTests(unittest.TestCase):
    def test_toolchain_manifest_and_caller_arguments_preserved(self):
        arguments = ["+1.95", "-vv", "--color", "never", "build", "--manifest-path", "source/Cargo.toml", "--offline"]
        parsed = invocation.classify(arguments)
        self.assertEqual(parsed.arguments, tuple(arguments))
        self.assertEqual(parsed.toolchain, "+1.95")
        self.assertEqual(parsed.manifest, "source/Cargo.toml")
        self.assertEqual(parsed.mode, "task")
        self.assertEqual(invocation.classify(["clean"] ).mode, "exclusive")

    def test_unknown_plugins_aliases_and_override_flags_rejected(self):
        for arguments in (["tauri", "build"], ["custom-alias"], ["rustc"], ["--config", "x", "build"],
                          ["build", "--target-dir=/elsewhere"], ["build", "--config=build.target-dir='x'"],
                          ["build", "-C/tmp"], ["build", "-Zunstable-options"], ["install", "pkg"],
                          ["build", "--manifest-path"], ["build", "--manifest-path=a", "--manifest-path=b"]):
            with self.subTest(arguments=arguments), self.assertRaises(state.BoundaryError):
                invocation.classify(arguments)

    def test_application_arguments_are_not_cargo_overrides(self):
        parsed = invocation.classify(["run", "--manifest-path=source/Cargo.toml", "--", "--target-dir", "out"])
        self.assertEqual(parsed.manifest, "source/Cargo.toml")
        self.assertEqual(parsed.mode, "task")

    def test_native_resolution_retains_cwd_toolchain_and_relative_manifest(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            workspace = root / "source"
            workspace.mkdir()
            manifest = workspace / "Cargo.toml"
            manifest.write_text("[workspace]\n")
            parsed = invocation.classify(["+1.95", "build", "--manifest-path", "source/Cargo.toml"])
            result = subprocess.CompletedProcess([], 0, json.dumps({"root": str(manifest)}), "")
            with patch.object(invocation.subprocess, "run", return_value=result) as run:
                resolved = invocation.resolve_workspace(Path("/native/cargo"), parsed, cwd=root, env={})
            self.assertEqual(resolved, workspace)
            self.assertEqual(run.call_args.args[0], ["/native/cargo", "+1.95", "locate-project", "--workspace",
                                                    "--message-format", "json", "--manifest-path", "source/Cargo.toml"])
            self.assertEqual(run.call_args.kwargs["cwd"], root)

    def test_native_failure_does_not_leak_config_in_stderr(self):
        result = subprocess.CompletedProcess([], 1, "", "private config value")
        with patch.object(invocation.subprocess, "run", return_value=result):
            with self.assertRaisesRegex(state.BoundaryError, "^workspace-resolution-failed$"):
                invocation.resolve_workspace(Path("/native/cargo"), invocation.classify(["build"]),
                                             cwd=Path("/"), env={})


class PlanTests(unittest.TestCase):
    def test_build_cache_readiness_excludes_download_migration_without_enabling_apply(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp).resolve()
            with patch.object(plan, "load_manifest", side_effect=ValueError()):
                result = plan.build_plan(home, [home], {})
            self.assertNotIn("registry-git-migration-not-planned", result["blockers"])
            for path in (home / ".cargo/registry", home / ".cargo/git", home / ".rustup"):
                self.assertIn(str(path), result["preserve"])
            self.assertFalse(result["apply_available"])
            self.assertIsNone(result["plan_id"])
            self.assertEqual(result["blockers"], ["shared-devcache-unverified"])
            self.assertEqual(list(home.iterdir()), [])

    def test_readiness_has_no_apply_token_and_does_not_write(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp).resolve()
            with patch.object(plan, "load_manifest", side_effect=ValueError()):
                result = plan.build_plan(home, [], {})
            self.assertEqual(result["status"], "blocked")
            self.assertIsNone(result["plan_id"])
            self.assertFalse(result["apply_available"])
            self.assertIn("shared-devcache-unverified", result["blockers"])
            self.assertEqual(list(home.iterdir()), [])

    def test_config_digest_changes_evidence_without_disclosing_values(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp).resolve()
            (home / ".cargo").mkdir()
            config = home / ".cargo/config.toml"
            config.write_text('[build]\ntarget-dir="PRIVATE_PATH_ONE"\n')
            with patch.object(plan, "load_manifest", side_effect=ValueError()):
                first = plan.build_plan(home, [], {"CARGO_HOME": "SECRET_HOME"})
                config.write_text('[build]\ntarget-dir="PRIVATE_PATH_TWO"\n')
                second = plan.build_plan(home, [], {"CARGO_HOME": "SECRET_HOME"})
            self.assertNotEqual(first["evidence_id"], second["evidence_id"])
            self.assertIn("cargo-config-needs-review", first["blockers"])
            self.assertNotIn("PRIVATE_PATH_ONE", json.dumps(first))
            self.assertNotIn("SECRET_HOME", json.dumps(first))

    def test_linked_config_not_read_and_missing_parser_blocks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            secret = root / "secret"
            secret.write_text("credentials")
            link = root / "config"
            link.symlink_to(secret)
            self.assertEqual(plan.inspect_config(link)["status"], "unreadable-or-linked")
            with patch.object(plan, "tomllib", None):
                self.assertEqual(plan.inspect_config(secret)["status"], "toml-parser-unavailable")

    def test_malformed_toml_and_include_cannot_silently_pass(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp).resolve() / "config"
            config.write_text("not toml")
            self.assertEqual(plan.inspect_config(config)["status"], "unparsed-preserve")
            config.write_text('include = ["private.toml"]\n')
            report = plan.inspect_config(config)
            self.assertEqual(report["review_keys"], ["include"])
            self.assertNotIn("private.toml", json.dumps(report))

    def test_doctor_does_not_trust_unqualified_installation_claim(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp).resolve()
            installation = home / state.STATE_RELATIVE / plan.MANIFEST_NAME
            installation.parent.mkdir(parents=True)
            installation.write_text('{"schema":1,"status":"ok"}')
            result = host_clean.build_doctor(home)
            self.assertEqual(result["bounds"]["cargo"]["status"], "incomplete")
            installation.write_text("{")
            self.assertEqual(host_clean.build_doctor(home)["bounds"]["cargo"]["status"], "uncertain")

    def test_cli_routes_readiness_and_rejects_apply(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = io.StringIO()
            with redirect_stdout(output):
                code = host_clean.main(["cargo", "plan", "--home", tmp, "--json"])
            self.assertEqual(code, 0)
            self.assertFalse(json.loads(output.getvalue())["apply_available"])
            with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as raised:
                host_clean.main(["cargo", "apply", "--approve", "anything"])
            self.assertEqual(raised.exception.code, 2)


class VolumeTests(unittest.TestCase):
    def test_uuid_mount_encryption_quota_and_container_all_required(self):
        observed = dict(volume_uuid=VOLUME, mounted=True, locked=False, encrypted=True,
                        mount_path="/Volumes/DevCache", quota_bytes=targets.QUOTA_BYTES, reserve_bytes=0)
        with patch.object(targets, "probe_apfs", return_value={}), \
                patch.object(targets, "volume_container", return_value={"container_uuid": CONTAINER}), \
                patch.object(targets, "probe_volume", return_value=observed) as probe:
            targets.verify_volume(Path("/Volumes/DevCache"), VOLUME, CONTAINER)
            for field, value in (("volume_uuid", BOOT), ("mounted", False), ("locked", True),
                                 ("encrypted", False), ("quota_bytes", 0), ("reserve_bytes", 1),
                                 ("mount_path", "/somewhere")):
                probe.return_value = dict(observed, **{field: value})
                with self.subTest(field=field), self.assertRaises(state.BoundaryError):
                    targets.verify_volume(Path("/Volumes/DevCache"), VOLUME, CONTAINER)
            probe.return_value = observed
            with self.assertRaises(state.BoundaryError):
                targets.verify_volume(Path("/Volumes/DevCache"), VOLUME, BOOT)


if __name__ == "__main__":
    unittest.main()
