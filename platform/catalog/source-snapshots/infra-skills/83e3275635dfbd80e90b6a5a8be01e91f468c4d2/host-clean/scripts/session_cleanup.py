#!/usr/bin/env python3
"""Safely scan, plan, and clean local agent session files.

The helper intentionally avoids direct mutation of CC Switch and CodeG SQLite
databases. CC Switch's session page scans raw Claude/Codex transcripts, so raw
file cleanup is enough for normal count reduction.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shlex
import shutil
import sqlite3
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
from dataclasses import asdict, dataclass, field
from datetime import datetime, timezone
from pathlib import Path, PurePosixPath
from typing import Any, Callable, Iterable


UUID_RE = re.compile(
    r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
)
SESSION_REF_RE = re.compile(
    r"(?:session-)?[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
)
BACKUP_DIR_RE = re.compile(r"\d{8}-\d{6}(?:-\d{3})?")
GIT_CLEANUP_ARTIFACT_TYPE = "git-cleanup"
GIT_CLEANUP_ARTIFACT_VERSION = 1
GIT_SUBMODULE_WARNING_PREFIX = "git-repository-submodule-preserved:"
PROCESS_PROTECTED_PROVIDERS = frozenset(
    {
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
    }
)
CODEG_REFERENCE_PROVIDERS = PROCESS_PROTECTED_PROVIDERS - {"codeg"}
SUPPORTED_PROVIDERS = frozenset({*PROCESS_PROTECTED_PROVIDERS, "cursor"})
PROCESS_COMMAND_PROVIDERS = {
    "claude": "claude",
    "codex": "codex",
    "pi": "pi",
    "pi-agent": "pi",
    "dsh": "deepseek-harness",
    "deepseek-harness": "deepseek-harness",
    "gemini": "gemini",
    "grok": "grokbuild",
    "grokbuild": "grokbuild",
    "grok-build": "grokbuild",
    "opencode": "opencode",
    "openclaw": "openclaw",
    "hermes": "hermes",
    "hermes-agent": "hermes",
    "codeg": "codeg",
}
PROCESS_SESSION_ID_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:-]{1,255}\Z")
CODEG_AGENT_PROVIDER_ALIASES = {
    "claude_code": "claude",
    "open_code": "opencode",
    "open_claw": "openclaw",
    "grok": "grokbuild",
    "grokbuild": "grokbuild",
    "deepseek": "deepseek-harness",
    "deepseek-harness": "deepseek-harness",
}
CODEG_REFERENCE_UNCERTAINTY_PREFIXES = (
    "codeg-db-unavailable:",
    "codeg-schema-unrecognized",
    "codeg-conversation-row-unrecognized:",
    "codeg-live-folder-state-unavailable",
    "codeg-live-folder-schema-unrecognized",
)


@dataclass
class SessionItem:
    item_type: str
    provider: str
    path: str
    session_id: str | None = None
    source_ref: str | None = None
    mutation: str = "path"
    metadata: dict[str, Any] = field(default_factory=dict)
    project_dir: str | None = None
    created_at_ms: int | None = None
    last_active_at_ms: int | None = None
    mtime: float = 0.0
    size_bytes: int = 0
    related_paths: list[str] = field(default_factory=list)
    keep_reasons: list[str] = field(default_factory=list)
    delete_reason: str | None = None
    state_fingerprint: str | None = None
    apply_fingerprint: dict[str, Any] | None = None


def item_identity(item: SessionItem) -> str:
    key = item.session_id or item.source_ref or item.path
    return f"{item.provider}:{item.item_type}:{key}"


def fingerprint_digest(value: Any) -> str:
    encoded = json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def normalize_sqlite_fingerprint_value(value: Any) -> Any:
    if isinstance(value, bytes):
        return {"bytes_sha256": hashlib.sha256(value).hexdigest()}
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    return str(value)


def sqlite_session_fingerprint(
    con: sqlite3.Connection,
    queries: Iterable[tuple[str, tuple[Any, ...]]],
) -> str:
    payload: list[dict[str, Any]] = []
    for sql, parameters in queries:
        cursor = con.execute(sql, parameters)
        columns = [description[0] for description in cursor.description or ()]
        rows = [
            [normalize_sqlite_fingerprint_value(value) for value in row]
            for row in cursor.fetchall()
        ]
        rows.sort(key=lambda row: json.dumps(row, ensure_ascii=False, sort_keys=True))
        payload.append({"columns": columns, "rows": rows})
    return fingerprint_digest(payload)


def path_state_fingerprint(path: Path) -> str:
    entries: list[dict[str, Any]] = []

    def add(candidate: Path, relative: str) -> None:
        try:
            info = candidate.lstat()
        except OSError as exc:
            entries.append({"path": relative, "error": type(exc).__name__})
            return
        entries.append(
            {
                "path": relative,
                "mode": info.st_mode,
                "size": info.st_size,
                "mtime_ns": info.st_mtime_ns,
                "inode": info.st_ino,
                "device": info.st_dev,
            }
        )

    if not path.exists() and not path.is_symlink():
        return fingerprint_digest([{"path": ".", "missing": True}])
    add(path, ".")
    if path.is_dir() and not path.is_symlink():
        for root, directories, files in os.walk(path, followlinks=False):
            directories.sort()
            files.sort()
            root_path = Path(root)
            for name in [*directories, *files]:
                candidate = root_path / name
                add(candidate, str(candidate.relative_to(path)))
    return fingerprint_digest(entries)


def planned_apply_fingerprint(item: SessionItem) -> dict[str, Any]:
    stable_metadata = {
        key: value for key, value in item.metadata.items() if key != "age_seconds"
    }
    state = {
        "item_type": item.item_type,
        "provider": item.provider,
        "path": item.path,
        "session_id": item.session_id,
        "source_ref": item.source_ref,
        "mutation": item.mutation,
        "metadata": stable_metadata,
        "project_dir": item.project_dir,
        "created_at_ms": item.created_at_ms,
        "last_active_at_ms": item.last_active_at_ms,
        "related_paths": sorted(item.related_paths),
        "state_fingerprint": item.state_fingerprint,
    }
    path_fingerprints: dict[str, str] = {}
    if item.mutation not in {"opencode-sqlite", "hermes-sqlite", "codeg-api"}:
        for raw_path in [item.path, *item.related_paths]:
            path_fingerprints[raw_path] = path_state_fingerprint(Path(raw_path))
    return {
        "state": fingerprint_digest(state),
        "paths": path_fingerprints,
    }


def attach_apply_fingerprints(items: Iterable[SessionItem]) -> None:
    for item in items:
        item.apply_fingerprint = planned_apply_fingerprint(item)


@dataclass
class ActiveState:
    ids_by_provider: dict[str, set[str]]
    uncertain_reasons: list[str] = field(default_factory=list)

    @property
    def ids(self) -> set[str]:
        return set().union(*self.ids_by_provider.values()) if self.ids_by_provider else set()


@dataclass
class ProviderStatus:
    scan_complete: bool = True
    active_detection_complete: bool = True
    uncertainty_reasons: list[str] = field(default_factory=list)

    @property
    def authoritative(self) -> bool:
        return self.scan_complete and self.active_detection_complete


@dataclass
class Plan:
    created_at: str
    home: str
    policy: dict[str, Any]
    active_ids: list[str]
    uncertainty_reasons: list[str]
    scanned: list[SessionItem]
    keep: list[SessionItem]
    delete: list[SessionItem]
    provider_status: dict[str, ProviderStatus] = field(default_factory=dict)
    git_cleanup: dict[str, Any] = field(default_factory=dict)
    cargo_gc: dict[str, Any] = field(default_factory=dict)


@dataclass(frozen=True)
class ApplyContext:
    home: Path
    codeg_base_url: str
    codeg_token: str
    codeg_data_dir: Path | None = None


def resolve_wtree_script() -> Path | None:
    """Resolve the bundled helper or the user's installed skill, never the scan root."""
    relative = Path("git-worktree-submodule/scripts/wtree.py")
    roots = (Path(__file__).resolve().parents[2], Path.home() / ".cursor/skills")
    for root in roots:
        try:
            candidate = (root / relative).resolve(strict=True)
            if candidate.is_file():
                return candidate
        except (OSError, RuntimeError):
            continue
    return None


def git_item_summary(
    repositories: list[dict[str, Any]],
    managed: list[dict[str, Any]],
    cleaned: list[dict[str, Any]],
    preserved: list[dict[str, Any]],
    failures: list[dict[str, Any]],
) -> dict[str, Any]:
    def metrics(item_type: str) -> dict[str, int]:
        provider_key = "worktrees" if item_type == "worktree" else "branches"
        provider_metrics = [
            repository.get(provider_key)
            for repository in repositories
            if isinstance(repository.get(provider_key), dict)
        ]
        if provider_metrics:
            return {
                key: sum(
                    int(metric.get(key, 0))
                    for metric in provider_metrics
                    if isinstance(metric.get(key, 0), int)
                )
                for key in ("candidate", "cleaned", "preserved", "failed")
            }
        return {
            "candidate": sum(item.get("item_type") == item_type for item in managed),
            "cleaned": sum(item.get("item_type") == item_type for item in cleaned),
            "preserved": sum(item.get("item_type") == item_type for item in preserved),
            "failed": sum(item.get("item_type") == item_type for item in failures),
        }

    return {
        "repositories": len(repositories),
        "managed": len(managed),
        "preserved": len(preserved),
        "failed": len(failures),
        "worktrees": metrics("worktree"),
        "branches": metrics("branch"),
    }


def aggregate_git_cleanup(
    code_root: Path,
    repositories: list[dict[str, Any]],
    warnings: list[str],
) -> dict[str, Any]:
    managed = [item for repository in repositories for item in repository.get("managed", [])]
    cleaned = [item for repository in repositories for item in repository.get("cleaned", [])]
    preserved = [item for repository in repositories for item in repository.get("preserved", [])]
    failures = [item for repository in repositories for item in repository.get("failures", [])]
    return {
        "code_root": str(code_root),
        "repositories": repositories,
        "managed": managed,
        "cleaned": cleaned,
        "preserved": preserved,
        "failures": failures,
        "warnings": warnings,
        "summary": git_item_summary(repositories, managed, cleaned, preserved, failures),
    }


def git_repository_failure(
    repo: Path,
    reason: str,
    detail: str,
    *,
    state: str = "preserved",
) -> dict[str, Any]:
    return {
        "item_type": "repository",
        "path": None,
        "branch": None,
        "head": None,
        "ownership_source": None,
        "state": state,
        "reason": reason,
        "detail": detail,
        "candidate": False,
    }


def discover_git_repositories(code_root: Path) -> tuple[list[Path], list[str]]:
    root = code_root.expanduser()
    if not root.exists():
        return [], [f"git-code-root-missing:{root}"]
    if not root.is_dir():
        return [], [f"git-code-root-unreadable:{root}"]

    repositories: dict[Path, Path] = {}
    superproject_common_dirs: dict[Path, Path] = {}
    warnings: list[str] = []
    try:
        for current, directories, _files in os.walk(root, topdown=True, followlinks=False):
            directories[:] = sorted(
                name
                for name in directories
                if name != ".git" and not (Path(current) / name).is_symlink()
            )
            candidate = Path(current)
            git_marker = candidate / ".git"
            if not git_marker.exists() and not git_marker.is_symlink():
                continue
            try:
                proc = subprocess.run(
                    [
                        "git",
                        "-C",
                        str(candidate),
                        "rev-parse",
                        "--path-format=absolute",
                        "--git-common-dir",
                    ],
                    check=False,
                    capture_output=True,
                    text=True,
                )
            except OSError as exc:
                warnings.append(f"git-repository-discovery-error:{candidate}:{exc}")
                continue
            if proc.returncode != 0 or not proc.stdout.strip():
                detail = (proc.stderr or proc.stdout or "git rev-parse failed").strip()
                warnings.append(f"git-repository-discovery-error:{candidate}:{detail}")
                continue
            common_dir = Path(proc.stdout.strip()).expanduser().resolve()
            superproject = subprocess.run(
                ["git", "-C", str(candidate), "rev-parse", "--show-superproject-working-tree"],
                check=False,
                capture_output=True,
                text=True,
            )
            if superproject.returncode != 0:
                detail = (superproject.stderr or superproject.stdout or "git rev-parse failed").strip()
                warnings.append(f"git-repository-discovery-error:{candidate}:{detail}")
                continue
            superproject_root = superproject.stdout.strip()
            if superproject_root:
                top_level = subprocess.run(
                    ["git", "-C", str(candidate), "rev-parse", "--show-toplevel"],
                    check=False,
                    capture_output=True,
                    text=True,
                )
                if top_level.returncode != 0 or not top_level.stdout.strip():
                    detail = (top_level.stderr or top_level.stdout or "git rev-parse failed").strip()
                    warnings.append(f"git-repository-discovery-error:{candidate}:{detail}")
                    continue
                primary_root = Path(top_level.stdout.strip()).expanduser().resolve()
                superproject_common = subprocess.run(
                    [
                        "git",
                        "-C",
                        superproject_root,
                        "rev-parse",
                        "--path-format=absolute",
                        "--git-common-dir",
                    ],
                    check=False,
                    capture_output=True,
                    text=True,
                )
                if superproject_common.returncode != 0 or not superproject_common.stdout.strip():
                    detail = (
                        superproject_common.stderr
                        or superproject_common.stdout
                        or "git rev-parse failed"
                    ).strip()
                    warnings.append(f"git-repository-discovery-error:{candidate}:{detail}")
                    continue
                superproject_common_dirs[common_dir] = Path(
                    superproject_common.stdout.strip()
                ).expanduser().resolve()
            else:
                primary_root = common_dir.parent.resolve()
            repositories.setdefault(common_dir, primary_root)
    except OSError as exc:
        warnings.append(f"git-code-root-unreadable:{root}:{exc}")
    mutation_repositories: list[Path] = []
    for common_dir, repository in repositories.items():
        superproject_common_dir = superproject_common_dirs.get(common_dir)
        if (
            superproject_common_dir is not None
            and superproject_common_dir != common_dir
            and superproject_common_dir in repositories
        ):
            warnings.append(f"{GIT_SUBMODULE_WARNING_PREFIX}{repository}")
            continue
        mutation_repositories.append(repository)
    if not mutation_repositories and not warnings:
        warnings.append(f"git-code-root-empty:{root}")
    return sorted(mutation_repositories, key=str), sorted(set(warnings))


def run_wtree_json(script: Path, argv: list[str]) -> dict[str, Any]:
    proc = subprocess.run(
        [sys.executable, str(script), *argv],
        check=False,
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout or "wtree command failed").strip()
        raise RuntimeError(f"wtree command failed ({proc.returncode}): {detail}")
    try:
        payload = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        raise ValueError(f"wtree command returned invalid JSON: {exc}") from exc
    if not isinstance(payload, dict):
        raise ValueError("wtree command returned a non-object JSON payload")
    return payload


def scan_git_cleanup(home: Path) -> dict[str, Any]:
    code_root = (home / "Codes").expanduser()
    repositories, warnings = discover_git_repositories(code_root)
    script = resolve_wtree_script()
    results: list[dict[str, Any]] = []
    for warning in warnings:
        if not warning.startswith(GIT_SUBMODULE_WARNING_PREFIX):
            continue
        repository = warning.removeprefix(GIT_SUBMODULE_WARNING_PREFIX)
        results.append(
            {
                "repo": repository,
                "common_dir": None,
                "origin_main": None,
                "managed": [],
                "preserved": [
                    {
                        "item_type": "repository",
                        "path": repository,
                        "branch": None,
                        "head": None,
                        "ownership_source": None,
                        "state": "preserved",
                        "reason": "repository-submodule",
                        "detail": (
                            "repository is a Git submodule of another discovered superproject "
                            "and is not independently mutated"
                        ),
                        "candidate": False,
                    }
                ],
                "failures": [],
            }
        )
    if script is None:
        for repository in repositories:
            results.append(
                {
                    "repo": str(repository),
                    "common_dir": None,
                    "origin_main": None,
                    "managed": [],
                    "preserved": [
                        git_repository_failure(
                            repository,
                            "git-helper-unavailable",
                            "bundled or installed git-worktree-submodule helper is unavailable",
                        )
                    ],
                    "failures": [],
                }
            )
        if repositories:
            warnings.append("git-helper-unavailable")
        return aggregate_git_cleanup(code_root, results, warnings)

    for repository in repositories:
        try:
            result = run_wtree_json(
                script,
                [
                    "managed-status",
                    "--repo",
                    str(repository),
                    "--code-root",
                    str(code_root),
                    "--json",
                ],
            )
        except (OSError, RuntimeError, ValueError) as exc:
            result = {
                "repo": str(repository),
                "common_dir": None,
                "origin_main": None,
                "managed": [],
                "preserved": [],
                "failures": [
                    git_repository_failure(
                        repository,
                        "repo-discovery-error",
                        f"managed-status failed: {exc}",
                    )
                ],
            }
        results.append(result)
    return aggregate_git_cleanup(code_root, results, warnings)


def git_cleanup_item_identity(item: dict[str, Any]) -> tuple[Any, Any, Any]:
    return item.get("item_type"), item.get("path"), item.get("branch")


def apply_git_cleanup(home: Path, planned: dict[str, Any]) -> dict[str, Any]:
    code_root = home / "Codes"
    script = resolve_wtree_script()
    warnings = list(planned.get("warnings", []))
    results: list[dict[str, Any]] = []
    for planned_repository in planned.get("repositories", []):
        repo_value = planned_repository.get("repo")
        if not isinstance(repo_value, str):
            continue
        if any(
            item.get("item_type") == "repository"
            and item.get("reason") == "repository-submodule"
            for item in planned_repository.get("preserved", [])
            if isinstance(item, dict)
        ):
            results.append(planned_repository)
            continue
        repository = Path(repo_value)
        if script is None:
            results.append(
                {
                    "repo": repo_value,
                    "common_dir": planned_repository.get("common_dir"),
                    "origin_main": None,
                    "managed": [],
                    "preserved": [],
                    "failures": [
                        git_repository_failure(
                            repository,
                            "git-helper-unavailable",
                            "bundled or installed git-worktree-submodule helper is unavailable",
                            state="failed",
                        )
                    ],
                }
            )
            continue
        if planned_repository.get("managed") == []:
            results.append(planned_repository)
            continue
        # Pre-delete Cargo reclaim while worktree paths still exist (stable locks).
        planned_worktree_paths = [
            item.get("path")
            for item in planned_repository.get("managed", [])
            if isinstance(item, dict) and item.get("item_type") == "worktree" and item.get("path")
        ]
        cargo_reclaim_before = None
        if planned_worktree_paths:
            try:
                from cargo_boundary.gc import reclaim_before_paths_removed

                cargo_reclaim_before = reclaim_before_paths_removed(home, planned_worktree_paths)
            except (OSError, RuntimeError, ValueError, KeyError, TypeError, ImportError) as exc:
                cargo_reclaim_before = {"status": "failed", "error": str(exc)}
        try:
            common_dir = planned_repository.get("common_dir")
            managed_targets = planned_repository.get("managed")
            if not isinstance(common_dir, str) or not isinstance(managed_targets, list):
                raise ValueError("planned Git repository identity or targets are invalid")
            result = run_wtree_json(
                script,
                [
                    "cleanup-merged",
                    "--repo",
                    repo_value,
                    "--code-root",
                    str(code_root),
                    "--expected-common-dir",
                    common_dir,
                    "--expected-targets-json",
                    json.dumps(managed_targets, sort_keys=True),
                    "--json",
                ],
            )
            if cargo_reclaim_before is not None:
                result["cargo_reclaim_before"] = cargo_reclaim_before
                if cargo_reclaim_before.get("status") == "incomplete":
                    result.setdefault("failures", []).append(
                        git_repository_failure(
                            repository,
                            "cargo-reclaim-before-incomplete",
                            f"cargo reclaim before worktree removal incomplete: {cargo_reclaim_before}",
                        )
                    )
                elif cargo_reclaim_before.get("status") == "failed":
                    result.setdefault("failures", []).append(
                        git_repository_failure(
                            repository,
                            "cargo-reclaim-before-failed",
                            f"cargo reclaim before worktree removal failed: {cargo_reclaim_before.get('error')}",
                        )
                    )
        except (OSError, RuntimeError, ValueError) as exc:
            failure_result = {
                "repo": repo_value,
                "common_dir": planned_repository.get("common_dir"),
                "origin_main": None,
                "managed": [],
                "preserved": [],
                "failures": [
                    git_repository_failure(
                        repository,
                        "repo-discovery-error",
                        f"cleanup-merged failed: {exc}",
                    )
                ],
            }
            if cargo_reclaim_before is not None:
                failure_result["cargo_reclaim_before"] = cargo_reclaim_before
            results.append(failure_result)
            continue

        try:
            post_status = run_wtree_json(
                script,
                [
                    "managed-status",
                    "--repo",
                    repo_value,
                    "--code-root",
                    str(code_root),
                    "--json",
                ],
            )
        except (OSError, RuntimeError, ValueError) as exc:
            result.setdefault("failures", []).append(
                git_repository_failure(
                    repository,
                    "git-post-apply-verification-failed",
                    f"managed-status verification failed: {exc}",
                )
            )
            results.append(result)
            continue

        remaining = {
            git_cleanup_item_identity(item)
            for item in [*post_status.get("managed", []), *post_status.get("preserved", [])]
        }
        for item in result.get("cleaned", []):
            if git_cleanup_item_identity(item) in remaining:
                result.setdefault("failures", []).append(
                    {
                        **item,
                        "state": "failed",
                        "reason": "git-post-apply-verification-failed",
                        "detail": "completed item remains in managed-status after cleanup",
                    }
                )
        # Sync Cargo Bound reclaim for removed worktree paths (same apply turn).
        cleaned_paths = [
            item.get("path")
            for item in result.get("cleaned", [])
            if isinstance(item, dict) and item.get("item_type") == "worktree" and item.get("path")
        ]
        if cleaned_paths:
            try:
                from cargo_boundary.gc import reclaim_after_paths_removed

                cargo_reclaim = reclaim_after_paths_removed(home, cleaned_paths)
                result["cargo_reclaim"] = cargo_reclaim
                if cargo_reclaim.get("status") == "incomplete":
                    result.setdefault("failures", []).append(
                        git_repository_failure(
                            repository,
                            "cargo-reclaim-incomplete",
                            f"cargo reclaim after worktree removal incomplete: {cargo_reclaim}",
                        )
                    )
            except (OSError, RuntimeError, ValueError, KeyError, TypeError, ImportError) as exc:
                result["cargo_reclaim"] = {"status": "failed", "error": str(exc)}
                result.setdefault("failures", []).append(
                    git_repository_failure(
                        repository,
                        "cargo-reclaim-failed",
                        f"cargo reclaim after worktree removal failed: {exc}",
                    )
                )
        results.append(result)
    if script is None and planned.get("repositories"):
        warnings.append("git-helper-unavailable")
    return aggregate_git_cleanup(code_root, results, warnings)


