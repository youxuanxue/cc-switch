#!/usr/bin/env python3
"""Freshness gate for xj-review preflight reuse.

The script is intentionally conservative. It only allows skipping the entry
preflight when a machine-checkable proof exists for the exact clean HEAD:

  - a local xj-review stamp recorded after a successful preflight for the same
    repo, HEAD, base ref SHA, and preflight fingerprint; or
  - a GitHub PR check named "preflight" that passed for the same HEAD.

It writes a materialized log to --log when fresh=true so the existing
pipeline.py parser can continue consuming one preflight artifact.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any


EXIT_OK = 0
EXIT_USAGE = 2
STAMP_VERSION = 1


class FreshError(Exception):
    """Usage or IO error."""


def _run(cmd: list[str], *, cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, check=False)
    except OSError as exc:
        return subprocess.CompletedProcess(cmd, 127, "", str(exc))


def _git(args: list[str], *, cwd: Path | None = None) -> str:
    proc = _run(["git", *args], cwd=cwd)
    if proc.returncode != 0:
        raise FreshError(proc.stderr.strip() or f"git {' '.join(args)} failed")
    return proc.stdout.strip()


def _repo_root() -> Path:
    return Path(_git(["rev-parse", "--show-toplevel"])).resolve()


def _repo_key(root: Path) -> str:
    return hashlib.sha256(str(root).encode("utf-8")).hexdigest()[:24]


def _stamp_dir() -> Path:
    root = Path(os.environ.get("XJ_REVIEW_PREFLIGHT_CACHE", tempfile.gettempdir()))
    path = root / "xj-review-preflight-fresh"
    path.mkdir(parents=True, exist_ok=True)
    return path


def _stamp_paths(root: Path) -> tuple[Path, Path]:
    key = _repo_key(root)
    return _stamp_dir() / f"{key}.json", _stamp_dir() / f"{key}.log"


def _clean_worktree(root: Path) -> tuple[bool, str]:
    unstaged = _run(["git", "diff", "--quiet"], cwd=root)
    if unstaged.returncode != 0:
        return False, "worktree has unstaged changes"
    staged = _run(["git", "diff", "--cached", "--quiet"], cwd=root)
    if staged.returncode != 0:
        return False, "index has staged changes"
    untracked = _run(["git", "ls-files", "--others", "--exclude-standard"], cwd=root)
    if untracked.returncode != 0:
        return False, "cannot inspect untracked files"
    if untracked.stdout.strip():
        return False, "worktree has untracked files"
    return True, "clean"


def _resolve_ref(root: Path, ref: str) -> str:
    return _git(["rev-parse", "--verify", ref], cwd=root)


def _file_hash(path: Path) -> str:
    if not path.exists():
        return "missing"
    h = hashlib.sha256()
    h.update(path.read_bytes())
    return h.hexdigest()


def _preflight_fingerprint(root: Path) -> str:
    """Hash versioned gate entrypoints that can change preflight semantics."""
    candidates = [
        root / "scripts" / "preflight.sh",
        root / "dev-rules" / "templates" / "preflight.sh",
    ]
    h = hashlib.sha256()
    for path in candidates:
        rel = str(path.relative_to(root))
        h.update(rel.encode("utf-8"))
        h.update(b"\0")
        h.update(_file_hash(path).encode("ascii"))
        h.update(b"\0")
    return h.hexdigest()


def _base_sha(root: Path, base: str) -> str:
    try:
        return _resolve_ref(root, base)
    except FreshError:
        return ""


def _proof_context(base: str) -> dict[str, Any]:
    root = _repo_root()
    head = _resolve_ref(root, "HEAD")
    clean, clean_reason = _clean_worktree(root)
    return {
        "repo_root": str(root),
        "head": head,
        "base": base,
        "base_sha": _base_sha(root, base),
        "preflight_fingerprint": _preflight_fingerprint(root),
        "clean": clean,
        "clean_reason": clean_reason,
    }


def _load_stamp(root: Path) -> dict[str, Any] | None:
    stamp_path, _ = _stamp_paths(root)
    if not stamp_path.exists():
        return None
    try:
        return json.loads(stamp_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None


def _stamp_matches(stamp: dict[str, Any], ctx: dict[str, Any]) -> tuple[bool, str]:
    if stamp.get("version") != STAMP_VERSION:
        return False, "local stamp version mismatch"
    for field in ("repo_root", "head", "base", "base_sha", "preflight_fingerprint"):
        if stamp.get(field) != ctx.get(field):
            return False, f"local stamp {field} mismatch"
    log_path = Path(str(stamp.get("log_path", "")))
    if not log_path.exists():
        return False, "local stamp log missing"
    return True, "local stamp matches"


def _materialize_local_log(stamp: dict[str, Any], target: Path) -> None:
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(Path(str(stamp["log_path"])), target)


def _write_synthetic_log(target: Path, payload: dict[str, Any]) -> None:
    target.parent.mkdir(parents=True, exist_ok=True)
    lines = [
        "=== xj-review: preflight freshness proof ===",
        "  ok: full preflight skipped by deterministic freshness proof",
    ]
    for key in ("source", "head", "base", "base_sha", "completed_at", "link"):
        val = payload.get(key)
        if val:
            lines.append(f"  {key}: {val}")
    target.write_text("\n".join(lines) + "\n", encoding="utf-8")


def _extract_pr_head(root: Path) -> tuple[str, str]:
    proc = _run(
        ["gh", "pr", "view", "--json", "headRefOid,number", "--jq", "."],
        cwd=root,
    )
    if proc.returncode != 0:
        return "", proc.stderr.strip() or "gh pr view failed"
    try:
        data = json.loads(proc.stdout)
    except json.JSONDecodeError:
        return "", "gh pr view returned non-json"
    return str(data.get("headRefOid") or ""), ""


def _github_preflight_proof(root: Path, head: str) -> tuple[dict[str, Any] | None, str]:
    pr_head, err = _extract_pr_head(root)
    if err:
        return None, err
    if pr_head != head:
        return None, "current HEAD is not the PR head"

    proc = _run(
        ["gh", "pr", "checks", "--json", "name,bucket,state,workflow,completedAt,link"],
        cwd=root,
    )
    if proc.returncode != 0:
        return None, proc.stderr.strip() or "gh pr checks failed"
    try:
        checks = json.loads(proc.stdout)
    except json.JSONDecodeError:
        return None, "gh pr checks returned non-json"
    if not isinstance(checks, list):
        return None, "gh pr checks returned unexpected shape"

    candidates = []
    for check in checks:
        name = str(check.get("name") or "")
        normalized = re.sub(r"\s+", " ", name.strip().lower())
        is_preflight = normalized == "preflight" or normalized.endswith(" / preflight")
        if is_preflight:
            candidates.append(check)
    if not candidates:
        return None, "no GitHub preflight check found"
    for check in candidates:
        if check.get("bucket") == "pass":
            return {
                "source": "github-check",
                "completed_at": check.get("completedAt") or "",
                "link": check.get("link") or "",
                "check_name": check.get("name") or "",
            }, "github preflight check passed"
    states = ", ".join(str(c.get("bucket") or c.get("state") or "?") for c in candidates)
    return None, f"GitHub preflight check not passing ({states})"


def _github_run_preflight_proof(root: Path, head: str) -> tuple[dict[str, Any] | None, str]:
    proc = _run(
        [
            "gh",
            "run",
            "list",
            "--commit",
            head,
            "--status",
            "success",
            "--limit",
            "20",
            "--json",
            "databaseId,headSha,workflowName,url,updatedAt",
        ],
        cwd=root,
    )
    if proc.returncode != 0:
        return None, proc.stderr.strip() or "gh run list failed"
    try:
        runs = json.loads(proc.stdout)
    except json.JSONDecodeError:
        return None, "gh run list returned non-json"
    if not isinstance(runs, list):
        return None, "gh run list returned unexpected shape"

    for run in runs:
        if str(run.get("headSha") or "") != head:
            continue
        run_id = str(run.get("databaseId") or "")
        if not run_id:
            continue
        view = _run(["gh", "run", "view", run_id, "--json", "jobs,url,updatedAt"], cwd=root)
        if view.returncode != 0:
            continue
        try:
            data = json.loads(view.stdout)
        except json.JSONDecodeError:
            continue
        jobs = data.get("jobs")
        if not isinstance(jobs, list):
            continue
        for job in jobs:
            normalized = re.sub(r"\s+", " ", str(job.get("name") or "").strip().lower())
            conclusion = str(job.get("conclusion") or "").lower()
            if (normalized == "preflight" or normalized.endswith(" / preflight")) and conclusion == "success":
                return {
                    "source": "github-run",
                    "completed_at": data.get("updatedAt") or run.get("updatedAt") or "",
                    "link": data.get("url") or run.get("url") or "",
                    "check_name": job.get("name") or "preflight",
                }, "GitHub workflow preflight job passed"
    return None, "no successful GitHub workflow preflight job found for HEAD"


def _emit(payload: dict[str, Any], *, as_json: bool) -> None:
    if as_json:
        print(json.dumps(payload, ensure_ascii=False, indent=2, sort_keys=True))
        return
    for key in ("fresh", "source", "reason", "head", "base", "log"):
        if key in payload:
            print(f"{key}={payload[key]}")


def cmd_check(args: argparse.Namespace) -> int:
    ctx = _proof_context(args.base)
    log_target = Path(args.log).expanduser()
    base_payload = {
        "verb": "check",
        "fresh": False,
        "source": "none",
        "reason": "",
        "head": ctx["head"],
        "base": ctx["base"],
        "base_sha": ctx["base_sha"],
        "log": str(log_target),
    }

    if not ctx["clean"]:
        base_payload["reason"] = ctx["clean_reason"]
        _emit(base_payload, as_json=args.json)
        return EXIT_OK
    if not ctx["base_sha"]:
        base_payload["reason"] = f"base ref not found: {args.base}"
        _emit(base_payload, as_json=args.json)
        return EXIT_OK

    stamp = _load_stamp(Path(ctx["repo_root"]))
    if stamp:
        ok, reason = _stamp_matches(stamp, ctx)
        if ok:
            _materialize_local_log(stamp, log_target)
            payload = {**base_payload, "fresh": True, "source": "local-stamp", "reason": reason}
            _emit(payload, as_json=args.json)
            return EXIT_OK
        base_payload["reason"] = reason
    else:
        base_payload["reason"] = "no local stamp"

    if not args.no_github:
        proof, reason = _github_preflight_proof(Path(ctx["repo_root"]), ctx["head"])
        if proof:
            payload = {
                **base_payload,
                **proof,
                "fresh": True,
                "reason": reason,
            }
            _write_synthetic_log(log_target, payload)
            _emit(payload, as_json=args.json)
            return EXIT_OK
        base_payload["reason"] = reason

        proof, reason = _github_run_preflight_proof(Path(ctx["repo_root"]), ctx["head"])
        if proof:
            payload = {
                **base_payload,
                **proof,
                "fresh": True,
                "reason": reason,
            }
            _write_synthetic_log(log_target, payload)
            _emit(payload, as_json=args.json)
            return EXIT_OK
        base_payload["reason"] = reason

    _emit(base_payload, as_json=args.json)
    return EXIT_OK


def cmd_record(args: argparse.Namespace) -> int:
    if args.status != 0:
        _emit(
            {
                "verb": "record",
                "recorded": False,
                "reason": f"preflight status was {args.status}",
            },
            as_json=args.json,
        )
        return EXIT_OK

    log = Path(args.log).expanduser()
    if not log.exists():
        raise FreshError(f"preflight log does not exist: {log}")
    text = log.read_text(encoding="utf-8", errors="replace")
    if re.search(r"^\s*FAIL:", text, re.MULTILINE):
        _emit(
            {"verb": "record", "recorded": False, "reason": "preflight log contains FAIL"},
            as_json=args.json,
        )
        return EXIT_OK

    ctx = _proof_context(args.base)
    if not ctx["clean"]:
        _emit(
            {"verb": "record", "recorded": False, "reason": ctx["clean_reason"]},
            as_json=args.json,
        )
        return EXIT_OK
    if not ctx["base_sha"]:
        _emit(
            {"verb": "record", "recorded": False, "reason": f"base ref not found: {args.base}"},
            as_json=args.json,
        )
        return EXIT_OK

    stamp_path, log_path = _stamp_paths(Path(ctx["repo_root"]))
    shutil.copyfile(log, log_path)
    stamp = {
        "version": STAMP_VERSION,
        **ctx,
        "recorded_at": int(time.time()),
        "log_path": str(log_path),
    }
    stamp_path.write_text(json.dumps(stamp, ensure_ascii=False, indent=2, sort_keys=True), encoding="utf-8")
    _emit(
        {
            "verb": "record",
            "recorded": True,
            "source": "local-stamp",
            "head": ctx["head"],
            "base": ctx["base"],
            "log": str(log_path),
        },
        as_json=args.json,
    )
    return EXIT_OK


def cmd_selftest(args: argparse.Namespace) -> int:
    old_cwd = Path.cwd()
    old_cache = os.environ.get("XJ_REVIEW_PREFLIGHT_CACHE")
    with tempfile.TemporaryDirectory(prefix="xj-review-fresh-test.") as td:
        scratch = Path(td)
        root = scratch / "repo"
        root.mkdir()
        cache = scratch / "cache"
        os.environ["XJ_REVIEW_PREFLIGHT_CACHE"] = str(cache)
        try:
            _run(["git", "init"], cwd=root)
            _run(["git", "config", "user.email", "test@example.invalid"], cwd=root)
            _run(["git", "config", "user.name", "Test User"], cwd=root)
            (root / "scripts").mkdir()
            (root / "dev-rules" / "templates").mkdir(parents=True)
            (root / "scripts" / "preflight.sh").write_text("#!/usr/bin/env bash\necho ok\n", encoding="utf-8")
            (root / "dev-rules" / "templates" / "preflight.sh").write_text("#!/usr/bin/env bash\necho template\n", encoding="utf-8")
            (root / "README.md").write_text("test\n", encoding="utf-8")
            _run(["git", "add", "."], cwd=root)
            commit = _run(["git", "commit", "-m", "initial"], cwd=root)
            if commit.returncode != 0:
                raise AssertionError(commit.stderr)
            os.chdir(root)

            check_log = scratch / "check.log"
            rc = cmd_check(argparse.Namespace(base="HEAD", log=str(check_log), json=True, no_github=True))
            if rc != 0 or check_log.exists():
                raise AssertionError("unstamped check should not be fresh")

            source_log = scratch / "preflight.log"
            source_log.write_text("=== preflight ===\n  ok: pass\n", encoding="utf-8")
            rc = cmd_record(argparse.Namespace(base="HEAD", log=str(source_log), status=0, json=True))
            if rc != 0:
                raise AssertionError("record failed")

            rc = cmd_check(argparse.Namespace(base="HEAD", log=str(check_log), json=True, no_github=True))
            if rc != 0 or "ok: pass" not in check_log.read_text(encoding="utf-8"):
                raise AssertionError("stamped check did not materialize log")

            (root / "README.md").write_text("dirty\n", encoding="utf-8")
            dirty_log = scratch / "dirty.log"
            rc = cmd_check(argparse.Namespace(base="HEAD", log=str(dirty_log), json=True, no_github=True))
            if rc != 0 or dirty_log.exists():
                raise AssertionError("dirty worktree should not be fresh")
        finally:
            os.chdir(old_cwd)
            if old_cache is None:
                os.environ.pop("XJ_REVIEW_PREFLIGHT_CACHE", None)
            else:
                os.environ["XJ_REVIEW_PREFLIGHT_CACHE"] = old_cache
    print("preflight_fresh selftest: PASS")
    return EXIT_OK


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="xj-review preflight freshness helper")
    sub = parser.add_subparsers(dest="cmd", required=True)

    check = sub.add_parser("check", help="decide whether entry preflight can be skipped")
    check.add_argument("--base", default="origin/main")
    check.add_argument("--log", default="/tmp/xj-review-preflight.txt")
    check.add_argument("--json", action="store_true")
    check.add_argument("--no-github", action="store_true", help="do not consult GitHub PR checks")
    check.set_defaults(func=cmd_check)

    record = sub.add_parser("record", help="record a successful full preflight for later reuse")
    record.add_argument("--base", default="origin/main")
    record.add_argument("--log", default="/tmp/xj-review-preflight.txt")
    record.add_argument("--status", type=int, default=0)
    record.add_argument("--json", action="store_true")
    record.set_defaults(func=cmd_record)

    selftest = sub.add_parser("selftest", help="run hermetic tests")
    selftest.set_defaults(func=cmd_selftest)
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return int(args.func(args))
    except FreshError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return EXIT_USAGE


if __name__ == "__main__":
    raise SystemExit(main())
