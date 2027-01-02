#!/usr/bin/env python3
"""Wait for all GitHub PR checks while binding to one exact head SHA."""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import time
from dataclasses import dataclass
from typing import Any, Callable


EXIT_GREEN = 0
EXIT_FAILED = 1
EXIT_ERROR = 2
EXIT_TIMEOUT = 3

HEX_SHA_RE = re.compile(r"^[0-9a-f]{7,40}$", re.IGNORECASE)

PASS_CONCLUSIONS = {"SUCCESS", "SKIPPED"}
PENDING_CHECK_STATUSES = {"EXPECTED", "IN_PROGRESS", "PENDING", "QUEUED", "REQUESTED", "WAITING"}
FAIL_CONCLUSIONS = {
    "ACTION_REQUIRED",
    "CANCELLED",
    "ERROR",
    "FAILURE",
    "NEUTRAL",
    "STALE",
    "STARTUP_FAILURE",
    "TIMED_OUT",
}


class WaitError(RuntimeError):
    pass


@dataclass(frozen=True)
class CheckState:
    name: str
    state: str
    detail: str
    url: str = ""


def _check_state(check: dict[str, Any]) -> CheckState:
    typename = str(check.get("__typename") or "")
    url = str(check.get("detailsUrl") or check.get("targetUrl") or "")
    if typename == "CheckRun" or "status" in check:
        name = str(check.get("name") or "unnamed-check")
        status = str(check.get("status") or "").upper()
        conclusion = str(check.get("conclusion") or "").upper()
        if status != "COMPLETED":
            return CheckState(name, "pending", status or "UNKNOWN", url)
        if conclusion in PASS_CONCLUSIONS:
            return CheckState(name, "pass", conclusion, url)
        if conclusion in FAIL_CONCLUSIONS:
            return CheckState(name, "fail", conclusion, url)
        raise WaitError(f"check {name!r} has unknown completed conclusion {conclusion!r}")

    if typename == "StatusContext" or "state" in check:
        name = str(check.get("context") or "unnamed-status")
        state = str(check.get("state") or "").upper()
        if state == "SUCCESS":
            return CheckState(name, "pass", state, url)
        if state in PENDING_CHECK_STATUSES:
            return CheckState(name, "pending", state, url)
        if state in FAIL_CONCLUSIONS:
            return CheckState(name, "fail", state, url)
        raise WaitError(f"status {name!r} has unknown state {state!r}")

    raise WaitError("statusCheckRollup contained an unknown check shape")


def classify_rollup(checks: list[dict[str, Any]], *, allow_no_checks: bool = False) -> dict[str, Any]:
    if not isinstance(checks, list):
        raise WaitError("statusCheckRollup is not a list")
    states = [_check_state(check) for check in checks]
    if not states and not allow_no_checks:
        return {
            "state": "pending",
            "passed": [],
            "pending": ["checks-not-registered"],
            "failed": [],
            "failed_details": [],
        }
    passed = [state.name for state in states if state.state == "pass"]
    pending = [state.name for state in states if state.state == "pending"]
    failed = [state.name for state in states if state.state == "fail"]
    failed_details = [
        {"name": s.name, "detail": s.detail, **({"url": s.url} if s.url else {})}
        for s in states
        if s.state == "fail"
    ]
    if pending:
        overall = "pending"
    elif failed:
        overall = "failure"
    else:
        overall = "green"
    return {
        "state": overall,
        "passed": passed,
        "pending": pending,
        "failed": failed,
        "failed_details": failed_details,
    }


def fetch_snapshot(pr: str, repo: str | None = None) -> dict[str, Any]:
    cmd = [
        "gh",
        "pr",
        "view",
        pr,
        "--json",
        "headRefOid,statusCheckRollup,baseRefName,mergeable,mergeStateStatus,isDraft",
    ]
    if repo:
        cmd.extend(["--repo", repo])
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    except OSError as exc:
        raise WaitError(f"cannot run gh: {exc}") from exc
    if proc.returncode != 0:
        raise WaitError(proc.stderr.strip() or "gh pr view failed")
    try:
        payload = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        raise WaitError(f"gh pr view returned invalid JSON: {exc}") from exc
    if not isinstance(payload, dict) or not payload.get("headRefOid"):
        raise WaitError("gh pr view omitted headRefOid")
    if "statusCheckRollup" not in payload:
        raise WaitError("gh pr view omitted statusCheckRollup")
    if payload["statusCheckRollup"] is None:
        payload["statusCheckRollup"] = []
    elif not isinstance(payload["statusCheckRollup"], list):
        raise WaitError("gh pr view returned invalid statusCheckRollup")
    return payload