def parse_iso_ms(value: Any) -> int | None:
    if not isinstance(value, str) or not value.strip():
        return None
    try:
        return int(datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp() * 1000)
    except ValueError:
        return None


def parse_timestamp_ms(value: Any) -> int | None:
    if isinstance(value, int):
        return value
    if isinstance(value, float):
        return int(value)
    return parse_iso_ms(value)


def path_size(path: Path) -> int:
    try:
        if path.is_dir():
            total = 0
            for child in path.rglob("*"):
                try:
                    if child.is_file() or child.is_symlink():
                        total += child.stat().st_size
                except OSError:
                    continue
            return total
        return path.stat().st_size
    except OSError:
        return 0


def latest_mtime(path: Path) -> float:
    try:
        latest = path.stat().st_mtime
    except OSError:
        return 0.0
    if not path.is_dir():
        return latest
    for child in path.rglob("*"):
        try:
            latest = max(latest, child.stat().st_mtime)
        except OSError:
            continue
    return latest


def read_head_tail(path: Path, head_n: int = 10, tail_n: int = 30) -> tuple[list[str], list[str]]:
    head: list[str] = []
    tail: list[str] = []
    try:
        with path.open("r", encoding="utf-8", errors="replace") as handle:
            for idx, line in enumerate(handle):
                if idx < head_n:
                    head.append(line)
                tail.append(line)
                if len(tail) > tail_n:
                    tail.pop(0)
    except OSError:
        return [], []
    return head, tail


def json_lines(lines: Iterable[str]) -> Iterable[dict[str, Any]]:
    for line in lines:
        try:
            value = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(value, dict):
            yield value


def collect_jsonl_files(root: Path) -> Iterable[Path]:
    if not root.exists():
        return []
    return root.rglob("*.jsonl")


def as_str(value: Any) -> str | None:
    return value if isinstance(value, str) and value else None


def parse_claude_session(path: Path) -> SessionItem | None:
    if path.name.startswith("agent-"):
        return None
    head, tail = read_head_tail(path)
    session_id: str | None = None
    project_dir: str | None = None
    created_at_ms: int | None = None
    last_active_at_ms: int | None = None

    for value in json_lines(head):
        session_id = session_id or as_str(value.get("sessionId"))
        project_dir = project_dir or as_str(value.get("cwd"))
        created_at_ms = created_at_ms or parse_timestamp_ms(value.get("timestamp"))

    for value in reversed(list(json_lines(tail))):
        last_active_at_ms = last_active_at_ms or parse_timestamp_ms(value.get("timestamp"))
        if last_active_at_ms is not None:
            break

    metadata_classified = session_id is not None
    session_id = session_id or path.stem
    if not session_id:
        return None

    related_paths: list[str] = []
    sidecar = path.with_suffix("")
    if sidecar.exists():
        related_paths.append(str(sidecar))

    try:
        mtime = path.stat().st_mtime
    except OSError:
        return None

    return SessionItem(
        item_type="raw-session",
        provider="claude",
        path=str(path),
        session_id=session_id,
        project_dir=project_dir,
        created_at_ms=created_at_ms,
        last_active_at_ms=last_active_at_ms,
        mtime=mtime,
        size_bytes=path_size(path) + sum(path_size(Path(p)) for p in related_paths),
        related_paths=related_paths,
        keep_reasons=[] if metadata_classified else ["metadata-unreadable"],
    )


def parse_codex_session(path: Path) -> SessionItem | None:
    head, tail = read_head_tail(path)
    session_id: str | None = None
    project_dir: str | None = None
    created_at_ms: int | None = None
    last_active_at_ms: int | None = None
    is_subagent = False

    for value in json_lines(head):
        created_at_ms = created_at_ms or parse_timestamp_ms(value.get("timestamp"))
        if value.get("type") != "session_meta":
            continue
        payload = value.get("payload")
        if not isinstance(payload, dict):
            continue
        source = payload.get("source")
        if isinstance(source, dict) and "subagent" in source:
            is_subagent = True
        session_id = session_id or as_str(payload.get("id"))
        project_dir = project_dir or as_str(payload.get("cwd"))
        created_at_ms = created_at_ms or parse_timestamp_ms(payload.get("timestamp"))

    if is_subagent:
        return None

    metadata_classified = session_id is not None
    for value in reversed(list(json_lines(tail))):
        last_active_at_ms = last_active_at_ms or parse_timestamp_ms(value.get("timestamp"))
        if last_active_at_ms is not None:
            break

    if not session_id:
        match = UUID_RE.search(path.name)
        session_id = match.group(0) if match else None
    if not session_id:
        return None

    try:
        mtime = path.stat().st_mtime
    except OSError:
        return None

    return SessionItem(
        item_type="raw-session",
        provider="codex",
        path=str(path),
        session_id=session_id,
        project_dir=project_dir,
        created_at_ms=created_at_ms,
        last_active_at_ms=last_active_at_ms,
        mtime=mtime,
        size_bytes=path_size(path),
        keep_reasons=[] if metadata_classified else ["metadata-unreadable"],
    )


def parse_pi_session_map(path: Path) -> dict[str, str]:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return {}
    if not isinstance(data, dict):
        return {}
    sessions = data.get("sessions")
    if not isinstance(sessions, dict):
        return {}
    mapping: dict[str, str] = {}
    for session_id, record in sessions.items():
        if not isinstance(session_id, str) or not isinstance(record, dict):
            continue
        session_file = record.get("sessionFile")
        if isinstance(session_file, str) and session_file:
            mapping[session_id] = session_file
    return mapping


def parse_pi_session(path: Path, mapped_ids: set[str]) -> SessionItem | None:
    head, tail = read_head_tail(path)
    session_id: str | None = None
    project_dir: str | None = None
    created_at_ms: int | None = None
    last_active_at_ms: int | None = None

    for value in json_lines(head):
        session_id = session_id or as_str(value.get("id"))
        project_dir = project_dir or as_str(value.get("cwd"))
        created_at_ms = created_at_ms or parse_timestamp_ms(value.get("createdAt") or value.get("timestamp"))

    for value in reversed(list(json_lines(tail))):
        last_active_at_ms = last_active_at_ms or parse_timestamp_ms(value.get("timestamp") or value.get("time"))
        if last_active_at_ms is not None:
            break

    if not session_id:
        match = UUID_RE.search(path.name)
        session_id = match.group(0) if match else None
    if not session_id and mapped_ids:
        for mapped_id in mapped_ids:
            if mapped_id in path.name:
                session_id = mapped_id
                break
    if not session_id:
        return None

    try:
        mtime = path.stat().st_mtime
    except OSError:
        return None

    return SessionItem(
        item_type="raw-session",
        provider="pi",
        path=str(path),
        session_id=session_id,
        project_dir=project_dir,
        created_at_ms=created_at_ms,
        last_active_at_ms=last_active_at_ms,
        mtime=mtime,
        size_bytes=path_size(path),
    )


def read_dsh_lines(path: Path) -> tuple[list[str] | None, str | None]:
    try:
        if path.name.endswith(".zstd"):
            content = subprocess.check_output(
                ["zstd", "-dc", str(path)], text=True, errors="replace", stderr=subprocess.DEVNULL
            )
            return content.splitlines(), None
        return path.read_text(encoding="utf-8", errors="replace").splitlines(), None
    except (OSError, subprocess.SubprocessError) as exc:
        return None, f"deepseek-harness-session-unreadable: {path}: {exc}"


def parse_dsh_session(path: Path) -> tuple[SessionItem | None, str | None]:
    lines, warning = read_dsh_lines(path)
    if warning:
        return None, warning
    if not lines:
        return None, f"deepseek-harness-session-empty: {path}"
    try:
        head = [json.loads(lines[0])]
    except json.JSONDecodeError as exc:
        return None, f"deepseek-harness-session-invalid-json: {path}: {exc}"
    session_id: str | None = as_str(head[0].get("id"))
    project_dir: str | None = as_str(head[0].get("cwd"))
    created_at_ms = parse_timestamp_ms(head[0].get("createdAt") or head[0].get("timestamp"))
    last_active_at_ms: int | None = None
    for raw_line in reversed(lines[1:]):
        try:
            value = json.loads(raw_line)
        except json.JSONDecodeError:
            continue
        last_active_at_ms = parse_timestamp_ms(value.get("timestamp") or value.get("time"))
        if last_active_at_ms is not None:
            break
    if not session_id:
        match = UUID_RE.search(path.parent.name) or UUID_RE.search(path.name)
        session_id = match.group(0) if match else None
    if not session_id:
        return None, f"deepseek-harness-session-id-missing: {path}"
    session_dir = path.parent
    mtime = latest_mtime(session_dir)
    return SessionItem(
        item_type="raw-session",
        provider="deepseek-harness",
        path=str(session_dir),
        session_id=session_id,
        project_dir=project_dir,
        created_at_ms=created_at_ms,
        last_active_at_ms=last_active_at_ms,
        mtime=mtime,
        size_bytes=path_size(session_dir),
    ), None


def parse_codeg_session_dir(path: Path) -> SessionItem | None:
    session_id = path.name
    mtime = latest_mtime(path)
    if not mtime:
        return None
    return SessionItem(
        item_type="raw-session",
        provider="codeg",
        path=str(path),
        session_id=session_id,
        created_at_ms=int(mtime * 1000),
        last_active_at_ms=int(mtime * 1000),
        mtime=mtime,
        size_bytes=path_size(path),
    )


def scan_pi_sessions(home: Path) -> tuple[list[SessionItem], str | None]:
    root = home / ".pi" / "agent" / "sessions"
    map_path = home / ".pi" / "pi-acp" / "session-map.json"
    mapped_sessions = parse_pi_session_map(map_path)
    mapped_ids = set(mapped_sessions)
    items: list[SessionItem] = []
    if root.exists():
        for path in root.rglob("*.jsonl"):
            parsed = parse_pi_session(path, mapped_ids)
            if parsed:
                items.append(parsed)
    return items, str(map_path) if map_path.exists() else None


def scan_dsh_sessions(home: Path) -> tuple[list[SessionItem], list[str]]:
    items: list[SessionItem] = []
    warnings: list[str] = []
    root = home / ".dsh" / "sessions"
    if not root.exists():
        return items, warnings
    for path in root.rglob("*"):
        if not path.is_file() or path.suffix not in {".jsonl", ".zstd"}:
            continue
        if path.name not in {"session.jsonl", "session.jsonl.zstd"}:
            continue
        parsed, warning = parse_dsh_session(path)
        if warning:
            warnings.append(warning)
        if parsed:
            items.append(parsed)
    return items, warnings


def parse_gemini_session(path: Path) -> tuple[SessionItem | None, str | None]:
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        return None, f"gemini-session-unreadable: {path}: {exc}"
    if not isinstance(value, dict):
        return None, f"gemini-session-invalid-json: {path}"
    session_id = as_str(value.get("sessionId"))
    if not session_id:
        return None, f"gemini-session-id-missing: {path}"
    if path.parent.name != "chats" or path.suffix != ".json" or path.stem != session_id:
        return None, f"gemini-session-path-mismatch: {path}"
    try:
        mtime = path.stat().st_mtime
    except OSError as exc:
        return None, f"gemini-session-unreadable: {path}: {exc}"
    return SessionItem(
        item_type="raw-session",
        provider="gemini",
        path=str(path),
        session_id=session_id,
        project_dir=as_str(value.get("project_root")),
        created_at_ms=parse_timestamp_ms(value.get("startTime")),
        last_active_at_ms=parse_timestamp_ms(value.get("lastUpdated")),
        mtime=mtime,
        size_bytes=path_size(path),
        source_ref=str(path),
        mutation="gemini-file",
    ), None


def scan_gemini_sessions(home: Path) -> tuple[list[SessionItem], list[str]]:
    items: list[SessionItem] = []
    warnings: list[str] = []
    root = home / ".gemini" / "tmp"
    if not root.exists():
        return items, warnings
    for path in root.rglob("session-*.json"):
        if not path.is_file():
            continue
        parsed, warning = parse_gemini_session(path)
        if warning:
            warnings.append(warning)
        if parsed:
            items.append(parsed)
    return items, warnings


def parse_grok_summary(path: Path) -> tuple[SessionItem | None, str | None]:
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        return None, f"grok-session-unreadable: {path}: {exc}"
    if not isinstance(value, dict):
        return None, f"grok-session-invalid-json: {path}"
    info = value.get("info")
    session_id = as_str(info.get("id")) if isinstance(info, dict) else None
    if not session_id:
        return None, f"grok-session-id-missing: {path}"
    if path.name != "summary.json" or path.parent.name != session_id:
        return None, f"grok-session-path-mismatch: {path}"
    return SessionItem(
        item_type="raw-session",
        provider="grokbuild",
        path=str(path.parent),
        session_id=session_id,
        project_dir=as_str(info.get("cwd")),
        created_at_ms=parse_timestamp_ms(value.get("created_at")),
        last_active_at_ms=parse_timestamp_ms(value.get("last_active_at") or value.get("updated_at")),
        mtime=latest_mtime(path.parent),
        size_bytes=path_size(path.parent),
        source_ref=str(path),
        mutation="grok-directory",
    ), None


def scan_grok_sessions(home: Path) -> tuple[list[SessionItem], list[str]]:
    items: list[SessionItem] = []
    warnings: list[str] = []
    for root in (home / ".grok" / "sessions", home / ".grok" / "archived_sessions"):
        if not root.exists():
            continue
        for path in root.rglob("summary.json"):
            if not path.is_file():
                continue
            parsed, warning = parse_grok_summary(path)
            if warning:
                warnings.append(warning)
            if parsed:
                items.append(parsed)
    return items, warnings


def parse_openclaw_session(path: Path) -> tuple[SessionItem | None, str | None]:
    if path.parent.name != "sessions" or path.suffix != ".jsonl" or not path.name.startswith("session-"):
        return None, f"openclaw-session-path-mismatch: {path}"
    head, tail = read_head_tail(path)
    if not head:
        return None, f"openclaw-session-unreadable: {path}"
    session_record: dict[str, Any] | None = None
    for value in json_lines(head):
        if value.get("type") == "session":
            session_record = value
            break
    session_id = as_str(session_record.get("id")) if session_record else None
    if not session_id:
        return None, f"openclaw-session-id-missing: {path}"
    if path.stem != session_id:
        return None, f"openclaw-session-path-mismatch: {path}"
    try:
        mtime = path.stat().st_mtime
    except OSError as exc:
        return None, f"openclaw-session-unreadable: {path}: {exc}"
    last_active_at_ms: int | None = None
    for value in reversed(list(json_lines(tail))):
        last_active_at_ms = parse_timestamp_ms(value.get("timestamp"))
        if last_active_at_ms is not None:
            break
    return SessionItem(
        item_type="raw-session",
        provider="openclaw",
        path=str(path),
        session_id=session_id,
        project_dir=as_str(session_record.get("cwd")),
        created_at_ms=parse_timestamp_ms(session_record.get("timestamp")),
        last_active_at_ms=last_active_at_ms,
        mtime=mtime,
        size_bytes=path_size(path),
        source_ref=str(path),
        mutation="openclaw-file",
    ), None


def openclaw_index_sidecar(
    path: Path,
    session_id: str,
) -> tuple[Path | None, list[str], str | None]:
    index_path = path.parent / "sessions.json"
    if not index_path.exists():
        return None, [], None
    try:
        data = json.loads(index_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        return None, [], f"openclaw-index-unreadable: {index_path}: {exc}"
    if not isinstance(data, dict):
        return None, [], f"openclaw-index-invalid-json: {index_path}"
    target = path.resolve()
    process_refs: list[str] = []
    for key, entry in data.items():
        if not isinstance(entry, dict) or entry.get("sessionId") != session_id:
            continue
        session_file = as_str(entry.get("sessionFile"))
        if not session_file:
            return None, [], f"openclaw-index-path-missing: {index_path}"
        if Path(session_file).expanduser().resolve() != target:
            return None, [], f"openclaw-index-path-mismatch: {index_path}"
        process_refs.append(key)
    return (index_path, process_refs, None) if process_refs else (None, [], None)


def scan_openclaw_sessions(home: Path) -> tuple[list[SessionItem], list[str]]:
    items: list[SessionItem] = []
    warnings: list[str] = []
    root = home / ".openclaw" / "agents"
    if not root.exists():
        return items, warnings
    for path in root.rglob("session-*.jsonl"):
        if not path.is_file():
            continue
        parsed, warning = parse_openclaw_session(path)
        if warning:
            warnings.append(warning)
            continue
        if not parsed:
            continue
        index_path, process_refs, index_warning = openclaw_index_sidecar(
            path,
            parsed.session_id,
        )
        if index_warning:
            warnings.append(index_warning)
            continue
        if index_path:
            parsed.related_paths.append(str(index_path))
            parsed.metadata["index_path"] = str(index_path)
            parsed.metadata["process_refs"] = process_refs
        items.append(parsed)
    return items, warnings


def parse_opencode_json_session(storage: Path, path: Path) -> tuple[SessionItem | None, str | None]:
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        return None, f"opencode-session-unreadable: {path}: {exc}"
    if not isinstance(value, dict):
        return None, f"opencode-session-invalid-json: {path}"
    session_id = as_str(value.get("id"))
    if not session_id:
        return None, f"opencode-session-id-missing: {path}"

    message_dir = storage / "message" / session_id
    related_paths = [str(path)]
    session_diff = storage / "session_diff" / f"{session_id}.json"
    if session_diff.exists():
        related_paths.append(str(session_diff))
    if message_dir.exists():
        for message_path in message_dir.rglob("*.json"):
            try:
                message = json.loads(message_path.read_text(encoding="utf-8"))
            except (OSError, UnicodeError, json.JSONDecodeError):
                continue
            message_id = as_str(message.get("id")) if isinstance(message, dict) else None
            part_dir = storage / "part" / message_id if message_id else None
            if part_dir and part_dir.exists():
                related_paths.append(str(part_dir))

    timestamp = value.get("time")
    timestamps = timestamp if isinstance(timestamp, dict) else {}
    primary_target = message_dir if message_dir.exists() else path
    paths = [primary_target, *(Path(raw) for raw in related_paths)]
    mtimes = [latest_mtime(candidate) for candidate in paths if candidate.exists()]
    return SessionItem(
        item_type="raw-session",
        provider="opencode",
        path=str(primary_target),
        session_id=session_id,
        source_ref=str(path),
        mutation="opencode-json",
        metadata={"session_file": str(path)},
        project_dir=as_str(value.get("directory")),
        created_at_ms=parse_timestamp_ms(timestamps.get("created")),
        last_active_at_ms=parse_timestamp_ms(timestamps.get("updated")),
        mtime=max(mtimes, default=0.0),
        size_bytes=sum(path_size(candidate) for candidate in paths),
        related_paths=related_paths,
    ), None


def scan_opencode_sessions(home: Path) -> tuple[list[SessionItem], list[str]]:
    base = home.expanduser() / ".local" / "share" / "opencode"
    db_path = base / "opencode.db"
    sqlite_items: list[SessionItem] = []
    warnings: list[str] = []
    if db_path.exists():
        required = {
            "session": {"id", "title", "directory", "time_created", "time_updated"},
            "message": {"id", "session_id"},
            "part": {"id", "message_id", "session_id"},
        }
        try:
            with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=2) as con:
                if any(not columns.issubset(sqlite_columns(con, table)) for table, columns in required.items()):
                    return [], [f"opencode-db-schema-unrecognized: {db_path}"]
                rows = con.execute(
                    "SELECT id, title, directory, time_created, time_updated "
                    "FROM session ORDER BY time_updated DESC"
                )
                for session_id, title, directory, created, updated in rows:
                    if not isinstance(session_id, str) or not session_id:
                        return [], [f"opencode-db-schema-unrecognized: {db_path}"]
                    state_fingerprint = sqlite_session_fingerprint(
                        con,
                        (
                            ("SELECT * FROM session WHERE id = ?", (session_id,)),
                            ("SELECT * FROM message WHERE session_id = ?", (session_id,)),
                            ("SELECT * FROM part WHERE session_id = ?", (session_id,)),
                        ),
                    )
                    metadata: dict[str, Any] = {}
                    if isinstance(title, str) and title:
                        metadata["title"] = title
                    sqlite_items.append(
                        SessionItem(
                            item_type="raw-session",
                            provider="opencode",
                            path=str(db_path),
                            session_id=session_id,
                            source_ref=f"sqlite:{db_path}:{session_id}",
                            mutation="opencode-sqlite",
                            metadata=metadata,
                            state_fingerprint=state_fingerprint,
                            project_dir=directory if isinstance(directory, str) and directory else None,
                            created_at_ms=parse_timestamp_ms(created),
                            last_active_at_ms=parse_timestamp_ms(updated),
                            mtime=db_path.stat().st_mtime,
                        )
                    )
        except (OSError, sqlite3.Error) as exc:
            return [], [f"opencode-db-unavailable: {db_path}: {exc}"]

    json_items: list[SessionItem] = []
    session_root = base / "storage" / "session"
    if session_root.exists():
        for path in session_root.rglob("*.json"):
            if not path.is_file():
                continue
            parsed, warning = parse_opencode_json_session(base / "storage", path)
            if warning:
                warnings.append(warning)
            if parsed:
                json_items.append(parsed)
    sqlite_ids = {item.session_id for item in sqlite_items}
    return sqlite_items + [item for item in json_items if item.session_id not in sqlite_ids], warnings


