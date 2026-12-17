import importlib.util
import io
import json
import os
import socket
import sqlite3
import stat
import subprocess
import tempfile
import sys
import threading
import time
import unittest
from contextlib import redirect_stdout
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock


SCRIPT_PATH = Path(__file__).with_name("session_cleanup.py")
REPO_ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("session_cleanup", SCRIPT_PATH)
if SPEC is None or SPEC.loader is None:
    raise ImportError(f"unable to load {SCRIPT_PATH}")
cleanup = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = cleanup
SPEC.loader.exec_module(cleanup)


def write_json(path: Path, value: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value), encoding="utf-8")


def write_jsonl(path: Path, values: list[object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(json.dumps(value) for value in values) + "\n", encoding="utf-8")


def create_opencode_db(path: Path, session_ids: tuple[str, ...]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with sqlite3.connect(path) as con:
        con.execute(
            "CREATE TABLE session "
            "(id TEXT PRIMARY KEY, title TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER)"
        )
        con.execute("CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT)")
        con.execute(
            "CREATE TABLE part "
            "(id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT)"
        )
        for index, session_id in enumerate(session_ids):
            con.execute(
                "INSERT INTO session VALUES (?, ?, ?, ?, ?)",
                (session_id, f"OpenCode {index}", f"/tmp/opencode-{index}", 1_785_542_400_000, 1_785_546_000_000),
            )


def create_hermes_db(path: Path, session_ids: tuple[str, ...]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with sqlite3.connect(path) as con:
        con.execute(
            "CREATE TABLE sessions "
            "(id TEXT PRIMARY KEY, title TEXT, cwd TEXT, started_at INTEGER, ended_at INTEGER)"
        )
        con.execute("CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT)")
        for index, session_id in enumerate(session_ids):
            con.execute(
                "INSERT INTO sessions VALUES (?, ?, ?, ?, ?)",
                (session_id, f"Hermes {index}", f"/tmp/hermes-{index}", 1_785_542_400, 1_785_546_000),
            )


def create_live_codeg_db(
    path: Path,
    conversations: tuple[tuple[object, ...], ...],
    opened_tabs: tuple[tuple[int, int], ...] = (),
    folders: tuple[tuple[int, str], ...] = (),
) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with sqlite3.connect(path) as con:
        con.execute(
            "CREATE TABLE conversation ("
            "id INTEGER PRIMARY KEY, folder_id INTEGER, title TEXT, agent_type TEXT, status TEXT, "
            "external_id TEXT, parent_id INTEGER, updated_at TEXT, deleted_at TEXT, pinned_at TEXT)"
        )
        con.execute("CREATE TABLE opened_tab (conversation_id INTEGER, is_active INTEGER)")
        con.execute(
            "CREATE TABLE folder (id INTEGER PRIMARY KEY, path TEXT, kind TEXT, deleted_at TEXT)"
        )
        con.executemany(
            "INSERT INTO conversation VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            conversations,
        )
        con.executemany("INSERT INTO opened_tab VALUES (?, ?)", opened_tabs)
        con.executemany(
            "INSERT INTO folder (id, path, kind, deleted_at) VALUES (?, ?, 'chat', NULL)",
            folders,
        )


def create_codeg_api_db(
    path: Path,
    port: object | None,
    token: object | None,
    conversation_ids: tuple[int, ...] = (42,),
) -> None:
    create_live_codeg_db(
        path,
        tuple(
            (
                conversation_id,
                None,
                "Delete through API",
                "claude",
                "completed",
                f"external-{conversation_id}",
                None,
                "2000-01-01T00:00:00Z",
                None,
                None,
            )
            for conversation_id in conversation_ids
        ),
    )
    metadata = []
    if port is not None:
        metadata.append(("web_service_port", port))
    if token is not None:
        metadata.append(("web_service_token", token))
    with sqlite3.connect(path) as con:
        con.execute(
            "CREATE TABLE app_metadata (key TEXT, value TEXT, deleted_at TEXT)"
        )
        con.executemany(
            "INSERT INTO app_metadata (key, value, deleted_at) VALUES (?, ?, NULL)",
            metadata,
        )


class CodeGTestServer:
    def __init__(
        self,
        status: int = 204,
        delay: float = 0.0,
        codeg_db: Path | None = None,
        backup_root: Path | None = None,
        redirect_url: str | None = None,
        redirect_status: int = 302,
        health_status: int = 200,
    ):
        self.status = status
        self.delay = delay
        self.codeg_db = codeg_db
        self.backup_root = backup_root
        self.redirect_url = redirect_url
        self.redirect_status = redirect_status
        self.health_status = health_status
        self.requests: list[dict[str, object]] = []
        self.backup_snapshots: list[dict[str, object]] = []
        outer = self

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(length).decode("utf-8"))
                outer.requests.append(
                    {
                        "path": self.path,
                        "authorization": self.headers.get("Authorization"),
                        "body": body,
                    }
                )
                if outer.backup_root is not None:
                    backup_dirs = sorted(
                        path for path in outer.backup_root.iterdir() if path.is_dir()
                    )
                    backup_dir = backup_dirs[-1]
                    manifest_path = backup_dir / "manifest.json"
                    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
                    database_backups = manifest.get("database_backups", [])
                    outer.backup_snapshots.append(
                        {
                            "archive_exists": (backup_dir / "deleted-sessions.tar.gz").exists(),
                            "database_backup_count": len(database_backups),
                            "database_backups_exist": all(
                                Path(entry["backup"]).exists() for entry in database_backups
                            ),
                        }
                    )
                if self.path == "/api/health":
                    self.send_response(outer.health_status)
                    self.end_headers()
                    return
                if outer.delay:
                    time.sleep(outer.delay)
                if outer.redirect_url is not None:
                    self.send_response(outer.redirect_status)
                    self.send_header("Location", outer.redirect_url)
                    self.end_headers()
                    return
                if outer.status < 400 and outer.codeg_db is not None:
                    with sqlite3.connect(outer.codeg_db) as con:
                        con.execute(
                            "UPDATE conversation SET deleted_at = ? WHERE id = ?",
                            ("2026-08-25T00:00:00Z", body["conversationId"]),
                        )
                self.send_response(outer.status)
                self.end_headers()

            def do_GET(self) -> None:
                outer.requests.append(
                    {
                        "path": self.path,
                        "authorization": self.headers.get("Authorization"),
                        "body": None,
                    }
                )
                self.send_response(outer.status)
                self.end_headers()

            def log_message(self, _format: str, *_args: object) -> None:
                return

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    @property
    def port(self) -> int:
        return int(self.server.server_address[1])

    def __enter__(self) -> "CodeGTestServer":
        self.thread.start()
        return self

    def __exit__(self, *_args: object) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()


def query_count(path: Path, table: str, where: str = "", parameters: tuple[object, ...] = ()) -> int:
    with sqlite3.connect(path) as con:
        row = con.execute(f"SELECT COUNT(*) FROM {table} {where}", parameters).fetchone()
    if row is None:
        raise AssertionError(f"count query returned no row for {table}")
    return int(row[0])


def declare_database_backups(backup_dir: Path, backup_paths: tuple[Path, ...]) -> None:
    manifest_path = backup_dir / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["database_backups"] = [
        {
            "provider": "opencode",
            "source": str(backup_dir.parent.parent / f"source-{index}.db"),
            "backup": str(backup_path),
        }
        for index, backup_path in enumerate(backup_paths)
    ]
    cleanup.write_private_json(manifest_path, manifest)


def write_git_cleanup_artifact(
    backup_root: Path,
    name: str,
    *,
    status: str = "complete",
    result: object | None = None,
) -> Path:
    backup = backup_root / name
    backup.mkdir(parents=True)
    backup.chmod(0o700)
    if result is None:
        result = {
            "artifact_type": "git-cleanup",
            "artifact_version": 1,
            "status": status,
            "home": str(backup_root.parent),
            "backup_dir": str(backup),
            "git_cleanup": {"summary": {"repositories": 1}},
        }
    cleanup.write_private_json(backup / "result.json", result)
    return backup


class ParserContractTests(unittest.TestCase):
    def test_default_plan_is_full_scope_for_seven_days(self):
        args = cleanup.build_parser().parse_args(["plan", "--home", "/tmp/example"])
        self.assertEqual(args.keep_recent_hours, 168)
        self.assertEqual(args.codex_keep_days, 7)
        self.assertEqual(args.cursor_keep_days, 7)
        self.assertFalse(hasattr(args, "include_cursor"))
        self.assertFalse(hasattr(args, "include_cursor_cache"))

    def test_removed_include_flags_are_rejected(self):
        with self.assertRaises(SystemExit):
            cleanup.build_parser().parse_args(["plan", "--include-cursor"])
        with self.assertRaises(SystemExit):
            cleanup.build_parser().parse_args(["plan", "--include-cursor-cache"])

    def test_negative_retention_windows_are_rejected(self) -> None:
        for flag in (
            "--keep-recent-hours",
            "--codex-keep-days",
            "--cursor-keep-days",
        ):
            with self.subTest(flag=flag), self.assertRaises(SystemExit):
                cleanup.build_parser().parse_args(["plan", flag, "-1"])

    def test_apply_items_includes_planned_item_lists(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            output = io.StringIO()
            with (
                mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
                redirect_stdout(output),
            ):
                exit_code = cleanup.main(
                    [
                        "apply",
                        "--home",
                        str(home),
                        "--codeg-data-dir",
                        str(home / "codeg"),
                        "--backup-root",
                        str(home / "backups"),
                        "--items",
                        "--json",
                    ]
                )

        payload = json.loads(output.getvalue())
        self.assertEqual(exit_code, 0)
        self.assertEqual(payload["items"], {"keep": [], "delete": []})


class WtreeScriptResolutionTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.checkout = self.root / "infra-skills"
        self.home = self.root / "home"
        self.relative = Path("git-worktree-submodule/scripts/wtree.py")
        self.bundled = self.checkout / self.relative
        self.installed = self.home / ".cursor/skills" / self.relative
        self.enterContext(mock.patch.object(
            cleanup, "__file__", str(self.checkout / "host-clean/scripts/session_cleanup.py")
        ))
        self.enterContext(mock.patch.object(Path, "home", return_value=self.home))

    def make_helper(self, path: Path) -> Path:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("# fixture helper\n", encoding="utf-8")
        return path

    def test_split_checkout_resolves_installed_skill_symlink(self) -> None:
        source = self.make_helper(self.root / "agent-skills" / self.relative)
        registry = self.home / ".cursor/skills"
        registry.mkdir(parents=True)
        (registry / "git-worktree-submodule").symlink_to(source.parents[1])

        self.assertEqual(cleanup.resolve_wtree_script(), source)

    def test_bundled_helper_retains_precedence(self) -> None:
        self.make_helper(self.bundled)
        self.make_helper(self.installed)

        self.assertEqual(cleanup.resolve_wtree_script(), self.bundled)

    def test_missing_helper_does_not_guess_sibling_checkout(self) -> None:
        self.make_helper(self.root / "agent-skills" / self.relative)

        self.assertIsNone(cleanup.resolve_wtree_script())

    def test_broken_and_looping_links_fail_closed(self) -> None:
        self.installed.parent.mkdir(parents=True)
        self.installed.symlink_to(self.root / "missing")
        self.assertIsNone(cleanup.resolve_wtree_script())
        self.installed.unlink()
        self.installed.symlink_to(self.installed)
        self.assertIsNone(cleanup.resolve_wtree_script())

    def test_directory_is_not_a_helper(self) -> None:
        self.installed.mkdir(parents=True)

        self.assertIsNone(cleanup.resolve_wtree_script())


class GitWorktreeCleanupTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.home = Path(self.temp_dir.name)
        self.code_root = self.home / "Codes"
        self.code_root.mkdir()

    def tearDown(self) -> None:
        self.temp_dir.cleanup()

    def init_repo(self, path: Path) -> None:
        subprocess.run(
            ["git", "init", "--initial-branch=main", str(path)],
            check=True,
            capture_output=True,
            text=True,
        )
        subprocess.run(
            ["git", "-C", str(path), "config", "user.email", "test@example.com"],
            check=True,
            capture_output=True,
            text=True,
        )
        subprocess.run(
            ["git", "-C", str(path), "config", "user.name", "Test User"],
            check=True,
            capture_output=True,
            text=True,
        )
        (path / "README.md").write_text("fixture\n", encoding="utf-8")
        subprocess.run(
            ["git", "-C", str(path), "add", "README.md"],
            check=True,
            capture_output=True,
            text=True,
        )
        subprocess.run(
            ["git", "-C", str(path), "commit", "-m", "fixture"],
            check=True,
            capture_output=True,
            text=True,
        )

    def provider_payload(
        self,
        repo: Path,
        *,
        managed: list[dict[str, object]] | None = None,
        preserved: list[dict[str, object]] | None = None,
        failures: list[dict[str, object]] | None = None,
    ) -> dict[str, object]:
        return {
            "repo": str(repo),
            "common_dir": str(repo / ".git"),
            "origin_main": "a" * 40,
            "managed": managed or [],
            "preserved": preserved or [],
            "failures": failures or [],
        }

    def test_discovery_deduplicates_linked_worktrees_and_keeps_nested_repositories(self) -> None:
        repo = self.code_root / "primary"
        self.init_repo(repo)
        linked = self.code_root / "linked"
        subprocess.run(
            ["git", "-C", str(repo), "worktree", "add", "-b", "linked", str(linked)],
            check=True,
            capture_output=True,
            text=True,
        )
        nested = repo / "nested"
        self.init_repo(nested)
        symlink = self.code_root / "symlinked"
        symlink.symlink_to(repo, target_is_directory=True)

        repositories, warnings = cleanup.discover_git_repositories(self.code_root)

        self.assertEqual(repositories, [repo.resolve(), nested.resolve()])
        self.assertEqual(warnings, [])

    def test_real_submodule_is_reported_but_never_scheduled_for_provider_mutation(self) -> None:
        submodule_source = self.home / "submodule-source"
        superproject = self.code_root / "superproject"
        self.init_repo(submodule_source)
        self.init_repo(superproject)
        subprocess.run(
            [
                "git",
                "-c",
                "protocol.file.allow=always",
                "-C",
                str(superproject),
                "submodule",
                "add",
                str(submodule_source),
                "modules/submodule",
            ],
            check=True,
            capture_output=True,
            text=True,
        )
        subprocess.run(
            ["git", "-C", str(superproject), "commit", "-am", "add submodule"],
            check=True,
            capture_output=True,
            text=True,
        )
        submodule = (superproject / "modules/submodule").resolve()
        helper = self.home / "git-worktree-submodule/scripts/wtree.py"
        cleaned_repositories: set[str] = set()
        calls: list[list[str]] = []

        def status_payload(repo: Path) -> dict[str, object]:
            common_dir = subprocess.run(
                [
                    "git",
                    "-C",
                    str(repo),
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-common-dir",
                ],
                check=True,
                capture_output=True,
                text=True,
            ).stdout.strip()
            head = subprocess.run(
                ["git", "-C", str(repo), "rev-parse", "HEAD"],
                check=True,
                capture_output=True,
                text=True,
            ).stdout.strip()
            branch = f"{repo.name}-wt-done"
            target = str((self.code_root / branch).resolve())
            managed = [
                {
                    "item_type": "worktree",
                    "path": target,
                    "branch": branch,
                    "head": head,
                },
                {
                    "item_type": "branch",
                    "path": target,
                    "branch": branch,
                    "head": head,
                },
            ]
            return {
                "repo": str(repo),
                "common_dir": common_dir,
                "managed": [] if str(repo) in cleaned_repositories else managed,
                "preserved": [],
                "failures": [],
            }

        def run_helper(_script: Path, argv: list[str]) -> dict[str, object]:
            calls.append(argv)
            repo = Path(argv[argv.index("--repo") + 1]).resolve()
            if argv[0] == "cleanup-merged":
                cleaned_repositories.add(str(repo))
                return {
                    "repo": str(repo),
                    "cleaned": status_payload(repo)["managed"],
                    "preserved": [],
                    "failures": [],
                }
            return status_payload(repo)

        with (
            mock.patch.object(cleanup, "resolve_wtree_script", return_value=helper),
            mock.patch.object(cleanup, "run_wtree_json", side_effect=run_helper),
        ):
            planned = cleanup.scan_git_cleanup(self.home)
            result = cleanup.apply_git_cleanup(self.home, planned)

        cleanup_repositories = [
            Path(argv[argv.index("--repo") + 1]).resolve()
            for argv in calls
            if argv[0] == "cleanup-merged"
        ]
        self.assertEqual(cleanup_repositories, [superproject.resolve()])
        submodule_entry = next(
            entry for entry in planned["repositories"] if Path(entry["repo"]) == submodule
        )
        self.assertEqual(submodule_entry["managed"], [])
        self.assertEqual(submodule_entry["preserved"][0]["reason"], "repository-submodule")
        self.assertEqual(result["failures"], [])

    def test_empty_code_root_has_stable_warning(self) -> None:
        repositories, warnings = cleanup.discover_git_repositories(self.code_root)

        self.assertEqual(repositories, [])
        self.assertEqual(warnings, [f"git-code-root-empty:{self.code_root}"])

    def test_plan_aggregates_read_only_managed_status_without_cleanup(self) -> None:
        repo = self.code_root / "repo"
        managed = {
            "item_type": "worktree",
            "path": str(repo / "repo-wt-done"),
            "branch": "repo-wt-done",
            "head": "b" * 40,
            "state": "potential",
            "reason": None,
            "detail": None,
        }
        payload = self.provider_payload(repo, managed=[managed])
        args = cleanup.build_parser().parse_args(
            [
                "plan",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.home / "codeg"),
                "--items",
                "--json",
            ]
        )

        with (
            mock.patch.object(cleanup, "resolve_wtree_script", return_value=Path("/fixture/wtree.py")),
            mock.patch.object(cleanup, "discover_git_repositories", return_value=([repo], [])),
            mock.patch.object(cleanup, "run_wtree_json", return_value=payload) as run_wtree,
            mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
        ):
            plan = cleanup.build_plan(args)

        self.assertEqual(
            run_wtree.call_args_list,
            [
                mock.call(
                    Path("/fixture/wtree.py"),
                    [
                        "managed-status",
                        "--repo",
                        str(repo),
                        "--code-root",
                        str(self.code_root.resolve()),
                        "--json",
                    ],
                )
            ],
        )
        self.assertEqual(plan.git_cleanup["managed"], [managed])
        self.assertEqual(plan.git_cleanup["summary"]["managed"], 1)
        rendered = cleanup.plan_to_json(plan, include_items=True)
        self.assertEqual(rendered["git_cleanup"]["managed"], [managed])

    def test_apply_preserves_empty_repository_without_remote_cleanup(self) -> None:
        repo = self.code_root / "unmanaged"
        preserved = {"item_type": "worktree", "path": str(repo), "reason": "worktree-unmanaged"}
        payload = self.provider_payload(repo, preserved=[preserved])
        planned = cleanup.aggregate_git_cleanup(self.code_root, [payload], [])
        with (
            mock.patch.object(cleanup, "resolve_wtree_script", return_value=Path("/fixture/wtree.py")),
            mock.patch.object(cleanup, "run_wtree_json") as run_wtree,
        ):
            result = cleanup.apply_git_cleanup(self.home, planned)
        run_wtree.assert_not_called()
        self.assertEqual(result["preserved"], [preserved])
        self.assertEqual(result["failures"], [])
        self.assertEqual(result["cleaned"], [])

    def test_apply_runs_git_cleanup_after_session_archive_validation_and_skips_retention_on_git_failure(self) -> None:
        transcript = self.home / ".claude/projects/project/session.jsonl"
        write_jsonl(transcript, [{"sessionId": "session"}])
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="claude",
            path=str(transcript),
            session_id="session",
        )
        repo = self.code_root / "repo"
        planned_git = {
            "code_root": str(self.code_root),
            "repositories": [self.provider_payload(repo)],
            "managed": [],
            "preserved": [],
            "failures": [],
            "warnings": [],
            "summary": {"repositories": 1, "managed": 0, "preserved": 0, "failed": 0},
        }
        plan = cleanup.Plan(
            created_at="2099-01-01T00:00:00+00:00",
            home=str(self.home),
            policy={"codeg_data_dir": str(self.home / "codeg")},
            active_ids=[],
            uncertainty_reasons=[],
            scanned=[item],
            keep=[],
            delete=[item],
            git_cleanup=planned_git,
        )
        args = cleanup.build_parser().parse_args(
            ["apply", "--home", str(self.home), "--backup-root", str(self.home / "backups")]
        )
        retained = cleanup.write_test_backup(self.home / "backups", "20260820-120000")

        def failed_git_apply(home: Path, planned: dict[str, object]) -> dict[str, object]:
            backups = sorted(
                archive
                for archive in (home / "backups").glob("*/deleted-sessions.tar.gz")
                if archive.parent.name != "20260820-120000"
            )
            self.assertEqual(len(backups), 1)
            self.assertTrue(backups[0].is_file())
            self.assertEqual(planned, planned_git)
            return {
                **planned_git,
                "failures": [
                    {
                        "repo": str(repo),
                        "item_type": "worktree",
                        "reason": "worktree-remove-refused",
                        "detail": "fixture refusal",
                    }
                ],
                "summary": {"repositories": 1, "managed": 0, "preserved": 0, "failed": 1},
            }

        with (
            mock.patch.object(cleanup, "apply_git_cleanup", side_effect=failed_git_apply),
            mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
        ):
            result = cleanup.backup_and_delete(plan, args)

        self.assertFalse(transcript.exists())
        self.assertTrue(retained.exists())
        self.assertEqual(result["git_cleanup"]["summary"]["failed"], 1)
        self.assertEqual(result["failures"][-1]["provider"], "git-worktree")
        self.assertEqual(result["backup_prune"]["skipped"], "cleanup failures")

    def test_apply_git_cleanup_verifies_cleaned_targets_are_absent_after_provider_run(self) -> None:
        repo = self.code_root / "repo"
        cleaned = {
            "item_type": "worktree",
            "path": str(repo / "repo-wt-done"),
            "branch": "repo-wt-done",
            "head": "b" * 40,
            "state": "cleaned",
            "reason": None,
            "detail": None,
        }
        planned = {
            "code_root": str(self.code_root),
            "repositories": [self.provider_payload(repo, managed=[cleaned])],
            "managed": [cleaned],
            "preserved": [],
            "failures": [],
            "warnings": [],
            "summary": {"repositories": 1, "managed": 1, "preserved": 0, "failed": 0},
        }
        cleanup_result = {
            **self.provider_payload(repo),
            "worktrees": {"candidate": 1, "cleaned": 1, "preserved": 0, "failed": 0},
            "branches": {"candidate": 0, "cleaned": 0, "preserved": 0, "failed": 0},
            "cleaned": [cleaned],
        }
        post_status = self.provider_payload(repo, managed=[cleaned])

        with (
            mock.patch.object(cleanup, "resolve_wtree_script", return_value=Path("/fixture/wtree.py")),
            mock.patch.object(
                cleanup,
                "run_wtree_json",
                side_effect=[cleanup_result, post_status],
            ) as run_wtree,
        ):
            result = cleanup.apply_git_cleanup(self.home, planned)

        cleanup_argv = run_wtree.call_args_list[0].args[1]
        self.assertEqual(
            cleanup_argv[cleanup_argv.index("--expected-common-dir") + 1],
            str(repo / ".git"),
        )
        self.assertEqual(
            json.loads(cleanup_argv[cleanup_argv.index("--expected-targets-json") + 1]),
            [cleaned],
        )
        self.assertEqual(result["summary"]["failed"], 1)
        failure = result["failures"][0]
        self.assertEqual(failure["reason"], "git-post-apply-verification-failed")
        self.assertIn("completed item remains", failure["detail"])

    def test_git_only_apply_persists_git_cleanup_result(self) -> None:
        repo = self.code_root / "repo"
        planned_git = {
            "code_root": str(self.code_root),
            "repositories": [self.provider_payload(repo)],
            "managed": [],
            "cleaned": [],
            "preserved": [],
            "failures": [],
            "warnings": [],
            "summary": {"repositories": 1, "managed": 0, "preserved": 0, "failed": 0},
        }
        git_result = {
            **planned_git,
            "cleaned": [
                {
                    "item_type": "worktree",
                    "path": str(repo / "repo-wt-done"),
                    "branch": "repo-wt-done",
                    "state": "cleaned",
                }
            ],
            "summary": {"repositories": 1, "managed": 0, "preserved": 0, "failed": 0},
        }
        plan = cleanup.Plan(
            created_at="2099-01-01T00:00:00+00:00",
            home=str(self.home),
            policy={"codeg_data_dir": str(self.home / "codeg")},
            active_ids=[],
            uncertainty_reasons=[],
            scanned=[],
            keep=[],
            delete=[],
            git_cleanup=planned_git,
        )
        args = cleanup.build_parser().parse_args(
            [
                "apply",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.home / "codeg"),
                "--backup-root",
                str(self.home / "backups"),
            ]
        )

        with (
            mock.patch.object(cleanup, "apply_git_cleanup", return_value=git_result),
            mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
        ):
            result = cleanup.backup_and_delete(plan, args)

        self.assertIsNotNone(result["backup_dir"])
        result_path = Path(result["backup_dir"]) / "result.json"
        self.assertTrue(result_path.is_file())
        self.assertEqual(stat.S_IMODE(result_path.stat().st_mode), 0o600)
        persisted = json.loads(result_path.read_text(encoding="utf-8"))
        self.assertEqual(persisted["artifact_type"], "git-cleanup")
        self.assertEqual(persisted["artifact_version"], 1)
        self.assertEqual(persisted["status"], "complete")
        self.assertEqual(persisted["git_cleanup"], git_result)
        self.assertEqual(persisted["post_cleanup_scan"], result["post_cleanup_scan"])
        self.assertTrue(
            cleanup.is_complete_owned_backup(Path(result["backup_dir"]), (self.home / "backups").resolve()),
            "a completed Git-only run should be a valid retention artifact",
        )

    def test_git_only_allocation_failure_does_not_call_git_cleanup(self) -> None:
        repo = self.code_root / "repo"
        planned_git = {
            "code_root": str(self.code_root),
            "repositories": [self.provider_payload(repo)],
            "managed": [],
            "preserved": [],
            "failures": [],
            "warnings": [],
            "summary": {"repositories": 1, "managed": 0, "preserved": 0, "failed": 0},
        }
        plan = cleanup.Plan(
            created_at="2099-01-01T00:00:00+00:00",
            home=str(self.home),
            policy={"codeg_data_dir": str(self.home / "codeg")},
            active_ids=[],
            uncertainty_reasons=[],
            scanned=[],
            keep=[],
            delete=[],
            git_cleanup=planned_git,
        )
        args = cleanup.build_parser().parse_args(
            ["apply", "--home", str(self.home), "--backup-root", str(self.home / "backups")]
        )

        with (
            mock.patch.object(cleanup, "allocate_backup_dir", side_effect=OSError("fixture allocation failure")),
            mock.patch.object(cleanup, "apply_git_cleanup") as apply_git_cleanup,
            mock.patch.object(cleanup, "build_plan", return_value=plan),
        ):
            with self.assertRaisesRegex(OSError, "fixture allocation failure"):
                cleanup.backup_and_delete(plan, args)

        apply_git_cleanup.assert_not_called()

    def test_git_only_initialization_failure_does_not_call_git_cleanup(self) -> None:
        repo = self.code_root / "repo"
        planned_git = {
            "code_root": str(self.code_root),
            "repositories": [self.provider_payload(repo)],
            "managed": [],
            "preserved": [],
            "failures": [],
            "warnings": [],
            "summary": {"repositories": 1, "managed": 0, "preserved": 0, "failed": 0},
        }
        plan = cleanup.Plan(
            created_at="2099-01-01T00:00:00+00:00",
            home=str(self.home),
            policy={"codeg_data_dir": str(self.home / "codeg")},
            active_ids=[],
            uncertainty_reasons=[],
            scanned=[],
            keep=[],
            delete=[],
            git_cleanup=planned_git,
        )
        args = cleanup.build_parser().parse_args(
            ["apply", "--home", str(self.home), "--backup-root", str(self.home / "backups")]
        )

        with (
            mock.patch.object(
                cleanup,
                "write_private_json_atomically",
                side_effect=OSError("fixture initialization failure"),
            ),
            mock.patch.object(cleanup, "apply_git_cleanup") as apply_git_cleanup,
            mock.patch.object(cleanup, "build_plan", return_value=plan),
        ):
            with self.assertRaisesRegex(OSError, "fixture initialization failure"):
                cleanup.backup_and_delete(plan, args)

        apply_git_cleanup.assert_not_called()

    def test_repeated_git_only_runs_keep_only_the_newest_completed_artifact(self) -> None:
        repo = self.code_root / "repo"
        planned_git = {
            "code_root": str(self.code_root),
            "repositories": [self.provider_payload(repo)],
            "managed": [],
            "preserved": [],
            "failures": [],
            "warnings": [],
            "summary": {"repositories": 1, "managed": 0, "preserved": 0, "failed": 0},
        }
        git_result = {**planned_git, "summary": {"repositories": 1, "managed": 0, "preserved": 0, "failed": 0}}
        plan = cleanup.Plan(
            created_at="2099-01-01T00:00:00+00:00",
            home=str(self.home),
            policy={"codeg_data_dir": str(self.home / "codeg")},
            active_ids=[],
            uncertainty_reasons=[],
            scanned=[],
            keep=[],
            delete=[],
            git_cleanup=planned_git,
        )
        args = cleanup.build_parser().parse_args(
            ["apply", "--home", str(self.home), "--backup-root", str(self.home / "backups")]
        )
        allocated = [
            self.home / "backups/20260820-120000",
            self.home / "backups/20260821-120000",
        ]

        def allocate(_root: Path, _stamp: str) -> Path:
            backup = allocated.pop(0)
            backup.mkdir(parents=True, mode=0o700)
            backup.chmod(0o700)
            return backup

        with (
            mock.patch.object(cleanup, "allocate_backup_dir", side_effect=allocate),
            mock.patch.object(cleanup, "apply_git_cleanup", return_value=git_result),
            mock.patch.object(cleanup, "build_plan", return_value=plan),
        ):
            cleanup.backup_and_delete(plan, args)
            cleanup.backup_and_delete(plan, args)

        self.assertFalse((self.home / "backups/20260820-120000").exists())
        self.assertTrue((self.home / "backups/20260821-120000").exists())

    def test_git_helper_unavailable_fails_apply_and_skips_retention(self) -> None:
        repo = self.code_root / "repo"
        planned_git = {
            "code_root": str(self.code_root),
            "repositories": [self.provider_payload(repo)],
            "managed": [],
            "cleaned": [],
            "preserved": [],
            "failures": [],
            "warnings": [],
            "summary": {"repositories": 1, "managed": 0, "preserved": 0, "failed": 0},
        }
        plan = cleanup.Plan(
            created_at="2099-01-01T00:00:00+00:00",
            home=str(self.home),
            policy={"codeg_data_dir": str(self.home / "codeg")},
            active_ids=[],
            uncertainty_reasons=[],
            scanned=[],
            keep=[],
            delete=[],
            git_cleanup=planned_git,
        )
        args = cleanup.build_parser().parse_args(
            [
                "apply",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.home / "codeg"),
                "--backup-root",
                str(self.home / "backups"),
            ]
        )
        retained = cleanup.write_test_backup(self.home / "backups", "20260820-120000")

        with (
            mock.patch.object(cleanup, "resolve_wtree_script", return_value=None),
            mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
        ):
            result = cleanup.backup_and_delete(plan, args)

        self.assertEqual(result["failures"][0]["provider"], "git-worktree")
        self.assertEqual(result["git_cleanup"]["failures"][0]["reason"], "git-helper-unavailable")
        self.assertEqual(result["backup_prune"]["skipped"], "cleanup failures")
        self.assertTrue(retained.exists())
        artifact = Path(result["backup_dir"])
        persisted = json.loads((artifact / "result.json").read_text(encoding="utf-8"))
        self.assertEqual(persisted["status"], "incomplete")
        self.assertFalse(cleanup.is_complete_owned_backup(artifact, (self.home / "backups").resolve()))

    def test_human_output_includes_preserved_and_failed_git_records_with_targets(self) -> None:
        repo = self.code_root / "repo"
        worktree = repo / "repo-wt-done"
        payload = {
            "scanned": {},
            "git_cleanup": {
                "summary": {"repositories": 1},
                "repositories": [
                    {
                        "repo": str(repo),
                        "preserved": [
                            {
                                "item_type": "worktree",
                                "path": str(worktree),
                                "branch": "repo-wt-done",
                                "reason": "worktree-dirty",
                                "detail": "fixture preserved",
                            }
                        ],
                        "failures": [
                            {
                                "item_type": "branch",
                                "path": None,
                                "branch": "repo-wt-done",
                                "reason": "branch-delete-refused",
                                "detail": "fixture failed",
                            }
                        ],
                    }
                ],
            },
        }
        output = io.StringIO()

        with redirect_stdout(output):
            cleanup.print_payload(payload, as_json=False)

        text = output.getvalue()
        self.assertIn(f"git_preserved: {repo}: worktree target={worktree}", text)
        self.assertIn("reason=worktree-dirty", text)
        self.assertIn(f"git_failed: {repo}: branch target=repo-wt-done", text)
        self.assertIn("reason=branch-delete-refused", text)


