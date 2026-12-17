from __future__ import annotations

import importlib.util
import json
import sys
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("ci_wait", ROOT / "scripts" / "ci_wait.py")
assert SPEC and SPEC.loader
ci_wait = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = ci_wait
SPEC.loader.exec_module(ci_wait)
FIXTURES = Path(__file__).parent / "fixtures"


def fixture(name: str) -> dict:
    return json.loads((FIXTURES / f"{name}.json").read_text(encoding="utf-8"))


class CiWaitTests(unittest.TestCase):
    def test_rollup_classification(self) -> None:
        self.assertEqual(ci_wait.classify_rollup(fixture("success")["statusCheckRollup"])["state"], "green")
        self.assertEqual(ci_wait.classify_rollup(fixture("pending")["statusCheckRollup"])["state"], "pending")
        failure = ci_wait.classify_rollup(fixture("failure")["statusCheckRollup"])
        self.assertEqual(failure["state"], "failure")
        self.assertEqual(failure["failed"], ["preflight"])

    def test_waits_for_same_head_until_green(self) -> None:
        snapshots = iter([fixture("pending"), fixture("success")])
        code, result = ci_wait.wait_for_pr(
            "87",
            fetcher=lambda _pr, _repo: next(snapshots),
            sleeper=lambda _seconds: None,
            clock=lambda: 0,
        )
        self.assertEqual(code, ci_wait.EXIT_GREEN)
        self.assertEqual(result["head"], fixture("success")["headRefOid"])

    def test_head_change_is_error(self) -> None:
        changed = fixture("success")
        changed["headRefOid"] = "2222222222222222222222222222222222222222"
        snapshots = iter([fixture("pending"), changed])
        code, result = ci_wait.wait_for_pr(
            "87",
            fetcher=lambda _pr, _repo: next(snapshots),
            sleeper=lambda _seconds: None,
            clock=lambda: 0,
        )
        self.assertEqual(code, ci_wait.EXIT_ERROR)
        self.assertEqual(result["state"], "head-changed")

    def test_pending_times_out(self) -> None:
        times = iter([0, 5])
        code, result = ci_wait.wait_for_pr(
            "87",
            timeout=5,
            fetcher=lambda _pr, _repo: fixture("pending"),
            sleeper=lambda _seconds: None,
            clock=lambda: next(times),
        )
        self.assertEqual(code, ci_wait.EXIT_TIMEOUT)
        self.assertEqual(result["state"], "timeout")

    def test_empty_rollup_requires_explicit_opt_in(self) -> None:
        self.assertEqual(ci_wait.classify_rollup([])["state"], "pending")
        self.assertEqual(ci_wait.classify_rollup([], allow_no_checks=True)["state"], "green")


if __name__ == "__main__":
    unittest.main()