def parse_hermes_jsonl_session(path: Path) -> tuple[SessionItem | None, str | None]:
    head, tail = read_head_tail(path, head_n=30, tail_n=10)
    parsed_head = list(json_lines(head))
    if not parsed_head:
        return None, f"hermes-session-unreadable: {path}"

    session_id: str | None = None
    project_dir: str | None = None
    created_at_ms: int | None = None
    last_active_at_ms: int | None = None
    for value in parsed_head:
        timestamp = parse_hermes_timestamp_ms(value.get("timestamp") or value.get("ts"))
        created_at_ms = created_at_ms or timestamp
        last_active_at_ms = timestamp or last_active_at_ms
        if value.get("type") not in {"session", "init"}:
            continue
        session_id = session_id or as_str(value.get("id")) or as_str(value.get("sessionId"))
        project_dir = project_dir or as_str(value.get("cwd")) or as_str(value.get("directory"))
    for value in reversed(list(json_lines(tail))):
        timestamp = parse_hermes_timestamp_ms(value.get("timestamp") or value.get("ts"))
        if timestamp is not None:
            last_active_at_ms = timestamp
            break
    session_id = session_id or path.stem
    try:
        mtime = path.stat().st_mtime
    except OSError as exc:
        return None, f"hermes-session-unreadable: {path}: {exc}"
    return SessionItem(
        item_type="raw-session",
        provider="hermes",
        path=str(path),
        session_id=session_id,
        source_ref=str(path),
        mutation="hermes-jsonl",
        project_dir=project_dir,
        created_at_ms=created_at_ms,
        last_active_at_ms=last_active_at_ms,
        mtime=mtime,
        size_bytes=path_size(path),
    ), None


def parse_hermes_timestamp_ms(value: Any) -> int | None:
    if isinstance(value, (int, float)):
        numeric = int(value)
        return numeric if numeric > 1_000_000_000_000 else numeric * 1000
    return parse_iso_ms(value)


def resolve_hermes_home(home: Path) -> Path:
    selected_home = home.expanduser()
    configured = os.environ.get("HERMES_HOME", "").strip()
    hermes_home = Path(configured) if configured else selected_home / ".hermes"
    resolved_home = selected_home.resolve()
    resolved_hermes_home = hermes_home.resolve()
    if not path_is_relative_to(resolved_hermes_home, resolved_home):
        raise ValueError(f"Hermes home must stay under selected home: {resolved_hermes_home}")
    return hermes_home


def scan_hermes_sessions(home: Path) -> tuple[list[SessionItem], list[str]]:
    try:
        hermes_home = resolve_hermes_home(home)
    except ValueError as exc:
        return [], [f"hermes-home-unavailable: {exc}"]
    db_path = hermes_home / "state.db"
    sqlite_items: list[SessionItem] = []
    warnings: list[str] = []
    if db_path.exists():
        required = {"sessions": {"id"}, "messages": {"session_id"}}
        try:
            with sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=2) as con:
                if any(not columns.issubset(sqlite_columns(con, table)) for table, columns in required.items()):
                    return [], [f"hermes-db-schema-unrecognized: {db_path}"]
                con.row_factory = sqlite3.Row
                for row in con.execute("SELECT * FROM sessions ORDER BY rowid DESC"):
                    session_id = row["id"]
                    if not isinstance(session_id, str) or not session_id:
                        return [], [f"hermes-db-schema-unrecognized: {db_path}"]
                    keys = set(row.keys())
                    title = row["title"] if "title" in keys else None
                    directory_key = "cwd" if "cwd" in keys else "directory" if "directory" in keys else None
                    created_key = "started_at" if "started_at" in keys else "created_at" if "created_at" in keys else None
                    updated_key = "ended_at" if "ended_at" in keys else "updated_at" if "updated_at" in keys else None
                    created = parse_hermes_timestamp_ms(row[created_key]) if created_key else None
                    updated = parse_hermes_timestamp_ms(row[updated_key]) if updated_key else None
                    state_fingerprint = sqlite_session_fingerprint(
                        con,
                        (
                            ("SELECT * FROM sessions WHERE id = ?", (session_id,)),
                            ("SELECT * FROM messages WHERE session_id = ?", (session_id,)),
                        ),
                    )
                    metadata = {}
                    if isinstance(title, str) and title:
                        metadata["title"] = title
                    sqlite_items.append(
                        SessionItem(
                            item_type="raw-session",
                            provider="hermes",
                            path=str(db_path),
                            session_id=session_id,
                            source_ref=f"sqlite:{db_path}#{session_id}",
                            mutation="hermes-sqlite",
                            metadata=metadata,
                            state_fingerprint=state_fingerprint,
                            project_dir=row[directory_key] if directory_key and isinstance(row[directory_key], str) else None,
                            created_at_ms=created,
                            last_active_at_ms=updated or created,
                            mtime=db_path.stat().st_mtime,
                        )
                    )
        except (OSError, sqlite3.Error) as exc:
            return [], [f"hermes-db-unavailable: {db_path}: {exc}"]

    jsonl_items: list[SessionItem] = []
    sessions_dir = hermes_home / "sessions"
    if sessions_dir.exists():
        for path in sessions_dir.iterdir():
            if not path.is_file() or path.suffix not in {".jsonl", ".json"}:
                continue
            parsed, warning = parse_hermes_jsonl_session(path)
            if warning:
                warnings.append(warning)
            if parsed:
                jsonl_items.append(parsed)
    sqlite_ids = {item.session_id for item in sqlite_items}
    return sqlite_items + [item for item in jsonl_items if item.session_id not in sqlite_ids], warnings


def scan_codeg_sessions(codeg_data_dir: Path) -> list[SessionItem]:
    items: list[SessionItem] = []
    root = codeg_data_dir / "chat-sessions"
    if not root.exists():
        return items
    for date_dir in root.iterdir():
        if not date_dir.is_dir():
            continue
        for session_dir in date_dir.iterdir():
            if not session_dir.is_dir():
                continue
            parsed = parse_codeg_session_dir(session_dir)
            if parsed:
                items.append(parsed)
    return items


def scan_codeg_conversations(codeg_data_dir: Path) -> tuple[list[SessionItem], set[str], list[str]]:
    codeg_db = codeg_data_dir / "codeg.db"
    if not codeg_db.exists():
        warnings = []
        if (codeg_data_dir / "chat-sessions").exists():
            warnings.append("codeg-live-folder-state-unavailable")
        return [], set(), warnings

    required = {
        "conversation": {
            "id",
            "folder_id",
            "title",
            "agent_type",
            "status",
            "external_id",
            "parent_id",
            "updated_at",
            "deleted_at",
            "pinned_at",
        },
        "opened_tab": {"conversation_id", "is_active"},
        "folder": {"id", "path", "kind", "deleted_at"},
    }
    items: list[SessionItem] = []
    active_ids: set[str] = set()
    try:
        with sqlite3.connect(f"file:{codeg_db}?mode=ro", uri=True, timeout=2) as con:
            if any(not columns.issubset(sqlite_columns(con, table)) for table, columns in required.items()):
                warnings = ["codeg-schema-unrecognized"]
                if (codeg_data_dir / "chat-sessions").exists():
                    warnings.append("codeg-live-folder-schema-unrecognized")
                return [], set(), warnings

            conversation_rows = list(
                con.execute(
                    "SELECT id, folder_id, title, agent_type, status, external_id, parent_id, "
                    "updated_at, deleted_at, pinned_at "
                    "FROM conversation WHERE deleted_at IS NULL"
                )
            )
            opened_rows = list(
                con.execute(
                    "SELECT conversation_id, is_active FROM opened_tab "
                    "WHERE conversation_id IS NOT NULL"
                )
            )
            folder_rows = list(
                con.execute(
                    "SELECT id, path FROM folder "
                    "WHERE kind = 'chat' AND deleted_at IS NULL"
                )
            )
    except (OSError, sqlite3.Error) as exc:
        warnings = [f"codeg-db-unavailable: {exc}"]
        if (codeg_data_dir / "chat-sessions").exists():
            warnings.append("codeg-live-folder-state-unavailable")
        return [], set(), warnings

    active_conversation_ids = {
        conversation_id
        for conversation_id, is_active in opened_rows
        if isinstance(conversation_id, (int, str))
        and not isinstance(conversation_id, bool)
        and conversation_id != ""
        and is_active == 1
    }
    for _folder_id, path in folder_rows:
        add_codeg_chat_dir_ref(active_ids, path)

    for (
        conversation_id,
        folder_id,
        _title,
        agent_type,
        status,
        external_id,
        parent_id,
        updated_at,
        _deleted_at,
        pinned_at,
    ) in conversation_rows:
        normalized_conversation_id = (
            conversation_id
            if isinstance(conversation_id, (int, str))
            and not isinstance(conversation_id, bool)
            and conversation_id != ""
            else None
        )
        if normalized_conversation_id is None:
            return [], set(), [f"codeg-conversation-row-unrecognized: {codeg_db}"]
        normalized_external_id = as_str(external_id)
        normalized_agent_type = as_str(agent_type)
        normalized_status = as_str(status)
        normalized_parent_id = (
            parent_id
            if isinstance(parent_id, (int, str))
            and not isinstance(parent_id, bool)
            and parent_id != ""
            else None
        )
        updated_at_ms = parse_timestamp_ms(updated_at)
        item = SessionItem(
            item_type="codeg-conversation",
            provider="codeg",
            path=str(codeg_db),
            session_id=normalized_external_id,
            last_active_at_ms=updated_at_ms,
            source_ref=f"codeg-conversation:{normalized_conversation_id}",
            mutation="codeg-api",
            metadata={
                "conversation_id": normalized_conversation_id,
                "folder_id": folder_id,
                "agent_type": normalized_agent_type,
                "status": normalized_status,
                "pinned": pinned_at is not None,
                "parent_id": normalized_parent_id,
                "external_id": normalized_external_id,
            },
        )
        if normalized_status == "in_progress":
            item.keep_reasons.append("codeg-in-progress")
        if pinned_at is not None:
            item.keep_reasons.append("codeg-pinned")
        if normalized_conversation_id in active_conversation_ids:
            item.keep_reasons.append("codeg-active-tab")
            add_db_active_ref(active_ids, normalized_external_id)
        if (
            normalized_status is None
            or updated_at_ms is None
            or (agent_type is not None and normalized_agent_type is None)
            or (external_id is not None and normalized_external_id is None)
            or (parent_id is not None and normalized_parent_id is None)
        ):
            item.keep_reasons.append("codeg-state-uncertain")
        items.append(item)
    return items, active_ids, []


def scan_raw_sessions(home: Path, codeg_data_dir: Path) -> tuple[list[SessionItem], list[str]]:
    items: list[SessionItem] = []
    warnings: list[str] = []
    for path in collect_jsonl_files(home / ".claude" / "projects"):
        parsed = parse_claude_session(path)
        if parsed:
            items.append(parsed)
    for root in (home / ".codex" / "sessions", home / ".codex" / "archived_sessions"):
        for path in collect_jsonl_files(root):
            parsed = parse_codex_session(path)
            if parsed:
                items.append(parsed)
    pi_items, _ = scan_pi_sessions(home)
    dsh_items, dsh_warnings = scan_dsh_sessions(home)
    gemini_items, gemini_warnings = scan_gemini_sessions(home)
    grok_items, grok_warnings = scan_grok_sessions(home)
    openclaw_items, openclaw_warnings = scan_openclaw_sessions(home)
    opencode_items, opencode_warnings = scan_opencode_sessions(home)
    hermes_items, hermes_warnings = scan_hermes_sessions(home)
    items.extend(pi_items)
    items.extend(dsh_items)
    items.extend(gemini_items)
    items.extend(grok_items)
    items.extend(openclaw_items)
    items.extend(opencode_items)
    items.extend(hermes_items)
    items.extend(scan_codeg_sessions(codeg_data_dir))
    warnings.extend(dsh_warnings)
    warnings.extend(gemini_warnings)
    warnings.extend(grok_warnings)
    warnings.extend(openclaw_warnings)
    warnings.extend(opencode_warnings)
    warnings.extend(hermes_warnings)
    return items, warnings


def scan_cursor_items(home: Path, include_cache: bool, cursor_keep_days: int) -> list[SessionItem]:
    items: list[SessionItem] = []
    roots = [(home / ".cursor" / "acp-sessions", "cursor-acp-session")]
    if include_cache:
        roots.extend(
            [
                (home / "Library/Application Support/Cursor/User/workspaceStorage", "cursor-workspace-storage"),
                (home / "Library/Application Support/Cursor/logs", "cursor-log"),
                (home / "Library/Application Support/Cursor/CachedData", "cursor-cache"),
            ]
        )

    cutoff = time.time() - cursor_keep_days * 86400
    for root, item_type in roots:
        if not root.exists():
            continue
        for child in root.iterdir():
            try:
                stat = child.stat()
            except OSError:
                continue
            item = SessionItem(
                item_type=item_type,
                provider="cursor",
                path=str(child),
                mtime=stat.st_mtime,
                size_bytes=path_size(child),
                delete_reason=f"cursor item older than {cursor_keep_days}d",
            )
            if stat.st_mtime >= cutoff:
                item.keep_reasons.append(f"cursor-recent-{cursor_keep_days}d")
            if item_type == "cursor-acp-session":
                item.keep_reasons.append("cursor-active-state-uncertain")
            items.append(item)
    return items


def session_refs(value: str) -> set[str]:
    refs: set[str] = set()
    for ref in SESSION_REF_RE.findall(value):
        refs.add(ref)
        if ref.startswith("session-"):
            refs.add(ref.removeprefix("session-"))
        else:
            refs.add(f"session-{ref}")
    return refs


def add_db_active_ref(ids: set[str], value: Any) -> None:
    if not isinstance(value, str) or not value.strip():
        return
    stripped = value.strip()
    ids.add(stripped)
    ids.update(session_refs(stripped))


def add_codeg_chat_dir_ref(ids: set[str], value: Any) -> None:
    if not isinstance(value, str) or not value.strip():
        return
    path = Path(value.strip())
    if path.name:
        ids.add(path.name)


def process_session_ids(process_listing: str) -> dict[str, set[str]]:
    ids_by_provider: dict[str, set[str]] = {}
    value_options = {"--resume", "--session-id", "--session", "--resume-session", "-s"}
    positional_resume_providers = {"codex"}

    for line in process_listing.splitlines():
        try:
            tokens = shlex.split(line)
        except ValueError:
            continue
        provider: str | None = None
        command_index = -1
        for index, token in enumerate(tokens):
            command = Path(token).name.lower()
            if command in PROCESS_COMMAND_PROVIDERS:
                provider = PROCESS_COMMAND_PROVIDERS[command]
                command_index = index
                break
        if provider is None:
            continue

        command_tokens = tokens[command_index + 1 :]
        matches: list[str] = []
        for index, token in enumerate(command_tokens):
            if token in value_options and index + 1 < len(command_tokens):
                matches.append(command_tokens[index + 1])
                continue
            option, separator, value = token.partition("=")
            if separator and option in value_options:
                matches.append(value)
                continue
            if (
                provider in positional_resume_providers
                and token == "resume"
                and index + 1 < len(command_tokens)
            ):
                matches.append(command_tokens[index + 1])

        for match in matches:
            if not PROCESS_SESSION_ID_RE.fullmatch(match) or match.lower() == "latest":
                continue
            provider_ids = ids_by_provider.setdefault(provider, set())
            provider_ids.add(match)
            provider_ids.update(session_refs(match))
    return ids_by_provider


def sqlite_columns(con: sqlite3.Connection, table: str) -> set[str]:
    return {row[1] for row in con.execute(f"PRAGMA table_info({table})")}


def active_session_state(home: Path, codeg_data_dir: Path) -> ActiveState:
    uncertain_reasons: list[str] = []
    try:
        ps = subprocess.check_output(["ps", "-axo", "pid=,command="], text=True, errors="replace")
    except (OSError, subprocess.SubprocessError) as exc:
        ps = ""
        uncertain_reasons.append(f"process-list-unavailable: {exc}")
    ids_by_provider = process_session_ids(ps)

    return ActiveState(ids_by_provider=ids_by_provider, uncertain_reasons=uncertain_reasons)


def uncertainty_provider(reason: str) -> str | None:
    prefixes = (
        ("deepseek-harness-", "deepseek-harness"),
        ("gemini-", "gemini"),
        ("grok-", "grokbuild"),
        ("openclaw-", "openclaw"),
        ("opencode-", "opencode"),
        ("hermes-", "hermes"),
        ("codeg-", "codeg"),
        ("cursor-", "cursor"),
        ("claude-", "claude"),
        ("codex-", "codex"),
        ("pi-", "pi"),
    )
    return next((provider for prefix, provider in prefixes if reason.startswith(prefix)), None)


def build_provider_status(
    active_state: ActiveState,
    scan_warnings: Iterable[str],
) -> dict[str, ProviderStatus]:
    statuses = {provider: ProviderStatus() for provider in SUPPORTED_PROVIDERS}
    for reason in active_state.uncertain_reasons:
        for provider in PROCESS_PROTECTED_PROVIDERS:
            status = statuses[provider]
            status.active_detection_complete = False
            status.uncertainty_reasons.append(reason)
    for reason in scan_warnings:
        provider = uncertainty_provider(reason)
        if provider is None:
            continue
        status = statuses[provider]
        status.scan_complete = False
        status.uncertainty_reasons.append(reason)
    return statuses


def codeg_reference_uncertainty_reasons(warnings: Iterable[str]) -> list[str]:
    return [
        reason
        for reason in warnings
        if any(reason.startswith(prefix) for prefix in CODEG_REFERENCE_UNCERTAINTY_PREFIXES)
    ]


def effective_ts(item: SessionItem) -> float:
    ms = item.last_active_at_ms or item.created_at_ms
    if ms is not None:
        return ms / 1000
    return item.mtime


def preserve_codeg_parents(
    keep: list[SessionItem], delete: list[SessionItem]
) -> tuple[list[SessionItem], list[SessionItem]]:
    while True:
        candidate_ids = {
            item.metadata.get("conversation_id")
            for item in delete
            if item.item_type == "codeg-conversation"
        }
        parents_to_keep = {
            item.metadata.get("parent_id")
            for item in keep
            if item.item_type == "codeg-conversation"
            and item.metadata.get("parent_id") in candidate_ids
        }
        if not parents_to_keep:
            return keep, delete
        next_delete: list[SessionItem] = []
        for item in delete:
            if (
                item.item_type == "codeg-conversation"
                and item.metadata.get("conversation_id") in parents_to_keep
            ):
                item.delete_reason = None
                item.keep_reasons.append("codeg-live-child")
                keep.append(item)
            else:
                next_delete.append(item)
        delete = next_delete


def order_codeg_candidates(delete: list[SessionItem]) -> list[SessionItem]:
    codeg_items = [item for item in delete if item.item_type == "codeg-conversation"]
    other_items = [item for item in delete if item.item_type != "codeg-conversation"]
    by_id = {item.metadata.get("conversation_id"): item for item in codeg_items}

    def depth(item: SessionItem) -> int:
        current = item.metadata.get("parent_id")
        seen: set[Any] = set()
        result = 0
        while current in by_id and current not in seen:
            seen.add(current)
            result += 1
            current = by_id[current].metadata.get("parent_id")
        return result

    codeg_items.sort(
        key=lambda item: (
            -depth(item),
            (
                0,
                item.metadata["conversation_id"],
            )
            if isinstance(item.metadata.get("conversation_id"), int)
            else (1, str(item.metadata.get("conversation_id") or "")),
        )
    )
    return other_items + codeg_items