class SkillContractTests(unittest.TestCase):
    def test_touched_skill_descriptions_use_the_discovery_prefix(self):
        frontmatter = (REPO_ROOT / "host-clean/SKILL.md").read_text(encoding="utf-8").split("---", 2)[1]
        self.assertIn("description:", frontmatter)
        self.assertIn("Use when", frontmatter)

    def test_skill_examples_match_parser_contract(self):
        skill = (REPO_ROOT / "host-clean/SKILL.md").read_text(encoding="utf-8")
        self.assertNotIn("--include-cursor", skill)
        self.assertNotIn("--include-cursor-cache", skill)
        self.assertIn("default 7 days", skill)
        self.assertIn("CodeG", skill)
        self.assertIn("CC Switch", skill)
        self.assertIn("`post_cleanup_scan` is `null`", skill)

    def test_skills_document_provider_owned_git_cleanup_contract(self):
        session_skill = (REPO_ROOT / "host-clean/SKILL.md").read_text(encoding="utf-8")

        self.assertIn("Git cleanup is part of the default `scan`, `plan`, and `apply` scope", session_skill)
        self.assertIn("recursive", session_skill)
        self.assertIn("does not follow directory symlinks", session_skill)
        self.assertIn("Git common directory", session_skill)
        self.assertIn("`managed-status --json`", session_skill)
        self.assertIn("`cleanup-merged --json`", session_skill)
        self.assertIn("codeg-reference-state-uncertain", session_skill)
        self.assertIn("repository-submodule", session_skill)
        self.assertIn("(item_type, path, branch, head)", session_skill)
        self.assertIn("backup failure suppresses Git cleanup", session_skill)
        self.assertIn("skips backup retention", session_skill)
        self.assertNotIn("--include-", session_skill)

    def test_approved_contract_documents_plan_binding_and_codeg_reference_uncertainty(self):
        approved = (REPO_ROOT / "docs/approved/design-session-cleanup-history.md").read_text(
            encoding="utf-8"
        )

        self.assertIn("repo-plan-mismatch", approved)
        self.assertIn("repository-submodule", approved)
        self.assertIn("(item_type, path, branch, head)", approved)
        self.assertIn("codeg-reference-state-uncertain", approved)


