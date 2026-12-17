#!/usr/bin/env python3
from __future__ import annotations

import importlib.util
import io
import json
import os
import stat
import sys
import tempfile
import unittest
import contextlib
from pathlib import Path
from unittest import mock
from contextlib import redirect_stdout


SCRIPT = Path(__file__).with_name("wtree.py")
SPEC = importlib.util.spec_from_file_location("wtree_under_test", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
wtree = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = wtree
SPEC.loader.exec_module(wtree)


class RegistryTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tempdir = tempfile.TemporaryDirectory(prefix="wtree-registry-test-")
        self.addCleanup(self.tempdir.cleanup)
        self.base = Path(self.tempdir.name)
        self.repo = self.base / "repo"
        self.repo.mkdir()
        wtree.run(["git", "init", "-b", "main", str(self.repo)])
        wtree.git(self.repo, "config", "user.email", "codex@example.invalid")
        wtree.git(self.repo, "config", "user.name", "Codex Test")
        (self.repo / "README.md").write_text("registry test\n", encoding="utf-8")
        wtree.git(self.repo, "add", "README.md")
        wtree.git(self.repo, "commit", "-m", "init")
        self.head = wtree.git(self.repo, "rev-parse", "HEAD")
        wtree.git(self.repo, "update-ref", "refs/remotes/origin/main", self.head)

    def entry(self, *, state: str = "active"):
        return wtree.ManagedWorktree(
            branch="repo-wt-done",
            main_worktree=self.repo.resolve(),
            worktree=(self.repo.parent / "repo-wt-done").resolve(),
            base="origin/main",
            created_at="2026-08-27T00:00:00+00:00",
            state=state,
        )

    def write_raw_registry(self, text: str, *, mode: int = 0o600) -> Path:
        ctx = wtree.repo_context(self.repo)
        path = wtree.managed_registry_path(ctx)
        path.write_text(text, encoding="utf-8")
        path.chmod(mode)
        return path

    def test_registry_round_trip_is_private_and_versioned(self) -> None:
        ctx = wtree.repo_context(self.repo)
        entry = self.entry()

        wtree.write_managed_registry(ctx, {entry.branch: entry})

        self.assertEqual(wtree.load_managed_registry(ctx), {entry.branch: entry})
        path = wtree.managed_registry_path(ctx)
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        self.assertEqual(json.loads(path.read_text(encoding="utf-8"))["version"], 1)

    def reconcile(self, *, apply=False):
        args = wtree.build_parser().parse_args([
            "reconcile-registry", "--repo", str(self.repo), "--json",
            *(["--apply"] if apply else []),
        ])
        output = io.StringIO()
        with redirect_stdout(output):
            args.func(args)
        return json.loads(output.getvalue())

    def test_reconcile_dry_run_backup_and_idempotence(self) -> None:
        ctx = wtree.repo_context(self.repo)
        entry = self.entry()
        wtree.write_managed_registry(ctx, {entry.branch: entry})
        before = wtree.managed_registry_path(ctx).read_bytes()
        self.assertEqual(len(self.reconcile()["would_retire"]), 1)
        self.assertEqual(wtree.managed_registry_path(ctx).read_bytes(), before)
        result = self.reconcile(apply=True)
        self.assertEqual(len(result["retired"]), 1)
        backup = Path(result["backup"])
        self.assertEqual(backup.read_bytes(), before)
        self.assertEqual(stat.S_IMODE(backup.stat().st_mode), 0o600)
        self.assertEqual(wtree.load_managed_registry(ctx), {})
        self.assertIsNone(self.reconcile(apply=True)["backup"])

    def test_reconcile_preserves_existing_branch_path_and_registration(self) -> None:
        ctx = wtree.repo_context(self.repo)
        entry = self.entry()
        wtree.write_managed_registry(ctx, {entry.branch: entry})
        wtree.git(self.repo, "branch", entry.branch)
        self.assertEqual(self.reconcile(apply=True)["preserved"][0]["reason"], "local-branch-present")
        wtree.git(self.repo, "branch", "-d", entry.branch)
        entry.worktree.mkdir()
        self.assertEqual(self.reconcile(apply=True)["preserved"][0]["reason"], "worktree-path-present")
        entry.worktree.rmdir()
        wtree.git(self.repo, "worktree", "add", "--detach", str(entry.worktree))
        self.assertEqual(self.reconcile(apply=True)["preserved"][0]["reason"], "git-registration-present")
        self.assertEqual(wtree.load_managed_registry(ctx), {entry.branch: entry})

    def test_reconcile_preserves_uncertain_path_and_failed_backup(self) -> None:
        ctx = wtree.repo_context(self.repo)
        entry = self.entry()
        wtree.write_managed_registry(ctx, {entry.branch: entry})
        original_lstat = Path.lstat

        def lstat(path, *args, **kwargs):
            if path == entry.worktree:
                raise PermissionError("unreadable")
            return original_lstat(path, *args, **kwargs)

        with mock.patch.object(Path, "lstat", lstat):
            self.assertEqual(self.reconcile(apply=True)["preserved"][0]["reason"], "worktree-path-uncertain")
        with mock.patch.object(wtree.tempfile, "mkstemp", side_effect=OSError("backup failed")):
            with self.assertRaises(OSError):
                self.reconcile(apply=True)
        self.assertEqual(wtree.load_managed_registry(ctx), {entry.branch: entry})

    def test_registry_refuses_symlinks_and_non_private_modes(self) -> None:
        ctx = wtree.repo_context(self.repo)
        path = wtree.managed_registry_path(ctx)
        target = self.base / "outside.json"
        target.write_text('{"version": 1, "entries": {}}\n', encoding="utf-8")
        path.symlink_to(target)

        with self.assertRaises(wtree.WtreeError):
            wtree.load_managed_registry(ctx)
        with self.assertRaises(wtree.WtreeError):
            wtree.write_managed_registry(ctx, {})
        self.assertTrue(path.is_symlink())

        path.unlink()
        path.write_text('{"version": 1, "entries": {}}\n', encoding="utf-8")
        path.chmod(0o640)
        with self.assertRaises(wtree.WtreeError):
            wtree.load_managed_registry(ctx)

        path.unlink()
        path.mkdir()
        with self.assertRaises(wtree.WtreeError):
            wtree.load_managed_registry(ctx)

    def test_registry_rejects_malformed_schema_and_ownership(self) -> None:
        valid_entry = {
            "branch": "repo-wt-done",
            "main_worktree": str(self.repo.resolve()),
            "worktree": str((self.repo.parent / "repo-wt-done").resolve()),
            "base": "origin/main",
            "created_at": "2026-08-27T00:00:00+00:00",
            "state": "active",
        }
        malformed = {
            "wrong version": {"version": 2, "entries": {}},
            "unknown top-level field": {"version": 1, "entries": {}, "extra": True},
            "mismatched key": {"version": 1, "entries": {"wrong": valid_entry}},
            "unknown entry field": {
                "version": 1,
                "entries": {"repo-wt-done": {**valid_entry, "extra": True}},
            },
            "unknown state": {
                "version": 1,
                "entries": {"repo-wt-done": {**valid_entry, "state": "deleted"}},
            },
            "relative main path": {
                "version": 1,
                "entries": {"repo-wt-done": {**valid_entry, "main_worktree": "repo"}},
            },
            "non-default worktree path": {
                "version": 1,
                "entries": {"repo-wt-done": {**valid_entry, "worktree": str(self.base / "elsewhere")}},
            },
        }
        other_main = self.repo.parent / "repo-wt-other-main"
        wtree.git(self.repo, "worktree", "add", "-b", "other-main", str(other_main), "main")
        ctx = wtree.repo_context(self.repo)
        other_ctx = wtree.repo_context(other_main)
        self.assertNotEqual(other_ctx.main_worktree.resolve(), other_main.resolve())
        malformed["wrong main worktree"] = {
            "version": 1,
            "entries": {"repo-wt-done": {**valid_entry, "main_worktree": str(other_main.resolve())}},
        }
        for label, payload in malformed.items():
            with self.subTest(label=label):
                self.write_raw_registry(json.dumps(payload) + "\n")
                with self.assertRaises(wtree.WtreeError):
                    wtree.load_managed_registry(ctx)

        self.write_raw_registry('{"version": 1, "version": 1, "entries": {}}\n')
        with self.assertRaises(wtree.WtreeError):
            wtree.load_managed_registry(ctx)

    def test_registry_replacement_preserves_previous_file_on_failure(self) -> None:
        ctx = wtree.repo_context(self.repo)
        active = self.entry()
        removed = self.entry(state="worktree-removed")
        wtree.write_managed_registry(ctx, {active.branch: active})

        with mock.patch.object(wtree.os, "replace", side_effect=OSError("replace failed")):
            with self.assertRaises(OSError):
                wtree.write_managed_registry(ctx, {removed.branch: removed})

        self.assertEqual(wtree.load_managed_registry(ctx), {active.branch: active})
        leftovers = list(ctx.common_dir.glob(f".{wtree.MANAGED_REGISTRY_FILE}.*.tmp"))
        self.assertEqual(leftovers, [])

    def test_registry_rehomes_stale_main_and_accepts_legacy_worktree_path(self) -> None:
        legacy_main = self.repo.parent / "repo-legacy-main"
        legacy_worktree = self.repo.parent / "legacy-main-wt-cursor-official-sessions"
        wtree.git(self.repo, "worktree", "add", "-b", "chore/cursor-official-sessions", str(legacy_worktree), "main")
        ctx = wtree.repo_context(self.repo)
        payload = {
            "version": 1,
            "entries": {
                "chore/cursor-official-sessions": {
                    "branch": "chore/cursor-official-sessions",
                    "main_worktree": str(legacy_main.resolve()),
                    "worktree": str(legacy_worktree.resolve()),
                    "base": "origin/main",
                    "created_at": "2026-08-28T08:10:32.423551+00:00",
                    "state": "active",
                }
            },
        }
        self.write_raw_registry(json.dumps(payload) + "\n")
        loaded = wtree.load_managed_registry(ctx)
        entry = loaded["chore/cursor-official-sessions"]
        self.assertEqual(entry.main_worktree, ctx.main_worktree.resolve())
        self.assertEqual(entry.worktree, legacy_worktree.resolve())

    def test_session_state_requires_exact_create_ownership(self) -> None:
        target = self.repo.parent / "repo-wt-done"
        wtree.git(self.repo, "worktree", "add", "-b", "repo-wt-done", str(target), "main")
        ctx = wtree.repo_context(self.repo)
        actual = next(item for item in ctx.worktrees if item.path == target.resolve())

        def write_state(
            *,
            source: str = "create",
            branch: str | None = "repo-wt-done",
            detached: bool = False,
            main_worktree: Path | None = None,
        ) -> None:
            wtree.write_session_state(
                target,
                base="origin/main",
                branch=branch,
                detached=detached,
                main_worktree=main_worktree or self.repo,
                source=source,
            )

        write_state()
        entry = wtree.managed_entry_from_session_state(ctx, actual)
        self.assertIsNotNone(entry)
        assert entry is not None
        self.assertEqual(entry.branch, "repo-wt-done")
        self.assertEqual(entry.worktree, target.resolve())

        for source in ("add", "switch"):
            with self.subTest(source=source):
                write_state(source=source)
                self.assertIsNone(wtree.managed_entry_from_session_state(ctx, actual))

        write_state(branch="repo-wt-other")
        self.assertIsNone(wtree.managed_entry_from_session_state(ctx, actual))

        write_state(main_worktree=self.base / "wrong-main")
        self.assertIsNone(wtree.managed_entry_from_session_state(ctx, actual))

        write_state(branch=None, detached=True)
        detached = wtree.Worktree(path=target.resolve(), head=actual.head, detached=True)
        self.assertIsNone(wtree.managed_entry_from_session_state(ctx, detached))

        nondefault = self.base / "custom-location"
        wtree.git(self.repo, "worktree", "add", "-b", "repo-wt-custom", str(nondefault), "main")
        nondefault_ctx = wtree.repo_context(self.repo)
        nondefault_wt = next(item for item in nondefault_ctx.worktrees if item.path == nondefault.resolve())
        wtree.write_session_state(
            nondefault,
            base="origin/main",
            branch="repo-wt-custom",
            detached=False,
            main_worktree=self.repo,
            source="create",
        )
        self.assertIsNone(wtree.managed_entry_from_session_state(nondefault_ctx, nondefault_wt))

    def test_create_default_branch_is_chore_slug_and_registers_ownership(self) -> None:
        ctx = wtree.repo_context(self.repo)
        self.assertEqual(wtree.default_branch_name(ctx, "done"), "chore/done")
        self.assertEqual(
            wtree._managed_default_worktree_path(ctx, "chore/done"),
            (self.repo.parent / "repo-wt-done").resolve(),
        )

        args = wtree.build_parser().parse_args(
            [
                "create",
                "done",
                "--repo",
                str(self.repo),
                "--base",
                "main",
                "--no-submodules",
                "--no-open-workspace",
                "--json",
            ]
        )
        output = io.StringIO()

        with redirect_stdout(output):
            args.func(args)

        entries = wtree.load_managed_registry(ctx)
        self.assertEqual(set(entries), {"chore/done"})
        self.assertEqual(entries["chore/done"].state, "active")
        self.assertEqual(entries["chore/done"].base, "main")
        self.assertEqual(entries["chore/done"].worktree, (self.repo.parent / "repo-wt-done").resolve())
        self.assertIn('"session_switch"', output.getvalue())
        linked_ctx = wtree.repo_context(entries["chore/done"].worktree)
        self.assertEqual(wtree.load_managed_registry(linked_ctx), entries)
        created = next(item for item in linked_ctx.worktrees if item.path == entries["chore/done"].worktree)
        self.assertEqual(created.branch, "refs/heads/chore/done")

    def test_create_accepts_explicit_chore_branch_and_registers_ownership(self) -> None:
        args = wtree.build_parser().parse_args(
            [
                "create",
                "done",
                "--branch",
                "chore/done",
                "--repo",
                str(self.repo),
                "--base",
                "main",
                "--no-submodules",
                "--no-open-workspace",
                "--json",
            ]
        )
        output = io.StringIO()

        with redirect_stdout(output):
            args.func(args)

        ctx = wtree.repo_context(self.repo)
        entries = wtree.load_managed_registry(ctx)
        self.assertEqual(set(entries), {"chore/done"})
        self.assertEqual(entries["chore/done"].worktree, (self.repo.parent / "repo-wt-done").resolve())
        self.assertIn('"session_switch"', output.getvalue())

    def test_legacy_wt_branch_still_maps_to_default_worktree_path(self) -> None:
        ctx = wtree.repo_context(self.repo)
        self.assertEqual(
            wtree._managed_default_worktree_path(ctx, "repo-wt-done"),
            (self.repo.parent / "repo-wt-done").resolve(),
        )

    def test_registry_create_refuses_to_adopt_registered_worktree(self) -> None:
        target = self.repo.parent / "repo-wt-existing"
        wtree.git(self.repo, "worktree", "add", "-b", "repo-wt-existing", str(target), "main")
        args = wtree.build_parser().parse_args(
            [
                "create",
                "existing",
                "--repo",
                str(self.repo),
                "--base",
                "main",
                "--no-submodules",
                "--no-open-workspace",
                "--json",
            ]
        )
        output = io.StringIO()

        with redirect_stdout(output), self.assertRaisesRegex(wtree.WtreeError, "use switch"):
            args.func(args)

        self.assertEqual(output.getvalue(), "")
        self.assertTrue(target.exists())
        self.assertFalse(wtree.session_state_path(target).exists())
        self.assertEqual(wtree.load_managed_registry(wtree.repo_context(self.repo)), {})

    def test_registry_create_rejects_custom_branch_before_creating_objects(self) -> None:
        target = self.repo.parent / "repo-wt-done"
        args = wtree.build_parser().parse_args(
            [
                "create",
                "done",
                "--branch",
                "custom-feature",
                "--repo",
                str(self.repo),
                "--base",
                "main",
                "--no-submodules",
                "--no-open-workspace",
                "--json",
            ]
        )
        output = io.StringIO()

        with redirect_stdout(output), self.assertRaises(wtree.WtreeError):
            args.func(args)

        self.assertEqual(output.getvalue(), "")
        self.assertFalse(target.exists())
        branch = wtree.run(
            ["git", "-C", str(self.repo), "show-ref", "--verify", "--quiet", "refs/heads/custom-feature"],
            check=False,
        )
        self.assertNotEqual(branch.returncode, 0)
        self.assertEqual(wtree.load_managed_registry(wtree.repo_context(self.repo)), {})

    def test_registry_create_rejects_legacy_wt_branch_before_creating_objects(self) -> None:
        target = self.repo.parent / "repo-wt-done"
        args = wtree.build_parser().parse_args(
            [
                "create",
                "done",
                "--branch",
                "repo-wt-done",
                "--repo",
                str(self.repo),
                "--base",
                "main",
                "--no-submodules",
                "--no-open-workspace",
                "--json",
            ]
        )
        output = io.StringIO()

        with redirect_stdout(output), self.assertRaises(wtree.WtreeError):
            args.func(args)

        self.assertEqual(output.getvalue(), "")
        self.assertFalse(target.exists())
        branch = wtree.run(
            ["git", "-C", str(self.repo), "show-ref", "--verify", "--quiet", "refs/heads/repo-wt-done"],
            check=False,
        )
        self.assertNotEqual(branch.returncode, 0)
        self.assertEqual(wtree.load_managed_registry(wtree.repo_context(self.repo)), {})

    def test_registry_failure_rolls_back_clean_create_without_session_output(self) -> None:
        args = wtree.build_parser().parse_args(
            [
                "create",
                "failure",
                "--repo",
                str(self.repo),
                "--base",
                "origin/main",
                "--no-submodules",
                "--no-open-workspace",
                "--json",
            ]
        )
        target = self.repo.parent / "repo-wt-failure"
        output = io.StringIO()
        real_remove = wtree._remove_worktree_locked

        def non_force_remove(ctx, worktree, *, force=False, expected):
            self.assertFalse(force)
            self.assertIsInstance(expected, wtree.WorktreeSnapshot)
            return real_remove(ctx, worktree, force=force, expected=expected)

        with (
            mock.patch.object(
                wtree,
                "write_managed_registry",
                side_effect=OSError("registry failed"),
            ) as registry_writer,
            mock.patch.object(
                wtree,
                "_remove_worktree_locked",
                side_effect=non_force_remove,
            ) as remover,
            redirect_stdout(output),
            self.assertRaisesRegex(wtree.WtreeError, "registry failed"),
        ):
            args.func(args)

        registry_writer.assert_called_once()
        remover.assert_called_once()
        self.assertFalse(remover.call_args.kwargs["force"])
        self.assertEqual(output.getvalue(), "")
        self.assertFalse(target.exists())
        self.assertNotIn(str(target.resolve()), wtree.git(self.repo, "worktree", "list", "--porcelain"))
        branch = wtree.run(
            ["git", "-C", str(self.repo), "show-ref", "--verify", "--quiet", "refs/heads/chore/failure"],
            check=False,
        )
        self.assertNotEqual(branch.returncode, 0)

    def test_registry_session_state_failure_rolls_back_create(self) -> None:
        args = wtree.build_parser().parse_args(
            [
                "create",
                "session-failure",
                "--repo",
                str(self.repo),
                "--base",
                "origin/main",
                "--no-submodules",
                "--no-open-workspace",
                "--json",
            ]
        )
        target = self.repo.parent / "repo-wt-session-failure"
        output = io.StringIO()
        real_remove = wtree._remove_worktree_locked

        def non_force_remove(ctx, worktree, *, force=False, expected):
            self.assertFalse(force)
            self.assertIsInstance(expected, wtree.WorktreeSnapshot)
            return real_remove(ctx, worktree, force=force, expected=expected)

        with (
            mock.patch.object(
                wtree,
                "write_session_state",
                side_effect=OSError("session state failed"),
            ) as session_writer,
            mock.patch.object(
                wtree,
                "_remove_worktree_locked",
                side_effect=non_force_remove,
            ) as remover,
            redirect_stdout(output),
            self.assertRaisesRegex(wtree.WtreeError, "session state failed"),
        ):
            args.func(args)

        session_writer.assert_called_once()
        remover.assert_called_once()
        self.assertFalse(remover.call_args.kwargs["force"])
        self.assertEqual(output.getvalue(), "")
        self.assertFalse(target.exists())
        self.assertNotIn(str(target.resolve()), wtree.git(self.repo, "worktree", "list", "--porcelain"))
        branch = wtree.run(
            [
                "git",
                "-C",
                str(self.repo),
                "show-ref",
                "--verify",
                "--quiet",
                "refs/heads/chore/session-failure",
            ],
            check=False,
        )
        self.assertNotEqual(branch.returncode, 0)
        self.assertEqual(wtree.load_managed_registry(wtree.repo_context(self.repo)), {})

    def test_registry_internal_remove_respects_non_force_mode(self) -> None:
        target = self.repo.parent / "repo-wt-dirty"
        wtree.git(self.repo, "worktree", "add", "-b", "repo-wt-dirty", str(target), "main")
        (target / "README.md").write_text("dirty\n", encoding="utf-8")
        ctx = wtree.repo_context(self.repo)
        expected = wtree.snapshot_for_worktree(ctx, target)

        with wtree.repo_lock(ctx):
            with self.assertRaises(wtree.WtreeError):
                wtree._remove_worktree_locked(ctx, target, force=False, expected=expected)

        self.assertTrue(target.exists())

    def test_nested_shared_submodule_remove_refusal_aborts_before_deinit(self) -> None:
        submodule = self.base / "submodule"
        wtree.run(["git", "init", "-b", "main", str(submodule)])
        wtree.git(submodule, "config", "user.email", "codex@example.invalid")
        wtree.git(submodule, "config", "user.name", "Codex Test")
        (submodule / "README.md").write_text("submodule\n", encoding="utf-8")
        wtree.git(submodule, "add", "README.md")
        wtree.git(submodule, "commit", "-m", "init submodule")
        wtree.run(
            [
                "git",
                "-C",
                str(self.repo),
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                str(submodule),
                "deps/shared",
            ]
        )
        wtree.git(self.repo, "commit", "-am", "add submodule")
        target = self.repo.parent / "repo-wt-nested-locked"
        wtree.git(self.repo, "worktree", "add", "-b", "repo-wt-nested-locked", str(target), "main")
        wtree.repair_submodules(target)
        ctx = wtree.repo_context(self.repo)
        canonical_pair = wtree.existing_canonical_submodule(ctx, "deps/shared")
        self.assertIsNotNone(canonical_pair)
        assert canonical_pair is not None
        canonical, _ = canonical_pair
        nested = target / "deps/shared"
        wtree.git(canonical, "worktree", "lock", str(nested))
        real_run = wtree.run
        commands: list[list[str]] = []

        def record_commands(args, **kwargs):
            commands.append(list(args))
            return real_run(args, **kwargs)

        with (
            mock.patch.object(wtree, "run", side_effect=record_commands),
            self.assertRaisesRegex(wtree.WtreeError, "nested submodule worktree removal refused"),
        ):
            wtree._remove_worktree_locked(
                ctx,
                target,
                force=False,
                expected=wtree.snapshot_for_worktree(ctx, target),
            )

        self.assertTrue(target.exists())
        self.assertTrue(nested.exists())
        nested_registrations = {item.path for item in wtree.repo_context(canonical).worktrees}
        self.assertIn(nested.resolve(), nested_registrations)
        self.assertFalse(
            any("submodule" in command and "deinit" in command for command in commands),
            commands,
        )
        self.assertEqual(wtree.git(target, "status", "--porcelain=v2", "--untracked-files=all"), "")


class ManagedInventoryTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tempdir = tempfile.TemporaryDirectory(prefix="wtree-inventory-test-")
        self.addCleanup(self.tempdir.cleanup)
        self.base = Path(self.tempdir.name)
        self.code_root = self.base / "Codes"
        self.code_root.mkdir()
        self.repo = self.code_root / "repo"
        self.repo.mkdir()
        wtree.run(["git", "init", "-b", "main", str(self.repo)])
        wtree.git(self.repo, "config", "user.email", "codex@example.invalid")
        wtree.git(self.repo, "config", "user.name", "Codex Test")
        (self.repo / "README.md").write_text("inventory test\n", encoding="utf-8")
        wtree.git(self.repo, "add", "README.md")
        wtree.git(self.repo, "commit", "-m", "init")
        self.head = wtree.git(self.repo, "rev-parse", "HEAD")
        wtree.git(self.repo, "update-ref", "refs/remotes/origin/main", self.head)

    def add_worktree(
        self,
        slug: str,
        *,
        branch: str | None = None,
        detached: bool = False,
        path: Path | None = None,
    ) -> Path:
        target = path or (self.code_root / f"repo-wt-{slug}")
        if detached:
            wtree.git(self.repo, "worktree", "add", "--detach", str(target), "main")
        else:
            branch_name = branch or f"repo-wt-{slug}"
            wtree.git(self.repo, "worktree", "add", "-b", branch_name, str(target), "main")
        return target.resolve()

    def write_state(self, target: Path, *, source: str = "create") -> None:
        ctx = wtree.repo_context(self.repo)
        actual = next(item for item in ctx.worktrees if item.path == target.resolve())
        branch = actual.branch.removeprefix("refs/heads/") if actual.branch else None
        wtree.write_session_state(
            target,
            base="origin/main",
            branch=branch,
            detached=actual.detached,
            main_worktree=self.repo,
            source=source,
        )

    def registry_entry(self, slug: str, *, state: str = "active"):
        return wtree.ManagedWorktree(
            branch=f"repo-wt-{slug}",
            main_worktree=self.repo.resolve(),
            worktree=(self.code_root / f"repo-wt-{slug}").resolve(),
            base="origin/main",
            created_at="2026-08-27T00:00:00+00:00",
            state=state,
        )

    @staticmethod
    def find_item(items, *, item_type: str, path: Path | None = None, branch: str | None = None):
        for item in items:
            if item["item_type"] != item_type:
                continue
            if path is not None and item["path"] != str(path.resolve()):
                continue
            if branch is not None and item["branch"] != branch:
                continue
            return item
        raise AssertionError(f"missing {item_type} item path={path} branch={branch}: {items!r}")

    def test_managed_inventory_reports_registry_owned_worktree_and_branch(self) -> None:
        target = self.add_worktree("done")
        self.write_state(target)
        ctx = wtree.repo_context(self.repo)
        entry = self.registry_entry("done")
        wtree.write_managed_registry(ctx, {entry.branch: entry})

        payload = wtree.managed_inventory(ctx, self.code_root)

        self.assertEqual(
            set(payload),
            {"repo", "common_dir", "origin_main", "managed", "preserved", "failures"},
        )
        self.assertEqual(payload["repo"], str(self.repo.resolve()))
        self.assertEqual(payload["common_dir"], str(ctx.common_dir))
        self.assertEqual(payload["origin_main"], self.head)
        worktree_item = self.find_item(payload["managed"], item_type="worktree", path=target)
        branch_item = self.find_item(payload["managed"], item_type="branch", branch="repo-wt-done")
        self.assertEqual(worktree_item["ownership_source"], "registry")
        self.assertEqual(branch_item["ownership_source"], "registry")
        self.assertEqual(worktree_item["state"], "potential")
        self.assertEqual(worktree_item["reason"], None)
        self.assertEqual(worktree_item["detail"], None)
        self.assertEqual(
            set(worktree_item),
            {"item_type", "path", "branch", "head", "ownership_source", "state", "reason", "detail"},
        )

    def test_managed_inventory_keeps_registry_ownership_after_switch(self) -> None:
        create_args = wtree.build_parser().parse_args(
            [
                "create",
                "switched",
                "--repo",
                str(self.repo),
                "--base",
                "origin/main",
                "--no-submodules",
                "--no-open-workspace",
                "--json",
            ]
        )
        with redirect_stdout(io.StringIO()):
            create_args.func(create_args)
        target = (self.code_root / "repo-wt-switched").resolve()

        switch_args = wtree.build_parser().parse_args(
            [
                "switch",
                "--repo",
                str(self.repo),
                "--path",
                str(target),
                "--no-repair",
                "--json",
            ]
        )
        with redirect_stdout(io.StringIO()):
            switch_args.func(switch_args)

        state = json.loads(wtree.session_state_path(target).read_text(encoding="utf-8"))
        self.assertEqual(state["source"], "switch")
        payload = wtree.managed_inventory(wtree.repo_context(self.repo), self.code_root)

        worktree_item = self.find_item(payload["managed"], item_type="worktree", path=target)
        branch_item = self.find_item(
            payload["managed"], item_type="branch", branch="chore/switched"
        )
        self.assertEqual(worktree_item["ownership_source"], "registry")
        self.assertEqual(branch_item["ownership_source"], "registry")

    def test_managed_inventory_accepts_legacy_create_state_without_writing_registry(self) -> None:
        target = self.add_worktree("legacy")
        self.write_state(target)
        ctx = wtree.repo_context(self.repo)
        registry = wtree.managed_registry_path(ctx)

        payload = wtree.managed_inventory(ctx, self.code_root)

        item = self.find_item(payload["managed"], item_type="worktree", path=target)
        self.assertEqual(item["ownership_source"], "session-state")
        self.assertFalse(registry.exists())

    def test_managed_inventory_preserves_unmanaged_and_owner_unproven_items(self) -> None:
        add_target = self.add_worktree("added")
        self.write_state(add_target, source="add")
        detached_target = self.add_worktree("detached", detached=True)
        self.write_state(detached_target)
        lookalike_target = self.add_worktree("lookalike")
        ctx = wtree.repo_context(self.repo)

        payload = wtree.managed_inventory(ctx, self.code_root)

        primary = self.find_item(payload["preserved"], item_type="worktree", path=self.repo)
        added = self.find_item(payload["preserved"], item_type="worktree", path=add_target)
        detached = self.find_item(payload["preserved"], item_type="worktree", path=detached_target)
        lookalike = self.find_item(payload["preserved"], item_type="worktree", path=lookalike_target)
        unproven_branch = self.find_item(
            payload["preserved"], item_type="branch", branch="repo-wt-lookalike"
        )
        self.assertEqual(primary["reason"], "worktree-unmanaged")
        self.assertEqual(added["reason"], "worktree-unmanaged")
        self.assertEqual(detached["reason"], "worktree-unmanaged")
        self.assertEqual(lookalike["reason"], "worktree-owner-record-missing")
        self.assertEqual(unproven_branch["reason"], "branch-owner-unproven")
        self.assertEqual(payload["managed"], [])

    def test_managed_inventory_surfaces_invalid_registry_without_adopting_worktree(self) -> None:
        target = self.add_worktree("invalid")
        self.write_state(target)
        ctx = wtree.repo_context(self.repo)
        registry = wtree.managed_registry_path(ctx)
        registry.write_text('{"version": 2, "entries": {}}\n', encoding="utf-8")
        registry.chmod(0o600)

        payload = wtree.managed_inventory(ctx, self.code_root)

        item = self.find_item(payload["preserved"], item_type="worktree", path=target)
        self.assertEqual(item["reason"], "worktree-owner-record-invalid")
        self.assertEqual(payload["failures"][0]["reason"], "worktree-owner-record-invalid")
        self.assertEqual(payload["managed"], [])

    def test_managed_inventory_surfaces_symlink_registry(self) -> None:
        target = self.add_worktree("symlink")
        self.write_state(target)
        ctx = wtree.repo_context(self.repo)
        outside = self.base / "outside-registry.json"
        outside.write_text('{"version": 1, "entries": {}}\n', encoding="utf-8")
        registry = wtree.managed_registry_path(ctx)
        registry.symlink_to(outside)

        payload = wtree.managed_inventory(ctx, self.code_root)

        item = self.find_item(payload["preserved"], item_type="worktree", path=target)
        self.assertEqual(item["reason"], "worktree-owner-record-invalid")
        self.assertEqual(payload["failures"][0]["reason"], "worktree-owner-record-invalid")
        self.assertTrue(registry.is_symlink())

    def test_managed_inventory_preserves_registry_mismatch_and_outside_code_root(self) -> None:
        mismatch_target = self.add_worktree("mismatch", branch="repo-wt-other")
        ctx = wtree.repo_context(self.repo)
        mismatch = self.registry_entry("mismatch")
        wtree.write_managed_registry(ctx, {mismatch.branch: mismatch})

        mismatch_payload = wtree.managed_inventory(ctx, self.code_root)
        mismatch_item = self.find_item(
            mismatch_payload["preserved"], item_type="worktree", path=mismatch_target
        )
        mismatch_branch = self.find_item(
            mismatch_payload["preserved"], item_type="branch", branch="repo-wt-other"
        )
        self.assertEqual(mismatch_item["reason"], "worktree-owner-record-mismatch")
        self.assertEqual(mismatch_branch["reason"], "branch-owner-unproven")

        wtree.managed_registry_path(ctx).unlink()
        outside_root = self.base / "narrow-root"
        outside_root.mkdir()
        outside_payload = wtree.managed_inventory(ctx, outside_root)
        outside_item = self.find_item(
            outside_payload["preserved"], item_type="worktree", path=mismatch_target
        )
        self.assertEqual(outside_item["reason"], "worktree-unmanaged")

    def test_managed_inventory_includes_registry_owned_removed_worktree_branch(self) -> None:
        branch = "repo-wt-retained"
        wtree.git(self.repo, "branch", branch, "main")
        ctx = wtree.repo_context(self.repo)
        entry = self.registry_entry("retained", state="worktree-removed")
        wtree.write_managed_registry(ctx, {branch: entry})

        payload = wtree.managed_inventory(ctx, self.code_root)

        item = self.find_item(payload["managed"], item_type="branch", branch=branch)
        self.assertEqual(item["path"], None)
        self.assertEqual(item["head"], self.head)
        self.assertEqual(item["ownership_source"], "registry")

    def test_managed_inventory_preserves_removed_branch_outside_code_root(self) -> None:
        branch = "repo-wt-outside"
        wtree.git(self.repo, "branch", branch, "main")
        ctx = wtree.repo_context(self.repo)
        entry = self.registry_entry("outside", state="worktree-removed")
        wtree.write_managed_registry(ctx, {branch: entry})
        narrow_root = self.repo / "nested-code-root"
        narrow_root.mkdir()

        payload = wtree.managed_inventory(ctx, narrow_root)

        item = self.find_item(payload["preserved"], item_type="branch", branch=branch)
        self.assertEqual(item["reason"], "branch-owner-unproven")
        self.assertEqual(payload["managed"], [])

    def test_managed_inventory_preserves_malformed_session_owner_record(self) -> None:
        target = self.add_worktree("malformed")
        state_path = wtree.session_state_path(target)
        state_path.write_text('{"source": "create"}\n', encoding="utf-8")
        ctx = wtree.repo_context(self.repo)

        payload = wtree.managed_inventory(ctx, self.code_root)

        item = self.find_item(payload["preserved"], item_type="worktree", path=target)
        self.assertEqual(item["reason"], "worktree-owner-record-invalid")
        self.assertEqual(payload["managed"], [])

    def test_managed_status_cli_is_byte_for_byte_read_only(self) -> None:
        remote = self.base / "remote.git"
        writer = self.base / "remote-writer"
        wtree.run(["git", "init", "--bare", "-b", "main", str(remote)])
        wtree.git(self.repo, "remote", "add", "origin", str(remote))
        wtree.git(self.repo, "push", "-u", "origin", "main")
        wtree.run(["git", "clone", str(remote), str(writer)])
        wtree.git(writer, "config", "user.email", "codex@example.invalid")
        wtree.git(writer, "config", "user.name", "Codex Test")
        (writer / "REMOTE.md").write_text("new remote commit\n", encoding="utf-8")
        wtree.git(writer, "add", "REMOTE.md")
        wtree.git(writer, "commit", "-m", "advance remote")
        wtree.git(writer, "push", "origin", "main")
        target = self.add_worktree("cli")
        self.write_state(target)
        ctx = wtree.repo_context(self.repo)
        entry = self.registry_entry("cli")
        wtree.write_managed_registry(ctx, {entry.branch: entry})
        registry = wtree.managed_registry_path(ctx)
        refs_before = wtree.run(["git", "-C", str(self.repo), "show-ref"]).stdout.encode()
        registry_before = registry.read_bytes()
        worktrees_before = wtree.run(
            ["git", "-C", str(self.repo), "worktree", "list", "--porcelain"]
        ).stdout.encode()

        proc = wtree.run(
            [
                sys.executable,
                str(SCRIPT),
                "managed-status",
                "--repo",
                str(self.repo),
                "--code-root",
                str(self.code_root),
                "--json",
            ]
        )
        payload = json.loads(proc.stdout)

        self.assertEqual(payload["managed"][0]["ownership_source"], "registry")
        self.assertEqual(payload["origin_main"], self.head)
        self.assertEqual(wtree.run(["git", "-C", str(self.repo), "show-ref"]).stdout.encode(), refs_before)
        self.assertEqual(registry.read_bytes(), registry_before)
        self.assertEqual(
            wtree.run(["git", "-C", str(self.repo), "worktree", "list", "--porcelain"]).stdout.encode(),
            worktrees_before,
        )


class CleanupMergedTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tempdir = tempfile.TemporaryDirectory(prefix="wtree-cleanup-test-")
        self.addCleanup(self.tempdir.cleanup)
        self.base = Path(self.tempdir.name)
        self.code_root = self.base / "Codes"
        self.code_root.mkdir()
        self.remote = self.base / "remote.git"
        self.repo = self.code_root / "repo"
        wtree.run(["git", "init", "--bare", "-b", "main", str(self.remote)])
        wtree.run(["git", "init", "-b", "main", str(self.repo)])
        wtree.git(self.repo, "config", "user.email", "codex@example.invalid")
        wtree.git(self.repo, "config", "user.name", "Codex Test")
        (self.repo / "README.md").write_text("cleanup test\n", encoding="utf-8")
        wtree.git(self.repo, "add", "README.md")
        wtree.git(self.repo, "commit", "-m", "init")
        wtree.git(self.repo, "remote", "add", "origin", str(self.remote))
        wtree.git(self.repo, "push", "-u", "origin", "main")
        self.main_head = wtree.git(self.repo, "rev-parse", "HEAD")

    def add_managed_worktree(
        self,
        slug: str,
        *,
        registry: bool = True,
        registry_base: str = "origin/main",
    ) -> tuple[Path, str]:
        branch = f"repo-wt-{slug}"
        target = (self.code_root / branch).resolve()
        wtree.git(self.repo, "worktree", "add", "-b", branch, str(target), "main")
        wtree.write_session_state(
            target,
            base="origin/main",
            branch=branch,
            detached=False,
            main_worktree=self.repo,
            source="create",
        )
        if registry:
            ctx = wtree.repo_context(self.repo)
            entry = wtree.ManagedWorktree(
                branch=branch,
                main_worktree=self.repo.resolve(),
                worktree=target,
                base=registry_base,
                created_at="2026-08-27T00:00:00+00:00",
                state="active",
            )
            entries = wtree.load_managed_registry(ctx)
            entries[branch] = entry
            wtree.write_managed_registry(ctx, entries)
        return target, branch

    @staticmethod
    def item(items, *, item_type: str, branch: str):
        for item in items:
            if item["item_type"] == item_type and item["branch"] == branch:
                return item
        raise AssertionError(f"missing {item_type} {branch}: {items!r}")

    def cleanup(self):
        with mock.patch.object(wtree, "detect_active_worktree_paths", return_value=(set(), [])):
            return wtree.cleanup_merged_worktrees(wtree.repo_context(self.repo), self.code_root)

    def planned_targets(self) -> tuple[Path, list[dict[str, object]]]:
        inventory = wtree.managed_inventory(wtree.repo_context(self.repo), self.code_root)
        return Path(inventory["common_dir"]), inventory["managed"]

    def test_fetch_exact_origin_main_rewinds_and_does_not_fetch_tags(self) -> None:
        writer = self.base / "writer"
        wtree.run(["git", "clone", str(self.remote), str(writer)])
        wtree.git(writer, "config", "user.email", "codex@example.invalid")
        wtree.git(writer, "config", "user.name", "Codex Test")
        (writer / "REMOTE.md").write_text("advance\n", encoding="utf-8")
        wtree.git(writer, "add", "REMOTE.md")
        wtree.git(writer, "commit", "-m", "advance")
        advanced = wtree.git(writer, "rev-parse", "HEAD")
        wtree.git(writer, "tag", "remote-only-tag")
        wtree.git(writer, "push", "origin", "main", "refs/tags/remote-only-tag")

        ctx = wtree.repo_context(self.repo)
        self.assertEqual(wtree.fetch_exact_origin_main(ctx), advanced)
        self.assertFalse(wtree.ref_exists(self.repo, "refs/tags/remote-only-tag"))

        wtree.git(writer, "reset", "--hard", self.main_head)
        wtree.git(writer, "push", "--force", "origin", "main")
        self.assertEqual(wtree.fetch_exact_origin_main(ctx), self.main_head)
        self.assertEqual(wtree._origin_main_head(ctx), self.main_head)

    def test_git_operation_reason_detects_merge_marker(self) -> None:
        target, _ = self.add_managed_worktree("operation")
        marker = Path(wtree.git(target, "rev-parse", "--git-path", "MERGE_HEAD"))
        if not marker.is_absolute():
            marker = target / marker
        marker.write_text(self.main_head + "\n", encoding="utf-8")

        self.assertEqual(wtree.git_operation_reason(target), "merge")

    def test_cleanup_removes_only_clean_merged_worktree_then_branch(self) -> None:
        target, branch = self.add_managed_worktree("done")

        payload = self.cleanup()

        self.assertFalse(target.exists())
        self.assertFalse(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))
        self.assertEqual(wtree.load_managed_registry(wtree.repo_context(self.repo)), {})
        self.assertEqual(self.item(payload["cleaned"], item_type="worktree", branch=branch)["head"], self.main_head)
        self.assertEqual(self.item(payload["cleaned"], item_type="branch", branch=branch)["head"], self.main_head)
        self.assertEqual(payload["origin_main"], self.main_head)
        self.assertEqual(payload["worktrees"]["cleaned"], 1)
        self.assertEqual(payload["branches"]["cleaned"], 1)

    def test_cleanup_plan_binding_handles_removed_branches_before_preserved_paths(self) -> None:
        preserved, _ = self.add_managed_worktree("aaa-dirty")
        (preserved / "UNTRACKED.md").write_text("keep\n", encoding="utf-8")
        first, first_branch = self.add_managed_worktree("yyy-clean")
        second, second_branch = self.add_managed_worktree("zzz-clean")
        expected_common_dir, expected_targets = self.planned_targets()
        with mock.patch.object(wtree, "detect_active_worktree_paths", return_value=(set(), [])):
            result = wtree.cleanup_merged_worktrees(
                wtree.repo_context(self.repo), self.code_root,
                expected_common_dir=expected_common_dir, expected_targets=expected_targets,
            )
        self.assertEqual(result["failures"], [])
        self.assertTrue((preserved / "UNTRACKED.md").exists())
        self.assertFalse(first.exists())
        self.assertFalse(second.exists())
        self.assertFalse(wtree.ref_exists(self.repo, f"refs/heads/{first_branch}"))
        self.assertFalse(wtree.ref_exists(self.repo, f"refs/heads/{second_branch}"))
        self.assertEqual(result["worktrees"]["cleaned"], 2)
        self.assertEqual(result["branches"]["cleaned"], 2)

    def test_cleanup_plan_binding_rejects_branch_head_drift_before_mutation(self) -> None:
        target, branch = self.add_managed_worktree("planned-head")
        expected_common_dir, expected_targets = self.planned_targets()
        (target / "DRIFT.md").write_text("drift\n", encoding="utf-8")
        wtree.git(target, "add", "DRIFT.md")
        wtree.git(target, "commit", "-m", "drift")

        payload = wtree.cleanup_merged_worktrees(
            wtree.repo_context(self.repo),
            self.code_root,
            expected_common_dir=expected_common_dir,
            expected_targets=expected_targets,
        )

        self.assertEqual(payload["failures"][0]["reason"], "repo-plan-mismatch")
        self.assertTrue(target.exists())
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))

    def test_cleanup_plan_binding_rejects_new_candidate_before_mutation(self) -> None:
        first_target, first_branch = self.add_managed_worktree("planned-first")
        expected_common_dir, expected_targets = self.planned_targets()
        second_target, second_branch = self.add_managed_worktree("planned-second")

        payload = wtree.cleanup_merged_worktrees(
            wtree.repo_context(self.repo),
            self.code_root,
            expected_common_dir=expected_common_dir,
            expected_targets=expected_targets,
        )

        self.assertEqual(payload["failures"][0]["reason"], "repo-plan-mismatch")
        self.assertTrue(first_target.exists())
        self.assertTrue(second_target.exists())
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{first_branch}"))
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{second_branch}"))

    def test_cleanup_plan_binding_rejects_new_candidate_created_during_fetch(self) -> None:
        first_target, first_branch = self.add_managed_worktree("planned-fetch-first")
        expected_common_dir, expected_targets = self.planned_targets()
        real_fetch = wtree.fetch_exact_origin_main
        created: list[tuple[Path, str]] = []

        def create_candidate_during_fetch(ctx):
            origin_main = real_fetch(ctx)
            created.append(self.add_managed_worktree("planned-fetch-second"))
            return origin_main

        with mock.patch.object(
            wtree,
            "fetch_exact_origin_main",
            side_effect=create_candidate_during_fetch,
        ):
            payload = wtree.cleanup_merged_worktrees(
                wtree.repo_context(self.repo),
                self.code_root,
                expected_common_dir=expected_common_dir,
                expected_targets=expected_targets,
            )

        second_target, second_branch = created[0]
        self.assertEqual(payload["failures"][0]["reason"], "repo-plan-mismatch")
        self.assertTrue(first_target.exists())
        self.assertTrue(second_target.exists())
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{first_branch}"))
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{second_branch}"))

    def test_cleanup_plan_binding_stops_after_drift_before_second_worktree_removal(self) -> None:
        first_target, first_branch = self.add_managed_worktree("planned-race-first")
        second_target, second_branch = self.add_managed_worktree("planned-race-second")
        expected_common_dir, expected_targets = self.planned_targets()
        real_inventory = wtree.managed_inventory
        injected: list[tuple[Path, str]] = []

        def inject_before_second_removal(ctx, code_root):
            registered_paths = {worktree.path.resolve() for worktree in wtree.repo_context(self.repo).worktrees}
            if first_target.resolve() not in registered_paths and not injected:
                injected.append(self.add_managed_worktree("planned-race-injected"))
            return real_inventory(wtree.repo_context(ctx.root), code_root)

        with (
            mock.patch.object(wtree, "detect_active_worktree_paths", return_value=(set(), [])),
            mock.patch.object(wtree, "managed_inventory", side_effect=inject_before_second_removal),
        ):
            payload = wtree.cleanup_merged_worktrees(
                wtree.repo_context(self.repo),
                self.code_root,
                expected_common_dir=expected_common_dir,
                expected_targets=expected_targets,
            )

        self.assertEqual(len(injected), 1, "cleanup must re-inventory before the second removal")
        injected_target, injected_branch = injected[0]
        self.assertFalse(first_target.exists())
        self.assertTrue(second_target.exists())
        self.assertTrue(injected_target.exists())
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{first_branch}"))
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{second_branch}"))
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{injected_branch}"))
        self.assertTrue(any(item["reason"] == "repo-plan-mismatch" for item in payload["failures"]))

    def test_cleanup_plan_binding_stops_before_branch_delete_after_inventory_drift(self) -> None:
        target, branch = self.add_managed_worktree("planned-branch-race")
        expected_common_dir, expected_targets = self.planned_targets()
        real_inventory = wtree.managed_inventory
        real_run = wtree.run
        injected: list[tuple[Path, str]] = []
        branch_deletions: list[list[str]] = []

        def inject_before_branch_delete(ctx, code_root):
            registered_paths = {worktree.path.resolve() for worktree in wtree.repo_context(self.repo).worktrees}
            if target.resolve() not in registered_paths and not injected:
                injected.append(self.add_managed_worktree("planned-branch-injected"))
            return real_inventory(wtree.repo_context(ctx.root), code_root)

        def record_branch_delete(args, **kwargs):
            if args[-4:] == ["branch", "-d", "--", branch]:
                branch_deletions.append(list(args))
            return real_run(args, **kwargs)

        with (
            mock.patch.object(wtree, "detect_active_worktree_paths", return_value=(set(), [])),
            mock.patch.object(wtree, "managed_inventory", side_effect=inject_before_branch_delete),
            mock.patch.object(wtree, "run", side_effect=record_branch_delete),
        ):
            payload = wtree.cleanup_merged_worktrees(
                wtree.repo_context(self.repo),
                self.code_root,
                expected_common_dir=expected_common_dir,
                expected_targets=expected_targets,
            )

        self.assertEqual(len(injected), 1, "cleanup must re-inventory before branch deletion")
        injected_target, injected_branch = injected[0]
        self.assertFalse(target.exists())
        self.assertTrue(injected_target.exists())
        self.assertEqual(branch_deletions, [])
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{injected_branch}"))
        self.assertTrue(any(item["reason"] == "repo-plan-mismatch" for item in payload["failures"]))

    def test_cleanup_plan_binding_cleans_multiple_candidates_without_drift(self) -> None:
        first_target, first_branch = self.add_managed_worktree("planned-clean-first")
        second_target, second_branch = self.add_managed_worktree("planned-clean-second")
        expected_common_dir, expected_targets = self.planned_targets()

        with mock.patch.object(wtree, "detect_active_worktree_paths", return_value=(set(), [])):
            payload = wtree.cleanup_merged_worktrees(
                wtree.repo_context(self.repo),
                self.code_root,
                expected_common_dir=expected_common_dir,
                expected_targets=expected_targets,
            )

        self.assertFalse(first_target.exists())
        self.assertFalse(second_target.exists())
        self.assertFalse(wtree.ref_exists(self.repo, f"refs/heads/{first_branch}"))
        self.assertFalse(wtree.ref_exists(self.repo, f"refs/heads/{second_branch}"))
        self.assertEqual(payload["worktrees"]["cleaned"], 2)
        self.assertEqual(payload["branches"]["cleaned"], 2)

    def test_cleanup_plan_binding_rejects_replaced_repository_path(self) -> None:
        target, _branch = self.add_managed_worktree("planned-replaced")
        expected_common_dir, expected_targets = self.planned_targets()
        displaced_repo = self.base / "displaced-repo"
        displaced_target = self.base / "displaced-worktree"
        target.rename(displaced_target)
        self.repo.rename(displaced_repo)
        self.repo.mkdir()
        wtree.run(["git", "init", "-b", "main", str(self.repo)])
        wtree.git(self.repo, "config", "user.email", "codex@example.invalid")
        wtree.git(self.repo, "config", "user.name", "Codex Test")
        (self.repo / "REPLACEMENT.md").write_text("replacement\n", encoding="utf-8")
        wtree.git(self.repo, "add", "REPLACEMENT.md")
        wtree.git(self.repo, "commit", "-m", "replacement")

        payload = wtree.cleanup_merged_worktrees(
            wtree.repo_context(self.repo),
            self.code_root,
            expected_common_dir=expected_common_dir,
            expected_targets=expected_targets,
        )

        self.assertEqual(payload["failures"][0]["reason"], "repo-plan-mismatch")
        self.assertTrue((self.repo / "REPLACEMENT.md").exists())
        self.assertTrue(displaced_target.exists())

    def test_cleanup_migrates_legacy_create_record_only_when_eligible(self) -> None:
        target, branch = self.add_managed_worktree("legacy", registry=False)

        payload = self.cleanup()

        self.assertFalse(target.exists())
        self.assertFalse(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))
        self.assertEqual(self.item(payload["cleaned"], item_type="branch", branch=branch)["ownership_source"], "session-state")
        self.assertEqual(wtree.load_managed_registry(wtree.repo_context(self.repo)), {})

    def test_cleanup_preserves_dirty_and_unmerged_worktrees(self) -> None:
        dirty_target, dirty_branch = self.add_managed_worktree("dirty")
        (dirty_target / "UNTRACKED.md").write_text("do not delete\n", encoding="utf-8")
        unstaged_target, unstaged_branch = self.add_managed_worktree("unstaged")
        (unstaged_target / "README.md").write_text("unstaged\n", encoding="utf-8")
        staged_target, staged_branch = self.add_managed_worktree("staged")
        (staged_target / "STAGED.md").write_text("staged\n", encoding="utf-8")
        wtree.git(staged_target, "add", "STAGED.md")
        unmerged_target, unmerged_branch = self.add_managed_worktree("unmerged")
        (unmerged_target / "FEATURE.md").write_text("feature\n", encoding="utf-8")
        wtree.git(unmerged_target, "add", "FEATURE.md")
        wtree.git(unmerged_target, "commit", "-m", "unmerged")

        payload = self.cleanup()

        self.assertEqual(self.item(payload["preserved"], item_type="worktree", branch=dirty_branch)["reason"], "worktree-dirty")
        self.assertEqual(self.item(payload["preserved"], item_type="worktree", branch=unstaged_branch)["reason"], "worktree-dirty")
        self.assertEqual(self.item(payload["preserved"], item_type="worktree", branch=staged_branch)["reason"], "worktree-dirty")
        self.assertEqual(self.item(payload["preserved"], item_type="worktree", branch=unmerged_branch)["reason"], "worktree-unmerged-head")
        self.assertTrue(dirty_target.exists())
        self.assertTrue(unstaged_target.exists())
        self.assertTrue(staged_target.exists())
        self.assertTrue(unmerged_target.exists())
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{dirty_branch}"))
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{unmerged_branch}"))

    def test_cleanup_fails_closed_when_active_visibility_is_uncertain(self) -> None:
        target, branch = self.add_managed_worktree("uncertain")

        with mock.patch.object(
            wtree,
            "detect_active_worktree_paths",
            return_value=(set(), ["process visibility incomplete"]),
        ):
            payload = wtree.cleanup_merged_worktrees(wtree.repo_context(self.repo), self.code_root)

        item = self.item(payload["preserved"], item_type="worktree", branch=branch)
        self.assertEqual(item["reason"], "worktree-active-state-uncertain")
        self.assertTrue(target.exists())
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))

    def test_cleanup_refreshes_active_detection_before_each_candidate(self) -> None:
        first_target, first_branch = self.add_managed_worktree("active-first")
        second_target, second_branch = self.add_managed_worktree("active-second")

        with mock.patch.object(
            wtree,
            "detect_active_worktree_paths",
            side_effect=[(set(), []), (set(), []), ({second_target}, [])],
        ) as detector:
            payload = wtree.cleanup_merged_worktrees(
                wtree.repo_context(self.repo),
                self.code_root,
            )

        self.assertEqual(detector.call_count, 3)
        self.item(payload["cleaned"], item_type="worktree", branch=first_branch)
        second = self.item(payload["preserved"], item_type="worktree", branch=second_branch)
        self.assertEqual(second["reason"], "worktree-active")
        self.assertFalse(first_target.exists())
        self.assertTrue(second_target.exists())

    def test_cleanup_preserves_active_and_git_operation_worktrees(self) -> None:
        active_target, active_branch = self.add_managed_worktree("active")
        operation_target, operation_branch = self.add_managed_worktree("operation-preserve")
        marker = Path(wtree.git(operation_target, "rev-parse", "--git-path", "MERGE_HEAD"))
        if not marker.is_absolute():
            marker = operation_target / marker
        marker.write_text(self.main_head + "\n", encoding="utf-8")

        with mock.patch.object(
            wtree,
            "detect_active_worktree_paths",
            return_value=({active_target}, []),
        ):
            payload = wtree.cleanup_merged_worktrees(wtree.repo_context(self.repo), self.code_root)

        self.assertEqual(self.item(payload["preserved"], item_type="worktree", branch=active_branch)["reason"], "worktree-active")
        self.assertEqual(self.item(payload["preserved"], item_type="worktree", branch=operation_branch)["reason"], "worktree-git-operation-in-progress")
        self.assertTrue(active_target.exists())
        self.assertTrue(operation_target.exists())

    def test_cleanup_preserves_locked_and_current_process_worktrees(self) -> None:
        locked_target, locked_branch = self.add_managed_worktree("locked")
        current_target, current_branch = self.add_managed_worktree("current")
        wtree.git(self.repo, "worktree", "lock", str(locked_target))

        with (
            mock.patch.object(wtree, "detect_active_worktree_paths", return_value=(set(), [])),
            mock.patch.object(wtree.Path, "cwd", return_value=current_target),
        ):
            payload = wtree.cleanup_merged_worktrees(wtree.repo_context(self.repo), self.code_root)

        self.assertEqual(self.item(payload["preserved"], item_type="worktree", branch=locked_branch)["reason"], "worktree-locked")
        self.assertEqual(self.item(payload["preserved"], item_type="worktree", branch=current_branch)["reason"], "worktree-active")
        self.assertTrue(locked_target.exists())
        self.assertTrue(current_target.exists())

    def test_cleanup_does_not_prune_an_unrelated_prunable_worktree(self) -> None:
        clean_target, clean_branch = self.add_managed_worktree("clean")
        prunable_target, prunable_branch = self.add_managed_worktree("prunable")
        moved_target = self.base / "moved-prunable"
        prunable_target.rename(moved_target)

        payload = self.cleanup()

        self.assertFalse(clean_target.exists())
        self.assertFalse(wtree.ref_exists(self.repo, f"refs/heads/{clean_branch}"))
        item = self.item(payload["preserved"], item_type="worktree", branch=prunable_branch)
        self.assertEqual(item["reason"], "worktree-prunable")
        registration = wtree.git(self.repo, "worktree", "list", "--porcelain")
        self.assertIn(str(prunable_target), registration)
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{prunable_branch}"))

    def test_cleanup_orphan_registry_branch_follows_branch_half(self) -> None:
        branch = "repo-wt-orphan"
        wtree.git(self.repo, "branch", branch, "main")
        ctx = wtree.repo_context(self.repo)
        entry = wtree.ManagedWorktree(
            branch=branch,
            main_worktree=self.repo.resolve(),
            worktree=(self.code_root / branch).resolve(),
            base="origin/main",
            created_at="2026-08-27T00:00:00+00:00",
            state="worktree-removed",
        )
        wtree.write_managed_registry(ctx, {branch: entry})

        payload = self.cleanup()

        self.assertFalse(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))
        self.assertEqual(self.item(payload["cleaned"], item_type="branch", branch=branch)["reason"], None)
        self.assertEqual(wtree.load_managed_registry(wtree.repo_context(self.repo)), {})

    def test_cleanup_requires_origin_main_base_for_registry_active_worktree(self) -> None:
        target, branch = self.add_managed_worktree("wrong-base", registry_base="main")

        payload = self.cleanup()

        worktree_item = self.item(payload["preserved"], item_type="worktree", branch=branch)
        branch_item = self.item(payload["preserved"], item_type="branch", branch=branch)
        self.assertEqual(worktree_item["reason"], "worktree-owner-record-mismatch")
        self.assertEqual(branch_item["reason"], "branch-owner-unproven")
        self.assertTrue(target.exists())
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))

    def test_cleanup_requires_origin_main_base_for_registry_orphan_branch(self) -> None:
        branch = "repo-wt-wrong-base-orphan"
        wtree.git(self.repo, "branch", branch, "main")
        ctx = wtree.repo_context(self.repo)
        entry = wtree.ManagedWorktree(
            branch=branch,
            main_worktree=self.repo.resolve(),
            worktree=(self.code_root / branch).resolve(),
            base="main",
            created_at="2026-08-27T00:00:00+00:00",
            state="worktree-removed",
        )
        wtree.write_managed_registry(ctx, {branch: entry})

        payload = self.cleanup()

        item = self.item(payload["preserved"], item_type="branch", branch=branch)
        self.assertEqual(item["reason"], "branch-owner-unproven")
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))

    def test_cleanup_revalidates_orphan_registry_base_after_inventory(self) -> None:
        branch = "repo-wt-orphan-base-race"
        wtree.git(self.repo, "branch", branch, "main")
        ctx = wtree.repo_context(self.repo)
        valid = wtree.ManagedWorktree(
            branch=branch,
            main_worktree=self.repo.resolve(),
            worktree=(self.code_root / branch).resolve(),
            base="origin/main",
            created_at="2026-08-27T00:00:00+00:00",
            state="worktree-removed",
        )
        wtree.write_managed_registry(ctx, {branch: valid})

        def change_base_after_inventory():
            invalid = wtree.ManagedWorktree(
                branch=valid.branch,
                main_worktree=valid.main_worktree,
                worktree=valid.worktree,
                base="main",
                created_at=valid.created_at,
                state=valid.state,
            )
            wtree.write_managed_registry(wtree.repo_context(self.repo), {branch: invalid})
            return set(), []

        with mock.patch.object(
            wtree,
            "detect_active_worktree_paths",
            side_effect=change_base_after_inventory,
        ):
            payload = wtree.cleanup_merged_worktrees(wtree.repo_context(self.repo), self.code_root)

        item = self.item(payload["preserved"], item_type="branch", branch=branch)
        self.assertEqual(item["reason"], "branch-owner-unproven")
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))

    def test_cleanup_preserves_unmerged_orphan_branch(self) -> None:
        target, branch = self.add_managed_worktree("orphan-unmerged")
        (target / "FEATURE.md").write_text("unmerged\n", encoding="utf-8")
        wtree.git(target, "add", "FEATURE.md")
        wtree.git(target, "commit", "-m", "unmerged orphan")
        head = wtree.git(target, "rev-parse", "HEAD")
        wtree.git(self.repo, "worktree", "remove", str(target))
        ctx = wtree.repo_context(self.repo)
        registry = wtree.load_managed_registry(ctx)
        active = registry[branch]
        registry[branch] = wtree.ManagedWorktree(
            branch=active.branch,
            main_worktree=active.main_worktree,
            worktree=active.worktree,
            base=active.base,
            created_at=active.created_at,
            state="worktree-removed",
        )
        wtree.write_managed_registry(ctx, registry)

        payload = self.cleanup()

        item = self.item(payload["preserved"], item_type="branch", branch=branch)
        self.assertEqual(item["reason"], "branch-unmerged")
        self.assertEqual(item["head"], head)
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))

    def test_cleanup_branch_delete_refusal_keeps_registry_ownership(self) -> None:
        target, branch = self.add_managed_worktree("branch-refused")
        real_run = wtree.run

        def reject_branch_delete(args, **kwargs):
            if args[-4:] == ["branch", "-d", "--", branch]:
                return wtree.subprocess.CompletedProcess(args=args, returncode=1, stdout="", stderr="refused")
            return real_run(args, **kwargs)

        with (
            mock.patch.object(wtree, "detect_active_worktree_paths", return_value=(set(), [])),
            mock.patch.object(wtree, "run", side_effect=reject_branch_delete),
        ):
            payload = wtree.cleanup_merged_worktrees(wtree.repo_context(self.repo), self.code_root)

        self.assertFalse(target.exists())
        failure = self.item(payload["failures"], item_type="branch", branch=branch)
        self.assertEqual(failure["reason"], "branch-delete-refused")
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))
        registry = wtree.load_managed_registry(wtree.repo_context(self.repo))
        self.assertEqual(registry[branch].state, "worktree-removed")

    def test_cleanup_fetch_failure_preserves_every_managed_candidate(self) -> None:
        target, branch = self.add_managed_worktree("fetch-failed")
        wtree.git(self.repo, "remote", "set-url", "origin", str(self.base / "missing.git"))

        payload = self.cleanup()

        self.assertEqual(self.item(payload["preserved"], item_type="worktree", branch=branch)["reason"], "repo-fetch-failed")
        self.assertEqual(payload["failures"][0]["reason"], "repo-fetch-failed")
        self.assertTrue(target.exists())
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))

    def test_cleanup_never_uses_force_push_or_remote_deletion(self) -> None:
        target, branch = self.add_managed_worktree("guarded")
        real_run = wtree.run
        seen: list[list[str]] = []

        def guarded_run(args, **kwargs):
            seen.append(list(args))
            self.assertNotIn("push", args)
            self.assertNotIn("--force", args)
            self.assertNotIn("-D", args)
            if "worktree" in args and "remove" in args:
                self.assertNotIn("--force", args)
            return real_run(args, **kwargs)

        with (
            mock.patch.object(wtree, "detect_active_worktree_paths", return_value=(set(), [])),
            mock.patch.object(wtree, "run", side_effect=guarded_run),
        ):
            payload = wtree.cleanup_merged_worktrees(wtree.repo_context(self.repo), self.code_root)

        self.assertFalse(target.exists())
        self.assertFalse(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))
        self.assertEqual(payload["branches"]["cleaned"], 1)
        self.assertTrue(any(command[-4:-1] == ["branch", "-d", "--"] for command in seen))

    def test_cleanup_failed_worktree_remove_preserves_branch(self) -> None:
        target, branch = self.add_managed_worktree("refused")

        with (
            mock.patch.object(wtree, "detect_active_worktree_paths", return_value=(set(), [])),
            mock.patch.object(wtree, "_remove_worktree_locked", side_effect=wtree.WtreeError("refused")),
        ):
            payload = wtree.cleanup_merged_worktrees(wtree.repo_context(self.repo), self.code_root)

        self.assertEqual(self.item(payload["failures"], item_type="worktree", branch=branch)["reason"], "worktree-remove-refused")
        self.assertEqual(self.item(payload["preserved"], item_type="branch", branch=branch)["reason"], "branch-checked-out")
        self.assertTrue(target.exists())
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))

    def test_cleanup_cli_has_no_force_option(self) -> None:
        parser = wtree.build_parser()
        args = parser.parse_args(
            [
                "cleanup-merged",
                "--repo",
                str(self.repo),
                "--code-root",
                str(self.code_root),
                "--json",
            ]
        )
        self.assertFalse(hasattr(args, "force"))
        with self.assertRaises(SystemExit):
            parser.parse_args(
                [
                    "cleanup-merged",
                    "--repo",
                    str(self.repo),
                    "--code-root",
                    str(self.code_root),
                    "--json",
                    "--force",
                ]
            )

    def test_public_non_force_remove_rechecks_dirty_state_inside_lock(self) -> None:
        target, _ = self.add_managed_worktree("race", registry=False)
        args = wtree.build_parser().parse_args(
            ["remove", "--repo", str(self.repo), "--path", str(target)]
        )

        @contextlib.contextmanager
        def dirty_before_lock_yields(_ctx):
            (target / "RACE.md").write_text("became dirty\n", encoding="utf-8")
            yield

        with (
            mock.patch.object(wtree, "repo_lock", side_effect=dirty_before_lock_yields),
            self.assertRaises(wtree.WtreeError),
        ):
            args.func(args)

        self.assertTrue(target.exists())

    def test_public_remove_refuses_identity_change_before_locked_mutation(self) -> None:
        target, branch = self.add_managed_worktree("public-identity-race", registry=False)
        args = wtree.build_parser().parse_args(
            ["remove", "--repo", str(self.repo), "--path", str(target)]
        )

        @contextlib.contextmanager
        def detach_before_lock_yields(_ctx):
            wtree.git(target, "switch", "--detach")
            yield

        with (
            mock.patch.object(wtree, "repo_lock", side_effect=detach_before_lock_yields),
            self.assertRaisesRegex(wtree.WtreeError, "identity changed"),
        ):
            args.func(args)

        self.assertTrue(target.exists())
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))

    def test_cleanup_refuses_identity_race_after_final_safety_check(self) -> None:
        target, branch = self.add_managed_worktree("cleanup-identity-race")
        real_safety = wtree._worktree_safety_reason
        calls = 0

        def detach_after_final_safety(*args, **kwargs):
            nonlocal calls
            calls += 1
            result = real_safety(*args, **kwargs)
            if calls == 2:
                self.assertEqual(result, (None, None))
                wtree.git(target, "switch", "--detach")
            return result

        with (
            mock.patch.object(wtree, "detect_active_worktree_paths", return_value=(set(), [])),
            mock.patch.object(wtree, "_worktree_safety_reason", side_effect=detach_after_final_safety),
        ):
            payload = wtree.cleanup_merged_worktrees(wtree.repo_context(self.repo), self.code_root)

        failure = self.item(payload["failures"], item_type="worktree", branch=branch)
        self.assertEqual(failure["reason"], "worktree-remove-refused")
        self.assertIn("identity changed", failure["detail"])
        self.assertTrue(target.exists())
        self.assertTrue(wtree.ref_exists(self.repo, f"refs/heads/{branch}"))

    def test_active_detector_unsupported_platform_is_uncertain(self) -> None:
        with mock.patch.object(wtree.sys, "platform", "unsupported-os"):
            active, errors = wtree.detect_active_worktree_paths()

        self.assertEqual(active, set())
        self.assertTrue(errors)

    def test_macos_active_detector_accepts_lsof_cwd_records_and_launcher_paths(self) -> None:
        ps = wtree.subprocess.CompletedProcess(
            args=[],
            returncode=0,
            stdout=(
                f"{os.getuid()} 101 /usr/local/bin/codex -C {self.code_root}/repo-wt-codex\n"
                f"{os.getuid()} 102 /Applications/Cursor.app/Contents/MacOS/Cursor --workspace {self.code_root}/repo-wt-cursor\n"
            ),
            stderr="",
        )
        lsof = wtree.subprocess.CompletedProcess(
            args=[],
            returncode=0,
            stdout=f"p101\nfcwd\nn{self.code_root}/repo-wt-cwd\np102\nfcwd\nn/\n",
            stderr="",
        )
        with (
            mock.patch.object(wtree.sys, "platform", "darwin"),
            mock.patch.object(wtree, "run", side_effect=[ps, lsof]),
        ):
            active, errors = wtree.detect_active_worktree_paths()

        self.assertEqual(errors, [])
        self.assertIn((self.code_root / "repo-wt-cwd").resolve(), active)
        self.assertIn((self.code_root / "repo-wt-codex").resolve(), active)
        self.assertIn((self.code_root / "repo-wt-cursor").resolve(), active)

    def test_macos_active_detector_lsof_failure_is_uncertain(self) -> None:
        ps = wtree.subprocess.CompletedProcess(args=[], returncode=0, stdout="", stderr="")
        lsof = wtree.subprocess.CompletedProcess(args=[], returncode=1, stdout="", stderr="denied")
        with (
            mock.patch.object(wtree.sys, "platform", "darwin"),
            mock.patch.object(wtree, "run", side_effect=[ps, lsof]),
        ):
            active, errors = wtree.detect_active_worktree_paths()

        self.assertEqual(active, set())
        self.assertTrue(errors)


class SkillContractTests(unittest.TestCase):
    def test_skill_documents_owned_cleanup_invariants(self) -> None:
        skill = Path(__file__).resolve().parents[1].joinpath("SKILL.md").read_text(encoding="utf-8")
        self.assertIn("wtree-managed.json", skill)
        self.assertIn("`source=create`", skill)
        self.assertIn("never uses force", skill)
        self.assertIn("never deletes remote branches", skill)
        self.assertIn("never archives Git objects", skill)
        self.assertIn("`git branch -d`", skill)
        self.assertIn("repo-plan-mismatch", skill)
        self.assertIn("repository-submodule", skill)


if __name__ == "__main__":
    unittest.main()