def build_plan(
    args: argparse.Namespace,
    *,
    git_snapshot: dict[str, Any] | None = None,
) -> Plan:
    home = Path(args.home).expanduser().resolve()
    codeg_data_dir = resolve_codeg_data_dir(home, getattr(args, "codeg_data_dir", None))
    now = time.time()
    active_state = active_session_state(home, codeg_data_dir)
    codeg_conversations, codeg_active_ids, codeg_warnings = scan_codeg_conversations(codeg_data_dir)
    codeg_protected_ids = set(codeg_active_ids)
    active_ids = active_state.ids | codeg_protected_ids
    scanned, scan_warnings = scan_raw_sessions(home, codeg_data_dir)
    scanned.extend(codeg_conversations)
    uncertainty_reasons = [*active_state.uncertain_reasons, *scan_warnings, *codeg_warnings]
    provider_status = build_provider_status(active_state, [*scan_warnings, *codeg_warnings])
    codeg_reference_uncertainty = codeg_reference_uncertainty_reasons(codeg_warnings)
    if codeg_reference_uncertainty:
        for provider in CODEG_REFERENCE_PROVIDERS:
            status = provider_status[provider]
            status.active_detection_complete = False
            status.uncertainty_reasons.extend(codeg_reference_uncertainty)
    codeg_state_uncertain = any(reason.startswith("codeg-live-folder-") for reason in uncertainty_reasons)
    scanned.extend(
        scan_cursor_items(home, include_cache=True, cursor_keep_days=args.cursor_keep_days)
    )

    keep_recent_cutoff = now - args.keep_recent_hours * 3600
    codex_cutoff = now - args.codex_keep_days * 86400

    codeg_conversations = [
        item for item in scanned if item.item_type == "codeg-conversation"
    ]
    other_items = [item for item in scanned if item.item_type != "codeg-conversation"]
    codeg_keep: list[SessionItem] = []
    codeg_delete: list[SessionItem] = []
    for item in codeg_conversations:
        agent_provider = CODEG_AGENT_PROVIDER_ALIASES.get(
            str(item.metadata.get("agent_type") or "").lower(),
            str(item.metadata.get("agent_type") or "").lower(),
        )
        process_ids = active_state.ids_by_provider.get(agent_provider, set())
        if item.session_id and (item.session_id in process_ids or item.session_id in codeg_active_ids):
            item.keep_reasons.append("active-or-open")
        if active_state.uncertain_reasons:
            item.keep_reasons.append("active-state-uncertain")
        if codeg_state_uncertain:
            item.keep_reasons.append("codeg-live-folder-state-uncertain")
        if effective_ts(item) >= keep_recent_cutoff:
            item.keep_reasons.append(f"recent-{args.keep_recent_hours}h")
        item.metadata["age_seconds"] = (
            max(0, int(now - effective_ts(item)))
            if item.last_active_at_ms is not None or item.created_at_ms is not None
            else None
        )

        if item.keep_reasons:
            codeg_keep.append(item)
        else:
            if not item.delete_reason:
                item.delete_reason = "inactive historical session"
            codeg_delete.append(item)

    codeg_keep, codeg_delete = preserve_codeg_parents(codeg_keep, codeg_delete)
    for item in codeg_keep:
        add_db_active_ref(codeg_protected_ids, item.metadata.get("external_id"))
        add_db_active_ref(active_ids, item.metadata.get("external_id"))

    keep = list(codeg_keep)
    delete: list[SessionItem] = []
    for item in other_items:
        process_ids = active_state.ids_by_provider.get(item.provider, set())
        process_refs = {
            ref
            for ref in [item.session_id, *item.metadata.get("process_refs", [])]
            if isinstance(ref, str) and ref
        }
        if process_refs & process_ids or (
            item.session_id and item.session_id in codeg_protected_ids
        ):
            item.keep_reasons.append("active-or-open")
        if item.provider in PROCESS_PROTECTED_PROVIDERS and active_state.uncertain_reasons:
            item.keep_reasons.append("active-state-uncertain")
        if item.provider in CODEG_REFERENCE_PROVIDERS and codeg_reference_uncertainty:
            item.keep_reasons.append("codeg-reference-state-uncertain")
        if item.provider == "codeg" and codeg_state_uncertain:
            item.keep_reasons.append("codeg-live-folder-state-uncertain")
        if effective_ts(item) >= keep_recent_cutoff:
            item.keep_reasons.append(f"recent-{args.keep_recent_hours}h")
        if item.provider == "codex" and item.mtime >= codex_cutoff:
            item.keep_reasons.append(f"codex-recent-{args.codex_keep_days}d")

        if item.keep_reasons:
            keep.append(item)
        else:
            if not item.delete_reason:
                item.delete_reason = "inactive historical session"
            delete.append(item)

    delete.extend(codeg_delete)
    delete = order_codeg_candidates(delete)
    attach_apply_fingerprints(delete)
    git_cleanup = scan_git_cleanup(home) if git_snapshot is None else git_snapshot
    try:
        from cargo_boundary.gc import build_session_gc_plan

        cargo_gc = build_session_gc_plan(home).payload()
        cargo_gc["apply_available"] = bool(
            [a for a in cargo_gc.get("actions", []) if a.get("action") != "preserve"]
        )
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, ImportError):
        cargo_gc = {
            "plan_kind": "cargo-gc",
            "plan_id": None,
            "actions": [],
            "bytes_estimate": 0,
            "apply_available": False,
            "status": "unavailable",
        }

    policy = {
        "keep_recent_hours": args.keep_recent_hours,
        "codex_keep_days": args.codex_keep_days,
        "cursor_keep_days": args.cursor_keep_days,
        "codeg_data_dir": str(codeg_data_dir),
        "default_scope": "all-supported-providers",
        "cursor_included": True,
        "cursor_cache_included": True,
        "git_code_root": str(home / "Codes"),
        "does_not_touch_sqlite": ["cc-switch.db", "codeg.db"],
    }
    return Plan(
        created_at=datetime.now(timezone.utc).isoformat(),
        home=str(home),
        policy=policy,
        active_ids=sorted(active_ids),
        uncertainty_reasons=uncertainty_reasons,
        scanned=scanned,
        keep=keep,
        delete=delete,
        provider_status=provider_status,
        git_cleanup=git_cleanup,
        cargo_gc=cargo_gc,
    )


def summarize(items: list[SessionItem]) -> dict[str, Any]:
    by_provider: dict[str, int] = {}
    by_type: dict[str, int] = {}
    size = 0
    reasons: dict[str, int] = {}
    for item in items:
        by_provider[item.provider] = by_provider.get(item.provider, 0) + 1
        by_type[item.item_type] = by_type.get(item.item_type, 0) + 1
        size += item.size_bytes
        for reason in item.keep_reasons:
            reasons[reason] = reasons.get(reason, 0) + 1
    result: dict[str, Any] = {
        "count": len(items),
        "size_bytes": size,
        "by_provider": dict(sorted(by_provider.items())),
        "by_type": dict(sorted(by_type.items())),
    }
    if reasons:
        result["keep_reasons"] = dict(sorted(reasons.items()))
    return result


def plan_to_json(plan: Plan, include_items: bool) -> dict[str, Any]:
    payload: dict[str, Any] = {
        "created_at": plan.created_at,
        "home": plan.home,
        "policy": plan.policy,
        "active_ids": plan.active_ids,
        "uncertainty_reasons": plan.uncertainty_reasons,
        "provider_status": {
            provider: asdict(status)
            for provider, status in sorted(plan.provider_status.items())
        },
        "scanned": summarize(plan.scanned),
        "keep": summarize(plan.keep),
        "delete": summarize(plan.delete),
        "git_cleanup": plan.git_cleanup,
        "cargo_gc": plan.cargo_gc,
    }
    if include_items:
        payload["items"] = {
            "keep": [asdict(item) for item in plan.keep],
            "delete": [asdict(item) for item in plan.delete],
        }
    return payload


def path_is_relative_to(path: Path, root: Path) -> bool:
    try:
        path.relative_to(root)
        return True
    except ValueError:
        return False


def provider_file_roots(home: Path, provider: str) -> list[Path]:
    return {
        "gemini": [home / ".gemini/tmp"],
        "grokbuild": [home / ".grok/sessions", home / ".grok/archived_sessions"],
        "openclaw": [home / ".openclaw/agents"],
        "opencode": [home / ".local/share/opencode/storage"],
        "hermes": [resolve_hermes_home(home) / "sessions"],
    }[provider]


def resolve_file_provider_target(item: SessionItem, home: Path) -> Path:
    expected_mutations = {
        "gemini": "gemini-file",
        "grokbuild": "grok-directory",
        "openclaw": "openclaw-file",
        "opencode": "opencode-json",
        "hermes": "hermes-jsonl",
    }
    if item.provider not in expected_mutations:
        raise ValueError(f"unsupported file provider: {item.provider}")
    if item.mutation != expected_mutations[item.provider]:
        raise ValueError(f"unexpected mutation for {item.provider}: {item.mutation}")

    raw_target = Path(item.path).expanduser()
    if not raw_target.is_absolute() or raw_target.is_symlink():
        raise ValueError(f"file provider target must be an absolute non-symlink path: {item.path}")
    resolved_home = home.expanduser().resolve()
    target = raw_target.resolve()
    roots = [root.resolve() for root in provider_file_roots(resolved_home, item.provider)]
    if not path_is_relative_to(target, resolved_home) or not any(
        path_is_relative_to(target, root) for root in roots
    ):
        raise ValueError(f"file provider target escapes approved roots: {target}")

    if item.provider == "gemini":
        if not target.is_file() or target.suffix != ".json" or target.stem != item.session_id:
            raise ValueError(f"gemini target does not match session: {target}")
    elif item.provider == "grokbuild":
        if not target.is_dir() or target.name != item.session_id:
            raise ValueError(f"grok target does not match session: {target}")
    elif item.provider == "openclaw":
        if (
            not target.is_file()
            or target.parent.name != "sessions"
            or target.suffix != ".jsonl"
            or target.stem != item.session_id
        ):
            raise ValueError(f"openclaw target does not match session: {target}")
    elif item.provider == "opencode":
        storage = (resolved_home / ".local/share/opencode/storage").resolve()
        session_file = Path(item.metadata.get("session_file", "")).expanduser()
        resolved_session_file = session_file.resolve()
        message_target = (storage / "message" / (item.session_id or "")).resolve()
        expected_target = message_target if message_target.exists() else resolved_session_file
        if (
            not item.session_id
            or target != expected_target
            or not session_file.is_absolute()
            or not resolved_session_file.is_file()
            or resolved_session_file != Path(item.source_ref or "").expanduser().resolve()
            or session_file.parent.parent.name != "session"
            or session_file.suffix != ".json"
            or session_file.stem != item.session_id
            or not path_is_relative_to(resolved_session_file, storage)
        ):
            raise ValueError(f"opencode target does not match session: {target}")
    elif item.provider == "hermes":
        if (
            not target.is_file()
            or target.parent.name != "sessions"
            or target.suffix not in {".json", ".jsonl"}
            or target.stem != item.session_id
            or Path(item.source_ref or "").expanduser().resolve() != target
        ):
            raise ValueError(f"hermes target does not match session: {target}")
    return target


def write_private_json_atomically(path: Path, payload: dict[str, Any]) -> None:
    fd, temporary = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=path.parent)
    temporary_path = Path(temporary)
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, ensure_ascii=False, indent=2)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary_path, path)
        path.chmod(0o600)
        directory_fd = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(directory_fd)
        finally:
            os.close(directory_fd)
    except OSError:
        try:
            temporary_path.unlink(missing_ok=True)
        except OSError:
            pass
        raise


def delete_openclaw_session(item: SessionItem, home: Path) -> list[str]:
    process_refs = item.metadata.get("process_refs")
    if not isinstance(process_refs, list) or not process_refs or any(
        not isinstance(ref, str) or not ref.strip() for ref in process_refs
    ):
        raise ValueError("openclaw deletion requires indexed session keys")
    environment = os.environ.copy()
    environment["HOME"] = str(home)
    environment["OPENCLAW_STATE_DIR"] = str(home / ".openclaw")
    for variable in ("OPENCLAW_CONFIG_PATH", "OPENCLAW_CONFIG_DIR", "OPENCLAW_HOME"):
        environment.pop(variable, None)
    if not item.session_id:
        raise ValueError("openclaw deletion requires a session ID")
    for process_ref in process_refs:
        parameters = json.dumps(
            {
                "key": process_ref,
                "expectedSessionId": item.session_id,
                "deleteTranscript": True,
            },
            separators=(",", ":"),
        )
        try:
            completed = subprocess.run(
                [
                    "openclaw",
                    "gateway",
                    "call",
                    "sessions.delete",
                    "--params",
                    parameters,
                    "--json",
                ],
                env=environment,
                text=True,
                capture_output=True,
                timeout=30,
                check=False,
            )
        except FileNotFoundError as exc:
            raise ValueError("openclaw CLI is unavailable") from exc
        except subprocess.TimeoutExpired as exc:
            raise ValueError("openclaw session deletion timed out") from exc
        if completed.returncode != 0:
            detail = (completed.stderr or completed.stdout).strip()
            raise ValueError(f"openclaw session deletion failed: {detail or completed.returncode}")
        try:
            response = json.loads(completed.stdout)
        except (TypeError, json.JSONDecodeError) as exc:
            raise ValueError("openclaw session deletion returned invalid JSON") from exc
        if (
            not isinstance(response, dict)
            or response.get("deleted") is not True
            or response.get("key", process_ref) != process_ref
        ):
            raise ValueError(f"openclaw session deletion was not confirmed: {process_ref}")
    return []


def prepare_file_provider_deletion(
    item: SessionItem,
    home: Path,
) -> PreparedPlainPathDeletion:
    resolve_file_provider_target(item, home)
    resolved_home = home.expanduser().resolve()
    mutation_paths = [item.path] if item.provider == "openclaw" else [*item.related_paths, item.path]
    return prepare_plain_path_deletion(
        item,
        resolved_home,
        approved_roots=provider_file_roots(resolved_home, item.provider),
        raw_paths=mutation_paths,
        expected_mutation=item.mutation,
        error_label="file provider",
    )


def delete_file_provider_item(
    item: SessionItem,
    home: Path,
    prepared: PreparedPlainPathDeletion | None = None,
) -> list[str]:
    owns_prepared = prepared is None
    prepared = prepared or prepare_file_provider_deletion(item, home)
    try:
        return prepared.delete()
    finally:
        if owns_prepared:
            prepared.close()


def sqlite_backup(source: Path, destination: Path) -> None:
    previous_umask = os.umask(0o077)
    try:
        with sqlite3.connect(f"file:{source}?mode=ro", uri=True, timeout=2) as src:
            with sqlite3.connect(destination) as dst:
                src.backup(dst)
    finally:
        os.umask(previous_umask)
    destination.chmod(0o600)


def resolve_sqlite_provider_target(item: SessionItem, home: Path) -> Path:
    expected_mutations = {
        "opencode": "opencode-sqlite",
        "hermes": "hermes-sqlite",
    }
    if item.provider not in expected_mutations:
        raise ValueError(f"unsupported SQLite provider: {item.provider}")
    if item.mutation != expected_mutations[item.provider]:
        raise ValueError(f"unexpected mutation for {item.provider}: {item.mutation}")
    if not item.session_id or not item.source_ref:
        raise ValueError(f"SQLite item is missing session identity: {item.provider}")

    raw_target = Path(item.path).expanduser()
    if not raw_target.is_absolute() or raw_target.is_symlink():
        raise ValueError(f"SQLite provider target must be an absolute non-symlink path: {item.path}")
    target = raw_target.resolve()
    resolved_home = home.expanduser().resolve()
    expected = {
        "opencode": resolved_home / ".local" / "share" / "opencode" / "opencode.db",
        "hermes": resolve_hermes_home(resolved_home) / "state.db",
    }[item.provider].resolve()
    if target != expected or not path_is_relative_to(target, resolved_home):
        provider_name = "OpenCode" if item.provider == "opencode" else "Hermes"
        raise ValueError(f"SQLite path does not match expected {provider_name} database: {target}")
    if not target.is_file():
        raise ValueError(f"SQLite provider database not found: {target}")

    if item.provider == "opencode":
        prefix = "sqlite:"
        rest = item.source_ref.removeprefix(prefix) if item.source_ref.startswith(prefix) else ""
        separator = rest.rfind(":")
    else:
        prefix = "sqlite:"
        rest = item.source_ref.removeprefix(prefix) if item.source_ref.startswith(prefix) else ""
        separator = rest.rfind("#")
    if separator <= 0:
        raise ValueError(f"invalid SQLite source reference: {item.source_ref}")
    source_path = Path(rest[:separator]).expanduser()
    source_session_id = rest[separator + 1 :]
    if not source_path.is_absolute() or source_path.resolve() != target:
        raise ValueError(f"SQLite source path does not match target database: {item.source_ref}")
    if source_session_id != item.session_id:
        raise ValueError(
            f"{item.provider} SQLite session ID mismatch: expected {item.session_id}, found {source_session_id}"
        )
    return target


def delete_sqlite_provider_item(item: SessionItem, home: Path) -> bool:
    target = resolve_sqlite_provider_target(item, home)
    session_id = item.session_id or ""
    con = sqlite3.connect(target, timeout=2)
    try:
        with con:
            if item.provider == "opencode":
                con.execute("DELETE FROM part WHERE session_id = ?", (session_id,))
                con.execute("DELETE FROM message WHERE session_id = ?", (session_id,))
                deleted = con.execute("DELETE FROM session WHERE id = ?", (session_id,)).rowcount
            else:
                con.execute("DELETE FROM messages WHERE session_id = ?", (session_id,))
                deleted = con.execute("DELETE FROM sessions WHERE id = ?", (session_id,)).rowcount
    finally:
        con.close()
    return deleted > 0


def read_codeg_web_credentials(codeg_db: Path) -> tuple[int, str]:
    environment_port = os.environ.get("CODEG_PORT", "").strip()
    environment_token = os.environ.get("CODEG_TOKEN", "").strip()
    metadata: dict[str, Any] = {}
    if not environment_port or not environment_token:
        try:
            with sqlite3.connect(f"file:{codeg_db}?mode=ro", uri=True, timeout=2) as con:
                rows = con.execute(
                    "SELECT key, value "
                    "FROM app_metadata "
                    "WHERE deleted_at IS NULL "
                    "AND key IN ('web_service_token', 'web_service_port')"
                ).fetchall()
        except (OSError, sqlite3.Error) as exc:
            raise ValueError("CodeG web credentials are unavailable") from exc
        metadata = {key: value for key, value in rows}

    raw_port = environment_port or metadata.get("web_service_port", 3080)
    try:
        port = int(raw_port)
    except (TypeError, ValueError) as exc:
        raise ValueError("invalid CodeG web service port") from exc
    if not 1 <= port <= 65535:
        raise ValueError("invalid CodeG web service port")

    raw_token = environment_token or metadata.get("web_service_token")
    token = raw_token.strip() if isinstance(raw_token, str) else ""
    if not token:
        raise ValueError("CodeG web service token is missing")
    return port, token


def delete_codeg_conversation(
    base_url: str,
    token: str,
    conversation_id: int,
    timeout: float = 3.0,
) -> None:
    class RejectRedirects(urllib.request.HTTPRedirectHandler):
        def redirect_request(
            self,
            req: urllib.request.Request,
            fp: Any,
            code: int,
            msg: str,
            headers: Any,
            newurl: str,
        ) -> None:
            return None

    request = urllib.request.Request(
        f"{base_url.rstrip('/')}/api/delete_conversation",
        data=json.dumps(
            {"conversationId": conversation_id},
            ensure_ascii=False,
            separators=(",", ":"),
        ).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json",
        },
        method="POST",
    )
    try:
        opener = urllib.request.build_opener(RejectRedirects())
        with opener.open(request, timeout=timeout):
            return
    except urllib.error.HTTPError as exc:
        status = exc.code
        exc.close()
        raise RuntimeError(f"CodeG delete request failed: HTTP {status}") from None
    except (TimeoutError, urllib.error.URLError) as exc:
        if isinstance(exc, TimeoutError) or isinstance(getattr(exc, "reason", None), TimeoutError):
            raise RuntimeError("CodeG delete request timed out") from None
        raise RuntimeError("CodeG delete request failed") from None


def probe_codeg_auth(
    base_url: str,
    token: str,
    timeout: float = 3.0,
) -> None:
    class RejectRedirects(urllib.request.HTTPRedirectHandler):
        def redirect_request(
            self,
            req: urllib.request.Request,
            fp: Any,
            code: int,
            msg: str,
            headers: Any,
            newurl: str,
        ) -> None:
            return None

    request = urllib.request.Request(
        f"{base_url.rstrip('/')}/api/health",
        data=b"{}",
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json",
        },
        method="POST",
    )
    try:
        opener = urllib.request.build_opener(RejectRedirects())
        with opener.open(request, timeout=timeout):
            return
    except urllib.error.HTTPError as exc:
        status = exc.code
        exc.close()
        raise RuntimeError(f"CodeG authentication probe failed: HTTP {status}") from None
    except (TimeoutError, urllib.error.URLError) as exc:
        if isinstance(exc, TimeoutError) or isinstance(getattr(exc, "reason", None), TimeoutError):
            raise RuntimeError("CodeG authentication probe timed out") from None
        raise RuntimeError("CodeG authentication probe failed") from None


def resolve_codeg_provider_target(item: SessionItem, home: Path, codeg_data_dir: Path) -> Path:
    raw_target = Path(item.path).expanduser()
    expected = (codeg_data_dir.expanduser().resolve() / "codeg.db").resolve()
    resolved_home = home.expanduser().resolve()
    if (
        item.provider != "codeg"
        or item.mutation != "codeg-api"
        or not raw_target.is_absolute()
        or raw_target.is_symlink()
        or raw_target.resolve() != expected
        or not path_is_relative_to(expected, resolved_home)
        or not expected.is_file()
    ):
        raise ValueError("CodeG API target does not match the configured database")
    return expected


def plain_path_roots(
    home: Path,
    codeg_data_dir: Path,
    provider: str,
    item_type: str,
) -> list[Path]:
    roots = {
        ("claude", "raw-session"): [home / ".claude/projects"],
        ("codex", "raw-session"): [
            home / ".codex/sessions",
            home / ".codex/archived_sessions",
        ],
        ("pi", "raw-session"): [home / ".pi/agent/sessions"],
        ("deepseek-harness", "raw-session"): [home / ".dsh/sessions"],
        ("codeg", "raw-session"): [codeg_data_dir / "chat-sessions"],
        ("cursor", "cursor-workspace-storage"): [
            home / "Library/Application Support/Cursor/User/workspaceStorage"
        ],
        ("cursor", "cursor-log"): [home / "Library/Application Support/Cursor/logs"],
        ("cursor", "cursor-cache"): [
            home / "Library/Application Support/Cursor/CachedData"
        ],
    }.get((provider, item_type))
    if roots is None:
        raise ValueError(f"plain path mutation is not allowed for {provider}:{item_type}")
    return [root.resolve() for root in roots]


def file_identity(info: os.stat_result) -> tuple[int, int, int]:
    return (info.st_dev, info.st_ino, stat.S_IFMT(info.st_mode))


def file_snapshot(info: os.stat_result) -> tuple[int, int, int, int, int, int]:
    return (
        info.st_dev,
        info.st_ino,
        info.st_mode,
        info.st_size,
        info.st_mtime_ns,
        info.st_ctime_ns,
    )


def require_descriptor_relative_deletion_support() -> None:
    required_dir_fd = {os.open, os.stat, os.unlink, os.rmdir}
    if (
        os.name != "posix"
        or not hasattr(os, "O_DIRECTORY")
        or not hasattr(os, "O_NOFOLLOW")
        or not required_dir_fd.issubset(os.supports_dir_fd)
        or os.stat not in os.supports_follow_symlinks
        or os.scandir not in os.supports_fd
    ):
        raise ValueError("descriptor-relative deletion is unavailable on this platform")


@dataclass(frozen=True)
class PlainPathEntrySnapshot:
    name: str
    snapshot: tuple[int, int, int, int, int, int]
    children: tuple[PlainPathEntrySnapshot, ...] = ()


@dataclass
class BoundPlainPathEntry:
    expected: PlainPathEntrySnapshot
    directory_fd: int | None = None
    children: tuple[BoundPlainPathEntry, ...] = ()


@dataclass
class PreparedPlainPathTarget:
    requested_path: Path
    raw_path: Path
    resolved_path: Path
    directory_chain: list[tuple[int, str, int, tuple[int, int, int]]]
    parent_fd: int
    name: str
    expected_entry: PlainPathEntrySnapshot | None

    def revalidate(self) -> None:
        for parent_fd, name, directory_fd, expected_identity in self.directory_chain:
            try:
                current = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
                opened = os.fstat(directory_fd)
            except OSError as exc:
                raise ValueError(
                    f"plain path component changed before deletion: {self.raw_path}: {exc}"
                ) from exc
            if (
                file_identity(current) != expected_identity
                or file_identity(opened) != expected_identity
                or not stat.S_ISDIR(current.st_mode)
            ):
                raise ValueError(f"plain path component changed before deletion: {self.raw_path}")

        try:
            current = os.stat(self.name, dir_fd=self.parent_fd, follow_symlinks=False)
        except FileNotFoundError:
            if self.expected_entry is None:
                return
            raise ValueError(f"plain path target changed before deletion: {self.raw_path}") from None
        except OSError as exc:
            raise ValueError(
                f"plain path target changed before deletion: {self.raw_path}: {exc}"
            ) from exc
        if self.expected_entry is None or file_snapshot(current) != self.expected_entry.snapshot:
            raise ValueError(f"plain path target changed before deletion: {self.raw_path}")