class SessionItemContractTests(unittest.TestCase):
    def test_item_identity_prefers_session_id_then_source_ref_then_path(self):
        with_session_id = cleanup.SessionItem(
            item_type="raw-session",
            provider="codex",
            path="/tmp/session.jsonl",
            session_id="session-id",
            source_ref="source-ref",
        )
        with_source_ref = cleanup.SessionItem(
            item_type="cursor-cache",
            provider="cursor",
            path="/tmp/cache",
            source_ref="source-ref",
        )
        with_path = cleanup.SessionItem(
            item_type="cursor-cache",
            provider="cursor",
            path="/tmp/cache",
        )

        self.assertEqual(
            cleanup.item_identity(with_session_id),
            "codex:raw-session:session-id",
        )
        self.assertEqual(
            cleanup.item_identity(with_source_ref),
            "cursor:cursor-cache:source-ref",
        )
        self.assertEqual(
            cleanup.item_identity(with_path),
            "cursor:cursor-cache:/tmp/cache",
        )


class ProcessActiveStateTests(unittest.TestCase):
    def test_extracts_provider_native_session_ids_from_supported_resume_commands(self) -> None:
        claude_id = "11111111-1111-4111-8111-111111111111"
        codex_id = "22222222-2222-4222-8222-222222222222"
        process_listing = "\n".join(
            (
                f"101 claude --resume {claude_id}",
                f"102 codex resume {codex_id}",
                "103 opencode -s ses_open_123",
                "104 gemini --resume gemini-session-123",
                "105 grok --resume 019f6af2-18b0-7673-958e-d25be650e172",
                "106 openclaw --session-id session-openclaw-123",
                "107 hermes --session-id hermes-session-123",
            )
        )

        ids_by_provider = cleanup.process_session_ids(process_listing)

        self.assertIn(claude_id, ids_by_provider["claude"])
        self.assertIn(codex_id, ids_by_provider["codex"])
        self.assertEqual(ids_by_provider["opencode"], {"ses_open_123"})
        self.assertIn("gemini-session-123", ids_by_provider["gemini"])
        self.assertIn(
            "019f6af2-18b0-7673-958e-d25be650e172",
            ids_by_provider["grokbuild"],
        )
        self.assertIn("session-openclaw-123", ids_by_provider["openclaw"])
        self.assertEqual(ids_by_provider["hermes"], {"hermes-session-123"})

    def test_process_ids_only_protect_the_matching_provider(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            shared_id = "ses_shared"
            opencode = cleanup.SessionItem(
                item_type="raw-session",
                provider="opencode",
                path=str(home / ".local/share/opencode/opencode.db"),
                session_id=shared_id,
                source_ref=f"sqlite:{home}/.local/share/opencode/opencode.db:{shared_id}",
                mutation="opencode-sqlite",
                mtime=1.0,
            )
            hermes = cleanup.SessionItem(
                item_type="raw-session",
                provider="hermes",
                path=str(home / ".hermes/state.db"),
                session_id=shared_id,
                source_ref=f"sqlite:{home}/.hermes/state.db#{shared_id}",
                mutation="hermes-sqlite",
                mtime=1.0,
            )
            args = cleanup.build_parser().parse_args(
                ["plan", "--home", str(home), "--codeg-data-dir", str(home / "codeg")]
            )

            with (
                mock.patch.object(
                    cleanup.subprocess,
                    "check_output",
                    return_value=f"101 opencode -s {shared_id}\n",
                ),
                mock.patch.object(cleanup, "scan_raw_sessions", return_value=([opencode, hermes], [])),
                mock.patch.object(cleanup, "scan_codeg_conversations", return_value=([], set(), [])),
                mock.patch.object(cleanup, "scan_cursor_items", return_value=[]),
                mock.patch.object(cleanup.time, "time", return_value=1_787_616_000.0),
            ):
                plan = cleanup.build_plan(args)

        self.assertIn(opencode, plan.keep)
        self.assertIn(hermes, plan.delete)

    def test_openclaw_session_key_protects_its_indexed_transcript(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            session_id = "session-openclaw-123"
            session_key = "agent:main:primary"
            session = home / ".openclaw/agents/main/sessions" / f"{session_id}.jsonl"
            write_jsonl(
                session,
                [
                    {
                        "type": "session",
                        "id": session_id,
                        "timestamp": "2026-01-01T00:00:00Z",
                    }
                ],
            )
            write_json(
                session.parent / "sessions.json",
                {
                    session_key: {
                        "sessionId": session_id,
                        "sessionFile": str(session),
                    }
                },
            )
            old = 1_767_225_600.0
            os.utime(session, (old, old))
            args = cleanup.build_parser().parse_args(
                ["plan", "--home", str(home), "--codeg-data-dir", str(home / "codeg")]
            )

            with (
                mock.patch.object(
                    cleanup.subprocess,
                    "check_output",
                    return_value=f"101 openclaw --session {session_key}\n",
                ),
                mock.patch.object(cleanup.time, "time", return_value=1_787_616_000.0),
            ):
                plan = cleanup.build_plan(args)

        matching = [item for item in plan.keep if item.session_id == session_id]
        self.assertEqual(len(matching), 1)
        self.assertIn("active-or-open", matching[0].keep_reasons)

    def test_process_list_failure_preserves_every_process_protected_provider(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            providers = (
                "claude",
                "codex",
                "pi",
                "deepseek-harness",
                "gemini",
                "grokbuild",
                "opencode",
                "openclaw",
                "hermes",
                "codeg",
            )
            items = [
                cleanup.SessionItem(
                    item_type="raw-session",
                    provider=provider,
                    path=str(home / provider / f"session-{index}"),
                    session_id=f"session-{index}",
                    mtime=1.0,
                )
                for index, provider in enumerate(providers)
            ]
            args = cleanup.build_parser().parse_args(
                ["plan", "--home", str(home), "--codeg-data-dir", str(home / "codeg")]
            )

            with (
                mock.patch.object(
                    cleanup.subprocess,
                    "check_output",
                    side_effect=OSError("fixture process list failure"),
                ),
                mock.patch.object(cleanup, "scan_raw_sessions", return_value=(items, [])),
                mock.patch.object(cleanup, "scan_codeg_conversations", return_value=([], set(), [])),
                mock.patch.object(cleanup, "scan_cursor_items", return_value=[]),
                mock.patch.object(cleanup.time, "time", return_value=1_787_616_000.0),
            ):
                plan = cleanup.build_plan(args)

        self.assertEqual({item.provider for item in plan.keep}, set(providers))
        self.assertEqual(plan.delete, [])
        for item in plan.keep:
            self.assertIn("active-state-uncertain", item.keep_reasons)


class DefaultScopeTests(unittest.TestCase):
    def test_cursor_storage_is_scanned_unconditionally_with_full_scope_policy(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            workspace = (
                home
                / "Library/Application Support/Cursor/User/workspaceStorage/workspace-old"
            )
            workspace.mkdir(parents=True)
            old = 946_684_800.0
            os.utime(workspace, (old, old))
            args = cleanup.build_parser().parse_args(
                ["plan", "--home", str(home), "--codeg-data-dir", str(home / "codeg")]
            )

            with (
                mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
                mock.patch.object(cleanup.time, "time", return_value=1_787_616_000.0),
            ):
                plan = cleanup.build_plan(args)

        cursor_item = next(item for item in plan.scanned if item.provider == "cursor")
        self.assertEqual(cursor_item.item_type, "cursor-workspace-storage")
        self.assertIn(cursor_item, plan.delete)
        self.assertEqual(plan.policy["default_scope"], "all-supported-providers")
        self.assertIs(plan.policy["cursor_included"], True)
        self.assertIs(plan.policy["cursor_cache_included"], True)
        self.assertNotIn("include_cursor", plan.policy)
        self.assertNotIn("include_cursor_cache", plan.policy)


class CodeGPlanningTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.home = Path(self.temp_dir.name)
        self.codeg_root = self.home / "codeg-data"
        self.db_path = self.codeg_root / "codeg.db"

    def tearDown(self) -> None:
        self.temp_dir.cleanup()

    def build_codeg_plan(self) -> tuple[cleanup.Plan, dict[str, str], Path]:
        external_ids = {
            "eligible": "11111111-1111-4111-8111-111111111111",
            "in_progress": "22222222-2222-4222-8222-222222222222",
            "pinned": "33333333-3333-4333-8333-333333333333",
            "active_tab": "44444444-4444-4444-8444-444444444444",
            "recent": "55555555-5555-4555-8555-555555555555",
            "process": "66666666-6666-4666-8666-666666666666",
            "protected_grandparent": "77777777-7777-4777-8777-777777777777",
            "protected_parent": "88888888-8888-4888-8888-888888888888",
            "protected_child": "99999999-9999-4999-8999-999999999999",
            "eligible_parent": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "eligible_child": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
            "uncertain": "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
        }
        old = "2026-08-01T00:00:00Z"
        conversations = (
            (1, 1, "Eligible", "claude", "completed", external_ids["eligible"], None, old, None, None),
            (2, 1, "Running", "claude", "in_progress", external_ids["in_progress"], None, old, None, None),
            (3, 1, "Pinned", "claude", "completed", external_ids["pinned"], None, old, None, old),
            (4, 1, "Open", "claude", "completed", external_ids["active_tab"], None, old, None, None),
            (5, 1, "Recent", "claude", "completed", external_ids["recent"], None, "2026-08-24T00:00:00Z", None, None),
            (6, 1, "Process", "claude_code", "completed", external_ids["process"], None, old, None, None),
            (7, 1, "Grandparent", "claude", "completed", external_ids["protected_grandparent"], None, old, None, None),
            (8, 1, "Parent", "claude", "completed", external_ids["protected_parent"], 7, old, None, None),
            (9, 1, "Live child", "claude", "in_progress", external_ids["protected_child"], 8, old, None, None),
            (10, 1, "Delete parent", "claude", "completed", external_ids["eligible_parent"], None, old, None, None),
            (11, 1, "Delete child", "claude", "completed", external_ids["eligible_child"], 10, old, None, None),
            (12, 1, "Unknown time", "claude", "completed", external_ids["uncertain"], None, "not-a-timestamp", None, None),
        )
        for external_id in external_ids.values():
            write_jsonl(
                self.home / ".claude/projects/codeg" / f"{external_id}.jsonl",
                [{"sessionId": external_id, "timestamp": old}],
            )
        live_chat_dir = self.codeg_root / "chat-sessions/2026-08-01/live-chat-session"
        live_chat_dir.mkdir(parents=True)
        (live_chat_dir / "article.md").write_text("live", encoding="utf-8")
        create_live_codeg_db(
            self.db_path,
            conversations,
            opened_tabs=((4, 1), (1, 0)),
            folders=((1, str(live_chat_dir)),),
        )
        args = cleanup.build_parser().parse_args(
            [
                "plan",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.codeg_root),
                "--keep-recent-hours",
                "168",
            ]
        )

        with (
            mock.patch.object(cleanup.time, "time", return_value=1_787_616_000.0),
            mock.patch.object(
                cleanup.subprocess,
                "check_output",
                return_value=f"123 claude --resume {external_ids['process']}\n",
            ),
        ):
            plan = cleanup.build_plan(args)
        return plan, external_ids, live_chat_dir

    def test_scans_live_codeg_rows_without_globally_activating_history(self) -> None:
        plan, external_ids, live_chat_dir = self.build_codeg_plan()

        codeg_items = {
            item.metadata.get("conversation_id"): item
            for item in plan.scanned
            if item.item_type == "codeg-conversation"
        }

        self.assertEqual(set(codeg_items), set(range(1, 13)))
        self.assertEqual(codeg_items[1].mutation, "codeg-api")
        self.assertEqual(Path(codeg_items[1].path), self.db_path.resolve())
        self.assertEqual(codeg_items[1].source_ref, "codeg-conversation:1")
        self.assertEqual(
            codeg_items[1].metadata,
            {
                "conversation_id": 1,
                "folder_id": 1,
                "agent_type": "claude",
                "status": "completed",
                "pinned": False,
                "parent_id": None,
                "external_id": external_ids["eligible"],
                "age_seconds": 2_073_600,
            },
        )
        self.assertNotIn(external_ids["eligible"], plan.active_ids)
        self.assertIn(external_ids["active_tab"], plan.active_ids)
        self.assertIn("live-chat-session", plan.active_ids)
        live_dir_item = next(
            item for item in plan.scanned if Path(item.path) == live_chat_dir.resolve()
        )
        self.assertIn(live_dir_item, plan.keep)

    def test_preserves_live_ancestors_and_orders_candidates_child_first(self) -> None:
        plan, _external_ids, _live_chat_dir = self.build_codeg_plan()
        kept_ids = {
            item.metadata.get("conversation_id")
            for item in plan.keep
            if item.item_type == "codeg-conversation"
        }
        deleted_ids = [
            item.metadata.get("conversation_id")
            for item in plan.delete
            if item.item_type == "codeg-conversation"
        ]

        self.assertTrue({2, 3, 4, 5, 6, 7, 8, 9, 12}.issubset(kept_ids))
        self.assertEqual(deleted_ids, [11, 1, 10])

    def test_canonical_claude_code_conversation_is_preserved_by_live_claude_process(self) -> None:
        plan, _external_ids, _live_chat_dir = self.build_codeg_plan()

        process_conversation = next(
            item
            for item in plan.scanned
            if item.item_type == "codeg-conversation"
            and item.metadata.get("conversation_id") == 6
        )

        self.assertEqual(process_conversation.metadata["agent_type"], "claude_code")
        self.assertIn(process_conversation, plan.keep)
        self.assertIn("active-or-open", process_conversation.keep_reasons)

    def test_canonical_codeg_wire_names_map_to_supported_process_providers(self) -> None:
        external_ids = {
            "claude_code": "claude-active-session",
            "open_code": "opencode-active-session",
            "open_claw": "openclaw-active-session",
        }
        old = "2026-08-01T00:00:00Z"
        create_live_codeg_db(
            self.db_path,
            tuple(
                (
                    index,
                    None,
                    agent_type,
                    agent_type,
                    "completed",
                    external_id,
                    None,
                    old,
                    None,
                    None,
                )
                for index, (agent_type, external_id) in enumerate(
                    external_ids.items(),
                    start=1,
                )
            ),
        )
        args = cleanup.build_parser().parse_args(
            [
                "plan",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.codeg_root),
            ]
        )
        process_listing = "\n".join(
            (
                f"1 claude --resume {external_ids['claude_code']}",
                f"2 opencode --session {external_ids['open_code']}",
                f"3 openclaw --session {external_ids['open_claw']}",
            )
        )

        with (
            mock.patch.object(cleanup.time, "time", return_value=1_787_616_000.0),
            mock.patch.object(cleanup.subprocess, "check_output", return_value=process_listing),
        ):
            plan = cleanup.build_plan(args)

        kept_wire_names = {
            item.metadata["agent_type"]
            for item in plan.keep
            if item.item_type == "codeg-conversation"
        }
        self.assertEqual(kept_wire_names, set(external_ids))

    def test_preserved_conversations_protect_provider_native_sessions(self) -> None:
        plan, external_ids, _live_chat_dir = self.build_codeg_plan()
        kept_raw_ids = {
            item.session_id
            for item in plan.keep
            if item.provider == "claude" and item.item_type == "raw-session"
        }
        deleted_raw_ids = {
            item.session_id
            for item in plan.delete
            if item.provider == "claude" and item.item_type == "raw-session"
        }

        self.assertTrue(
            {
                external_ids["in_progress"],
                external_ids["pinned"],
                external_ids["active_tab"],
                external_ids["recent"],
                external_ids["process"],
                external_ids["protected_grandparent"],
                external_ids["protected_parent"],
                external_ids["protected_child"],
                external_ids["uncertain"],
            }.issubset(kept_raw_ids)
        )
        self.assertIn(external_ids["eligible"], deleted_raw_ids)

    def test_uncertain_codeg_reference_metadata_protects_all_referenceable_providers_only(self) -> None:
        providers = sorted(cleanup.PROCESS_PROTECTED_PROVIDERS - {"codeg"})

        def raw_items(home: Path) -> list[cleanup.SessionItem]:
            return [
                cleanup.SessionItem(
                    item_type="raw-session",
                    provider=provider,
                    path=str(home / provider / f"session-{index}"),
                    session_id=f"session-{index}",
                    mtime=1.0,
                )
                for index, provider in enumerate(providers)
            ]

        for storage_state in ("unreadable", "schema-invalid"):
            with self.subTest(storage_state=storage_state), tempfile.TemporaryDirectory() as tmp:
                home = Path(tmp)
                codeg_root = home / "codeg"
                db_path = codeg_root / "codeg.db"
                codeg_root.mkdir()
                if storage_state == "unreadable":
                    db_path.write_bytes(b"not sqlite")
                else:
                    with sqlite3.connect(db_path) as con:
                        con.execute("CREATE TABLE conversation (id TEXT PRIMARY KEY)")
                        con.execute("CREATE TABLE opened_tab (conversation_id TEXT)")
                items = raw_items(home)
                args = cleanup.build_parser().parse_args(
                    ["plan", "--home", str(home), "--codeg-data-dir", str(codeg_root)]
                )
                with (
                    mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
                    mock.patch.object(cleanup, "scan_raw_sessions", return_value=(items, [])),
                    mock.patch.object(cleanup, "scan_cursor_items", return_value=[]),
                    mock.patch.object(cleanup.time, "time", return_value=1_787_616_000.0),
                ):
                    uncertain_plan = cleanup.build_plan(args)

                self.assertEqual({item.provider for item in uncertain_plan.keep}, set(providers))
                self.assertEqual(uncertain_plan.delete, [])
                for item in uncertain_plan.keep:
                    self.assertIn("codeg-reference-state-uncertain", item.keep_reasons)
                    self.assertFalse(uncertain_plan.provider_status[item.provider].authoritative)

        for storage_state in ("absent", "empty"):
            with self.subTest(storage_state=storage_state), tempfile.TemporaryDirectory() as tmp:
                home = Path(tmp)
                codeg_root = home / "codeg"
                if storage_state == "empty":
                    create_live_codeg_db(codeg_root / "codeg.db", ())
                items = raw_items(home)
                args = cleanup.build_parser().parse_args(
                    ["plan", "--home", str(home), "--codeg-data-dir", str(codeg_root)]
                )
                with (
                    mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
                    mock.patch.object(cleanup, "scan_raw_sessions", return_value=(items, [])),
                    mock.patch.object(cleanup, "scan_cursor_items", return_value=[]),
                    mock.patch.object(cleanup.time, "time", return_value=1_787_616_000.0),
                ):
                    authoritative_plan = cleanup.build_plan(args)

                self.assertEqual(
                    {item.provider for item in authoritative_plan.delete},
                    set(providers),
                )
                self.assertEqual(authoritative_plan.keep, [])
                self.assertTrue(
                    all(
                        authoritative_plan.provider_status[provider].authoritative
                        for provider in providers
                    )
                )

    def test_codeg_age_metadata_does_not_make_apply_fingerprint_stale(self) -> None:
        plan, _external_ids, _live_chat_dir = self.build_codeg_plan()
        planned = next(
            item
            for item in plan.delete
            if item.item_type == "codeg-conversation"
            and item.metadata.get("conversation_id") == 1
        )
        args = cleanup.build_parser().parse_args(
            [
                "plan",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.codeg_root),
                "--keep-recent-hours",
                "168",
            ]
        )
        with (
            mock.patch.object(cleanup.time, "time", return_value=1_787_616_005.0),
            mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
        ):
            current = cleanup.build_plan(args)

        self.assertEqual(planned.metadata["age_seconds"], 2_073_600)
        self.assertEqual(
            next(
                item
                for item in current.delete
                if item.item_type == "codeg-conversation"
                and item.metadata.get("conversation_id") == 1
            ).metadata["age_seconds"],
            2_073_605,
        )
        cleanup.validate_planned_item_against_plan(planned, current)


class CodeGHttpTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.home = Path(self.temp_dir.name)
        self.db_path = self.home / "codeg-data/codeg.db"
        self.codeg_env = mock.patch.dict(
            os.environ,
            {"CODEG_PORT": "", "CODEG_TOKEN": ""},
        )
        self.codeg_env.start()

    def tearDown(self) -> None:
        self.codeg_env.stop()
        self.temp_dir.cleanup()

    def assert_conversation_unchanged(self) -> None:
        self.assertEqual(
            query_count(
                self.db_path,
                "conversation",
                "WHERE id = 42 AND deleted_at IS NULL",
            ),
            1,
        )

    def test_reads_credentials_and_posts_compact_delete_request(self) -> None:
        with CodeGTestServer() as server:
            create_codeg_api_db(self.db_path, server.port, "test-token")

            port, token = cleanup.read_codeg_web_credentials(self.db_path)
            cleanup.delete_codeg_conversation(
                f"http://127.0.0.1:{port}", token, 42
            )

        self.assertEqual(len(server.requests), 1)
        self.assertEqual(server.requests[0]["path"], "/api/delete_conversation")
        self.assertEqual(server.requests[0]["authorization"], "Bearer test-token")
        self.assertEqual(server.requests[0]["body"], {"conversationId": 42})
        self.assert_conversation_unchanged()

    def test_authenticated_health_probe_is_non_mutating(self) -> None:
        with CodeGTestServer() as server:
            create_codeg_api_db(self.db_path, server.port, "test-token")

            cleanup.probe_codeg_auth(
                f"http://127.0.0.1:{server.port}",
                "test-token",
            )

        self.assertEqual(
            server.requests,
            [
                {
                    "path": "/api/health",
                    "authorization": "Bearer test-token",
                    "body": {},
                }
            ],
        )
        self.assert_conversation_unchanged()

    def test_health_probe_auth_failure_is_sanitized_and_non_mutating(self) -> None:
        with CodeGTestServer(health_status=401) as server:
            create_codeg_api_db(self.db_path, server.port, "test-token")

            with self.assertRaisesRegex(
                RuntimeError,
                "CodeG authentication probe failed: HTTP 401",
            ) as raised:
                cleanup.probe_codeg_auth(
                    f"http://127.0.0.1:{server.port}",
                    "test-token",
                )

        self.assertNotIn("test-token", str(raised.exception))
        self.assertEqual([request["path"] for request in server.requests], ["/api/health"])
        self.assert_conversation_unchanged()

    def test_defaults_missing_port_to_3080(self) -> None:
        create_codeg_api_db(self.db_path, None, "test-token")

        port, token = cleanup.read_codeg_web_credentials(self.db_path)

        self.assertEqual(port, 3080)
        self.assertEqual(token, "test-token")
        self.assert_conversation_unchanged()

    def test_environment_overrides_persisted_codeg_credentials(self) -> None:
        create_codeg_api_db(self.db_path, 3080, "persisted-token")

        with mock.patch.dict(
            os.environ,
            {
                "CODEG_PORT": "4312",
                "CODEG_TOKEN": "runtime-token",
            },
            clear=True,
        ):
            port, token = cleanup.read_codeg_web_credentials(self.db_path)

        self.assertEqual(port, 4312)
        self.assertEqual(token, "runtime-token")
        self.assert_conversation_unchanged()

    def test_complete_environment_credentials_do_not_require_database_metadata(self) -> None:
        with mock.patch.dict(
            os.environ,
            {
                "CODEG_PORT": "4312",
                "CODEG_TOKEN": "runtime-token",
            },
            clear=True,
        ):
            try:
                port, token = cleanup.read_codeg_web_credentials(self.db_path)
            except ValueError as exc:
                self.fail(f"complete environment credentials should bypass database metadata: {exc}")

        self.assertEqual(port, 4312)
        self.assertEqual(token, "runtime-token")

    def test_environment_credentials_override_database_per_field(self) -> None:
        create_codeg_api_db(self.db_path, 3081, "persisted-token")

        with mock.patch.dict(
            os.environ,
            {"CODEG_TOKEN": "runtime-token"},
            clear=True,
        ):
            token_override_port, token_override = cleanup.read_codeg_web_credentials(
                self.db_path
            )
        with mock.patch.dict(
            os.environ,
            {"CODEG_PORT": "4312"},
            clear=True,
        ):
            port_override, port_override_token = cleanup.read_codeg_web_credentials(
                self.db_path
            )

        self.assertEqual((token_override_port, token_override), (3081, "runtime-token"))
        self.assertEqual((port_override, port_override_token), (4312, "persisted-token"))
        self.assert_conversation_unchanged()

    def test_whitespace_environment_credentials_fall_back_to_database(self) -> None:
        create_codeg_api_db(self.db_path, 3081, "persisted-token")

        with mock.patch.dict(
            os.environ,
            {
                "CODEG_PORT": "   ",
                "CODEG_TOKEN": "   ",
            },
            clear=True,
        ):
            port, token = cleanup.read_codeg_web_credentials(self.db_path)

        self.assertEqual(port, 3081)
        self.assertEqual(token, "persisted-token")
        self.assert_conversation_unchanged()

    def test_rejects_invalid_environment_port_without_exposing_token(self) -> None:
        create_codeg_api_db(self.db_path, 3080, "persisted-token")

        with (
            mock.patch.dict(
                os.environ,
                {
                    "CODEG_PORT": "not-a-port",
                    "CODEG_TOKEN": "runtime-secret-token",
                },
                clear=True,
            ),
            self.assertRaisesRegex(ValueError, "invalid CodeG web service port") as raised,
        ):
            cleanup.read_codeg_web_credentials(self.db_path)

        self.assertNotIn("runtime-secret-token", str(raised.exception))
        self.assert_conversation_unchanged()

    def test_rejects_invalid_port_without_modifying_database(self) -> None:
        for invalid_port in ("not-a-port", "0", "65536"):
            with self.subTest(port=invalid_port):
                self.db_path.unlink(missing_ok=True)
                create_codeg_api_db(self.db_path, invalid_port, "test-token")

                with self.assertRaisesRegex(ValueError, "invalid CodeG web service port") as raised:
                    cleanup.read_codeg_web_credentials(self.db_path)

                self.assertNotIn("test-token", str(raised.exception))
                self.assert_conversation_unchanged()

    def test_rejects_missing_token_without_modifying_database(self) -> None:
        create_codeg_api_db(self.db_path, 3080, "   ")

        with self.assertRaisesRegex(ValueError, "CodeG web service token is missing") as raised:
            cleanup.read_codeg_web_credentials(self.db_path)

        self.assertNotIn("test-token", str(raised.exception))
        self.assert_conversation_unchanged()

    def test_connection_refusal_is_sanitized_and_does_not_modify_database(self) -> None:
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            unused_port = int(probe.getsockname()[1])
        create_codeg_api_db(self.db_path, unused_port, "test-token")

        with self.assertRaisesRegex(RuntimeError, "CodeG delete request failed") as raised:
            cleanup.delete_codeg_conversation(
                f"http://127.0.0.1:{unused_port}", "test-token", 42, timeout=0.2
            )

        self.assertNotIn("test-token", str(raised.exception))
        self.assert_conversation_unchanged()

    def test_http_errors_are_sanitized_and_do_not_modify_database(self) -> None:
        for status in (401, 500):
            with self.subTest(status=status), CodeGTestServer(status=status) as server:
                self.db_path.unlink(missing_ok=True)
                create_codeg_api_db(self.db_path, server.port, "test-token")

                with self.assertRaisesRegex(RuntimeError, f"CodeG delete request failed: HTTP {status}") as raised:
                    cleanup.delete_codeg_conversation(
                        f"http://127.0.0.1:{server.port}", "test-token", 42
                    )

                self.assertNotIn("test-token", str(raised.exception))
                self.assert_conversation_unchanged()

    def test_timeout_is_sanitized_and_does_not_modify_database(self) -> None:
        with CodeGTestServer(delay=0.2) as server:
            create_codeg_api_db(self.db_path, server.port, "test-token")

            with self.assertRaisesRegex(RuntimeError, "CodeG delete request timed out") as raised:
                cleanup.delete_codeg_conversation(
                    f"http://127.0.0.1:{server.port}", "test-token", 42, timeout=0.01
                )

            self.assertNotIn("test-token", str(raised.exception))
            self.assert_conversation_unchanged()

    def test_rejects_redirect_without_contacting_target_or_forwarding_token(self) -> None:
        with CodeGTestServer() as target:
            target_url = f"http://127.0.0.1:{target.port}/redirect-target"
            with CodeGTestServer(redirect_url=target_url, redirect_status=302) as redirector:
                create_codeg_api_db(self.db_path, redirector.port, "test-token")

                with self.assertRaisesRegex(
                    RuntimeError,
                    "CodeG delete request failed: HTTP 302",
                ) as raised:
                    cleanup.delete_codeg_conversation(
                        f"http://127.0.0.1:{redirector.port}",
                        "test-token",
                        42,
                    )

        self.assertEqual(len(redirector.requests), 1)
        self.assertEqual(target.requests, [])
        self.assertNotIn("test-token", str(raised.exception))
        self.assert_conversation_unchanged()


class SqliteProviderScannerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.home = Path(self.temp_dir.name)
        self.hermes_env = mock.patch.dict("os.environ", {"HERMES_HOME": ""})
        self.hermes_env.start()

    def tearDown(self) -> None:
        self.hermes_env.stop()
        self.temp_dir.cleanup()

    def test_opencode_prefers_sqlite_over_duplicate_legacy_json(self) -> None:
        db_path = self.home / ".local/share/opencode/opencode.db"
        create_opencode_db(db_path, ("ses_shared", "ses_sqlite"))
        storage = self.home / ".local/share/opencode/storage"
        write_json(
            storage / "session/project/ses_shared.json",
            {"id": "ses_shared", "directory": "/tmp/shared", "time": {"created": 1, "updated": 2}},
        )
        write_json(
            storage / "session/project/ses_legacy.json",
            {"id": "ses_legacy", "directory": "/tmp/legacy", "time": {"created": 3, "updated": 4}},
        )

        items, warnings = cleanup.scan_opencode_sessions(self.home)

        self.assertEqual(warnings, [])
        self.assertEqual({item.session_id for item in items}, {"ses_shared", "ses_sqlite", "ses_legacy"})
        by_id = {item.session_id: item for item in items}
        self.assertEqual(Path(by_id["ses_shared"].path), db_path)
        self.assertEqual(by_id["ses_shared"].source_ref, f"sqlite:{db_path}:ses_shared")
        self.assertEqual(by_id["ses_shared"].mutation, "opencode-sqlite")
        self.assertEqual(by_id["ses_legacy"].mutation, "opencode-json")

    def test_hermes_prefers_sqlite_over_duplicate_jsonl(self) -> None:
        db_path = self.home / ".hermes/state.db"
        create_hermes_db(db_path, ("hermes-shared", "hermes-sqlite"))
        write_jsonl(
            self.home / ".hermes/sessions/hermes-shared.jsonl",
            [{"type": "session", "id": "hermes-shared", "timestamp": "2026-08-01T00:00:00Z"}],
        )
        write_jsonl(
            self.home / ".hermes/sessions/hermes-jsonl.jsonl",
            [{"type": "session", "id": "hermes-jsonl", "timestamp": "2026-08-01T00:00:00Z"}],
        )

        items, warnings = cleanup.scan_hermes_sessions(self.home)

        self.assertEqual(warnings, [])
        self.assertEqual(
            {item.session_id for item in items},
            {"hermes-shared", "hermes-sqlite", "hermes-jsonl"},
        )
        by_id = {item.session_id: item for item in items}
        self.assertEqual(Path(by_id["hermes-shared"].path), db_path)
        self.assertEqual(by_id["hermes-shared"].source_ref, f"sqlite:{db_path}#hermes-shared")
        self.assertEqual(by_id["hermes-shared"].mutation, "hermes-sqlite")
        self.assertEqual(by_id["hermes-jsonl"].mutation, "hermes-jsonl")
        self.assertEqual(by_id["hermes-shared"].created_at_ms, 1_785_542_400_000)

    def test_hermes_scans_every_sqlite_session_beyond_five_hundred(self) -> None:
        session_ids = tuple(f"hermes-{index:03d}" for index in range(501))
        create_hermes_db(self.home / ".hermes/state.db", session_ids)

        items, warnings = cleanup.scan_hermes_sessions(self.home)

        self.assertEqual(warnings, [])
        self.assertEqual({item.session_id for item in items}, set(session_ids))

    def test_missing_provider_storage_returns_empty_results(self) -> None:
        self.assertEqual(cleanup.scan_opencode_sessions(self.home), ([], []))
        self.assertEqual(cleanup.scan_hermes_sessions(self.home), ([], []))

    def test_incompatible_opencode_database_is_uncertain(self) -> None:
        db_path = self.home / ".local/share/opencode/opencode.db"
        db_path.parent.mkdir(parents=True)
        with sqlite3.connect(db_path) as con:
            con.execute("CREATE TABLE session (id TEXT PRIMARY KEY)")

        items, warnings = cleanup.scan_opencode_sessions(self.home)

        self.assertEqual(items, [])
        self.assertEqual(len(warnings), 1)
        self.assertTrue(warnings[0].startswith(f"opencode-db-schema-unrecognized: {db_path}"))

    def test_unreadable_hermes_database_is_uncertain(self) -> None:
        db_path = self.home / ".hermes/state.db"
        db_path.parent.mkdir(parents=True)
        db_path.write_bytes(b"not sqlite")

        items, warnings = cleanup.scan_hermes_sessions(self.home)

        self.assertEqual(items, [])
        self.assertEqual(len(warnings), 1)
        self.assertTrue(warnings[0].startswith(f"hermes-db-unavailable: {db_path}:"))

    def test_hermes_uses_configured_home_under_selected_home(self) -> None:
        hermes_home = self.home / "configured-hermes"
        db_path = hermes_home / "state.db"
        create_hermes_db(db_path, ("configured-session",))

        with mock.patch.dict("os.environ", {"HERMES_HOME": str(hermes_home)}):
            items, warnings = cleanup.scan_hermes_sessions(self.home)

        self.assertEqual(warnings, [])
        self.assertEqual([item.session_id for item in items], ["configured-session"])
        self.assertEqual(Path(items[0].path), db_path)

    def test_aggregate_scan_includes_sqlite_providers(self) -> None:
        create_opencode_db(self.home / ".local/share/opencode/opencode.db", ("ses_aggregate",))
        create_hermes_db(self.home / ".hermes/state.db", ("hermes-aggregate",))

        items, warnings = cleanup.scan_raw_sessions(self.home, self.home / "codeg")

        self.assertEqual(warnings, [])
        self.assertEqual(
            {(item.provider, item.session_id) for item in items},
            {("opencode", "ses_aggregate"), ("hermes", "hermes-aggregate")},
        )


class SqliteProviderMutationTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.home = Path(self.temp_dir.name)
        self.runtime_env = mock.patch.dict(
            os.environ,
            {"CODEG_PORT": "", "CODEG_TOKEN": "", "HERMES_HOME": ""},
        )
        self.runtime_env.start()

    def tearDown(self) -> None:
        self.runtime_env.stop()
        self.temp_dir.cleanup()

    def test_sqlite_backup_captures_wal_rows_and_is_private(self) -> None:
        source = self.home / "source.db"
        destination = self.home / "backups/source.db"
        destination.parent.mkdir()
        con = sqlite3.connect(source)
        try:
            con.execute("PRAGMA journal_mode=WAL")
            con.execute("PRAGMA wal_autocheckpoint=0")
            con.execute("CREATE TABLE session (id TEXT PRIMARY KEY)")
            con.execute("INSERT INTO session VALUES ('ses_1')")
            con.commit()

            cleanup.sqlite_backup(source, destination)
        finally:
            con.close()

        self.assertEqual(query_count(destination, "session"), 1)
        self.assertEqual(stat.S_IMODE(destination.stat().st_mode), 0o600)

    def test_deletes_opencode_parts_messages_and_session(self) -> None:
        db_path = self.home / ".local/share/opencode/opencode.db"
        create_opencode_db(db_path, ("ses_delete", "ses_keep"))
        with sqlite3.connect(db_path) as con:
            con.execute("INSERT INTO message VALUES ('msg_delete', 'ses_delete', 1, '{}')")
            con.execute("INSERT INTO message VALUES ('msg_keep', 'ses_keep', 1, '{}')")
            con.execute("INSERT INTO part VALUES ('part_delete', 'msg_delete', 'ses_delete', 1, '{}')")
            con.execute("INSERT INTO part VALUES ('part_keep', 'msg_keep', 'ses_keep', 1, '{}')")
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="opencode",
            path=str(db_path),
            session_id="ses_delete",
            source_ref=f"sqlite:{db_path}:ses_delete",
            mutation="opencode-sqlite",
        )

        deleted = cleanup.delete_sqlite_provider_item(item, self.home)

        self.assertTrue(deleted)
        self.assertEqual(query_count(db_path, "part", "WHERE session_id = ?", ("ses_delete",)), 0)
        self.assertEqual(query_count(db_path, "message", "WHERE session_id = ?", ("ses_delete",)), 0)
        self.assertEqual(query_count(db_path, "session", "WHERE id = ?", ("ses_delete",)), 0)
        self.assertEqual(query_count(db_path, "session", "WHERE id = ?", ("ses_keep",)), 1)

    def test_opencode_delete_rolls_back_all_rows_when_session_delete_fails(self) -> None:
        db_path = self.home / ".local/share/opencode/opencode.db"
        create_opencode_db(db_path, ("ses_delete",))
        with sqlite3.connect(db_path) as con:
            con.execute("INSERT INTO message VALUES ('msg_delete', 'ses_delete', 1, '{}')")
            con.execute("INSERT INTO part VALUES ('part_delete', 'msg_delete', 'ses_delete', 1, '{}')")
            con.execute(
                "CREATE TRIGGER reject_session_delete BEFORE DELETE ON session "
                "BEGIN SELECT RAISE(ABORT, 'blocked'); END"
            )
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="opencode",
            path=str(db_path),
            session_id="ses_delete",
            source_ref=f"sqlite:{db_path}:ses_delete",
            mutation="opencode-sqlite",
        )

        with self.assertRaises(sqlite3.IntegrityError):
            cleanup.delete_sqlite_provider_item(item, self.home)

        self.assertEqual(query_count(db_path, "part"), 1)
        self.assertEqual(query_count(db_path, "message"), 1)
        self.assertEqual(query_count(db_path, "session"), 1)

    def test_deletes_hermes_messages_before_session(self) -> None:
        db_path = self.home / ".hermes/state.db"
        create_hermes_db(db_path, ("hermes-delete", "hermes-keep"))
        with sqlite3.connect(db_path) as con:
            con.execute("INSERT INTO messages (session_id, role, content) VALUES ('hermes-delete', 'user', 'delete')")
            con.execute("INSERT INTO messages (session_id, role, content) VALUES ('hermes-keep', 'user', 'keep')")
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="hermes",
            path=str(db_path),
            session_id="hermes-delete",
            source_ref=f"sqlite:{db_path}#hermes-delete",
            mutation="hermes-sqlite",
        )

        deleted = cleanup.delete_sqlite_provider_item(item, self.home)

        self.assertTrue(deleted)
        self.assertEqual(query_count(db_path, "messages", "WHERE session_id = ?", ("hermes-delete",)), 0)
        self.assertEqual(query_count(db_path, "sessions", "WHERE id = ?", ("hermes-delete",)), 0)
        self.assertEqual(query_count(db_path, "sessions", "WHERE id = ?", ("hermes-keep",)), 1)

    def test_rejects_sqlite_path_outside_expected_provider_database(self) -> None:
        expected_db = self.home / ".local/share/opencode/opencode.db"
        foreign_db = self.home / ".local/share/opencode/other.db"
        create_opencode_db(expected_db, ("ses_keep",))
        create_opencode_db(foreign_db, ("ses_delete",))
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="opencode",
            path=str(foreign_db),
            session_id="ses_delete",
            source_ref=f"sqlite:{foreign_db}:ses_delete",
            mutation="opencode-sqlite",
        )

        with self.assertRaisesRegex(ValueError, "expected OpenCode database"):
            cleanup.delete_sqlite_provider_item(item, self.home)

        self.assertEqual(query_count(foreign_db, "session"), 1)

    def test_rejects_sqlite_source_session_id_mismatch(self) -> None:
        db_path = self.home / ".hermes/state.db"
        create_hermes_db(db_path, ("hermes-delete",))
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="hermes",
            path=str(db_path),
            session_id="hermes-delete",
            source_ref=f"sqlite:{db_path}#different-session",
            mutation="hermes-sqlite",
        )

        with self.assertRaisesRegex(ValueError, "session ID mismatch"):
            cleanup.delete_sqlite_provider_item(item, self.home)

        self.assertEqual(query_count(db_path, "sessions"), 1)

    def test_apply_records_database_backup_before_mutation(self) -> None:
        db_path = self.home / ".local/share/opencode/opencode.db"
        create_opencode_db(db_path, ("ses_delete",))
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="opencode",
            path=str(db_path),
            session_id="ses_delete",
            source_ref=f"sqlite:{db_path}:ses_delete",
            mutation="opencode-sqlite",
        )
        plan = cleanup.Plan(
            created_at="2099-01-01T00:00:00+00:00",
            home=str(self.home),
            policy={"codeg_data_dir": str(self.home / "codeg")},
            active_ids=[],
            uncertainty_reasons=[],
            scanned=[item],
            keep=[],
            delete=[item],
        )
        args = cleanup.build_parser().parse_args(
            ["apply", "--home", str(self.home), "--backup-root", str(self.home / "backups")]
        )

        result = cleanup.backup_and_delete(plan, args)

        self.assertEqual(result["failures"], [])
        self.assertEqual(query_count(db_path, "session"), 0)
        self.assertEqual(len(result["database_backups"]), 1)
        backup = Path(result["database_backups"][0]["backup"])
        self.assertEqual(query_count(backup, "session"), 1)
        manifest = json.loads(Path(result["manifest"]).read_text(encoding="utf-8"))
        self.assertEqual(manifest["database_backups"], result["database_backups"])
        self.assertTrue((Path(result["backup_dir"]) / "archive-complete.json").exists())

    def test_database_backup_failure_blocks_every_mutation_and_retention(self) -> None:
        db_path = self.home / ".local/share/opencode/opencode.db"
        db_path.parent.mkdir(parents=True)
        db_path.write_bytes(b"not sqlite")
        transcript = self.home / ".claude/projects/project/session.jsonl"
        write_jsonl(transcript, [{"sessionId": "session"}])
        db_item = cleanup.SessionItem(
            item_type="raw-session",
            provider="opencode",
            path=str(db_path),
            session_id="ses_delete",
            source_ref=f"sqlite:{db_path}:ses_delete",
            mutation="opencode-sqlite",
        )
        file_item = cleanup.SessionItem(
            item_type="raw-session",
            provider="claude",
            path=str(transcript),
            session_id="session",
        )
        plan = cleanup.Plan(
            created_at="2099-01-01T00:00:00+00:00",
            home=str(self.home),
            policy={"codeg_data_dir": str(self.home / "codeg")},
            active_ids=[],
            uncertainty_reasons=[],
            scanned=[file_item, db_item],
            keep=[],
            delete=[file_item, db_item],
        )
        backup_root = self.home / "backups"
        retained = cleanup.write_test_backup(backup_root, "20260820-120000")
        args = cleanup.build_parser().parse_args(
            ["apply", "--home", str(self.home), "--backup-root", str(backup_root)]
        )

        result = cleanup.backup_and_delete(plan, args)

        backup_dir = Path(result["backup_dir"])
        self.assertTrue(result["failures"])
        self.assertTrue(transcript.exists())
        self.assertTrue(db_path.exists())
        self.assertTrue(retained.exists())
        self.assertFalse((backup_dir / "archive-complete.json").exists())
        self.assertTrue((backup_dir / "result.json").exists())
        self.assertEqual(result["backup_prune"]["skipped"], "database backup failures")

    def test_missing_codeg_credentials_stop_only_codeg_without_sql_fallback(self) -> None:
        codeg_root = self.home / "codeg-data"
        db_path = codeg_root / "codeg.db"
        create_live_codeg_db(
            db_path,
            (
                (
                    1,
                    None,
                    "Keep",
                    "claude",
                    "completed",
                    "external-1",
                    None,
                    "2026-08-01T00:00:00Z",
                    None,
                    None,
                ),
            ),
        )
        original_db = db_path.read_bytes()
        transcript = self.home / ".claude/projects/project/session.jsonl"
        write_jsonl(transcript, [{"sessionId": "session"}])
        codeg_item = cleanup.SessionItem(
            item_type="codeg-conversation",
            provider="codeg",
            path=str(db_path),
            session_id="external-1",
            source_ref="codeg-conversation:1",
            mutation="codeg-api",
            metadata={"conversation_id": 1},
        )
        file_item = cleanup.SessionItem(
            item_type="raw-session",
            provider="claude",
            path=str(transcript),
            session_id="session",
        )
        plan = cleanup.Plan(
            created_at="2099-01-01T00:00:00+00:00",
            home=str(self.home),
            policy={"codeg_data_dir": str(codeg_root)},
            active_ids=[],
            uncertainty_reasons=[],
            scanned=[codeg_item, file_item],
            keep=[],
            delete=[codeg_item, file_item],
        )
        args = cleanup.build_parser().parse_args(
            ["apply", "--home", str(self.home), "--backup-root", str(self.home / "backups")]
        )

        result = cleanup.backup_and_delete(plan, args)

        self.assertTrue(result["failures"])
        self.assertEqual(result["failures"][0]["provider"], "codeg")
        self.assertEqual(result["failures"][0]["stage"], "credentials")
        self.assertEqual(result["deleted_path_count"], 1)
        self.assertTrue(db_path.exists())
        self.assertEqual(db_path.read_bytes(), original_db)
        self.assertFalse(transcript.exists())
        self.assertFalse((Path(result["backup_dir"]) / "archive-complete.json").exists())


class ApplyOrchestrationTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.home = Path(self.temp_dir.name)
        self.codeg_root = self.home / "codeg-data"
        self.codeg_db = self.codeg_root / "codeg.db"
        self.opencode_db = self.home / ".local/share/opencode/opencode.db"
        self.backup_root = self.home / "backups"
        self.runtime_env = mock.patch.dict(
            os.environ,
            {"CODEG_PORT": "", "CODEG_TOKEN": "", "HERMES_HOME": ""},
        )
        self.runtime_env.start()

    def tearDown(self) -> None:
        self.runtime_env.stop()
        self.temp_dir.cleanup()

    def create_full_scope_plan(
        self,
        server_port: int,
        conversation_ids: tuple[int, ...] = (42,),
    ) -> tuple[cleanup.Plan, object, Path]:
        grok_dir = self.home / ".grok/sessions/project/grok-old"
        summary = grok_dir / "summary.json"
        write_json(
            summary,
            {
                "info": {"id": "grok-old", "cwd": "/tmp/grok"},
                "created_at": "2000-01-01T00:00:00Z",
                "updated_at": "2000-01-01T00:00:00Z",
            },
        )
        old = 946_684_800.0
        os.utime(summary, (old, old))
        os.utime(grok_dir, (old, old))
        create_opencode_db(self.opencode_db, ("opencode-old",))
        create_codeg_api_db(
            self.codeg_db,
            server_port,
            "test-token",
            conversation_ids=conversation_ids,
        )
        args = cleanup.build_parser().parse_args(
            [
                "apply",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.codeg_root),
                "--backup-root",
                str(self.backup_root),
            ]
        )
        with mock.patch.object(cleanup.subprocess, "check_output", return_value=""):
            plan = cleanup.build_plan(args)
        self.assertEqual(
            {(item.provider, item.mutation) for item in plan.delete},
            {
                ("grokbuild", "grok-directory"),
                ("opencode", "opencode-sqlite"),
                ("codeg", "codeg-api"),
            },
        )
        return plan, args, grok_dir

    def apply(self, plan: cleanup.Plan, args: object) -> dict[str, object]:
        with mock.patch.object(cleanup.subprocess, "check_output", return_value=""):
            return cleanup.backup_and_delete(plan, args)

    def test_applies_all_providers_after_all_backups_and_verifies_fresh_plan(self) -> None:
        with CodeGTestServer(
            codeg_db=self.codeg_db,
            backup_root=self.backup_root,
        ) as server:
            plan, args, grok_dir = self.create_full_scope_plan(server.port)

            with mock.patch.object(cleanup, "scan_git_cleanup", wraps=cleanup.scan_git_cleanup) as git_scan:
                result = self.apply(plan, args)
            self.assertEqual(git_scan.call_count, 1, "only the final full-scope scan rediscovers Git repositories")

        self.assertEqual(result["failures"], [])
        self.assertFalse(grok_dir.exists())
        self.assertEqual(query_count(self.opencode_db, "session"), 0)
        self.assertEqual(
            query_count(self.codeg_db, "conversation", "WHERE deleted_at IS NULL"),
            0,
        )
        self.assertEqual(result["verified_deleted_count"], 3)
        self.assertEqual(result["post_cleanup_scan"]["count"], 0)
        self.assertEqual(
            [request["path"] for request in server.requests],
            ["/api/health", "/api/delete_conversation"],
        )
        self.assertEqual(
            server.backup_snapshots,
            [
                {
                    "archive_exists": True,
                    "database_backup_count": 2,
                    "database_backups_exist": True,
                },
                {
                    "archive_exists": True,
                    "database_backup_count": 2,
                    "database_backups_exist": True,
                },
            ],
        )
        self.assertEqual(
            {entry["provider"] for entry in result["database_backups"]},
            {"codeg", "opencode"},
        )
        self.assertTrue((Path(result["backup_dir"]) / "archive-complete.json").exists())

    def test_codeg_failure_stops_that_provider_but_independent_providers_continue(self) -> None:
        retained = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        with CodeGTestServer(status=500, backup_root=self.backup_root) as server:
            plan, args, grok_dir = self.create_full_scope_plan(
                server.port,
                conversation_ids=(41, 42),
            )

            result = self.apply(plan, args)

        self.assertEqual(
            [request["path"] for request in server.requests],
            ["/api/health", "/api/delete_conversation"],
        )
        self.assertFalse(grok_dir.exists())
        self.assertEqual(query_count(self.opencode_db, "session"), 0)
        self.assertEqual(
            query_count(self.codeg_db, "conversation", "WHERE deleted_at IS NULL"),
            2,
        )
        self.assertEqual(result["verified_deleted_count"], 2)
        self.assertTrue(retained.exists())
        self.assertEqual(result["backup_prune"]["skipped"], "cleanup failures")
        self.assertFalse((Path(result["backup_dir"]) / "archive-complete.json").exists())
        self.assertEqual(
            {
                "provider": result["failures"][0]["provider"],
                "identity": result["failures"][0]["identity"],
                "stage": result["failures"][0]["stage"],
            },
            {
                "provider": "codeg",
                "identity": "codeg:codeg-conversation:external-41",
                "stage": "mutation",
            },
        )
        serialized = json.dumps(result)
        self.assertNotIn("test-token", serialized)
        self.assertNotIn(
            "test-token",
            Path(result["manifest"]).read_text(encoding="utf-8"),
        )
        self.assertNotIn(
            "test-token",
            (Path(result["backup_dir"]) / "result.json").read_text(encoding="utf-8"),
        )

    def test_codeg_auth_preflight_failure_blocks_delete_calls_only(self) -> None:
        with CodeGTestServer(health_status=401, codeg_db=self.codeg_db) as server:
            plan, args, grok_dir = self.create_full_scope_plan(server.port)

            result = self.apply(plan, args)

        self.assertEqual([request["path"] for request in server.requests], ["/api/health"])
        self.assertEqual(
            query_count(self.codeg_db, "conversation", "WHERE deleted_at IS NULL"),
            1,
        )
        self.assertFalse(grok_dir.exists())
        self.assertEqual(query_count(self.opencode_db, "session"), 0)
        codeg_failure = next(
            failure for failure in result["failures"] if failure["provider"] == "codeg"
        )
        self.assertEqual(codeg_failure["stage"], "preflight")
        self.assertNotIn("test-token", json.dumps(result))
        self.assertFalse((Path(result["backup_dir"]) / "archive-complete.json").exists())

    def test_modified_after_plan_file_is_preserved_while_other_providers_continue(self) -> None:
        with CodeGTestServer(codeg_db=self.codeg_db) as server:
            plan, args, grok_dir = self.create_full_scope_plan(server.port)
            changed = time.time() + 10
            os.utime(grok_dir / "summary.json", (changed, changed))
            os.utime(grok_dir, (changed, changed))

            result = self.apply(plan, args)

        self.assertTrue(grok_dir.exists())
        self.assertEqual(query_count(self.opencode_db, "session"), 0)
        self.assertEqual(
            query_count(self.codeg_db, "conversation", "WHERE deleted_at IS NULL"),
            0,
        )
        self.assertEqual(result["verified_deleted_count"], 2)
        self.assertEqual(result["failures"][0]["provider"], "grokbuild")
        self.assertEqual(result["failures"][0]["stage"], "pre-mutation-validation")
        self.assertEqual(result["failures"][0]["error"], "skipped: modified after plan")
        self.assertEqual(result["backup_prune"]["skipped"], "cleanup failures")

    def test_same_second_file_change_after_plan_is_preserved(self) -> None:
        with CodeGTestServer(codeg_db=self.codeg_db) as server:
            plan, args, grok_dir = self.create_full_scope_plan(server.port)
            summary = grok_dir / "summary.json"
            write_json(
                summary,
                {
                    "info": {"id": "grok-old", "cwd": "/tmp/grok"},
                    "created_at": "2000-01-01T00:00:00Z",
                    "updated_at": "2000-01-01T00:00:00Z",
                    "generated_title": "changed after planning",
                },
            )
            plan_second = int(cleanup.datetime.fromisoformat(plan.created_at).timestamp())
            same_second_ns = plan_second * 1_000_000_000 + 900_000_000
            os.utime(summary, ns=(same_second_ns, same_second_ns))
            os.utime(grok_dir, ns=(same_second_ns, same_second_ns))

            result = self.apply(plan, args)

        self.assertTrue(grok_dir.exists())
        self.assertEqual(query_count(self.opencode_db, "session"), 0)
        self.assertEqual(
            query_count(self.codeg_db, "conversation", "WHERE deleted_at IS NULL"),
            0,
        )
        self.assertEqual(result["failures"][0]["provider"], "grokbuild")
        self.assertEqual(result["failures"][0]["stage"], "pre-mutation-validation")

    def test_codeg_candidate_becoming_active_is_preserved_before_dispatch(self) -> None:
        with CodeGTestServer(codeg_db=self.codeg_db) as server:
            plan, args, grok_dir = self.create_full_scope_plan(server.port)
            with sqlite3.connect(self.codeg_db) as con:
                con.execute("INSERT INTO opened_tab VALUES (42, 1)")

            result = self.apply(plan, args)

        self.assertEqual([request["path"] for request in server.requests], ["/api/health"])
        self.assertEqual(
            query_count(self.codeg_db, "conversation", "WHERE deleted_at IS NULL"),
            1,
        )
        self.assertFalse(grok_dir.exists())
        self.assertEqual(query_count(self.opencode_db, "session"), 0)
        codeg_failure = next(
            failure for failure in result["failures"] if failure["provider"] == "codeg"
        )
        self.assertEqual(codeg_failure["stage"], "pre-mutation-validation")

    def test_codeg_candidate_becoming_pinned_is_preserved_before_dispatch(self) -> None:
        with CodeGTestServer(codeg_db=self.codeg_db) as server:
            plan, args, _grok_dir = self.create_full_scope_plan(server.port)
            with sqlite3.connect(self.codeg_db) as con:
                con.execute(
                    "UPDATE conversation SET pinned_at = ? WHERE id = 42",
                    ("2026-08-25T00:00:00Z",),
                )

            result = self.apply(plan, args)

        self.assertEqual([request["path"] for request in server.requests], ["/api/health"])
        self.assertEqual(
            query_count(self.codeg_db, "conversation", "WHERE deleted_at IS NULL"),
            1,
        )
        codeg_failure = next(
            failure for failure in result["failures"] if failure["provider"] == "codeg"
        )
        self.assertEqual(codeg_failure["stage"], "pre-mutation-validation")

    def test_opencode_target_new_activity_is_preserved_before_dispatch(self) -> None:
        with CodeGTestServer(codeg_db=self.codeg_db) as server:
            plan, args, _grok_dir = self.create_full_scope_plan(server.port)
            with sqlite3.connect(self.opencode_db) as con:
                con.execute(
                    "INSERT INTO message VALUES (?, ?, ?, ?)",
                    ("new-target-message", "opencode-old", 1_787_626_800_000, "{}"),
                )

            result = self.apply(plan, args)

        self.assertEqual(
            query_count(self.opencode_db, "session", "WHERE id = ?", ("opencode-old",)),
            1,
        )
        self.assertEqual(
            query_count(
                self.opencode_db,
                "message",
                "WHERE id = ?",
                ("new-target-message",),
            ),
            1,
        )
        opencode_failure = next(
            failure for failure in result["failures"] if failure["provider"] == "opencode"
        )
        self.assertEqual(opencode_failure["stage"], "pre-mutation-validation")

    def test_unrelated_opencode_row_change_does_not_block_target_deletion(self) -> None:
        with CodeGTestServer(codeg_db=self.codeg_db) as server:
            plan, args, _grok_dir = self.create_full_scope_plan(server.port)
            with sqlite3.connect(self.opencode_db) as con:
                con.execute(
                    "INSERT INTO session VALUES (?, ?, ?, ?, ?)",
                    (
                        "unrelated-current",
                        "Unrelated",
                        "/tmp/unrelated",
                        1_787_626_800_000,
                        1_787_626_800_000,
                    ),
                )

            result = self.apply(plan, args)

        self.assertEqual(result["failures"], [])
        self.assertEqual(
            query_count(self.opencode_db, "session", "WHERE id = ?", ("opencode-old",)),
            0,
        )
        self.assertEqual(
            query_count(
                self.opencode_db,
                "session",
                "WHERE id = ?",
                ("unrelated-current",),
            ),
            1,
        )

    def test_hermes_target_new_activity_is_preserved_before_dispatch(self) -> None:
        hermes_db = self.home / ".hermes/state.db"
        create_hermes_db(hermes_db, ("hermes-old",))
        args = cleanup.build_parser().parse_args(
            [
                "apply",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.codeg_root),
                "--backup-root",
                str(self.backup_root),
            ]
        )
        with mock.patch.object(cleanup.subprocess, "check_output", return_value=""):
            plan = cleanup.build_plan(args)
        with sqlite3.connect(hermes_db) as con:
            con.execute(
                "INSERT INTO messages (session_id, role, content) VALUES (?, ?, ?)",
                ("hermes-old", "user", "new activity"),
            )

        result = self.apply(plan, args)

        self.assertEqual(
            query_count(hermes_db, "sessions", "WHERE id = ?", ("hermes-old",)),
            1,
        )
        self.assertEqual(query_count(hermes_db, "messages"), 1)
        self.assertEqual(result["failures"][0]["provider"], "hermes")
        self.assertEqual(result["failures"][0]["stage"], "pre-mutation-validation")

    def test_deletes_multiple_openclaw_sessions_sharing_one_index(self) -> None:
        sessions_dir = self.home / ".openclaw/agents/main/sessions"
        first = sessions_dir / "session-first.jsonl"
        second = sessions_dir / "session-second.jsonl"
        write_jsonl(
            first,
            [{"type": "session", "id": "session-first", "timestamp": "2000-01-01T00:00:00Z"}],
        )
        write_jsonl(
            second,
            [{"type": "session", "id": "session-second", "timestamp": "2000-01-01T00:00:00Z"}],
        )
        old = 946_684_800.0
        os.utime(first, (old, old))
        os.utime(second, (old, old))
        index = sessions_dir / "sessions.json"
        write_json(
            index,
            {
                "agent:first": {"sessionId": "session-first", "sessionFile": str(first)},
                "agent:second": {"sessionId": "session-second", "sessionFile": str(second)},
            },
        )
        os.utime(index, (old, old))
        args = cleanup.build_parser().parse_args(
            [
                "apply",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.codeg_root),
                "--backup-root",
                str(self.backup_root),
            ]
        )
        with mock.patch.object(cleanup.subprocess, "check_output", return_value=""):
            plan = cleanup.build_plan(args)
        self.assertCountEqual(
            [item.session_id for item in plan.delete],
            ["session-first", "session-second"],
        )

        def provider_delete(item: cleanup.SessionItem, home: Path) -> list[str]:
            data = json.loads(index.read_text(encoding="utf-8"))
            for key in item.metadata["process_refs"]:
                data.pop(key)
            write_json(index, data)
            session_path = Path(item.path)
            session_path.rename(session_path.with_name(f"{session_path.name}.deleted.test"))
            return []

        with mock.patch.object(cleanup, "delete_openclaw_session", side_effect=provider_delete):
            result = self.apply(plan, args)

        self.assertEqual(result["failures"], [])
        self.assertFalse(first.exists())
        self.assertFalse(second.exists())
        self.assertEqual(json.loads(index.read_text(encoding="utf-8")), {})
        self.assertEqual(result["verified_deleted_count"], 2)

    def test_result_write_failure_leaves_no_completion_marker_or_retention_prune(self) -> None:
        old_backup = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        grok_dir = self.home / ".grok/sessions/project/grok-old"
        summary = grok_dir / "summary.json"
        write_json(
            summary,
            {
                "info": {"id": "grok-old", "cwd": "/tmp/grok"},
                "created_at": "2000-01-01T00:00:00Z",
                "updated_at": "2000-01-01T00:00:00Z",
            },
        )
        old = 946_684_800.0
        os.utime(summary, (old, old))
        os.utime(grok_dir, (old, old))
        args = cleanup.build_parser().parse_args(
            [
                "apply",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.codeg_root),
                "--backup-root",
                str(self.backup_root),
            ]
        )
        with mock.patch.object(cleanup.subprocess, "check_output", return_value=""):
            plan = cleanup.build_plan(args)
        original_write = cleanup.write_private_json
        original_atomic_write = cleanup.write_private_json_atomically

        def fail_result_write(path: Path, payload: dict[str, object]) -> None:
            if path.name == "result.json":
                raise OSError("fixture result write failure")
            original_write(path, payload)

        def fail_atomic_result_write(path: Path, payload: dict[str, object]) -> None:
            if path.name == "result.json":
                raise OSError("fixture result write failure")
            original_atomic_write(path, payload)

        with (
            mock.patch.object(cleanup, "write_private_json", side_effect=fail_result_write),
            mock.patch.object(
                cleanup,
                "write_private_json_atomically",
                side_effect=fail_atomic_result_write,
            ),
        ):
            with self.assertRaisesRegex(OSError, "fixture result write failure"):
                self.apply(plan, args)

        new_backups = [path for path in self.backup_root.iterdir() if path != old_backup]
        self.assertEqual(len(new_backups), 1)
        self.assertFalse((new_backups[0] / "archive-complete.json").exists())
        self.assertTrue(old_backup.exists())

    def test_success_response_without_mutation_fails_fresh_plan_verification(self) -> None:
        with CodeGTestServer() as server:
            plan, args, _grok_dir = self.create_full_scope_plan(server.port)

            result = self.apply(plan, args)

        self.assertEqual(
            query_count(self.codeg_db, "conversation", "WHERE deleted_at IS NULL"),
            1,
        )
        self.assertEqual(result["verified_deleted_count"], 2)
        verification_failure = next(
            failure
            for failure in result["failures"]
            if failure["stage"] == "post-apply-verification"
        )
        self.assertEqual(verification_failure["provider"], "codeg")
        self.assertEqual(
            verification_failure["identity"],
            "codeg:codeg-conversation:external-42",
        )
        self.assertEqual(result["backup_prune"]["skipped"], "cleanup failures")

    def test_failed_post_cleanup_scan_does_not_reuse_pre_apply_summary(self) -> None:
        with CodeGTestServer(codeg_db=self.codeg_db) as server:
            plan, args, grok_dir = self.create_full_scope_plan(server.port)
            original_build_plan = cleanup.build_plan

            def fail_after_mutations(scan_args: object, **kwargs: object) -> cleanup.Plan:
                mutations_finished = (
                    not grok_dir.exists()
                    and query_count(self.opencode_db, "session") == 0
                    and query_count(
                        self.codeg_db,
                        "conversation",
                        "WHERE deleted_at IS NULL",
                    )
                    == 0
                )
                if mutations_finished:
                    raise OSError("fixture post-cleanup scan failure")
                return original_build_plan(scan_args, **kwargs)

            with (
                mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
                mock.patch.object(cleanup, "build_plan", side_effect=fail_after_mutations),
            ):
                result = cleanup.backup_and_delete(plan, args)

        self.assertIsNone(result["post_cleanup_scan"])
        self.assertEqual(result["verified_deleted_count"], 0)
        self.assertEqual(result["backup_prune"]["skipped"], "cleanup failures")
        scan_failure = next(
            failure
            for failure in result["failures"]
            if failure["stage"] == "post-cleanup-scan"
        )
        self.assertEqual(
            scan_failure,
            {
                "provider": "all",
                "identity": "full-scope-scan",
                "stage": "post-cleanup-scan",
                "error": "fixture post-cleanup scan failure",
            },
        )
        persisted = json.loads(
            (Path(result["backup_dir"]) / "result.json").read_text(encoding="utf-8")
        )
        self.assertIsNone(persisted["post_cleanup_scan"])

    def test_uncertain_provider_post_scan_blocks_completion_and_retention(self) -> None:
        retained = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        with CodeGTestServer(codeg_db=self.codeg_db) as server:
            plan, args, grok_dir = self.create_full_scope_plan(server.port)
            original_build_plan = cleanup.build_plan

            def make_opencode_uncertain_after_mutations(scan_args: object, **kwargs: object) -> cleanup.Plan:
                current = original_build_plan(scan_args, **kwargs)
                mutations_finished = (
                    not grok_dir.exists()
                    and query_count(self.opencode_db, "session") == 0
                    and query_count(
                        self.codeg_db,
                        "conversation",
                        "WHERE deleted_at IS NULL",
                    )
                    == 0
                )
                if mutations_finished:
                    current.provider_status["opencode"] = cleanup.ProviderStatus(
                        scan_complete=False,
                        active_detection_complete=True,
                        uncertainty_reasons=["opencode-db-unavailable: fixture"],
                    )
                return current

            with (
                mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
                mock.patch.object(
                    cleanup,
                    "build_plan",
                    side_effect=make_opencode_uncertain_after_mutations,
                ),
            ):
                result = cleanup.backup_and_delete(plan, args)

        verification_failure = next(
            failure
            for failure in result["failures"]
            if failure["provider"] == "opencode"
            and failure["stage"] == "post-apply-verification"
        )
        self.assertIn("provider scan uncertain", verification_failure["error"])
        self.assertEqual(result["verified_deleted_count"], 2)
        self.assertEqual(result["backup_prune"]["skipped"], "cleanup failures")
        self.assertFalse((Path(result["backup_dir"]) / "archive-complete.json").exists())
        self.assertTrue(retained.exists())

    def test_deepseek_scanner_warning_blocks_completion_and_retention(self) -> None:
        valid_dir = self.home / ".dsh/sessions/valid-old"
        valid_session = valid_dir / "session.jsonl"
        write_jsonl(
            valid_session,
            [
                {
                    "id": "dsh-valid-old",
                    "cwd": "/tmp/project",
                    "timestamp": "2000-01-01T00:00:00Z",
                }
            ],
        )
        corrupt_session = self.home / ".dsh/sessions/corrupt/session.jsonl"
        corrupt_session.parent.mkdir(parents=True)
        corrupt_session.write_text("{not-json}\n", encoding="utf-8")
        old = 946_684_800.0
        for path in (valid_session, valid_dir, corrupt_session, corrupt_session.parent):
            os.utime(path, (old, old))
        retained = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        args = cleanup.build_parser().parse_args(
            [
                "apply",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.codeg_root),
                "--backup-root",
                str(self.backup_root),
            ]
        )

        with mock.patch.object(cleanup.subprocess, "check_output", return_value=""):
            plan = cleanup.build_plan(args)
            warning = next(
                reason
                for reason in plan.uncertainty_reasons
                if reason.startswith("deepseek-harness-session-invalid-json:")
            )
            result = cleanup.backup_and_delete(plan, args)

        self.assertFalse(valid_dir.exists())
        self.assertTrue(result["failures"], result)
        verification_failure = next(
            failure
            for failure in result["failures"]
            if failure["provider"] == "deepseek-harness"
            and failure["stage"] == "post-apply-verification"
        )
        self.assertIn(warning.split(":", 1)[0], verification_failure["error"])
        self.assertEqual(result["verified_deleted_count"], 0)
        self.assertEqual(result["backup_prune"]["skipped"], "cleanup failures")
        self.assertFalse((Path(result["backup_dir"]) / "archive-complete.json").exists())
        self.assertTrue(retained.exists())

    def test_file_backup_failure_is_structured_and_blocks_every_mutation(self) -> None:
        plan, args, grok_dir = self.create_full_scope_plan(3080)

        with mock.patch.object(
            cleanup.tarfile,
            "open",
            side_effect=cleanup.tarfile.TarError("fixture archive failure"),
        ):
            result = self.apply(plan, args)

        self.assertEqual(
            set(result["failures"][0]),
            {"provider", "identity", "stage", "error"},
        )
        self.assertEqual(result["failures"][0]["provider"], "backup")
        self.assertEqual(result["failures"][0]["stage"], "file-backup")
        self.assertTrue(grok_dir.exists())
        self.assertEqual(query_count(self.opencode_db, "session"), 1)
        self.assertEqual(
            query_count(self.codeg_db, "conversation", "WHERE deleted_at IS NULL"),
            1,
        )

    def assert_backup_integrity_failure_blocked_mutation(
        self,
        result: dict[str, object],
        grok_dir: Path,
        retained: Path,
    ) -> None:
        self.assertTrue(grok_dir.exists())
        self.assertEqual(query_count(self.opencode_db, "session"), 1)
        self.assertEqual(
            query_count(self.codeg_db, "conversation", "WHERE deleted_at IS NULL"),
            1,
        )
        failure = result["failures"][0]
        self.assertEqual(failure["provider"], "backup")
        self.assertEqual(failure["stage"], "backup-integrity")
        self.assertEqual(result["backup_prune"]["skipped"], "backup integrity failure")
        backup_dir = Path(result["backup_dir"])
        self.assertTrue((backup_dir / "result.json").exists())
        self.assertFalse((backup_dir / "archive-complete.json").exists())
        self.assertTrue(retained.exists())

    def test_corrupted_archive_integrity_barrier_blocks_every_mutation(self) -> None:
        retained = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        plan, args, grok_dir = self.create_full_scope_plan(3080)
        original_validate = cleanup.validate_pending_backup

        def corrupt_then_validate(*validation_args: object, **validation_kwargs: object) -> None:
            backup_dir = Path(validation_args[0])
            (backup_dir / "deleted-sessions.tar.gz").write_bytes(b"not a tar archive")
            original_validate(*validation_args, **validation_kwargs)

        with mock.patch.object(
            cleanup,
            "validate_pending_backup",
            side_effect=corrupt_then_validate,
        ):
            result = self.apply(plan, args)

        self.assert_backup_integrity_failure_blocked_mutation(result, grok_dir, retained)

    def test_incomplete_unsafe_archive_integrity_barrier_blocks_every_mutation(self) -> None:
        retained = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        plan, args, grok_dir = self.create_full_scope_plan(3080)
        original_validate = cleanup.validate_pending_backup

        def replace_then_validate(*validation_args: object, **validation_kwargs: object) -> None:
            backup_dir = Path(validation_args[0])
            archive_path = backup_dir / "deleted-sessions.tar.gz"
            with cleanup.tarfile.open(archive_path, "w:gz") as archive:
                archive.add(backup_dir / "manifest.json", arcname="manifest.json")
                unsafe = cleanup.tarfile.TarInfo("../escape")
                unsafe.size = 1
                archive.addfile(unsafe, io.BytesIO(b"x"))
            archive_path.chmod(0o600)
            original_validate(*validation_args, **validation_kwargs)

        with mock.patch.object(
            cleanup,
            "validate_pending_backup",
            side_effect=replace_then_validate,
        ):
            result = self.apply(plan, args)

        self.assert_backup_integrity_failure_blocked_mutation(result, grok_dir, retained)

    def test_directory_archive_missing_descendant_blocks_every_mutation(self) -> None:
        retained = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        plan, args, grok_dir = self.create_full_scope_plan(3080)
        planned_grok_dir = Path(
            next(item.path for item in plan.delete if item.provider == "grokbuild")
        )
        original_validate = cleanup.validate_pending_backup

        def omit_descendants_then_validate(
            *validation_args: object,
            **validation_kwargs: object,
        ) -> None:
            backup_dir = Path(validation_args[0])
            archive_path = backup_dir / "deleted-sessions.tar.gz"
            with cleanup.tarfile.open(archive_path, "w:gz") as archive:
                archive.add(backup_dir / "manifest.json", arcname="manifest.json")
                archive.add(
                    grok_dir,
                    arcname=str(planned_grok_dir).lstrip("/"),
                    recursive=False,
                )
            archive_path.chmod(0o600)
            original_validate(*validation_args, **validation_kwargs)

        with mock.patch.object(
            cleanup,
            "validate_pending_backup",
            side_effect=omit_descendants_then_validate,
        ):
            result = self.apply(plan, args)

        self.assertTrue(result["failures"], result)
        self.assert_backup_integrity_failure_blocked_mutation(result, grok_dir, retained)

    def test_corrupted_database_backup_integrity_barrier_blocks_every_mutation(self) -> None:
        retained = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        plan, args, grok_dir = self.create_full_scope_plan(3080)
        original_validate = cleanup.validate_pending_backup

        def corrupt_then_validate(*validation_args: object, **validation_kwargs: object) -> None:
            database_backups = validation_args[3]
            Path(database_backups[0]["backup"]).write_bytes(b"not sqlite")
            original_validate(*validation_args, **validation_kwargs)

        with mock.patch.object(
            cleanup,
            "validate_pending_backup",
            side_effect=corrupt_then_validate,
        ):
            result = self.apply(plan, args)

        self.assert_backup_integrity_failure_blocked_mutation(result, grok_dir, retained)


class BackupRetentionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.home = Path(self.temp_dir.name)
        self.backup_root = self.home / "backups"

    def tearDown(self) -> None:
        self.temp_dir.cleanup()

    def assert_invalid_database_backup_is_preserved(self, old_backup: Path) -> None:
        cleanup.write_test_backup(self.backup_root, "20260821-120000")

        result = cleanup.prune_backup_history(self.backup_root, keep=1)

        self.assertEqual(result["deleted"], 0)
        self.assertTrue(old_backup.exists())
        self.assertTrue((self.backup_root / "20260821-120000").exists())

    def test_retention_preserves_backup_when_any_declared_database_backup_is_missing(self) -> None:
        old_backup = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        databases_dir = old_backup / "databases"
        valid_backup = databases_dir / "opencode-valid.db"
        missing_backup = databases_dir / "hermes-missing.db"
        create_opencode_db(valid_backup, ("ses-valid",))
        valid_backup.chmod(0o600)
        declare_database_backups(old_backup, (valid_backup, missing_backup))

        self.assert_invalid_database_backup_is_preserved(old_backup)

    def test_retention_preserves_backup_when_declared_database_backup_is_damaged(self) -> None:
        old_backup = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        damaged_backup = old_backup / "databases/opencode-damaged.db"
        damaged_backup.parent.mkdir(mode=0o700)
        damaged_backup.write_bytes(b"not sqlite")
        damaged_backup.chmod(0o600)
        declare_database_backups(old_backup, (damaged_backup,))

        self.assert_invalid_database_backup_is_preserved(old_backup)

    def test_retention_preserves_backup_when_declared_database_backup_is_a_symlink(self) -> None:
        old_backup = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        external_backup = self.home / "external.db"
        create_opencode_db(external_backup, ("ses-external",))
        external_backup.chmod(0o600)
        symlink_backup = old_backup / "databases/opencode-symlink.db"
        symlink_backup.parent.mkdir(mode=0o700)
        symlink_backup.symlink_to(external_backup)
        declare_database_backups(old_backup, (symlink_backup,))

        self.assert_invalid_database_backup_is_preserved(old_backup)

    def test_retention_preserves_backup_when_declared_database_backup_has_wrong_permissions(self) -> None:
        old_backup = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        permissive_backup = old_backup / "databases/opencode-permissive.db"
        create_opencode_db(permissive_backup, ("ses-permissive",))
        permissive_backup.chmod(0o644)
        declare_database_backups(old_backup, (permissive_backup,))

        self.assert_invalid_database_backup_is_preserved(old_backup)

    def test_retention_preserves_backup_when_declared_database_backup_is_outside_databases_dir(self) -> None:
        old_backup = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        misplaced_backup = old_backup / "opencode-misplaced.db"
        create_opencode_db(misplaced_backup, ("ses-misplaced",))
        misplaced_backup.chmod(0o600)
        declare_database_backups(old_backup, (misplaced_backup,))

        self.assert_invalid_database_backup_is_preserved(old_backup)

    def test_no_candidate_apply_scans_before_pruning_backup_history(self) -> None:
        older = cleanup.write_test_backup(self.backup_root, "20260820-120000")
        latest = cleanup.write_test_backup(self.backup_root, "20260821-120000")
        plan = cleanup.Plan(
            created_at="2026-08-25T00:00:00+00:00",
            home=str(self.home),
            policy={"codeg_data_dir": str(self.home / "codeg-data")},
            active_ids=[],
            uncertainty_reasons=[],
            scanned=[],
            keep=[],
            delete=[],
            provider_status={},
        )
        args = cleanup.build_parser().parse_args(
            [
                "apply",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.home / "codeg-data"),
                "--backup-root",
                str(self.backup_root),
            ]
        )

        with (
            mock.patch.object(cleanup, "build_plan", side_effect=ValueError("scan failed")),
            self.assertRaisesRegex(ValueError, "scan failed"),
        ):
            cleanup.backup_and_delete(plan, args)

        self.assertTrue(older.exists())
        self.assertTrue(latest.exists())

    def test_retention_recognizes_completed_git_artifacts_and_preserves_invalid_ones(self) -> None:
        older = write_git_cleanup_artifact(self.backup_root, "20260820-120000")
        latest = write_git_cleanup_artifact(self.backup_root, "20260825-120000")

        malformed = self.backup_root / "20260821-120000"
        malformed.mkdir(parents=True, mode=0o700)
        malformed.chmod(0o700)
        malformed_result = malformed / "result.json"
        malformed_result.write_text("{not-json", encoding="utf-8")
        malformed_result.chmod(0o600)

        incomplete = write_git_cleanup_artifact(
            self.backup_root,
            "20260822-120000",
            status="pending",
        )

        non_private = write_git_cleanup_artifact(self.backup_root, "20260823-120000")
        (non_private / "result.json").chmod(0o644)

        external = write_git_cleanup_artifact(self.home / "external", "20260819-120000")
        symlinked = self.backup_root / "20260824-120000"
        symlinked.symlink_to(external, target_is_directory=True)

        result = cleanup.prune_backup_history(self.backup_root, keep=1)

        self.assertEqual(result["deleted"], 1)
        self.assertFalse(older.exists())
        self.assertTrue(latest.exists())
        self.assertTrue(malformed.exists())
        self.assertTrue(incomplete.exists())
        self.assertTrue(non_private.exists())
        self.assertTrue(symlinked.is_symlink())

    def test_retention_preserves_backups_with_non_private_core_artifacts(self) -> None:
        cases = {
            "directory": lambda backup: backup,
            "manifest": lambda backup: backup / "manifest.json",
            "archive": lambda backup: backup / "deleted-sessions.tar.gz",
            "completion": lambda backup: backup / "archive-complete.json",
        }
        for label, select_target in cases.items():
            with self.subTest(label=label):
                case_root = self.backup_root / label
                older = cleanup.write_test_backup(case_root, "20260820-120000")
                latest = cleanup.write_test_backup(case_root, "20260821-120000")
                select_target(older).chmod(0o755 if label == "directory" else 0o644)

                result = cleanup.prune_backup_history(case_root, keep=1)

                self.assertEqual(result["deleted"], 0)
                self.assertTrue(older.exists())
                self.assertTrue(latest.exists())