def wait_for_pr(
    pr: str,
    *,
    repo: str | None = None,
    expected_head: str | None = None,
    timeout: float = 1800,
    interval: float = 5,
    allow_no_checks: bool = False,
    fetcher: Callable[[str, str | None], dict[str, Any]] = fetch_snapshot,
    sleeper: Callable[[float], None] = time.sleep,
    clock: Callable[[], float] = time.monotonic,
) -> tuple[int, dict[str, Any]]:
    if expected_head is not None and not HEX_SHA_RE.fullmatch(expected_head):
        raise WaitError(
            f"expected_head must be a 7-40 character hex SHA prefix, got {expected_head!r}"
        )
    started = clock()
    bound_head = expected_head
    head_bound = False
    while True:
        snapshot = fetcher(pr, repo)
        current_head = str(snapshot["headRefOid"])
        if bound_head is None:
            bound_head = current_head
            head_bound = True
        elif not head_bound:
            if not current_head.lower().startswith(bound_head.lower()):
                return EXIT_ERROR, {
                    "state": "head-changed",
                    "expected_head": bound_head,
                    "actual_head": current_head,
                }
            bound_head = current_head
            head_bound = True
        elif current_head.lower() != bound_head.lower():
            return EXIT_ERROR, {
                "state": "head-changed",
                "expected_head": bound_head,
                "actual_head": current_head,
            }

        result = classify_rollup(snapshot["statusCheckRollup"], allow_no_checks=allow_no_checks)
        result.update({"head": bound_head, "pr": pr})
        for src_key, dst_key in (
            ("baseRefName", "base_ref"),
            ("mergeable", "mergeable"),
            ("mergeStateStatus", "merge_state"),
            ("isDraft", "is_draft"),
        ):
            if src_key in snapshot and snapshot[src_key] is not None:
                result[dst_key] = snapshot[src_key]
        if result["state"] == "green":
            return EXIT_GREEN, result
        if result["state"] == "failure":
            return EXIT_FAILED, result
        elapsed = clock() - started
        if elapsed >= timeout:
            result["state"] = "timeout"
            result["timeout_seconds"] = timeout
            return EXIT_TIMEOUT, result
        sleeper(min(interval, max(0, timeout - elapsed)))


def _emit(result: dict[str, Any], *, as_json: bool) -> None:
    if as_json:
        print(json.dumps(result, indent=2, sort_keys=True))
        return
    for key in (
        "state",
        "pr",
        "head",
        "base_ref",
        "mergeable",
        "merge_state",
        "is_draft",
        "expected_head",
        "actual_head",
        "pending",
        "failed",
    ):
        if key in result:
            value = result[key]
            if isinstance(value, list):
                value = ",".join(value) or "none"
            print(f"{key}={value}")
    for item in result.get("failed_details") or []:
        suffix = f" ({item['url']})" if item.get("url") else ""
        print(f"failed_detail={item['name']}:{item['detail']}{suffix}")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="wait for GitHub PR checks on an exact head SHA")
    parser.add_argument("pr", help="PR number or URL")
    parser.add_argument("--repo", help="OWNER/REPO when not running inside the target repository")
    parser.add_argument(
        "--expected-head",
        help="fail if the PR is not or stops being this 7-40 char hex SHA (prefix or full)",
    )
    parser.add_argument("--timeout", type=float, default=1800, help="overall timeout in seconds")
    parser.add_argument("--interval", type=float, default=5, help="internal poll interval in seconds")
    parser.add_argument("--allow-no-checks", action="store_true", help="treat an empty rollup as green")
    parser.add_argument("--json", action="store_true")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.timeout < 0 or args.interval <= 0:
        print("timeout must be >= 0 and interval must be > 0", file=sys.stderr)
        return EXIT_ERROR
    try:
        code, result = wait_for_pr(
            args.pr,
            repo=args.repo,
            expected_head=args.expected_head,
            timeout=args.timeout,
            interval=args.interval,
            allow_no_checks=args.allow_no_checks,
        )
    except WaitError as exc:
        print(str(exc), file=sys.stderr)
        return EXIT_ERROR
    _emit(result, as_json=args.json)
    return code


if __name__ == "__main__":
    raise SystemExit(main())