class PreparedPlainPathDeletion:
    def __init__(self, targets: list[PreparedPlainPathTarget], file_descriptors: list[int]):
        self.targets = targets
        self.file_descriptors = file_descriptors

    def close(self) -> None:
        while self.file_descriptors:
            os.close(self.file_descriptors.pop())

    def delete(self, before_delete: Callable[[], None] | None = None) -> list[str]:
        for target in self.targets:
            target.revalidate()

        present_targets = [target for target in self.targets if target.expected_entry is not None]
        mutation_targets = [
            target
            for target in present_targets
            if not any(
                other is not target
                and other.expected_entry is not None
                and stat.S_ISDIR(other.expected_entry.snapshot[2])
                and target.resolved_path != other.resolved_path
                and path_is_relative_to(target.resolved_path, other.resolved_path)
                for other in present_targets
            )
        ]
        bound_descriptors: list[int] = []
        try:
            bound_targets = [
                (
                    target,
                    bind_plain_entry(
                        target.parent_fd,
                        target.expected_entry,
                        bound_descriptors,
                    ),
                )
                for target in mutation_targets
                if target.expected_entry is not None
            ]
            for target, bound in bound_targets:
                revalidate_bound_plain_entry(target.parent_fd, bound)
            if before_delete is not None:
                before_delete()
            for target, bound in bound_targets:
                delete_plain_entry(target.parent_fd, bound)
        finally:
            while bound_descriptors:
                os.close(bound_descriptors.pop())
        return [str(target.resolved_path) for target in present_targets]


def open_directory_component(
    parent_fd: int,
    name: str,
) -> tuple[int, tuple[int, int, int]]:
    directory_fd: int | None = None
    try:
        before = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
        if not stat.S_ISDIR(before.st_mode):
            raise ValueError(f"plain path component is not a directory: {name}")
        directory_fd = os.open(
            name,
            os.O_RDONLY
            | os.O_DIRECTORY
            | os.O_NOFOLLOW
            | getattr(os, "O_CLOEXEC", 0),
            dir_fd=parent_fd,
        )
        opened = os.fstat(directory_fd)
    except OSError as exc:
        if directory_fd is not None:
            os.close(directory_fd)
        raise ValueError(f"plain path component is unavailable or unsafe: {name}: {exc}") from exc
    expected_identity = file_identity(before)
    if file_identity(opened) != expected_identity:
        os.close(directory_fd)
        raise ValueError(f"plain path component changed while opening: {name}")
    return directory_fd, expected_identity


def scan_directory_names(directory_fd: int) -> tuple[str, ...]:
    try:
        with os.scandir(directory_fd) as entries:
            return tuple(sorted(entry.name for entry in entries))
    except OSError as exc:
        raise ValueError(f"plain path directory changed during enumeration: {exc}") from exc


def snapshot_plain_entry(
    parent_fd: int,
    name: str,
    expected_snapshot: tuple[int, int, int, int, int, int] | None = None,
) -> PlainPathEntrySnapshot:
    try:
        current = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
    except OSError as exc:
        raise ValueError(f"plain path object changed during preparation: {name}: {exc}") from exc
    current_snapshot = file_snapshot(current)
    if expected_snapshot is not None and current_snapshot != expected_snapshot:
        raise ValueError(f"plain path object changed during preparation: {name}")
    if stat.S_ISREG(current.st_mode):
        return PlainPathEntrySnapshot(name=name, snapshot=current_snapshot)
    if not stat.S_ISDIR(current.st_mode):
        raise ValueError(f"plain path object has an unsupported type: {name}")

    directory_fd: int | None = None
    try:
        directory_fd = os.open(
            name,
            os.O_RDONLY
            | os.O_DIRECTORY
            | os.O_NOFOLLOW
            | getattr(os, "O_CLOEXEC", 0),
            dir_fd=parent_fd,
        )
        opened = os.fstat(directory_fd)
        if file_snapshot(opened) != current_snapshot:
            raise ValueError(f"plain path directory changed while preparing: {name}")
        child_names = scan_directory_names(directory_fd)
        children: list[PlainPathEntrySnapshot] = []
        for child_name in child_names:
            try:
                child_info = os.stat(
                    child_name,
                    dir_fd=directory_fd,
                    follow_symlinks=False,
                )
            except OSError as exc:
                raise ValueError(
                    f"plain path child changed during preparation: {child_name}: {exc}"
                ) from exc
            children.append(
                snapshot_plain_entry(
                    directory_fd,
                    child_name,
                    file_snapshot(child_info),
                )
            )
        try:
            current_entry = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
            opened_after = os.fstat(directory_fd)
        except OSError as exc:
            raise ValueError(
                f"plain path directory changed during preparation: {name}: {exc}"
            ) from exc
        if (
            scan_directory_names(directory_fd) != child_names
            or file_snapshot(current_entry) != current_snapshot
            or file_snapshot(opened_after) != current_snapshot
        ):
            raise ValueError(f"plain path directory changed during preparation: {name}")
        return PlainPathEntrySnapshot(
            name=name,
            snapshot=current_snapshot,
            children=tuple(children),
        )
    except OSError as exc:
        raise ValueError(f"plain path directory changed during preparation: {name}: {exc}") from exc
    finally:
        if directory_fd is not None:
            os.close(directory_fd)


def prepare_plain_path_deletion(
    item: SessionItem,
    home: Path,
    codeg_data_dir: Path | None = None,
    *,
    approved_roots: list[Path] | None = None,
    raw_paths: list[str] | None = None,
    expected_mutation: str = "path",
    error_label: str = "plain path",
) -> PreparedPlainPathDeletion:
    require_descriptor_relative_deletion_support()
    resolved_home = home.expanduser().resolve()
    resolved_codeg_data_dir = (
        codeg_data_dir.expanduser().resolve()
        if codeg_data_dir is not None
        else (resolved_home / "Library/Application Support/codeg").resolve()
    )
    if item.mutation != expected_mutation:
        raise ValueError(f"unexpected {error_label} mutation: {item.mutation}")
    if approved_roots is not None:
        lexical_roots = [root.expanduser().absolute() for root in approved_roots]
        roots = [root.resolve() for root in lexical_roots]
        if any(lexical != resolved for lexical, resolved in zip(lexical_roots, roots)):
            raise ValueError(f"{error_label} approved roots are unsafe")
    else:
        roots = plain_path_roots(
            resolved_home,
            resolved_codeg_data_dir,
            item.provider,
            item.item_type,
        )
    if any(not path_is_relative_to(root, resolved_home) for root in roots):
        raise ValueError(f"{error_label} approved roots must stay under selected home")

    target_specs: list[tuple[Path, Path, Path]] = []
    seen: set[str] = set()
    for raw_path in raw_paths if raw_paths is not None else [*item.related_paths, item.path]:
        candidate_path = Path(raw_path).expanduser()
        if not candidate_path.is_absolute() or candidate_path.is_symlink():
            raise ValueError(f"{error_label} target must be an absolute non-symlink path: {raw_path}")
        if ".." in candidate_path.parts:
            raise ValueError(f"{error_label} target contains unsafe traversal: {raw_path}")
        candidate = candidate_path.resolve()
        approved_root = next(
            (
                root
                for root in roots
                if candidate != root and path_is_relative_to(candidate, root)
            ),
            None,
        )
        if approved_root is None:
            raise ValueError(f"{error_label} target escapes approved roots: {candidate}")
        key = str(candidate)
        if key not in seen:
            target_specs.append((candidate_path.absolute(), candidate, candidate))
            seen.add(key)

    targets: list[PreparedPlainPathTarget] = []
    file_descriptors: list[int] = []
    try:
        for requested_path, raw_path, resolved_path in target_specs:
            root_fd = os.open(
                "/",
                os.O_RDONLY
                | os.O_DIRECTORY
                | os.O_NOFOLLOW
                | getattr(os, "O_CLOEXEC", 0),
            )
            file_descriptors.append(root_fd)
            parent_fd = root_fd
            directory_chain: list[tuple[int, str, int, tuple[int, int, int]]] = []
            for component in raw_path.parts[1:-1]:
                directory_fd, expected_identity = open_directory_component(parent_fd, component)
                file_descriptors.append(directory_fd)
                directory_chain.append(
                    (parent_fd, component, directory_fd, expected_identity)
                )
                parent_fd = directory_fd
            try:
                target_info = os.stat(
                    raw_path.name,
                    dir_fd=parent_fd,
                    follow_symlinks=False,
                )
            except FileNotFoundError:
                expected_entry = None
            except OSError as exc:
                raise ValueError(f"plain path target is unavailable: {raw_path}: {exc}") from exc
            else:
                if not (stat.S_ISREG(target_info.st_mode) or stat.S_ISDIR(target_info.st_mode)):
                    raise ValueError(f"plain path target has an unsupported type: {raw_path}")
                expected_entry = snapshot_plain_entry(
                    parent_fd,
                    raw_path.name,
                    file_snapshot(target_info),
                )
            targets.append(
                PreparedPlainPathTarget(
                    requested_path=requested_path,
                    raw_path=raw_path,
                    resolved_path=resolved_path,
                    directory_chain=directory_chain,
                    parent_fd=parent_fd,
                    name=raw_path.name,
                    expected_entry=expected_entry,
                )
            )
    except Exception:
        while file_descriptors:
            os.close(file_descriptors.pop())
        raise
    return PreparedPlainPathDeletion(targets, file_descriptors)


def bind_plain_entry(
    parent_fd: int,
    expected: PlainPathEntrySnapshot,
    bound_descriptors: list[int],
) -> BoundPlainPathEntry:
    try:
        current = os.stat(expected.name, dir_fd=parent_fd, follow_symlinks=False)
    except OSError as exc:
        raise ValueError(
            f"plain path object changed before deletion: {expected.name}: {exc}"
        ) from exc
    if file_snapshot(current) != expected.snapshot:
        raise ValueError(f"plain path object changed before deletion: {expected.name}")
    if stat.S_ISREG(current.st_mode):
        if expected.children:
            raise ValueError(f"plain path file snapshot is invalid: {expected.name}")
        return BoundPlainPathEntry(expected=expected)
    if not stat.S_ISDIR(current.st_mode):
        raise ValueError(f"plain path object has an unsupported type: {expected.name}")

    try:
        directory_fd = os.open(
            expected.name,
            os.O_RDONLY
            | os.O_DIRECTORY
            | os.O_NOFOLLOW
            | getattr(os, "O_CLOEXEC", 0),
            dir_fd=parent_fd,
        )
        bound_descriptors.append(directory_fd)
        opened = os.fstat(directory_fd)
    except OSError as exc:
        raise ValueError(
            f"plain path directory changed before deletion: {expected.name}: {exc}"
        ) from exc
    if file_snapshot(opened) != expected.snapshot:
        raise ValueError(f"plain path directory changed while opening: {expected.name}")
    expected_names = tuple(child.name for child in expected.children)
    if scan_directory_names(directory_fd) != expected_names:
        raise ValueError(f"plain path directory changed during enumeration: {expected.name}")
    children = tuple(
        bind_plain_entry(directory_fd, child, bound_descriptors)
        for child in expected.children
    )
    try:
        current_entry = os.stat(
            expected.name,
            dir_fd=parent_fd,
            follow_symlinks=False,
        )
        opened_after = os.fstat(directory_fd)
    except OSError as exc:
        raise ValueError(
            f"plain path directory changed during enumeration: {expected.name}: {exc}"
        ) from exc
    if (
        scan_directory_names(directory_fd) != expected_names
        or file_snapshot(current_entry) != expected.snapshot
        or file_snapshot(opened_after) != expected.snapshot
    ):
        raise ValueError(f"plain path directory changed during enumeration: {expected.name}")
    return BoundPlainPathEntry(
        expected=expected,
        directory_fd=directory_fd,
        children=children,
    )


def revalidate_bound_plain_entry(
    parent_fd: int,
    bound: BoundPlainPathEntry,
) -> None:
    expected = bound.expected
    try:
        current = os.stat(expected.name, dir_fd=parent_fd, follow_symlinks=False)
    except OSError as exc:
        raise ValueError(
            f"plain path object changed before deletion: {expected.name}: {exc}"
        ) from exc
    if file_snapshot(current) != expected.snapshot:
        raise ValueError(f"plain path object changed before deletion: {expected.name}")
    if stat.S_ISREG(current.st_mode):
        if bound.directory_fd is not None or bound.children:
            raise ValueError(f"plain path file binding is invalid: {expected.name}")
        return
    if not stat.S_ISDIR(current.st_mode) or bound.directory_fd is None:
        raise ValueError(f"plain path object changed before deletion: {expected.name}")
    try:
        opened = os.fstat(bound.directory_fd)
    except OSError as exc:
        raise ValueError(
            f"plain path directory changed before deletion: {expected.name}: {exc}"
        ) from exc
    expected_names = tuple(child.expected.name for child in bound.children)
    if (
        file_snapshot(opened) != expected.snapshot
        or scan_directory_names(bound.directory_fd) != expected_names
    ):
        raise ValueError(f"plain path directory changed before deletion: {expected.name}")
    for child in bound.children:
        revalidate_bound_plain_entry(bound.directory_fd, child)
    try:
        current_entry = os.stat(
            expected.name,
            dir_fd=parent_fd,
            follow_symlinks=False,
        )
        opened_after = os.fstat(bound.directory_fd)
    except OSError as exc:
        raise ValueError(
            f"plain path directory changed before deletion: {expected.name}: {exc}"
        ) from exc
    if (
        scan_directory_names(bound.directory_fd) != expected_names
        or file_snapshot(current_entry) != expected.snapshot
        or file_snapshot(opened_after) != expected.snapshot
    ):
        raise ValueError(f"plain path directory changed before deletion: {expected.name}")


def delete_plain_entry(
    parent_fd: int,
    bound: BoundPlainPathEntry,
) -> None:
    expected = bound.expected
    try:
        current = os.stat(expected.name, dir_fd=parent_fd, follow_symlinks=False)
    except OSError as exc:
        raise ValueError(
            f"plain path object changed before deletion: {expected.name}: {exc}"
        ) from exc
    if file_snapshot(current) != expected.snapshot:
        raise ValueError(f"plain path object changed before deletion: {expected.name}")
    if stat.S_ISREG(current.st_mode):
        try:
            os.unlink(expected.name, dir_fd=parent_fd)
        except OSError as exc:
            raise ValueError(
                f"plain path file deletion failed: {expected.name}: {exc}"
            ) from exc
        return
    if not stat.S_ISDIR(current.st_mode) or bound.directory_fd is None:
        raise ValueError(f"plain path object has an unsupported type: {expected.name}")

    try:
        opened = os.fstat(bound.directory_fd)
    except OSError as exc:
        raise ValueError(
            f"plain path directory changed before deletion: {expected.name}: {exc}"
        ) from exc
    if file_snapshot(opened) != expected.snapshot:
        raise ValueError(f"plain path directory changed before deletion: {expected.name}")
    for index, child in enumerate(bound.children):
        remaining_names = tuple(
            remaining.expected.name for remaining in bound.children[index:]
        )
        if scan_directory_names(bound.directory_fd) != remaining_names:
            raise ValueError(
                f"plain path directory changed during deletion: {expected.name}"
            )
        delete_plain_entry(bound.directory_fd, child)
    if scan_directory_names(bound.directory_fd):
        raise ValueError(f"plain path directory changed during deletion: {expected.name}")
    try:
        current_entry = os.stat(
            expected.name,
            dir_fd=parent_fd,
            follow_symlinks=False,
        )
        opened_after = os.fstat(bound.directory_fd)
    except OSError as exc:
        raise ValueError(
            f"plain path directory changed before removal: {expected.name}: {exc}"
        ) from exc
    expected_identity = (
        expected.snapshot[0],
        expected.snapshot[1],
        stat.S_IFMT(expected.snapshot[2]),
    )
    if (
        file_identity(current_entry) != file_identity(opened_after)
        or file_identity(opened_after) != expected_identity
    ):
        raise ValueError(f"plain path directory changed before removal: {expected.name}")
    try:
        os.rmdir(expected.name, dir_fd=parent_fd)
    except OSError as exc:
        raise ValueError(
            f"plain path directory deletion failed: {expected.name}: {exc}"
        ) from exc


def delete_plain_path_item(
    item: SessionItem,
    home: Path,
    codeg_data_dir: Path | None = None,
) -> list[str]:
    prepared = prepare_plain_path_deletion(item, home, codeg_data_dir)
    try:
        return prepared.delete()
    finally:
        prepared.close()


def apply_item(
    item: SessionItem,
    context: ApplyContext,
    prepared_path_deletion: PreparedPlainPathDeletion | None = None,
) -> list[str]:
    if item.mutation == "path":
        if prepared_path_deletion is not None:
            return prepared_path_deletion.delete()
        return delete_plain_path_item(item, context.home, context.codeg_data_dir)
    if item.mutation in {
        "gemini-file",
        "grok-directory",
        "opencode-json",
        "hermes-jsonl",
    }:
        return delete_file_provider_item(item, context.home, prepared_path_deletion)
    if item.mutation == "openclaw-file":
        return delete_openclaw_session(item, context.home)
    if item.mutation in {"opencode-sqlite", "hermes-sqlite"}:
        delete_sqlite_provider_item(item, context.home)
        return []
    if item.mutation == "codeg-api":
        delete_codeg_conversation(
            context.codeg_base_url,
            context.codeg_token,
            int(item.metadata["conversation_id"]),
        )
        return []
    raise ValueError(f"unsupported mutation: {item.mutation}")


def verify_deleted_identities(
    before: Iterable[SessionItem],
    after: Plan,
) -> list[dict[str, str]]:
    remaining = {item_identity(item) for item in after.scanned}
    failures: list[dict[str, str]] = []
    for item in before:
        identity = item_identity(item)
        status = after.provider_status.get(item.provider)
        if status is None or not status.authoritative:
            reasons = status.uncertainty_reasons if status is not None else []
            detail = "; ".join(reasons) if reasons else "provider status unavailable"
            failures.append(
                {
                    "provider": item.provider,
                    "identity": identity,
                    "stage": "post-apply-verification",
                    "error": f"provider scan uncertain or unavailable: {detail}",
                }
            )
        elif identity in remaining:
            failures.append(
                {
                    "provider": item.provider,
                    "identity": identity,
                    "stage": "post-apply-verification",
                    "error": "completed identity remains after cleanup",
                }
            )
    return failures


def validate_planned_item_against_plan(
    item: SessionItem,
    current_plan: Plan,
    ignored_paths: Iterable[str] = (),
) -> None:
    planned = item.apply_fingerprint
    if not isinstance(planned, dict):
        return

    identity = item_identity(item)
    current_by_identity = {
        item_identity(candidate): candidate for candidate in current_plan.scanned
    }
    current = current_by_identity.get(identity)
    deletable = {item_identity(candidate) for candidate in current_plan.delete}
    if current is None or identity not in deletable:
        raise ValueError("skipped: modified after plan")

    current_fingerprint = current.apply_fingerprint
    if not isinstance(current_fingerprint, dict):
        raise ValueError("skipped: modified after plan")
    if planned.get("state") != current_fingerprint.get("state"):
        raise ValueError("skipped: modified after plan")

    ignored = set(ignored_paths)
    planned_paths = {
        path: value
        for path, value in planned.get("paths", {}).items()
        if path not in ignored
    }
    current_paths = {
        path: value
        for path, value in current_fingerprint.get("paths", {}).items()
        if path not in ignored
    }
    if planned_paths != current_paths:
        raise ValueError("skipped: modified after plan")


def failure_record(item: SessionItem, stage: str, error: str) -> dict[str, str]:
    return {
        "provider": item.provider,
        "identity": item_identity(item),
        "stage": stage,
        "error": error,
    }


def global_failure_record(
    provider: str,
    identity: str,
    stage: str,
    error: str,
) -> dict[str, str]:
    return {
        "provider": provider,
        "identity": identity,
        "stage": stage,
        "error": error,
    }


def sanitize_error(error: BaseException, secrets: Iterable[str] = ()) -> str:
    message = str(error)
    for secret in secrets:
        if secret:
            message = message.replace(secret, "[redacted]")
    return message


def resolve_codeg_data_dir(home: Path, codeg_data_dir_arg: str | None) -> Path:
    codeg_data_dir = (
        Path(codeg_data_dir_arg).expanduser()
        if codeg_data_dir_arg
        else home / "Library/Application Support/codeg"
    )
    resolved = codeg_data_dir.resolve()
    if not path_is_relative_to(resolved, home):
        raise ValueError(f"CodeG data directory must stay under home: {resolved}")
    return resolved


def resolve_backup_root(home: Path, backup_root_arg: str | None) -> Path:
    backup_root = (
        Path(backup_root_arg).expanduser()
        if backup_root_arg
        else home / ".local/state/agent-session-cleanup/backups"
    )
    resolved = backup_root.resolve()
    if not path_is_relative_to(resolved, home):
        raise ValueError(f"backup root must stay under home: {resolved}")
    return resolved


def allocate_backup_dir(backup_root: Path, stamp: str) -> Path:
    backup_root.mkdir(mode=0o700, parents=True, exist_ok=True)
    backup_root.chmod(0o700)
    for suffix in range(1000):
        name = stamp if suffix == 0 else f"{stamp}-{suffix:03d}"
        candidate = backup_root / name
        try:
            candidate.mkdir(mode=0o700)
        except FileExistsError:
            continue
        return candidate
    raise FileExistsError(f"could not allocate unique backup directory under {backup_root}")