class PostApplyVerificationTests(unittest.TestCase):
    def test_uncertain_provider_scan_fails_completed_opencode_hermes_and_codeg_identities(self) -> None:
        providers = {
            "opencode": "ses_completed",
            "hermes": "hermes-completed",
            "codeg": "external-completed",
        }
        completed = [
            cleanup.SessionItem(
                item_type="codeg-conversation" if provider == "codeg" else "raw-session",
                provider=provider,
                path=f"/tmp/{provider}",
                session_id=session_id,
            )
            for provider, session_id in providers.items()
        ]
        after = cleanup.Plan(
            created_at="2026-08-25T00:00:00+00:00",
            home="/tmp",
            policy={},
            active_ids=[],
            uncertainty_reasons=[
                "opencode-db-unavailable: fixture",
                "hermes-db-unavailable: fixture",
                "codeg-db-unavailable: fixture",
            ],
            scanned=[],
            keep=[],
            delete=[],
            provider_status={
                provider: cleanup.ProviderStatus(
                    scan_complete=False,
                    active_detection_complete=True,
                    uncertainty_reasons=[f"{provider}-scan-unavailable: fixture"],
                )
                for provider in providers
            },
        )

        failures = cleanup.verify_deleted_identities(completed, after)

        self.assertEqual({failure["provider"] for failure in failures}, set(providers))
        self.assertEqual(
            {failure["identity"] for failure in failures},
            {cleanup.item_identity(item) for item in completed},
        )
        self.assertTrue(
            all("provider scan uncertain" in failure["error"] for failure in failures)
        )


class FileProviderScannerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.home = Path(self.temp_dir.name)

    def tearDown(self) -> None:
        self.temp_dir.cleanup()

    def test_scans_gemini_session_json(self) -> None:
        session = self.home / ".gemini/tmp/project/chats/session-abc.json"
        write_json(
            session,
            {
                "sessionId": "session-abc",
                "startTime": "2026-08-01T00:00:00Z",
                "lastUpdated": "2026-08-01T01:00:00Z",
                "project_root": "/tmp/gemini-project",
            },
        )

        items, warnings = cleanup.scan_gemini_sessions(self.home)

        self.assertEqual(warnings, [])
        self.assertEqual(len(items), 1)
        self.assertEqual(items[0].session_id, "session-abc")
        self.assertEqual(items[0].created_at_ms, 1785542400000)
        self.assertEqual(items[0].last_active_at_ms, 1785546000000)
        self.assertEqual(items[0].project_dir, "/tmp/gemini-project")
        self.assertEqual(items[0].mutation, "gemini-file")

    def test_scans_grok_summary(self) -> None:
        summary = self.home / ".grok/sessions/project/session-old/summary.json"
        write_json(
            summary,
            {
                "info": {"id": "session-old", "cwd": "/tmp/work"},
                "generated_title": "Old Grok session",
                "created_at": "2026-08-01T00:00:00Z",
                "updated_at": "2026-08-01T01:00:00Z",
            },
        )

        items, warnings = cleanup.scan_grok_sessions(self.home)

        self.assertEqual(warnings, [])
        self.assertEqual(items[0].session_id, "session-old")
        self.assertEqual(items[0].mutation, "grok-directory")
        self.assertEqual(Path(items[0].path), summary.parent)

    def test_scans_openclaw_with_index_sidecar(self) -> None:
        session = self.home / ".openclaw/agents/main/sessions/session-abc.jsonl"
        write_jsonl(
            session,
            [{"type": "session", "id": "session-abc", "timestamp": "2026-08-01T00:00:00Z"}],
        )
        index = session.parent / "sessions.json"
        write_json(
            index,
            {"agent:main": {"sessionId": "session-abc", "sessionFile": str(session)}},
        )

        items, warnings = cleanup.scan_openclaw_sessions(self.home)

        self.assertEqual(warnings, [])
        self.assertIn(str(index), items[0].related_paths)

    def test_opencode_session_without_messages_uses_existing_session_file_as_target(self) -> None:
        session = self.home / ".local/share/opencode/storage/session/project/ses-empty.json"
        write_json(
            session,
            {
                "id": "ses-empty",
                "directory": "/tmp/opencode",
                "time": {"created": 1, "updated": 2},
            },
        )

        items, warnings = cleanup.scan_opencode_sessions(self.home)

        self.assertEqual(warnings, [])
        self.assertEqual(len(items), 1)
        self.assertEqual(Path(items[0].path), session)

    def test_warns_for_non_utf8_gemini_session(self) -> None:
        session = self.home / ".gemini/tmp/project/chats/session-corrupt.json"
        session.parent.mkdir(parents=True)
        session.write_bytes(b"\xff")

        items, warnings = cleanup.scan_gemini_sessions(self.home)

        self.assertEqual(items, [])
        self.assertEqual(len(warnings), 1)
        self.assertTrue(warnings[0].startswith(f"gemini-session-unreadable: {session}:"))

    def test_warns_for_non_utf8_grok_summary(self) -> None:
        summary = self.home / ".grok/sessions/project/session-corrupt/summary.json"
        summary.parent.mkdir(parents=True)
        summary.write_bytes(b"\xff")

        items, warnings = cleanup.scan_grok_sessions(self.home)

        self.assertEqual(items, [])
        self.assertEqual(len(warnings), 1)
        self.assertTrue(warnings[0].startswith(f"grok-session-unreadable: {summary}:"))

    def test_warns_for_non_utf8_openclaw_index(self) -> None:
        session = self.home / ".openclaw/agents/main/sessions/session-abc.jsonl"
        write_jsonl(session, [{"type": "session", "id": "session-abc"}])
        index = session.parent / "sessions.json"
        index.write_bytes(b"\xff")

        items, warnings = cleanup.scan_openclaw_sessions(self.home)

        self.assertEqual(items, [])
        self.assertEqual(len(warnings), 1)
        self.assertTrue(warnings[0].startswith(f"openclaw-index-unreadable: {index}:"))


class FileProviderDeletionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.home = Path(self.temp_dir.name)

    def tearDown(self) -> None:
        self.temp_dir.cleanup()

    def test_rejects_file_target_outside_provider_root(self) -> None:
        outside = self.home / "outside/session-abc.json"
        write_json(outside, {"sessionId": "session-abc"})
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="gemini",
            path=str(outside),
            session_id="session-abc",
            mutation="gemini-file",
        )

        with self.assertRaises(ValueError):
            cleanup.delete_file_provider_item(item, self.home)

        self.assertTrue(outside.exists())

    def test_rejects_grok_directory_id_mismatch(self) -> None:
        session_dir = self.home / ".grok/sessions/project/not-session-old"
        session_dir.mkdir(parents=True)
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="grokbuild",
            path=str(session_dir),
            session_id="session-old",
            mutation="grok-directory",
        )

        with self.assertRaises(ValueError):
            cleanup.delete_file_provider_item(item, self.home)

        self.assertTrue(session_dir.exists())

    def test_deletes_gemini_session_file(self) -> None:
        session = self.home / ".gemini/tmp/project/chats/session-abc.json"
        write_json(session, {"sessionId": "session-abc"})
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="gemini",
            path=str(session),
            session_id="session-abc",
            mutation="gemini-file",
        )

        deleted = cleanup.delete_file_provider_item(item, self.home)

        self.assertEqual(deleted, [str(session.resolve())])
        self.assertFalse(session.exists())

    def assert_parent_swap_preserves_outside_target(
        self,
        item: cleanup.SessionItem,
        provider_root: Path,
        outside_root: Path,
        outside_target: Path,
    ) -> None:
        parked_root = provider_root.with_name(f"{provider_root.name}-validated")
        original_resolve = cleanup.resolve_file_provider_target

        def resolve_then_swap(
            candidate: cleanup.SessionItem,
            home: Path,
        ) -> Path:
            resolved = original_resolve(candidate, home)
            provider_root.rename(parked_root)
            provider_root.symlink_to(outside_root, target_is_directory=True)
            return resolved

        with (
            mock.patch.object(
                cleanup,
                "resolve_file_provider_target",
                side_effect=resolve_then_swap,
            ),
            self.assertRaisesRegex(ValueError, "approved roots|changed|unsafe"),
        ):
            cleanup.delete_file_provider_item(item, self.home)

        self.assertTrue(outside_target.exists())
        self.assertTrue((parked_root / Path(item.path).relative_to(provider_root)).exists())

    def test_gemini_parent_swap_preserves_outside_file(self) -> None:
        provider_root = self.home / ".gemini/tmp"
        session = provider_root / "project/chats/session-abc.json"
        write_json(session, {"sessionId": "session-abc"})
        outside_root = self.home / "outside-gemini"
        outside_session = outside_root / session.relative_to(provider_root)
        write_json(outside_session, {"sessionId": "session-abc", "outside": True})
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="gemini",
            path=str(session),
            session_id="session-abc",
            mutation="gemini-file",
        )

        self.assert_parent_swap_preserves_outside_target(
            item,
            provider_root,
            outside_root,
            outside_session,
        )

    def test_grok_parent_swap_preserves_outside_directory(self) -> None:
        provider_root = self.home / ".grok/sessions"
        session = provider_root / "project/session-abc"
        write_json(session / "summary.json", {"info": {"id": "session-abc"}})
        outside_root = self.home / "outside-grok"
        outside_session = outside_root / session.relative_to(provider_root)
        write_json(outside_session / "keep.json", {"outside": True})
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="grokbuild",
            path=str(session),
            session_id="session-abc",
            mutation="grok-directory",
        )

        self.assert_parent_swap_preserves_outside_target(
            item,
            provider_root,
            outside_root,
            outside_session,
        )

    def test_openclaw_deletion_uses_provider_cli_and_confirms_every_key(self) -> None:
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="openclaw",
            path=str(self.home / ".openclaw/agents/main/sessions/session-abc.jsonl"),
            session_id="session-abc",
            mutation="openclaw-file",
            metadata={"process_refs": ["agent:main:first", "agent:main:second"]},
        )
        responses = [
            subprocess.CompletedProcess(
                args=[],
                returncode=0,
                stdout=json.dumps({"deleted": True, "key": key}),
                stderr="",
            )
            for key in ("agent:main:first", "agent:main:second")
        ]

        with mock.patch.object(cleanup.subprocess, "run", side_effect=responses) as run:
            self.assertEqual(cleanup.delete_openclaw_session(item, self.home), [])

        self.assertEqual(
            run.call_args_list[0].args[0],
            [
                "openclaw",
                "gateway",
                "call",
                "sessions.delete",
                "--params",
                '{"key":"agent:main:first","expectedSessionId":"session-abc","deleteTranscript":true}',
                "--json",
            ],
        )
        self.assertEqual(run.call_count, 2)
        self.assertEqual(run.call_args_list[0].kwargs["env"]["HOME"], str(self.home))
        self.assertEqual(
            run.call_args_list[0].kwargs["env"]["OPENCLAW_STATE_DIR"],
            str(self.home / ".openclaw"),
        )

    def test_openclaw_deletion_fails_closed_without_indexed_keys(self) -> None:
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="openclaw",
            path="/tmp/session-abc.jsonl",
            session_id="session-abc",
            mutation="openclaw-file",
        )

        with self.assertRaisesRegex(ValueError, "requires indexed session keys"):
            cleanup.delete_openclaw_session(item, self.home)

    def test_openclaw_deletion_fails_closed_on_partial_confirmation(self) -> None:
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="openclaw",
            path="/tmp/session-abc.jsonl",
            session_id="session-abc",
            mutation="openclaw-file",
            metadata={"process_refs": ["agent:main:first", "agent:main:second"]},
        )
        response = subprocess.CompletedProcess(
            args=[],
            returncode=0,
            stdout=json.dumps({"deleted": False, "key": "agent:main:first"}),
            stderr="",
        )

        with (
            mock.patch.object(cleanup.subprocess, "run", return_value=response),
            self.assertRaisesRegex(ValueError, "was not confirmed"),
        ):
            cleanup.delete_openclaw_session(item, self.home)

    def test_openclaw_deletion_fails_closed_when_cli_is_unavailable(self) -> None:
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="openclaw",
            path="/tmp/session-abc.jsonl",
            session_id="session-abc",
            mutation="openclaw-file",
            metadata={"process_refs": ["agent:main:first"]},
        )

        with (
            mock.patch.object(cleanup.subprocess, "run", side_effect=FileNotFoundError),
            self.assertRaisesRegex(ValueError, "CLI is unavailable"),
        ):
            cleanup.delete_openclaw_session(item, self.home)


class PlainPathDeletionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.home = Path(self.temp_dir.name)
        self.codeg_root = self.home / "custom-codeg"

    def tearDown(self) -> None:
        self.temp_dir.cleanup()

    def test_rejects_each_provider_item_type_outside_its_approved_root(self) -> None:
        cases = (
            ("claude", "raw-session"),
            ("codex", "raw-session"),
            ("pi", "raw-session"),
            ("deepseek-harness", "raw-session"),
            ("codeg", "raw-session"),
            ("cursor", "cursor-workspace-storage"),
            ("cursor", "cursor-log"),
            ("cursor", "cursor-cache"),
        )
        for index, (provider, item_type) in enumerate(cases):
            with self.subTest(provider=provider, item_type=item_type):
                escaped = self.home / "unapproved" / f"item-{index}"
                escaped.parent.mkdir(parents=True, exist_ok=True)
                escaped.write_text("keep", encoding="utf-8")
                item = cleanup.SessionItem(
                    item_type=item_type,
                    provider=provider,
                    path=str(escaped),
                    session_id=f"session-{index}",
                )

                with self.assertRaisesRegex(ValueError, "approved roots"):
                    cleanup.delete_plain_path_item(item, self.home, self.codeg_root)

                self.assertTrue(escaped.exists())

    def test_related_path_escape_blocks_all_plain_path_mutation(self) -> None:
        transcript = self.home / ".claude/projects/project/session.jsonl"
        transcript.parent.mkdir(parents=True)
        transcript.write_text("session", encoding="utf-8")
        escaped = self.home / "unapproved/sidecar"
        escaped.parent.mkdir(parents=True)
        escaped.write_text("keep", encoding="utf-8")
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="claude",
            path=str(transcript),
            session_id="session",
            related_paths=[str(escaped)],
        )

        with self.assertRaisesRegex(ValueError, "approved roots"):
            cleanup.delete_plain_path_item(item, self.home, self.codeg_root)

        self.assertTrue(transcript.exists())
        self.assertTrue(escaped.exists())

    def test_parent_symlink_escape_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as external_tmp:
            external = Path(external_tmp)
            escaped = external / "session.jsonl"
            escaped.write_text("keep", encoding="utf-8")
            project_root = self.home / ".claude/projects"
            project_root.mkdir(parents=True)
            (project_root / "linked").symlink_to(external, target_is_directory=True)
            item = cleanup.SessionItem(
                item_type="raw-session",
                provider="claude",
                path=str(project_root / "linked/session.jsonl"),
                session_id="session",
            )

            with self.assertRaises(ValueError):
                cleanup.delete_plain_path_item(item, self.home, self.codeg_root)

            self.assertTrue(escaped.exists())

    def test_missing_descriptor_relative_support_fails_closed(self) -> None:
        transcript = self.home / ".claude/projects/project/session.jsonl"
        transcript.parent.mkdir(parents=True)
        transcript.write_text("session", encoding="utf-8")
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="claude",
            path=str(transcript),
            session_id="session",
        )
        incomplete_support = cleanup.os.supports_dir_fd - {cleanup.os.open}

        with (
            mock.patch.object(cleanup.os, "supports_dir_fd", incomplete_support),
            self.assertRaisesRegex(ValueError, "descriptor-relative deletion is unavailable"),
        ):
            cleanup.delete_plain_path_item(item, self.home, self.codeg_root)

        self.assertTrue(transcript.exists())

    def test_deletes_plain_file_through_resolved_home_path(self) -> None:
        transcript = self.home / ".claude/projects/project/session.jsonl"
        transcript.parent.mkdir(parents=True)
        transcript.write_text("session", encoding="utf-8")
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="claude",
            path=str(transcript),
            session_id="session",
        )

        deleted = cleanup.delete_plain_path_item(item, self.home, self.codeg_root)

        self.assertEqual(deleted, [str(transcript.resolve())])
        self.assertFalse(transcript.exists())

    def test_directory_change_between_snapshot_and_open_preserves_unplanned_child(self) -> None:
        target = self.home / ".dsh/sessions/race"
        selected = target / "session.jsonl"
        selected.parent.mkdir(parents=True)
        selected.write_text("selected", encoding="utf-8")
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="deepseek-harness",
            path=str(target),
            session_id="race",
        )
        injected = target / "arrived-after-stat.txt"
        prepared = cleanup.prepare_plain_path_deletion(item, self.home, self.codeg_root)
        real_open = cleanup.os.open
        injected_once = False

        def open_after_snapshot(
            path: object,
            flags: int,
            mode: int = 0o777,
            *,
            dir_fd: int | None = None,
        ) -> int:
            nonlocal injected_once
            if (
                path == target.name
                and dir_fd == prepared.targets[0].parent_fd
                and not injected_once
            ):
                injected.write_text("unplanned", encoding="utf-8")
                injected_once = True
            return real_open(path, flags, mode, dir_fd=dir_fd)

        try:
            with (
                mock.patch.object(cleanup.os, "open", side_effect=open_after_snapshot),
                self.assertRaisesRegex(ValueError, "changed"),
            ):
                prepared.delete()
        finally:
            prepared.close()

        self.assertTrue(target.exists())
        self.assertTrue(selected.exists())
        self.assertTrue(injected.exists())

    def test_nested_directory_change_after_preparation_preserves_unplanned_child(self) -> None:
        target = self.home / ".dsh/sessions/nested-race"
        selected = target / "messages/session.jsonl"
        selected.parent.mkdir(parents=True)
        selected.write_text("selected", encoding="utf-8")
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="deepseek-harness",
            path=str(target),
            session_id="nested-race",
        )
        injected = selected.parent / "arrived-after-preparation.txt"
        prepared = cleanup.prepare_plain_path_deletion(item, self.home, self.codeg_root)
        injected.write_text("unplanned", encoding="utf-8")

        try:
            with self.assertRaisesRegex(ValueError, "changed"):
                prepared.delete()
        finally:
            prepared.close()

        self.assertTrue(target.exists())
        self.assertTrue(selected.exists())
        self.assertTrue(injected.exists())

    def test_directory_change_during_enumeration_preserves_unplanned_child(self) -> None:
        target = self.home / ".dsh/sessions/enumeration-race"
        selected = target / "session.jsonl"
        selected.parent.mkdir(parents=True)
        selected.write_text("selected", encoding="utf-8")
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="deepseek-harness",
            path=str(target),
            session_id="enumeration-race",
        )
        injected = target / "arrived-during-enumeration.txt"
        prepared = cleanup.prepare_plain_path_deletion(item, self.home, self.codeg_root)
        real_scandir = cleanup.os.scandir
        injected_once = False

        def scandir_after_open(path: object) -> object:
            nonlocal injected_once
            if isinstance(path, int) and not injected_once:
                injected.write_text("unplanned", encoding="utf-8")
                injected_once = True
            return real_scandir(path)

        try:
            with (
                mock.patch.object(cleanup.os, "scandir", side_effect=scandir_after_open),
                self.assertRaisesRegex(ValueError, "changed"),
            ):
                prepared.delete()
        finally:
            prepared.close()

        self.assertTrue(target.exists())
        self.assertTrue(selected.exists())
        self.assertTrue(injected.exists())

    def assert_parent_swap_after_validation_is_rejected(
        self,
        target: Path,
        outside_root: Path,
        outside_target: Path,
        provider_root: Path,
        item: cleanup.SessionItem,
    ) -> None:
        parked_root = provider_root.with_name(f"{provider_root.name}-validated")
        original_validate = cleanup.validate_planned_item_against_plan
        swapped = False

        def validate_then_swap(*args: object, **kwargs: object) -> None:
            nonlocal swapped
            original_validate(*args, **kwargs)
            if not swapped:
                provider_root.rename(parked_root)
                provider_root.symlink_to(outside_root, target_is_directory=True)
                swapped = True

        args = cleanup.build_parser().parse_args(
            [
                "apply",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.codeg_root),
                "--backup-root",
                str(self.home / "backups"),
            ]
        )
        with (
            mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
            mock.patch.object(
                cleanup,
                "validate_planned_item_against_plan",
                side_effect=validate_then_swap,
            ),
        ):
            plan = cleanup.build_plan(args)
            planned = next(
                candidate
                for candidate in plan.delete
                if cleanup.item_identity(candidate) == cleanup.item_identity(item)
            )
            result = cleanup.backup_and_delete(plan, args)

        self.assertTrue(result["failures"], result)
        mutation_failure = next(
            failure
            for failure in result["failures"]
            if failure["identity"] == cleanup.item_identity(planned)
            and failure["stage"] == "mutation"
        )
        self.assertIn("changed", mutation_failure["error"])
        self.assertTrue(outside_target.exists())
        self.assertTrue((parked_root / target.relative_to(provider_root)).exists())

    def test_file_parent_swap_after_validation_preserves_outside_target(self) -> None:
        provider_root = self.home / ".claude/projects"
        target = provider_root / "project/session.jsonl"
        write_jsonl(
            target,
            [
                {
                    "sessionId": "claude-parent-swap",
                    "cwd": "/tmp/project",
                    "timestamp": "2000-01-01T00:00:00Z",
                }
            ],
        )
        outside_root = self.home / "outside-file"
        outside_target = outside_root / target.relative_to(provider_root)
        outside_target.parent.mkdir(parents=True)
        outside_target.write_text("outside", encoding="utf-8")
        old = 946_684_800.0
        os.utime(target, (old, old))
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="claude",
            path=str(target),
            session_id="claude-parent-swap",
        )

        self.assert_parent_swap_after_validation_is_rejected(
            target,
            outside_root,
            outside_target,
            provider_root,
            item,
        )

    def test_directory_parent_swap_after_validation_preserves_outside_target(self) -> None:
        provider_root = self.home / ".dsh/sessions"
        target = provider_root / "dsh-parent-swap"
        session = target / "session.jsonl"
        write_jsonl(
            session,
            [
                {
                    "id": "dsh-parent-swap",
                    "cwd": "/tmp/project",
                    "timestamp": "2000-01-01T00:00:00Z",
                }
            ],
        )
        outside_root = self.home / "outside-directory"
        outside_target = outside_root / target.relative_to(provider_root)
        outside_target.mkdir(parents=True)
        (outside_target / "outside.txt").write_text("outside", encoding="utf-8")
        old = 946_684_800.0
        os.utime(session, (old, old))
        os.utime(target, (old, old))
        item = cleanup.SessionItem(
            item_type="raw-session",
            provider="deepseek-harness",
            path=str(target),
            session_id="dsh-parent-swap",
        )

        self.assert_parent_swap_after_validation_is_rejected(
            target,
            outside_root,
            outside_target,
            provider_root,
            item,
        )

    def test_parent_swap_after_deletion_preserves_outside_empty_ancestor(self) -> None:
        provider_root = self.home / ".claude/projects"
        target = provider_root / "project/session.jsonl"
        write_jsonl(
            target,
            [
                {
                    "sessionId": "claude-post-delete-swap",
                    "cwd": "/tmp/project",
                    "timestamp": "2000-01-01T00:00:00Z",
                }
            ],
        )
        old = 946_684_800.0
        os.utime(target, (old, old))
        args = cleanup.build_parser().parse_args(
            [
                "apply",
                "--home",
                str(self.home),
                "--codeg-data-dir",
                str(self.codeg_root),
                "--backup-root",
                str(self.home / "backups"),
            ]
        )
        original_apply = cleanup.apply_item

        with tempfile.TemporaryDirectory() as external_tmp:
            outside_root = Path(external_tmp)
            outside_ancestor = outside_root / "project"
            outside_ancestor.mkdir()
            parked_root = provider_root.with_name("projects-deleted")
            swapped = False

            def delete_then_swap(
                item: cleanup.SessionItem,
                context: cleanup.ApplyContext,
                prepared: cleanup.PreparedPlainPathDeletion | None = None,
            ) -> list[str]:
                nonlocal swapped
                deleted = original_apply(item, context, prepared)
                if item.mutation == "path" and not swapped:
                    provider_root.rename(parked_root)
                    provider_root.symlink_to(outside_root, target_is_directory=True)
                    swapped = True
                return deleted

            with (
                mock.patch.object(cleanup.subprocess, "check_output", return_value=""),
                mock.patch.object(cleanup, "apply_item", side_effect=delete_then_swap),
            ):
                plan = cleanup.build_plan(args)
                result = cleanup.backup_and_delete(plan, args)

            self.assertEqual(result["failures"], [])
            self.assertTrue(outside_ancestor.exists())


class ApplyDispatchTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory()
        self.home = Path(self.temp_dir.name)
        self.hermes_env = mock.patch.dict("os.environ", {"HERMES_HOME": ""})
        self.hermes_env.start()
        self.context = cleanup.ApplyContext(
            home=self.home,
            codeg_base_url="",
            codeg_token="",
        )

    def tearDown(self) -> None:
        self.hermes_env.stop()
        self.temp_dir.cleanup()

    def test_applies_opencode_json_deletion_with_related_storage(self) -> None:
        storage = self.home / ".local/share/opencode/storage"
        session_file = storage / "session/project/ses-legacy.json"
        message_file = storage / "message/ses-legacy/msg-1.json"
        part_file = storage / "part/msg-1/part-1.json"
        session_diff = storage / "session_diff/ses-legacy.json"
        write_json(
            session_file,
            {
                "id": "ses-legacy",
                "directory": "/tmp/opencode",
                "time": {"created": 1, "updated": 2},
            },
        )
        write_json(message_file, {"id": "msg-1", "session_id": "ses-legacy"})
        write_json(part_file, {"id": "part-1", "session_id": "ses-legacy"})
        write_json(session_diff, {"session_id": "ses-legacy"})
        items, warnings = cleanup.scan_opencode_sessions(self.home)
        self.assertEqual(warnings, [])

        deleted = cleanup.apply_item(items[0], self.context)

        self.assertEqual(
            {Path(path) for path in deleted},
            {
                session_file.resolve(),
                message_file.parent.resolve(),
                part_file.parent.resolve(),
                session_diff.resolve(),
            },
        )
        for path in (session_file, message_file.parent, part_file.parent, session_diff):
            self.assertFalse(path.exists())

    def test_applies_opencode_json_deletion_without_message_directory(self) -> None:
        session_file = (
            self.home
            / ".local/share/opencode/storage/session/project/ses-empty.json"
        )
        write_json(
            session_file,
            {
                "id": "ses-empty",
                "directory": "/tmp/opencode",
                "time": {"created": 1, "updated": 2},
            },
        )
        items, warnings = cleanup.scan_opencode_sessions(self.home)
        self.assertEqual(warnings, [])

        deleted = cleanup.apply_item(items[0], self.context)

        self.assertEqual(deleted, [str(session_file.resolve())])
        self.assertFalse(session_file.exists())

    def test_applies_hermes_jsonl_deletion(self) -> None:
        session = self.home / ".hermes/sessions/hermes-old.jsonl"
        write_jsonl(
            session,
            [
                {
                    "type": "session",
                    "id": "hermes-old",
                    "timestamp": "2000-01-01T00:00:00Z",
                }
            ],
        )
        items, warnings = cleanup.scan_hermes_sessions(self.home)
        self.assertEqual(warnings, [])

        deleted = cleanup.apply_item(items[0], self.context)

        self.assertEqual(deleted, [str(session.resolve())])
        self.assertFalse(session.exists())


if __name__ == "__main__":
    unittest.main()