def is_owned_backup_valid(
    path: Path,
    resolved_root: Path,
    require_completion: bool = True,
) -> bool:
    if path.is_symlink() or not path.is_dir() or not BACKUP_DIR_RE.fullmatch(path.name):
        return False
    try:
        resolved_path = path.resolve()
        if not path_is_relative_to(resolved_path, resolved_root):
            return False
        if stat.S_IMODE(path.stat().st_mode) != 0o700:
            return False
        manifest_path = path / "manifest.json"
        archive_path = path / "deleted-sessions.tar.gz"
        if any(candidate.is_symlink() for candidate in (manifest_path, archive_path)):
            return False
        if not manifest_path.is_file() or not archive_path.is_file():
            return False
        if any(
            stat.S_IMODE(candidate.stat().st_mode) != 0o600
            for candidate in (manifest_path, archive_path)
        ):
            return False
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        if not isinstance(manifest, dict):
            return False
        if not isinstance(manifest.get("home"), str):
            return False
        if not isinstance(manifest.get("policy"), dict) or not isinstance(manifest.get("items"), dict):
            return False
        declared_archive = manifest.get("backup_archive")
        if not isinstance(declared_archive, str) or Path(declared_archive).expanduser().resolve() != archive_path.resolve():
            return False
        database_backups = manifest.get("database_backups", [])
        if not isinstance(database_backups, list):
            return False
        databases_dir = path / "databases"
        resolved_databases_dir = databases_dir.resolve()
        if database_backups and (databases_dir.is_symlink() or not databases_dir.is_dir()):
            return False
        if database_backups and stat.S_IMODE(databases_dir.stat().st_mode) != 0o700:
            return False
        for database_backup in database_backups:
            if not isinstance(database_backup, dict):
                return False
            declared_database_backup = database_backup.get("backup")
            if not isinstance(declared_database_backup, str):
                return False
            database_backup_path = Path(declared_database_backup).expanduser()
            if database_backup_path.is_symlink() or not database_backup_path.is_file():
                return False
            resolved_database_backup = database_backup_path.resolve()
            if not path_is_relative_to(resolved_database_backup, resolved_databases_dir):
                return False
            if stat.S_IMODE(database_backup_path.stat().st_mode) != 0o600:
                return False
            with sqlite3.connect(f"file:{resolved_database_backup}?mode=ro", uri=True, timeout=2) as con:
                if con.execute("PRAGMA quick_check").fetchall() != [("ok",)]:
                    return False
        if not require_completion:
            return True
        completion_path = path / "archive-complete.json"
        if completion_path.is_symlink() or not completion_path.is_file():
            return False
        if stat.S_IMODE(completion_path.stat().st_mode) != 0o600:
            return False
        completion = json.loads(completion_path.read_text(encoding="utf-8"))
        declared_complete_archive = completion.get("backup_archive") if isinstance(completion, dict) else None
        if isinstance(declared_complete_archive, str) and Path(declared_complete_archive).expanduser().resolve() == archive_path.resolve():
            return True
    except (OSError, ValueError, json.JSONDecodeError, sqlite3.Error):
        return False
    return False


def is_complete_owned_git_cleanup_artifact(path: Path, resolved_root: Path) -> bool:
    if path.is_symlink() or not path.is_dir() or not BACKUP_DIR_RE.fullmatch(path.name):
        return False
    try:
        resolved_path = path.resolve()
        if not path_is_relative_to(resolved_path, resolved_root):
            return False
        if stat.S_IMODE(path.stat().st_mode) != 0o700:
            return False
        result_path = path / "result.json"
        if result_path.is_symlink() or not result_path.is_file():
            return False
        if stat.S_IMODE(result_path.stat().st_mode) != 0o600:
            return False
        result = json.loads(result_path.read_text(encoding="utf-8"))
        if not isinstance(result, dict):
            return False
        declared_backup_dir = result.get("backup_dir")
        return (
            result.get("artifact_type") == GIT_CLEANUP_ARTIFACT_TYPE
            and type(result.get("artifact_version")) is int
            and result["artifact_version"] == GIT_CLEANUP_ARTIFACT_VERSION
            and result.get("status") == "complete"
            and isinstance(result.get("home"), str)
            and isinstance(declared_backup_dir, str)
            and Path(declared_backup_dir).expanduser().resolve() == resolved_path
            and isinstance(result.get("git_cleanup"), dict)
        )
    except (OSError, ValueError, json.JSONDecodeError):
        return False


def is_complete_owned_backup(path: Path, resolved_root: Path) -> bool:
    return is_owned_backup_valid(path, resolved_root, require_completion=True) or is_complete_owned_git_cleanup_artifact(
        path,
        resolved_root,
    )


def expected_selected_archive_members(plan: Plan) -> dict[str, tuple[str, int | None]]:
    expected: dict[str, tuple[str, int | None]] = {"manifest.json": ("file", None)}
    database_mutations = {"opencode-sqlite", "hermes-sqlite", "codeg-api"}
    seen_sources: set[str] = set()

    def add_source(path: Path) -> None:
        try:
            info = path.lstat()
        except OSError as exc:
            raise ValueError(f"selected file backup target is unavailable: {path}: {exc}") from exc
        if stat.S_ISLNK(info.st_mode):
            raise ValueError(f"selected file backup target is a symlink: {path}")
        member_name = str(path).lstrip("/").rstrip("/")
        member_path = PurePosixPath(member_name)
        if not member_name or member_path.is_absolute() or ".." in member_path.parts:
            raise ValueError(f"selected file backup target has an unsafe archive path: {path}")
        if stat.S_ISREG(info.st_mode):
            shape = ("file", info.st_size)
        elif stat.S_ISDIR(info.st_mode):
            shape = ("directory", None)
        else:
            raise ValueError(f"selected file backup target has an unsupported type: {path}")
        previous = expected.get(member_name)
        if previous is not None and previous != shape:
            raise ValueError(f"selected file backup target has conflicting archive shapes: {path}")
        expected[member_name] = shape

    for item in plan.delete:
        if item.mutation in database_mutations:
            continue
        for raw_path in [item.path, *item.related_paths]:
            path = Path(raw_path).expanduser()
            source_key = str(path)
            if source_key in seen_sources:
                continue
            seen_sources.add(source_key)
            add_source(path)
            if not path.is_dir():
                continue
            for root, directories, files in os.walk(path, followlinks=False):
                directories.sort()
                files.sort()
                root_path = Path(root)
                for name in [*directories, *files]:
                    add_source(root_path / name)
    return expected


def validate_pending_backup(
    backup_dir: Path,
    plan: Plan,
    database_targets: dict[tuple[str, str], Path],
    database_backups: list[dict[str, str]],
) -> None:
    manifest_path = backup_dir / "manifest.json"
    archive_path = backup_dir / "deleted-sessions.tar.gz"
    if backup_dir.is_symlink() or not backup_dir.is_dir():
        raise ValueError("backup directory is unavailable or is a symlink")
    if stat.S_IMODE(backup_dir.stat().st_mode) != 0o700:
        raise ValueError("backup directory mode must be 0700")
    for private_path in (manifest_path, archive_path):
        if private_path.is_symlink() or not private_path.is_file():
            raise ValueError(f"backup artifact is missing or is a symlink: {private_path.name}")
        if stat.S_IMODE(private_path.stat().st_mode) != 0o600:
            raise ValueError(f"backup artifact mode must be 0600: {private_path.name}")

    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if not isinstance(manifest, dict):
        raise ValueError("backup manifest must be an object")
    expected_manifest = plan_to_json(plan, include_items=True)
    for key, expected in expected_manifest.items():
        if manifest.get(key) != expected:
            raise ValueError(f"backup manifest is incomplete or stale: {key}")
    declared_archive = manifest.get("backup_archive")
    if (
        not isinstance(declared_archive, str)
        or Path(declared_archive).expanduser().resolve() != archive_path.resolve()
    ):
        raise ValueError("backup manifest archive location is invalid")
    if manifest.get("database_backups") != database_backups:
        raise ValueError("backup manifest database declarations are incomplete or stale")

    expected_database_keys = set(database_targets)
    declared_database_keys: set[tuple[str, str]] = set()
    databases_dir = backup_dir / "databases"
    if database_backups:
        if databases_dir.is_symlink() or not databases_dir.is_dir():
            raise ValueError("database backup directory is unavailable or is a symlink")
        if stat.S_IMODE(databases_dir.stat().st_mode) != 0o700:
            raise ValueError("database backup directory mode must be 0700")
    resolved_databases_dir = databases_dir.resolve()
    for entry in database_backups:
        if not isinstance(entry, dict):
            raise ValueError("database backup declaration must be an object")
        provider = entry.get("provider")
        source_value = entry.get("source")
        backup_value = entry.get("backup")
        if not all(isinstance(value, str) and value for value in (provider, source_value, backup_value)):
            raise ValueError("database backup declaration is incomplete")
        source = Path(source_value).expanduser().resolve()
        expected_source = database_targets.get((provider, str(source)))
        if expected_source is None or expected_source.resolve() != source:
            raise ValueError("database backup source is not a selected target")
        declared_database_keys.add((provider, str(source)))
        backup_path = Path(backup_value).expanduser()
        if backup_path.is_symlink() or not backup_path.is_file():
            raise ValueError("declared database backup is missing or is a symlink")
        resolved_backup = backup_path.resolve()
        if not path_is_relative_to(resolved_backup, resolved_databases_dir):
            raise ValueError("declared database backup escapes the database backup directory")
        if stat.S_IMODE(backup_path.stat().st_mode) != 0o600:
            raise ValueError("declared database backup mode must be 0600")
        with sqlite3.connect(f"file:{resolved_backup}?mode=ro", uri=True, timeout=2) as con:
            if con.execute("PRAGMA quick_check").fetchall() != [("ok",)]:
                raise ValueError("declared database backup failed SQLite quick_check")
    if declared_database_keys != expected_database_keys:
        raise ValueError("database backup declarations do not cover every selected database")

    expected_archive_members = expected_selected_archive_members(plan)

    with tarfile.open(archive_path, "r:gz") as archive:
        members = archive.getmembers()
        member_shapes: dict[str, tuple[str, int | None]] = {}
        for member in members:
            member_path = PurePosixPath(member.name)
            if member_path.is_absolute() or ".." in member_path.parts:
                raise ValueError(f"backup archive contains an unsafe member: {member.name}")
            if member.issym() or member.islnk():
                raise ValueError(f"backup archive contains a link member: {member.name}")
            member_name = member.name.rstrip("/")
            if member_name in member_shapes:
                raise ValueError(f"backup archive contains a duplicate member: {member.name}")
            if member.isfile():
                shape = ("file", member.size)
            elif member.isdir():
                shape = ("directory", None)
            else:
                raise ValueError(f"backup archive contains an unsupported member: {member.name}")
            member_shapes[member_name] = shape
        missing_members = expected_archive_members.keys() - member_shapes.keys()
        if missing_members:
            raise ValueError(
                "backup archive is missing selected members: "
                + ", ".join(sorted(missing_members))
            )
        unexpected_members = member_shapes.keys() - expected_archive_members.keys()
        if unexpected_members:
            raise ValueError(
                "backup archive contains unselected members: "
                + ", ".join(sorted(unexpected_members))
            )
        wrong_shapes = {
            name
            for name, expected_shape in expected_archive_members.items()
            if member_shapes[name] != expected_shape
            and not (name == "manifest.json" and member_shapes[name][0] == "file")
        }
        if wrong_shapes:
            raise ValueError(
                "backup archive contains non-restorable selected members: "
                + ", ".join(sorted(wrong_shapes))
            )
        embedded_manifest_file = archive.extractfile("manifest.json")
        if embedded_manifest_file is None:
            raise ValueError("backup archive manifest is unreadable")
        with embedded_manifest_file:
            embedded_manifest = json.load(embedded_manifest_file)
        if embedded_manifest != manifest:
            raise ValueError("backup archive manifest does not match the declared manifest")


def preview_backup_retention(
    backup_root: Path,
    pending_backup: Path,
    keep: int = 1,
) -> tuple[dict[str, Any], list[Path]]:
    if keep < 1:
        raise ValueError("backup retention must keep at least one backup")
    resolved_root = backup_root.resolve()
    if not is_owned_backup_valid(pending_backup, resolved_root, require_completion=False):
        raise ValueError("pending backup is not restorable")
    owned_backups = sorted(
        {
            child.resolve()
            for child in backup_root.iterdir()
            if is_complete_owned_backup(child, resolved_root)
        }
        | {pending_backup.resolve()},
        key=lambda path: path.name,
    )
    to_delete = owned_backups[:-keep]
    kept = owned_backups[-keep:]
    return (
        {
            "kept": [str(path) for path in kept],
            "deleted": len(to_delete),
            "deleted_paths": [str(path) for path in to_delete],
            "failures": [],
        },
        to_delete,
    )


def execute_backup_retention(
    backup_root: Path,
    to_delete: Iterable[Path],
    kept: Iterable[str],
) -> dict[str, Any]:
    resolved_root = backup_root.resolve()
    failures: list[dict[str, str]] = []
    deleted_paths: list[str] = []
    for path in to_delete:
        if not is_complete_owned_backup(path, resolved_root):
            failures.append({"path": str(path), "error": "backup changed before retention"})
            continue
        try:
            shutil.rmtree(path)
            deleted_paths.append(str(path))
        except OSError as exc:
            failures.append({"path": str(path), "error": str(exc)})
    return {
        "kept": [path for path in kept if Path(path).exists()],
        "deleted": len(deleted_paths),
        "deleted_paths": deleted_paths,
        "failures": failures,
    }


def prune_backup_history(backup_root: Path, keep: int = 1) -> dict[str, Any]:
    if keep < 1:
        raise ValueError("backup retention must keep at least one backup")
    if not backup_root.exists():
        return {"kept": [], "deleted": 0, "deleted_paths": [], "failures": []}
    resolved_root = backup_root.resolve()
    owned_backups = sorted(
        (
            child
            for child in backup_root.iterdir()
            if is_complete_owned_backup(child, resolved_root)
        ),
        key=lambda path: path.name,
    )
    to_delete = owned_backups[:-keep]
    failures: list[dict[str, str]] = []
    deleted_paths: list[str] = []
    for path in to_delete:
        try:
            shutil.rmtree(path)
            deleted_paths.append(str(path))
        except OSError as exc:
            failures.append({"path": str(path), "error": str(exc)})
    kept = [str(path) for path in owned_backups if path.exists()]
    return {
        "kept": kept,
        "deleted": len(deleted_paths),
        "deleted_paths": deleted_paths,
        "failures": failures,
    }


def write_private_json(path: Path, payload: dict[str, Any]) -> None:
    previous_umask = os.umask(0o077)
    try:
        path.write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")
    finally:
        os.umask(previous_umask)
    path.chmod(0o600)


def prune_pi_session_map(home: Path, deleted_items: list[SessionItem], backup_dir: Path) -> dict[str, Any]:
    deleted_pi_ids = {item.session_id for item in deleted_items if item.provider == "pi" and item.session_id}
    if not deleted_pi_ids:
        return {"removed": 0}
    map_path = home / ".pi" / "pi-acp" / "session-map.json"
    if not map_path.exists():
        return {"removed": 0}
    try:
        original_text = map_path.read_text(encoding="utf-8")
        data = json.loads(original_text)
    except (OSError, json.JSONDecodeError) as exc:
        return {"path": str(map_path), "error": f"session-map unreadable: {exc}"}
    sessions = data.get("sessions") if isinstance(data, dict) else None
    if not isinstance(sessions, dict):
        return {"path": str(map_path), "error": "session-map schema unrecognized"}
    removed = 0
    for session_id in sorted(deleted_pi_ids):
        if session_id in sessions:
            sessions.pop(session_id)
            removed += 1
    if not removed:
        return {"path": str(map_path), "removed": 0}
    try:
        backup_copy = backup_dir / "pi-session-map.before.json"
        previous_umask = os.umask(0o077)
        try:
            backup_copy.write_text(original_text, encoding="utf-8")
        finally:
            os.umask(previous_umask)
        backup_copy.chmod(0o600)
        map_path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    except OSError as exc:
        return {"path": str(map_path), "error": f"session-map prune failed: {exc}"}
    return {"path": str(map_path), "removed": removed, "backup": str(backup_copy)}


def git_failure_records(git_cleanup: dict[str, Any]) -> list[dict[str, str]]:
    records: list[dict[str, str]] = []
    for failure in git_cleanup.get("failures", []):
        if not isinstance(failure, dict):
            continue
        identity = ":".join(
            str(value or "")
            for value in (
                failure.get("item_type", "repository"),
                failure.get("path"),
                failure.get("branch"),
            )
        ).rstrip(":")
        detail = str(failure.get("detail") or "Git worktree cleanup failed")
        reason = str(failure.get("reason") or "git-cleanup-failed")
        records.append(
            global_failure_record(
                "git-worktree",
                identity,
                "git-cleanup",
                f"{reason}: {detail}",
            )
        )
    return records


def apply_planned_cargo_gc(home: Path, planned: dict[str, Any]) -> dict[str, Any]:
    """Apply the cargo_gc section from a host-clean plan (approve by plan_id)."""
    plan_id = planned.get("plan_id")
    if not plan_id or not planned.get("apply_available"):
        return {"status": "skipped", "reason": "no-cargo-gc-actions"}
    try:
        from cargo_boundary.gc import apply_gc_plan, build_gc_plan

        fresh = build_gc_plan(
            home,
            idle_days=int(planned.get("idle_days", 14)),
            soft_trim_days=int(planned.get("soft_trim_days", 7)),
            include_idle_trim=bool(planned.get("include_idle_trim", True)),
        )
        if fresh.plan_id != plan_id:
            return {
                "status": "failed",
                "error": "cargo-gc-plan-changed",
                "planned_id": plan_id,
                "fresh_id": fresh.plan_id,
            }
        return apply_gc_plan(fresh, approval=plan_id)
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, ImportError) as exc:
        return {"status": "failed", "error": str(exc)}


def cargo_gc_failure_records(cargo_gc: dict[str, Any]) -> list[dict[str, str]]:
    if cargo_gc.get("status") in {None, "applied", "skipped", "empty", "noop"}:
        return []
    if cargo_gc.get("status") in {"failed", "incomplete"} or cargo_gc.get("error"):
        return [
            global_failure_record(
                "cargo-gc",
                str(cargo_gc.get("plan_id") or "cargo-gc"),
                "cargo-gc",
                str(cargo_gc.get("error") or cargo_gc.get("status") or "cargo-gc-failed"),
            )
        ]
    return []


def backup_and_delete(plan: Plan, args: argparse.Namespace) -> dict[str, Any]:
    home = Path(plan.home).resolve()
    backup_root = resolve_backup_root(home, args.backup_root)
    verification_args = argparse.Namespace(**vars(args))
    verification_args.home = plan.home
    verification_args.codeg_data_dir = plan.policy["codeg_data_dir"]
    if not plan.delete:
        backup_dir: Path | None = None
        if plan.git_cleanup.get("repositories"):
            stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
            backup_dir = allocate_backup_dir(backup_root, stamp)
            write_private_json_atomically(
                backup_dir / "result.json",
                {
                    "artifact_type": GIT_CLEANUP_ARTIFACT_TYPE,
                    "artifact_version": GIT_CLEANUP_ARTIFACT_VERSION,
                    "status": "pending",
                    "home": str(home),
                    "backup_dir": str(backup_dir),
                    "git_cleanup": plan.git_cleanup,
                },
            )
        git_cleanup = apply_git_cleanup(home, plan.git_cleanup)
        failures = git_failure_records(git_cleanup)
        cargo_gc = apply_planned_cargo_gc(home, plan.cargo_gc)
        failures.extend(cargo_gc_failure_records(cargo_gc))
        post_cleanup_plan = build_plan(verification_args)
        if failures:
            backup_prune: dict[str, Any] = {
                "kept": [],
                "deleted": 0,
                "deleted_paths": [],
                "failures": [],
                "skipped": "cleanup failures",
            }
        else:
            backup_prune = {
                "kept": [],
                "deleted": 0,
                "deleted_paths": [],
                "failures": [],
                "pending": "artifact completion",
            }
        result = {
            "backup_dir": str(backup_dir) if backup_dir is not None else None,
            "manifest": None,
            "backup_archive": None,
            "scanned": summarize(plan.scanned),
            "kept": summarize(plan.keep),
            "delete_candidates": summarize(plan.delete),
            "deleted_path_count": 0,
            "deleted_database_item_count": 0,
            "database_backups": [],
            "pi_session_map_prune": {"removed": 0},
            "git_cleanup": git_cleanup,
            "cargo_gc": cargo_gc,
            "backup_prune": backup_prune,
            "post_cleanup_scan": summarize(post_cleanup_plan.scanned),
            "verified_deleted_count": 0,
            "failures": failures,
        }
        if backup_dir is not None:
            result.update(
                {
                    "artifact_type": GIT_CLEANUP_ARTIFACT_TYPE,
                    "artifact_version": GIT_CLEANUP_ARTIFACT_VERSION,
                    "status": "incomplete" if failures else "complete",
                    "home": str(home),
                }
            )
            write_private_json_atomically(backup_dir / "result.json", result)
        if failures:
            return result
        backup_prune = prune_backup_history(backup_root, keep=1)
        failures.extend(
            global_failure_record(
                "backup",
                str(failure.get("path", backup_root)),
                "backup-retention",
                str(failure.get("error", "backup retention failed")),
            )
            for failure in backup_prune["failures"]
        )
        result["backup_prune"] = backup_prune
        result["failures"] = failures
        if backup_dir is not None:
            write_private_json_atomically(backup_dir / "result.json", result)
        return result

    stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    backup_dir = allocate_backup_dir(backup_root, stamp)
    manifest_path = backup_dir / "manifest.json"
    archive_path = backup_dir / "deleted-sessions.tar.gz"
    completion_path = backup_dir / "archive-complete.json"
    sqlite_mutations = {"opencode-sqlite", "hermes-sqlite"}
    database_mutations = {*sqlite_mutations, "codeg-api"}
    codeg_data_dir = Path(plan.policy["codeg_data_dir"]).expanduser().resolve()

    manifest = plan_to_json(plan, include_items=True)
    manifest["backup_archive"] = str(archive_path)
    manifest["database_backups"] = []
    write_private_json(manifest_path, manifest)

    failures: list[dict[str, str]] = []
    database_backups: list[dict[str, str]] = []
    database_targets: dict[tuple[str, str], Path] = {}
    for item in plan.delete:
        if item.mutation not in database_mutations:
            continue
        try:
            target = (
                resolve_codeg_provider_target(item, home, codeg_data_dir)
                if item.mutation == "codeg-api"
                else resolve_sqlite_provider_target(item, home)
            )
            database_targets[(item.provider, str(target))] = target
        except (OSError, ValueError) as exc:
            failures.append(
                failure_record(
                    item,
                    "database-backup-validation",
                    f"database target validation failed: {exc}",
                )
            )

    if not failures and database_targets:
        databases_dir = backup_dir / "databases"
        databases_dir.mkdir(mode=0o700)
        for (provider, _), source in sorted(database_targets.items()):
            destination = databases_dir / f"{provider}-{source.name}"
            try:
                sqlite_backup(source, destination)
            except (OSError, sqlite3.Error) as exc:
                target_item = next(
                    candidate
                    for candidate in plan.delete
                    if candidate.provider == provider and Path(candidate.path).resolve() == source
                )
                failures.append(
                    failure_record(
                        target_item,
                        "database-backup",
                        f"database backup failed: {exc}",
                    )
                )
                break
            database_backups.append(
                {"provider": provider, "source": str(source), "backup": str(destination)}
            )

    manifest["database_backups"] = database_backups
    write_private_json(manifest_path, manifest)

    def backup_failure_result(reason: str) -> dict[str, Any]:
        result = {
            "backup_dir": str(backup_dir),
            "manifest": str(manifest_path),
            "backup_archive": str(archive_path) if archive_path.exists() else None,
            "database_backups": database_backups,
            "scanned": summarize(plan.scanned),
            "kept": summarize(plan.keep),
            "delete_candidates": summarize(plan.delete),
            "deleted_path_count": 0,
            "deleted_database_item_count": 0,
            "pi_session_map_prune": {"removed": 0},
            "git_cleanup": plan.git_cleanup,
            "backup_prune": {
                "kept": [],
                "deleted": 0,
                "deleted_paths": [],
                "failures": [],
                "skipped": reason,
            },
            "post_cleanup_scan": summarize(plan.scanned),
            "verified_deleted_count": 0,
            "failures": failures,
        }
        write_private_json_atomically(backup_dir / "result.json", result)
        return result

    if failures:
        return backup_failure_result("database backup failures")

    seen: set[str] = set()
    try:
        previous_umask = os.umask(0o077)
        try:
            archive = tarfile.open(archive_path, "w:gz")
        finally:
            os.umask(previous_umask)
        with archive as tar:
            tar.add(manifest_path, arcname="manifest.json")
            for item in plan.delete:
                if item.mutation in database_mutations:
                    continue
                for raw in [item.path, *item.related_paths]:
                    path = Path(raw)
                    if not path.exists():
                        continue
                    key = str(path.resolve())
                    if key in seen:
                        continue
                    seen.add(key)
                    tar.add(path, arcname=str(path).lstrip("/"), recursive=True)
        archive_path.chmod(0o600)
    except (OSError, tarfile.TarError) as exc:
        failures.append(
            global_failure_record(
                "backup",
                str(archive_path),
                "file-backup",
                f"file backup failed: {exc}",
            )
        )
        return backup_failure_result("file backup failures")

    try:
        validate_pending_backup(
            backup_dir,
            plan,
            database_targets,
            database_backups,
        )
    except (OSError, ValueError, json.JSONDecodeError, sqlite3.Error, tarfile.TarError) as exc:
        failures.append(
            global_failure_record(
                "backup",
                str(backup_dir),
                "backup-integrity",
                f"backup integrity validation failed: {exc}",
            )
        )
        return backup_failure_result("backup integrity failure")

    deleted_paths: list[str] = []
    ancestor_cleanup_paths: list[str] = []
    completed_items: list[SessionItem] = []
    deleted_database_items = 0
    codeg_items = [item for item in plan.delete if item.mutation == "codeg-api"]
    codeg_token = ""
    codeg_base_url = ""
    failed_providers: set[str] = set()
    if codeg_items:
        try:
            codeg_port, codeg_token = read_codeg_web_credentials(codeg_data_dir / "codeg.db")
            codeg_base_url = f"http://127.0.0.1:{codeg_port}"
        except (OSError, ValueError, sqlite3.Error) as exc:
            failures.append(
                failure_record(
                    codeg_items[0],
                    "credentials",
                    sanitize_error(exc),
                )
            )
            failed_providers.add("codeg")
        else:
            try:
                probe_codeg_auth(codeg_base_url, codeg_token)
            except RuntimeError as exc:
                failures.append(
                    failure_record(
                        codeg_items[0],
                        "preflight",
                        sanitize_error(exc, (codeg_token,)),
                    )
                )
                failed_providers.add("codeg")

    context = ApplyContext(
        home=home,
        codeg_base_url=codeg_base_url,
        codeg_token=codeg_token,
        codeg_data_dir=codeg_data_dir,
    )
    openclaw_groups: dict[str, list[SessionItem]] = {}
    for candidate in plan.delete:
        if candidate.mutation != "openclaw-file":
            continue
        index_path = candidate.metadata.get("index_path")
        if isinstance(index_path, str):
            openclaw_groups.setdefault(index_path, []).append(candidate)
    validated_openclaw_indexes: set[str] = set()

    for item in plan.delete:
        if item.provider in failed_providers:
            continue
        prepared_path_deletion: PreparedPlainPathDeletion | None = None
        try:
            if item.mutation == "path":
                prepared_path_deletion = prepare_plain_path_deletion(
                    item,
                    context.home,
                    context.codeg_data_dir,
                )
            elif item.mutation in {
                "gemini-file",
                "grok-directory",
                "openclaw-file",
                "opencode-json",
                "hermes-jsonl",
            }:
                prepared_path_deletion = prepare_file_provider_deletion(
                    item,
                    context.home,
                )
            ignored_paths: set[str] = set()
            index_path = item.metadata.get("index_path")
            if item.mutation == "openclaw-file" and isinstance(index_path, str):
                if index_path not in validated_openclaw_indexes:
                    batch_plan = build_plan(verification_args, git_snapshot=plan.git_cleanup)
                    for candidate in openclaw_groups[index_path]:
                        validate_planned_item_against_plan(candidate, batch_plan)
                    validated_openclaw_indexes.add(index_path)
                ignored_paths.add(index_path)
            # Session eligibility does not consume Git inventory. Git targets are
            # revalidated by the bound helper call and the final full-scope scan.
            current_plan = build_plan(verification_args, git_snapshot=plan.git_cleanup)
            validate_planned_item_against_plan(item, current_plan, ignored_paths)
        except (OSError, ValueError, sqlite3.Error) as exc:
            if prepared_path_deletion is not None:
                prepared_path_deletion.close()
            failures.append(
                failure_record(
                    item,
                    "pre-mutation-validation",
                    sanitize_error(exc, (codeg_token,)),
                )
            )
            failed_providers.add(item.provider)
            continue
        try:
            item_deleted_paths = apply_item(item, context, prepared_path_deletion)
        except (KeyError, OSError, RuntimeError, TypeError, ValueError, sqlite3.Error) as exc:
            failures.append(
                failure_record(
                    item,
                    "mutation",
                    sanitize_error(exc, (codeg_token,)),
                )
            )
            failed_providers.add(item.provider)
            continue
        finally:
            if prepared_path_deletion is not None:
                prepared_path_deletion.close()
        deleted_paths.extend(item_deleted_paths)
        if item.mutation != "path":
            ancestor_cleanup_paths.extend(item_deleted_paths)
        completed_items.append(item)
        if item.mutation in sqlite_mutations:
            deleted_database_items += 1

    prune_result = prune_pi_session_map(home, completed_items, backup_dir)
    if prune_result.get("error"):
        failures.append(
            global_failure_record(
                "pi",
                "pi:session-map",
                "sidecar-prune",
                str(prune_result["error"]),
            )
        )

    git_cleanup = apply_git_cleanup(home, plan.git_cleanup)
    failures.extend(git_failure_records(git_cleanup))
    cargo_gc = apply_planned_cargo_gc(home, plan.cargo_gc)
    failures.extend(cargo_gc_failure_records(cargo_gc))

    remove_empty_ancestors(
        ancestor_cleanup_paths,
        [
            home / ".claude" / "projects",
            home / ".codex" / "sessions",
            home / ".codex" / "archived_sessions",
            home / ".pi" / "agent" / "sessions",
            home / ".dsh" / "sessions",
            home / ".local" / "share" / "opencode" / "storage",
            home / ".hermes" / "sessions",
            Path(plan.policy["codeg_data_dir"]) / "chat-sessions",
        ],
    )

    try:
        post_cleanup_plan = build_plan(verification_args)
    except (OSError, ValueError, sqlite3.Error) as exc:
        failures.append(
            global_failure_record(
                "all",
                "full-scope-scan",
                "post-cleanup-scan",
                sanitize_error(exc, (codeg_token,)),
            )
        )
        post_cleanup_scan = None
        verified_deleted_count = 0
    else:
        verification_failures = verify_deleted_identities(completed_items, post_cleanup_plan)
        failures.extend(verification_failures)
        post_cleanup_scan = summarize(post_cleanup_plan.scanned)
        verified_deleted_count = len(completed_items) - len(verification_failures)

    retention_targets: list[Path] = []
    if failures:
        backup_prune: dict[str, Any] = {
            "kept": [],
            "deleted": 0,
            "deleted_paths": [],
            "failures": [],
            "skipped": "cleanup failures",
        }
    else:
        try:
            backup_prune, retention_targets = preview_backup_retention(
                backup_root,
                backup_dir,
                keep=1,
            )
        except (OSError, ValueError, json.JSONDecodeError, sqlite3.Error) as exc:
            failures.append(
                global_failure_record(
                    "backup",
                    str(backup_root),
                    "backup-retention-preview",
                    f"backup retention preview failed: {exc}",
                )
            )
            backup_prune = {
                "kept": [],
                "deleted": 0,
                "deleted_paths": [],
                "failures": [],
                "skipped": "backup retention preview failure",
            }

    result = {
        "backup_dir": str(backup_dir),
        "manifest": str(manifest_path),
        "backup_archive": str(archive_path),
        "database_backups": database_backups,
        "scanned": summarize(plan.scanned),
        "kept": summarize(plan.keep),
        "delete_candidates": summarize(plan.delete),
        "deleted_path_count": len(deleted_paths),
        "deleted_database_item_count": deleted_database_items,
        "pi_session_map_prune": prune_result,
        "git_cleanup": git_cleanup,
        "cargo_gc": cargo_gc,
        "backup_prune": backup_prune,
        "post_cleanup_scan": post_cleanup_scan,
        "verified_deleted_count": verified_deleted_count,
        "failures": failures,
    }
    result_path = backup_dir / "result.json"
    write_private_json_atomically(result_path, result)
    if failures:
        return result

    try:
        write_private_json_atomically(
            completion_path,
            {"backup_archive": str(archive_path)},
        )
    except OSError as exc:
        failures.append(
            global_failure_record(
                "backup",
                str(completion_path),
                "completion-marker",
                f"completion marker failed: {exc}",
            )
        )
        backup_prune = {
            "kept": [],
            "deleted": 0,
            "deleted_paths": [],
            "failures": [],
            "skipped": "completion marker failure",
        }
        result["backup_prune"] = backup_prune
        result["failures"] = failures
        write_private_json_atomically(result_path, result)
        return result

    retention_result = execute_backup_retention(
        backup_root,
        retention_targets,
        backup_prune["kept"],
    )
    if retention_result["failures"]:
        completion_path.unlink(missing_ok=True)
        failures.extend(
            global_failure_record(
                "backup",
                str(failure.get("path", backup_root)),
                "backup-retention",
                str(failure.get("error", "backup retention failed")),
            )
            for failure in retention_result["failures"]
        )
        result["backup_prune"] = retention_result
        result["failures"] = failures
        write_private_json_atomically(result_path, result)
    return result


def remove_empty_ancestors(deleted_paths: list[str], roots: list[Path]) -> None:
    resolved_roots = [root.resolve() for root in roots if root.exists()]
    candidates = sorted({Path(path).resolve().parent for path in deleted_paths}, key=lambda p: len(p.parts), reverse=True)
    for start in candidates:
        current = start
        while True:
            stop_root = next((root for root in resolved_roots if path_is_relative_to(current, root)), None)
            if stop_root is None or current == stop_root:
                break
            try:
                current.rmdir()
            except OSError:
                break
            current = current.parent


def print_payload(payload: dict[str, Any], as_json: bool) -> None:
    if as_json:
        print(json.dumps(payload, ensure_ascii=False, indent=2))
        return
    print(f"scanned: {payload.get('scanned')}")
    if "keep" in payload:
        print(f"keep: {payload.get('keep')}")
    if "delete" in payload:
        print(f"delete: {payload.get('delete')}")
    if "git_cleanup" in payload:
        git_cleanup = payload["git_cleanup"]
        if isinstance(git_cleanup, dict):
            print(f"git_cleanup: {git_cleanup.get('summary', {})}")
            for repository in git_cleanup.get("repositories", []):
                if not isinstance(repository, dict):
                    continue
                for state, items in (
                    ("preserved", repository.get("preserved", [])),
                    ("failed", repository.get("failures", [])),
                ):
                    for item in items:
                        if not isinstance(item, dict):
                            continue
                        target = item.get("path") or item.get("branch") or repository.get("repo")
                        print(
                            f"git_{state}: {repository.get('repo')}: "
                            f"{item.get('item_type')} target={target} "
                            f"branch={item.get('branch')} reason={item.get('reason')} "
                            f"detail={item.get('detail')}"
                        )
    if "backup_dir" in payload:
        print(f"backup_dir: {payload['backup_dir']}")
        print(f"manifest: {payload['manifest']}")
        print(f"backup_archive: {payload['backup_archive']}")
        print(f"failures: {len(payload.get('failures', []))}")


def write_claude_session(home: Path, project: str, session_id: str, ts: str) -> Path:
    root = home / ".claude" / "projects" / project
    root.mkdir(parents=True, exist_ok=True)
    path = root / f"{session_id}.jsonl"
    path.write_text(
        "\n".join(
            [
                json.dumps({"sessionId": session_id, "cwd": f"/tmp/{project}", "timestamp": ts}),
                json.dumps({"type": "user", "message": {"role": "user", "content": "hello"}, "sessionId": session_id, "timestamp": ts}),
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    sidecar = path.with_suffix("")
    sidecar.mkdir()
    (sidecar / "tool.txt").write_text("tool result", encoding="utf-8")
    old = time.time() - 10 * 86400
    os.utime(path, (old, old))
    os.utime(sidecar, (old, old))
    return path


def write_codex_session(home: Path, session_id: str, ts: str) -> Path:
    root = home / ".codex" / "sessions" / "2026" / "01" / "01"
    root.mkdir(parents=True, exist_ok=True)
    path = root / f"rollout-2026-01-01T00-00-00-{session_id}.jsonl"
    path.write_text(
        "\n".join(
            [
                json.dumps({"timestamp": ts, "type": "session_meta", "payload": {"id": session_id, "cwd": "/tmp/codex", "timestamp": ts}}),
                json.dumps({"timestamp": ts, "type": "response_item", "payload": {"type": "message", "role": "user", "content": "hello"}}),
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    old = time.time() - 10 * 86400
    os.utime(path, (old, old))
    return path


def create_codeg_db(home: Path, session_id: str) -> None:
    db_path = home / "Library/Application Support/codeg/codeg.db"
    db_path.parent.mkdir(parents=True, exist_ok=True)
    con = sqlite3.connect(db_path)
    con.execute(
        "CREATE TABLE conversation ("
        "id INTEGER PRIMARY KEY, folder_id INTEGER, title TEXT, agent_type TEXT, status TEXT, "
        "external_id TEXT, parent_id INTEGER, updated_at TEXT, deleted_at TEXT, pinned_at TEXT)"
    )
    con.execute("CREATE TABLE opened_tab (conversation_id INTEGER, is_active INTEGER)")
    con.execute("CREATE TABLE folder (id INTEGER PRIMARY KEY, path TEXT, kind TEXT, deleted_at TEXT)")
    con.execute(
        "INSERT INTO conversation VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        (
            1,
            None,
            "Self-test conversation",
            "claude",
            "completed",
            session_id,
            None,
            "2026-01-01T00:00:00Z",
            None,
            None,
        ),
    )
    con.execute("INSERT INTO opened_tab VALUES (?, ?)", (1, 1))
    con.commit()
    con.close()


def write_test_backup(backup_root: Path, name: str) -> Path:
    backup = backup_root / name
    backup.mkdir(parents=True)
    backup.chmod(0o700)
    manifest_path = backup / "manifest.json"
    archive_path = backup / "deleted-sessions.tar.gz"
    write_private_json(
        manifest_path,
        {
            "created_at": "2026-08-20T12:00:00+00:00",
            "home": str(backup_root.parent),
            "policy": {},
            "items": {"keep": [], "delete": []},
            "backup_archive": str(archive_path),
        },
    )
    with tarfile.open(archive_path, "w:gz") as archive:
        archive.add(manifest_path, arcname="manifest.json")
    archive_path.chmod(0o600)
    write_private_json(backup / "archive-complete.json", {"backup_archive": str(archive_path)})
    return backup


def write_pi_session(home: Path, session_id: str, ts: str, cwd: str) -> Path:
    root = home / ".pi" / "agent" / "sessions" / f"--{cwd.strip('/').replace('/', '-')}--"
    root.mkdir(parents=True, exist_ok=True)
    path = root / f"{ts.replace(':', '-').replace('Z', '')}_{session_id}.jsonl"
    path.write_text(
        "\n".join(
            [
                json.dumps({"type": "session", "version": 3, "id": session_id, "timestamp": ts, "cwd": cwd}),
                json.dumps({"type": "message", "timestamp": ts, "message": {"role": "user", "content": "hello"}}),
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    old = time.time() - 10 * 86400
    os.utime(path, (old, old))
    return path


def write_dsh_session(home: Path, session_id: str, ts: str, cwd: str) -> Path:
    root = home / ".dsh" / "sessions" / f"--{cwd.strip('/').replace('/', '-')}--" / session_id
    root.mkdir(parents=True, exist_ok=True)
    path = root / "session.jsonl"
    path.write_text(
        "\n".join(
            [
                json.dumps({"type": "session", "version": 0, "id": session_id, "createdAt": 1780000000000, "cwd": cwd}),
                json.dumps({"type": "message", "seq": 1, "time": 1780000000001, "data": {"role": "user", "content": "hello"}}),
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    old = time.time() - 10 * 86400
    os.utime(path, (old, old))
    return path


def write_codeg_session_dir(home: Path, date: str, session_id: str) -> Path:
    root = home / "Library/Application Support/codeg/chat-sessions" / date / session_id
    root.mkdir(parents=True, exist_ok=True)
    marker = root / "article.md"
    marker.write_text("hello", encoding="utf-8")
    old = time.time() - 10 * 86400
    os.utime(root, (old, old))
    os.utime(marker, (old, old))
    return root


def write_pi_session_map(home: Path, paths_by_id: dict[str, Path]) -> Path:
    map_path = home / ".pi" / "pi-acp" / "session-map.json"
    map_path.parent.mkdir(parents=True, exist_ok=True)
    sessions = {
        session_id: {
            "sessionId": session_id,
            "cwd": "/tmp/pi",
            "sessionFile": str(path),
            "updatedAt": "2026-01-01T00:00:00.000Z",
        }
        for session_id, path in paths_by_id.items()
    }
    map_path.write_text(json.dumps({"version": 1, "sessions": sessions}, ensure_ascii=False, indent=2), encoding="utf-8")
    old = time.time() - 10 * 86400
    os.utime(map_path, (old, old))
    return map_path


def assert_true(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def non_negative_int(value: str) -> int:
    parsed = int(value)
    if parsed < 0:
        raise argparse.ArgumentTypeError("must be a non-negative integer")
    return parsed


def run_self_test() -> dict[str, Any]:
    equal_resume = "55555555-5555-4555-8555-555555555555"
    spaced_resume = "66666666-6666-4666-8666-666666666666"
    codex_resume = "77777777-7777-4777-8777-777777777777"
    parsed_process_ids = process_session_ids(
        f"123 claude --resume={equal_resume}\n"
        f"124 claude --session-id {spaced_resume}\n"
        f"125 codex resume {codex_resume}\n"
    )
    prefixed_resume = "session-99999999-9999-4999-8999-999999999999"
    for provider, provider_ids in process_session_ids(
        f"126 claude --resume {prefixed_resume}\n"
    ).items():
        parsed_process_ids.setdefault(provider, set()).update(provider_ids)
    claude_process_ids = parsed_process_ids.get("claude", set())
    codex_process_ids = parsed_process_ids.get("codex", set())
    assert_true(equal_resume in claude_process_ids, "--resume=<id> should be detected")
    assert_true(spaced_resume in claude_process_ids, "--session-id <id> should be detected")
    assert_true(codex_resume in codex_process_ids, "codex resume <id> should be detected")
    assert_true(prefixed_resume in claude_process_ids, "session-prefixed active IDs should be detected")
    assert_true(
        prefixed_resume.removeprefix("session-") in claude_process_ids,
        "session-prefixed active IDs should match raw IDs",
    )
    raw_ref = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
    assert_true(f"session-{raw_ref}" in session_refs(raw_ref), "raw refs should also match session-prefixed IDs")

    with tempfile.TemporaryDirectory(prefix="session-cleanup-fail-closed-test-") as tmp:
        home = Path(tmp)
        malformed_path = home / ".claude" / "projects" / "malformed" / "broken-session.jsonl"
        malformed_path.parent.mkdir(parents=True, exist_ok=True)
        malformed_path.write_text("not valid jsonl\n", encoding="utf-8")
        malformed_codex_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
        malformed_codex_path = home / ".codex" / "sessions" / f"rollout-{malformed_codex_id}.jsonl"
        malformed_codex_path.parent.mkdir(parents=True, exist_ok=True)
        malformed_codex_path.write_text("not valid jsonl\n", encoding="utf-8")
        old = time.time() - 10 * 86400
        os.utime(malformed_path, (old, old))
        os.utime(malformed_codex_path, (old, old))

        cursor_path = home / ".cursor" / "acp-sessions" / "possibly-active"
        cursor_path.mkdir(parents=True)
        (cursor_path / "meta.json").write_text("{}\n", encoding="utf-8")
        os.utime(cursor_path, (old, old))

        args = argparse.Namespace(
            home=str(home),
            keep_recent_hours=48,
            codex_keep_days=7,
            cursor_keep_days=7,
            items=False,
            json=True,
            backup_root=str(home / "backups"),
        )
        plan = build_plan(args)
        keep_paths = {item.path for item in plan.keep}
        assert_true(str(malformed_path.resolve()) in keep_paths, "malformed Claude transcripts should be kept")
        assert_true(str(malformed_codex_path.resolve()) in keep_paths, "malformed Codex transcripts should be kept")
        assert_true(str(cursor_path.resolve()) in keep_paths, "unclassified Cursor ACP sessions should be kept")

    with tempfile.TemporaryDirectory(prefix="session-cleanup-uncertain-test-") as tmp:
        home = Path(tmp)
        uncertain_session = "88888888-8888-4888-8888-888888888888"
        write_claude_session(home, "uncertain-project", uncertain_session, "2026-01-01T00:00:00Z")
        bad_db = home / "Library/Application Support/codeg/codeg.db"
        bad_db.parent.mkdir(parents=True, exist_ok=True)
        bad_db.write_text("not sqlite", encoding="utf-8")
        args = argparse.Namespace(
            home=str(home),
            keep_recent_hours=48,
            codex_keep_days=7,
            cursor_keep_days=7,
            items=False,
            json=True,
            backup_root=str(home / "backups"),
        )
        plan = build_plan(args)
        keep_ids = {item.session_id for item in plan.keep}
        assert_true(plan.uncertainty_reasons, "unreadable CodeG DB should be reported as uncertain")
        assert_true(
            not plan.provider_status["codeg"].authoritative,
            "unreadable CodeG DB should make CodeG verification non-authoritative",
        )
        assert_true(
            not plan.provider_status["claude"].authoritative,
            "unreadable CodeG references should make Claude verification non-authoritative",
        )
        assert_true(
            uncertain_session in keep_ids,
            "unreadable CodeG references should protect possibly referenced Claude sessions",
        )

    with tempfile.TemporaryDirectory(prefix="session-cleanup-codeg-schema-test-") as tmp:
        home = Path(tmp)
        conversation_id_session = "99999999-9999-4999-8999-999999999999"
        write_claude_session(home, "conversation-id-project", conversation_id_session, "2026-01-01T00:00:00Z")
        create_codeg_db(home, conversation_id_session)
        args = argparse.Namespace(
            home=str(home),
            keep_recent_hours=48,
            codex_keep_days=7,
            cursor_keep_days=7,
            items=False,
            json=True,
            backup_root=str(home / "backups"),
        )
        plan = build_plan(args)
        keep_ids = {item.session_id for item in plan.keep}
        assert_true(not plan.uncertainty_reasons, "live CodeG schema should be classified")
        assert_true(conversation_id_session in keep_ids, "active CodeG conversation session should be kept")

    with tempfile.TemporaryDirectory(prefix="session-cleanup-codeg-data-dir-test-") as tmp:
        home = Path(tmp)
        custom_root = home / "Codes/dev/codeg-data"
        custom_session = "abababab-abab-4bab-8bab-abababababab"
        referenced_claude = "cdcdcdcd-cdcd-4dcd-8dcd-cdcdcdcdcdcd"
        session_dir = custom_root / "chat-sessions" / "2026-08-10" / custom_session
        session_dir.mkdir(parents=True)
        marker = session_dir / "article.md"
        marker.write_text("hello", encoding="utf-8")
        old = time.time() - 10 * 86400
        os.utime(session_dir, (old, old))
        os.utime(marker, (old, old))
        write_claude_session(home, "custom-codeg-project", referenced_claude, "2026-01-01T00:00:00Z")
        db_path = custom_root / "codeg.db"
        con = sqlite3.connect(db_path)
        con.execute(
            "CREATE TABLE conversation ("
            "id INTEGER PRIMARY KEY, folder_id INTEGER, title TEXT, agent_type TEXT, status TEXT, "
            "external_id TEXT, parent_id INTEGER, updated_at TEXT, deleted_at TEXT, pinned_at TEXT)"
        )
        con.execute("CREATE TABLE opened_tab (conversation_id INTEGER, is_active INTEGER)")
        con.execute("CREATE TABLE folder (id INTEGER PRIMARY KEY, path TEXT, kind TEXT, deleted_at TEXT)")
        con.execute(
            "INSERT INTO conversation VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (
                1,
                None,
                "Custom root",
                "claude",
                "completed",
                referenced_claude,
                None,
                "2026-01-01T00:00:00Z",
                None,
                None,
            ),
        )
        con.execute("INSERT INTO opened_tab VALUES (?, ?)", (1, 1))
        con.commit()
        con.close()
        previous_codeg_data_dir = os.environ.get("CODEG_DATA_DIR")
        os.environ["CODEG_DATA_DIR"] = str(custom_root)
        try:
            args = build_parser().parse_args(
                [
                    "plan",
                    "--home",
                    str(home),
                    "--keep-recent-hours",
                    "48",
                    "--codex-keep-days",
                    "7",
                    "--cursor-keep-days",
                    "7",
                ]
            )
            plan = build_plan(args)
        finally:
            if previous_codeg_data_dir is None:
                os.environ.pop("CODEG_DATA_DIR", None)
            else:
                os.environ["CODEG_DATA_DIR"] = previous_codeg_data_dir
        scanned_ids = {item.session_id for item in plan.scanned}
        keep_ids = {item.session_id for item in plan.keep}
        assert_true(custom_session in scanned_ids, "CODEG_DATA_DIR sessions should be scanned")
        assert_true(referenced_claude in keep_ids, "CODEG_DATA_DIR active references should be kept")

    with tempfile.TemporaryDirectory(prefix="session-cleanup-codeg-live-folder-test-") as tmp:
        home = Path(tmp)
        codeg_root = home / "Codes/dev/codeg-data"
        live_chat_id = "1234567890abcdef1234567890abcdef"
        live_chat_dir = codeg_root / "chat-sessions" / "2026-08-01" / live_chat_id
        live_chat_dir.mkdir(parents=True)
        marker = live_chat_dir / "article.md"
        marker.write_text("keep live chat", encoding="utf-8")
        old = time.time() - 10 * 86400
        os.utime(live_chat_dir, (old, old))
        os.utime(marker, (old, old))
        db_path = codeg_root / "codeg.db"
        con = sqlite3.connect(db_path)
        con.execute(
            "CREATE TABLE conversation ("
            "id INTEGER PRIMARY KEY, folder_id INTEGER, title TEXT, agent_type TEXT, status TEXT, "
            "external_id TEXT, parent_id INTEGER, updated_at TEXT, deleted_at TEXT, pinned_at TEXT)"
        )
        con.execute("CREATE TABLE opened_tab (conversation_id INTEGER, is_active INTEGER)")
        con.execute("CREATE TABLE folder (id INTEGER PRIMARY KEY, path TEXT, kind TEXT, deleted_at TEXT)")
        con.execute(
            "INSERT INTO folder (id, path, kind, deleted_at) VALUES (?, ?, 'chat', NULL)",
            (1, str(live_chat_dir)),
        )
        con.commit()
        con.close()
        args = argparse.Namespace(
            home=str(home),
            keep_recent_hours=48,
            codex_keep_days=7,
            cursor_keep_days=7,
            codeg_data_dir=str(codeg_root),
            items=False,
            json=True,
            backup_root=str(home / "backups"),
        )
        plan = build_plan(args)
        keep_ids = {item.session_id for item in plan.keep}
        assert_true(live_chat_id in keep_ids, "old CodeG directories bound to live chat folders should be kept")

    with tempfile.TemporaryDirectory(prefix="session-cleanup-unknown-codeg-schema-test-") as tmp:
        home = Path(tmp)
        unknown_schema_session = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
        write_claude_session(home, "unknown-schema-project", unknown_schema_session, "2026-01-01T00:00:00Z")
        db_path = home / "Library/Application Support/codeg/codeg.db"
        db_path.parent.mkdir(parents=True, exist_ok=True)
        con = sqlite3.connect(db_path)
        con.execute("CREATE TABLE conversation (id TEXT PRIMARY KEY)")
        con.execute("CREATE TABLE opened_tab (conversation_id TEXT)")
        con.commit()
        con.close()
        args = argparse.Namespace(
            home=str(home),
            keep_recent_hours=48,
            codex_keep_days=7,
            cursor_keep_days=7,
            items=False,
            json=True,
            backup_root=str(home / "backups"),
        )
        plan = build_plan(args)
        keep_ids = {item.session_id for item in plan.keep}
        assert_true("codeg-schema-unrecognized" in plan.uncertainty_reasons, "unknown CodeG schema should be uncertain")
        assert_true(
            not plan.provider_status["codeg"].authoritative,
            "unknown CodeG schema should make CodeG verification non-authoritative",
        )
        assert_true(
            not plan.provider_status["claude"].authoritative,
            "unknown CodeG references should make Claude verification non-authoritative",
        )
        assert_true(
            unknown_schema_session in keep_ids,
            "CodeG schema uncertainty should protect possibly referenced Claude sessions",
        )

    with tempfile.TemporaryDirectory(prefix="session-cleanup-modified-dir-test-") as tmp:
        home = Path(tmp)
        modified_dir_session = "cccccccc-cccc-4ccc-8ccc-cccccccccccc"
        modified_dir = write_codeg_session_dir(home, "2026-08-10", modified_dir_session)
        create_codeg_db(home, "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee")
        args = argparse.Namespace(
            home=str(home),
            keep_recent_hours=48,
            codex_keep_days=7,
            cursor_keep_days=7,
            items=False,
            json=True,
            backup_root=str(home / "backups"),
        )
        plan = build_plan(args)
        marker = modified_dir / "article.md"
        marker.write_text("modified after plan", encoding="utf-8")
        future = time.time() + 5
        os.utime(marker, (future, future))
        result = backup_and_delete(plan, args)
        assert_true(
            any(
                failure["provider"] == "codeg"
                and failure["identity"] == f"codeg:raw-session:{modified_dir_session}"
                and failure["stage"] == "pre-mutation-validation"
                for failure in result["failures"]
            ),
            "session directories modified after plan should be skipped",
        )
        assert_true(marker.exists(), "modified session directory should remain")

    with tempfile.TemporaryDirectory(prefix="session-cleanup-pi-modified-test-") as tmp:
        home = Path(tmp)
        modified_pi_session = "dddddddd-dddd-4ddd-8ddd-dddddddddddd"
        modified_pi_path = write_pi_session(home, modified_pi_session, "2026-01-01T00:00:00Z", "/Users/example/Codes/pi-modified")
        modified_pi_map = write_pi_session_map(home, {modified_pi_session: modified_pi_path})
        args = argparse.Namespace(
            home=str(home),
            keep_recent_hours=48,
            codex_keep_days=7,
            cursor_keep_days=7,
            items=False,
            json=True,
            backup_root=str(home / "backups"),
        )
        plan = build_plan(args)
        future = time.time() + 5
        os.utime(modified_pi_path, (future, future))
        result = backup_and_delete(plan, args)
        assert_true(
            any(
                failure["provider"] == "pi"
                and failure["identity"] == f"pi:raw-session:{modified_pi_session}"
                and failure["stage"] == "pre-mutation-validation"
                for failure in result["failures"]
            ),
            "modified pi transcript should be skipped",
        )
        assert_true(modified_pi_path.exists(), "modified pi transcript should remain")
        pi_map = json.loads(modified_pi_map.read_text(encoding="utf-8"))
        assert_true(modified_pi_session in pi_map["sessions"], "skipped pi transcript should remain in session-map")
        assert_true(result["pi_session_map_prune"].get("removed") == 0, "skipped pi transcript should not be pruned")

    with tempfile.TemporaryDirectory(prefix="session-cleanup-empty-apply-test-") as tmp:
        home = Path(tmp)
        backup_root = home / "backups"
        for name in ("20260820-120000", "20260821-120000", "20260822-120000"):
            write_test_backup(backup_root, name)
        args = argparse.Namespace(
            home=str(home),
            keep_recent_hours=48,
            codex_keep_days=7,
            cursor_keep_days=7,
            items=False,
            json=True,
            backup_root=str(backup_root),
        )
        plan = build_plan(args)
        assert_true(not plan.delete, "empty apply test should have no delete candidates")
        result = backup_and_delete(plan, args)
        assert_true(result["backup_dir"] is None, "empty apply should not create an empty backup")
        assert_true(result["backup_prune"]["deleted"] == 2, "empty apply should still enforce backup retention")
        assert_true(
            (backup_root / "20260822-120000").exists(),
            "empty apply should keep the latest meaningful backup",
        )

    with tempfile.TemporaryDirectory(prefix="session-cleanup-test-") as tmp:
        home = Path(tmp)
        delete_claude = "11111111-1111-4111-8111-111111111111"
        keep_claude = "22222222-2222-4222-8222-222222222222"
        delete_codex = "33333333-3333-4333-8333-333333333333"
        keep_codex = "44444444-4444-4444-8444-444444444444"
        pi_delete = "55555555-5555-4555-8555-555555555555"
        pi_mapped_delete = "66666666-6666-4666-8666-666666666666"
        dsh_delete = "77777777-7777-4777-8777-777777777777"
        codeg_delete = "88888888-8888-4888-8888-888888888888"
        old_ts = "2026-01-01T00:00:00Z"
        delete_claude_path = write_claude_session(home, "delete-project", delete_claude, old_ts)
        keep_claude_path = write_claude_session(home, "keep-project", keep_claude, old_ts)
        delete_codex_path = write_codex_session(home, delete_codex, old_ts)
        keep_codex_path = write_codex_session(home, keep_codex, old_ts)
        pi_delete_path = write_pi_session(home, pi_delete, old_ts, "/Users/example/Codes/pi-delete")
        pi_mapped_delete_path = write_pi_session(home, pi_mapped_delete, old_ts, "/Users/example/Codes/pi-mapped-delete")
        pi_map_path = write_pi_session_map(home, {pi_mapped_delete: pi_mapped_delete_path})
        dsh_delete_path = write_dsh_session(home, dsh_delete, old_ts, "/Users/example/Codes/dsh-delete")
        codeg_delete_path = write_codeg_session_dir(home, "2026-08-10", codeg_delete)
        unrelated_empty_dir = home / ".dsh" / "sessions" / "--Users-example-Codes-unrelated--" / "placeholder"
        unrelated_empty_dir.mkdir(parents=True)
        create_codeg_db(home, keep_claude)
        os.utime(keep_codex_path, None)

        args = argparse.Namespace(
            home=str(home),
            keep_recent_hours=48,
            codex_keep_days=7,
            cursor_keep_days=7,
            items=False,
            json=True,
            backup_root=str(home / "backups"),
        )
        plan = build_plan(args)
        keep_ids = {item.session_id for item in plan.keep}
        delete_ids = {item.session_id for item in plan.delete}
        providers = {item.provider for item in plan.scanned}
        assert_true(keep_claude in keep_ids, "CodeG-referenced Claude session should be kept")
        assert_true(keep_codex in keep_ids, "recent Codex session should be kept")
        assert_true(delete_claude in delete_ids, "old inactive Claude session should be deleted")
        assert_true(delete_codex in delete_ids, "old inactive Codex session should be deleted")
        assert_true(pi_delete in delete_ids, "old inactive pi session should be deleted")
        assert_true(pi_mapped_delete in delete_ids, "old mapped pi session should be deleted")
        assert_true(dsh_delete in delete_ids, "old inactive deepseek-harness session should be deleted")
        assert_true(codeg_delete in delete_ids, "old inactive CodeG session directory should be deleted")
        assert_true({"pi", "deepseek-harness", "codeg"}.issubset(providers), "new providers should be scanned")

        try:
            resolve_backup_root(home, str(home.parent / "outside-backups"))
        except ValueError:
            pass
        else:
            raise AssertionError("backup root outside HOME should be rejected")

        backup_root = Path(args.backup_root)
        for name in ("20000101-000000", "20000102-000000"):
            write_test_backup(backup_root, name)

        old_umask = os.umask(0o022)
        try:
            result = backup_and_delete(plan, args)
        finally:
            os.umask(old_umask)
        assert_true(not result["failures"], f"apply failures: {result['failures']}")
        assert_true(result["backup_prune"]["deleted"] == 2, "apply should retain only the latest backup")
        assert_true(not delete_claude_path.exists(), "delete Claude transcript should be removed")
        assert_true(not delete_claude_path.with_suffix("").exists(), "Claude sidecar should be removed")
        assert_true(keep_claude_path.exists(), "kept Claude transcript should remain")
        assert_true(not delete_codex_path.exists(), "delete Codex transcript should be removed")
        assert_true(keep_codex_path.exists(), "kept Codex transcript should remain")
        assert_true(not pi_delete_path.exists(), "delete pi transcript should be removed")
        assert_true(not pi_mapped_delete_path.exists(), "mapped pi transcript should be removed")
        assert_true(not dsh_delete_path.exists(), "delete dsh session should be removed")
        assert_true(not codeg_delete_path.exists(), "delete CodeG session directory should be removed")
        assert_true(unrelated_empty_dir.exists(), "unrelated empty session directories should not be pruned")
        pruned_map = json.loads(pi_map_path.read_text(encoding="utf-8"))
        assert_true(pi_mapped_delete not in pruned_map["sessions"], "deleted pi session should be pruned from session-map")
        pi_map_backup = Path(result["pi_session_map_prune"]["backup"])
        assert_true(pi_map_backup.exists(), "pi session-map backup should exist")

        backup_dir = Path(result["backup_dir"])
        manifest_path = Path(result["manifest"])
        archive_path = Path(result["backup_archive"])
        result_path = backup_dir / "result.json"
        completion_path = backup_dir / "archive-complete.json"
        assert_true(manifest_path.exists(), "manifest should exist")
        assert_true(archive_path.exists(), "backup archive should exist")
        assert_true(backup_dir.stat().st_mode & 0o777 == 0o700, "backup directory should be mode 0700")
        for private_path in (manifest_path, archive_path, completion_path, result_path, pi_map_backup):
            assert_true(private_path.stat().st_mode & 0o777 == 0o600, f"{private_path.name} should be mode 0600")

        collision_root = home / "collision-test"
        first_collision_dir = allocate_backup_dir(collision_root, "fixed-stamp")
        second_collision_dir = allocate_backup_dir(collision_root, "fixed-stamp")
        assert_true(first_collision_dir.name == "fixed-stamp", "first backup should use the timestamp")
        assert_true(second_collision_dir.name == "fixed-stamp-001", "colliding backup should use a suffix")

        retention_root = home / "retention-test"
        for name in ("20260820-120000", "20260821-120000", "20260822-120000"):
            write_test_backup(retention_root, name)
        incomplete_backup = retention_root / "20260823-120000"
        incomplete_backup.mkdir()
        write_private_json(incomplete_backup / "manifest.json", {"created_at": "20260823-120000"})
        unknown_dir = retention_root / "manual-notes"
        unknown_dir.mkdir()
        external_backup = home / "external-backup"
        external_backup.mkdir()
        write_private_json(external_backup / "manifest.json", {"created_at": "external"})
        backup_symlink = retention_root / "20260819-120000"
        backup_symlink.symlink_to(external_backup, target_is_directory=True)
        retention_result = prune_backup_history(retention_root, keep=1)
        assert_true(retention_result["deleted"] == 2, "backup retention should delete all but the latest backup")
        assert_true(
            (retention_root / "20260822-120000").exists(),
            "backup retention should preserve the latest timestamped backup",
        )
        assert_true(incomplete_backup.exists(), "backup retention should preserve incomplete timestamped directories")
        assert_true(unknown_dir.exists(), "backup retention should preserve unknown directories")
        assert_true(backup_symlink.exists(), "backup retention should preserve directory symlinks")
        assert_true(external_backup.exists(), "backup retention should not follow directory symlinks")
        assert_true(not retention_result["failures"], "backup retention should not report failures")

        with tarfile.open(archive_path, "r:gz") as archive:
            names = set(archive.getnames())
        assert_true("manifest.json" in names, "archive should include manifest")
        assert_true(
            any(name.endswith(f"/{delete_claude_path.name}") for name in names),
            "archive should include deleted Claude transcript",
        )
        assert_true(
            any(name.endswith(f"/{delete_codex_path.name}") for name in names),
            "archive should include deleted Codex transcript",
        )

        return {
            "ok": True,
            "scanned": summarize(plan.scanned),
            "kept": summarize(plan.keep),
            "deleted": summarize(plan.delete),
            "backup_archive_entries": len(names),
        }


def build_parser() -> argparse.ArgumentParser:
    base = argparse.ArgumentParser(description=__doc__)
    sub = base.add_subparsers(dest="command", required=True)
    sub.add_parser("self-test", help="run deterministic tests against a temporary HOME")
    for name in ("scan", "plan", "apply"):
        p = sub.add_parser(name)
        p.add_argument("--home", default=str(Path.home()), help="home directory to scan")
        p.add_argument("--keep-recent-hours", type=non_negative_int, default=168)
        p.add_argument("--codex-keep-days", type=non_negative_int, default=7)
        p.add_argument("--cursor-keep-days", type=non_negative_int, default=7)
        p.add_argument(
            "--codeg-data-dir",
            default=os.environ.get("CODEG_DATA_DIR"),
            help="CodeG data root (default: CODEG_DATA_DIR or ~/Library/Application Support/codeg)",
        )
        p.add_argument("--items", action="store_true", help="include keep/delete item lists in JSON output")
        p.add_argument("--json", action="store_true", help="emit JSON")
        if name == "apply":
            p.add_argument("--backup-root", help="backup root directory")
    return base


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.command == "self-test":
        print(json.dumps(run_self_test(), ensure_ascii=False, indent=2))
        return 0
    plan = build_plan(args)
    if args.command == "scan":
        payload: dict[str, Any] = {
            "created_at": plan.created_at,
            "home": plan.home,
            "policy": plan.policy,
            "active_ids": plan.active_ids,
            "uncertainty_reasons": plan.uncertainty_reasons,
            "scanned": summarize(plan.scanned),
            "git_cleanup": plan.git_cleanup,
        }
        if args.items:
            payload["items"] = [asdict(item) for item in plan.scanned]
        print_payload(payload, args.json)
        return 0
    if args.command == "plan":
        print_payload(plan_to_json(plan, include_items=args.items), args.json)
        return 0
    if args.command == "apply":
        result = backup_and_delete(plan, args)
        if args.items:
            result["items"] = plan_to_json(plan, include_items=True)["items"]
        print_payload(result, args.json)
        return 1 if result["failures"] else 0
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
