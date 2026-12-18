#!/usr/bin/env python3
"""Centralized upstream drift monitor for all active GitHub forks.

Runs from a single repository (e.g. cc-switch) on a schedule or manually:
- Discovers all non-archived fork repositories owned by `--owner` (public + private
  when authenticated with a PAT; falls back to the current repo when using a
  repo-scoped GITHUB_TOKEN).
- Checks upstream drift via GitHub Compare API (zero clone for in-sync forks).
- For forks that are behind their parent's default branch, optionally previews
  merge conflicts via `git merge-tree --write-tree` and creates/updates a single
  `[upstream-merge]` tracking issue in that fork.
- Automatically closes the tracking issue once the fork catches up.

This tool never merges, never pushes, never opens a PR, and never runs an agent.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Protocol

LABEL = "upstream-merge-needed"
TITLE_PREFIX = "[upstream-merge]"
COMMIT_LIMIT = 30
WORKFLOW_RELPATH = ".github/workflows/upstream-merge-notify.yml"


@dataclass
class ForkSpec:
    full_name: str
    default_branch: str
    parent_full_name: str
    parent_default_branch: str
    clone_url: str
    parent_clone_url: str
    private: bool = False
    has_issues: bool = True


@dataclass
class DriftReport:
    fork: ForkSpec
    behind_by: int
    ahead_by: int
    commits: list[str] = field(default_factory=list)
    conflict_files: list[str] = field(default_factory=list)
    conflict_preview_status: str = "skipped"  # clean | conflicts | unavailable | skipped
    open_merge_prs: list[dict[str, Any]] = field(default_factory=list)


class GitHubHost(Protocol):
    def list_forks(self, owner: str) -> list[ForkSpec]: ...
    def get_fork(self, full_name: str) -> ForkSpec | None: ...
    def compare_upstream(self, fork: ForkSpec) -> tuple[int, int, list[str]]: ...
    def list_open_merge_prs(self, full_name: str, base: str) -> list[dict[str, Any]]: ...
    def list_tracking_issues(self, full_name: str) -> list[dict[str, Any]]: ...
    def ensure_label(self, full_name: str) -> None: ...
    def create_issue(self, full_name: str, title: str, body: str) -> int: ...
    def update_issue(self, full_name: str, number: int, title: str, body: str) -> None: ...
    def close_issue(self, full_name: str, number: int, comment: str) -> None: ...


def _run(cmd: list[str], *, cwd: Path | None = None, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=env,
        text=True,
        capture_output=True,
        check=False,
    )


def _gh_json(args: list[str]) -> Any:
    res = _run(["gh", *args])
    if res.returncode != 0:
        raise RuntimeError(f"gh {' '.join(args)} failed: {res.stderr.strip() or res.stdout.strip()}")
    text = res.stdout.strip()
    return json.loads(text) if text else None


def _parse_fork_spec(repo: dict[str, Any]) -> ForkSpec | None:
    if not repo.get("fork") or repo.get("archived") or repo.get("disabled"):
        return None
    parent = repo.get("parent")
    if not isinstance(parent, dict) or not parent.get("full_name"):
        return None
    return ForkSpec(
        full_name=repo["full_name"],
        default_branch=repo.get("default_branch") or "main",
        parent_full_name=parent["full_name"],
        parent_default_branch=parent.get("default_branch") or "main",
        clone_url=repo.get("clone_url") or f"https://github.com/{repo['full_name']}.git",
        parent_clone_url=parent.get("clone_url") or f"https://github.com/{parent['full_name']}.git",
        private=bool(repo.get("private", False)),
        has_issues=bool(repo.get("has_issues", True)),
    )


class LiveGitHubHost:
    """GitHub CLI backed implementation."""

    def get_fork(self, full_name: str) -> ForkSpec | None:
        data = _gh_json(["api", f"repos/{full_name}"])
        return _parse_fork_spec(data) if isinstance(data, dict) else None

    def list_forks(self, owner: str) -> list[ForkSpec]:
        def _flatten(raw: Any) -> list[dict[str, Any]]:
            if not isinstance(raw, list):
                return []
            items: list[dict[str, Any]] = []
            for entry in raw:
                if isinstance(entry, list):
                    items.extend(r for r in entry if isinstance(r, dict))
                elif isinstance(entry, dict):
                    items.append(entry)
            return items

        candidates: list[dict[str, Any]] = []
        # Try authenticated user/repos first so private forks are included when PAT is used.
        try:
            raw = _gh_json(["api", "--paginate", "--slurp", "user/repos?affiliation=owner&per_page=100"])
            candidates = [
                r for r in _flatten(raw)
                if r.get("owner", {}).get("login", "").lower() == owner.lower()
            ]
        except RuntimeError:
            # Repo-scoped GITHUB_TOKEN cannot read /user/repos; fall back to public owner list
            # or the single current repository.
            current_repo = os.environ.get("GITHUB_REPOSITORY", "").strip()
            if current_repo:
                spec = self.get_fork(current_repo)
                return [spec] if spec else []
            raw = _gh_json(["api", "--paginate", "--slurp", f"users/{owner}/repos?type=owner&per_page=100"])
            candidates = _flatten(raw)

        forks: list[ForkSpec] = []
        for repo in candidates:
            if not repo.get("fork") or repo.get("archived") or repo.get("disabled"):
                continue
            # List endpoint omits `parent`; fetch full repo metadata for forks only.
            spec = self.get_fork(repo["full_name"])
            if spec:
                forks.append(spec)
        return sorted(forks, key=lambda f: f.full_name.lower())

    def compare_upstream(self, fork: ForkSpec) -> tuple[int, int, list[str]]:
        parent_owner = fork.parent_full_name.split("/", 1)[0]
        head_ref = f"{parent_owner}:{fork.parent_default_branch}"
        data = _gh_json([
            "api",
            f"repos/{fork.full_name}/compare/{fork.default_branch}...{head_ref}",
        ])
        behind_by = int(data.get("ahead_by", 0))
        ahead_by = int(data.get("behind_by", 0))
        commits: list[str] = []
        for item in (data.get("commits") or [])[:COMMIT_LIMIT]:
            sha = str(item.get("sha", ""))[:7]
            msg = str((item.get("commit") or {}).get("message", "")).splitlines()[0]
            if sha:
                commits.append(f"{sha} {msg}".strip())
        return behind_by, ahead_by, commits

    def list_open_merge_prs(self, full_name: str, base: str) -> list[dict[str, Any]]:
        try:
            prs = _gh_json([
                "pr", "list",
                "--repo", full_name,
                "--state", "open",
                "--base", base,
                "--json", "number,title,url,headRefName",
            ])
        except RuntimeError:
            return []
        if not isinstance(prs, list):
            return []
        return [
            pr for pr in prs
            if isinstance(pr, dict) and str(pr.get("headRefName", "")).startswith("merge/upstream-")
        ]

    def list_tracking_issues(self, full_name: str) -> list[dict[str, Any]]:
        issues = _gh_json([
            "issue", "list",
            "--repo", full_name,
            "--state", "open",
            "--search", f'"{TITLE_PREFIX}" in:title',
            "--json", "number,title,url",
        ])
        if not isinstance(issues, list):
            return []
        return [
            i for i in issues
            if isinstance(i, dict) and str(i.get("title", "")).startswith(TITLE_PREFIX)
        ]

    def ensure_label(self, full_name: str) -> None:
        _run([
            "gh", "label", "create", LABEL,
            "--repo", full_name,
            "--color", "D93F0B",
            "--description", "Fork is behind upstream default branch",
            "--force",
        ])

    def create_issue(self, full_name: str, title: str, body: str) -> int:
        self.ensure_label(full_name)
        res = _run([
            "gh", "issue", "create",
            "--repo", full_name,
            "--title", title,
            "--body", body,
            "--label", LABEL,
        ])
        if res.returncode != 0:
            # Retry without label in case token lacks label permissions.
            res = _run([
                "gh", "issue", "create",
                "--repo", full_name,
                "--title", title,
                "--body", body,
            ])
        if res.returncode != 0:
            raise RuntimeError(f"issue create failed for {full_name}: {res.stderr.strip()}")
        url = res.stdout.strip().splitlines()[-1]
        return int(url.rstrip("/").split("/")[-1])

    def update_issue(self, full_name: str, number: int, title: str, body: str) -> None:
        res = _run([
            "gh", "issue", "edit", str(number),
            "--repo", full_name,
            "--title", title,
            "--body", body,
        ])
        if res.returncode != 0:
            raise RuntimeError(f"issue edit #{number} failed for {full_name}: {res.stderr.strip()}")

    def close_issue(self, full_name: str, number: int, comment: str) -> None:
        res = _run([
            "gh", "issue", "close", str(number),
            "--repo", full_name,
            "--comment", comment,
        ])
        if res.returncode != 0:
            raise RuntimeError(f"issue close #{number} failed for {full_name}: {res.stderr.strip()}")


def preview_merge_conflicts(fork: ForkSpec) -> tuple[str, list[str]]:
    """Best-effort `git merge-tree --write-tree` conflict preview in a temp bare repo."""
    token = os.environ.get("GH_TOKEN", "").strip()
    env = {**os.environ, "GIT_TERMINAL_PROMPT": "0"}
    git_auth = (
        ["-c", "credential.helper=!f() { echo username=x-access-token; echo password=\"$GH_TOKEN\"; }; f"]
        if token
        else []
    )

    with tempfile.TemporaryDirectory(prefix="fork-sweep-") as tmp:
        repo_dir = Path(tmp)
        if _run(["git", "init", "--bare", "--quiet"], cwd=repo_dir, env=env).returncode != 0:
            return "unavailable", []
        f1 = _run(
            ["git", *git_auth, "fetch", "--quiet", "--filter=blob:none", fork.clone_url, f"{fork.default_branch}:refs/heads/fork"],
            cwd=repo_dir,
            env=env,
        )
        f2 = _run(
            ["git", *git_auth, "fetch", "--quiet", "--filter=blob:none", fork.parent_clone_url, f"{fork.parent_default_branch}:refs/heads/upstream"],
            cwd=repo_dir,
            env=env,
        )
        if f1.returncode != 0 or f2.returncode != 0:
            return "unavailable", []
        mt = _run(
            ["git", "merge-tree", "--write-tree", "--name-only", "--no-messages", "refs/heads/fork", "refs/heads/upstream"],
            cwd=repo_dir,
            env=env,
        )
        if mt.returncode == 0:
            return "clean", []
        if mt.returncode == 1:
            lines = [line.strip() for line in mt.stdout.splitlines() if line.strip()]
            # First line is the merged tree OID; remaining lines are conflicted paths.
            conflicts = sorted(set(lines[1:])) if len(lines) > 1 else []
            return "conflicts", conflicts
        return "unavailable", []


def render_issue(report: DriftReport, run_url: str = "") -> tuple[str, str]:
    fork = report.fork
    title = (
        f"{TITLE_PREFIX} {fork.full_name} is {report.behind_by} "
        f"commit{'s' if report.behind_by != 1 else ''} behind {fork.parent_full_name}"
    )
    lines = [
        f"`{fork.full_name}` (`{fork.default_branch}`) is **{report.behind_by}** "
        f"commit(s) behind `{fork.parent_full_name}` (`{fork.parent_default_branch}`) "
        f"and **{report.ahead_by}** commit(s) ahead.",
        "",
    ]

    if report.conflict_preview_status == "clean":
        lines.append("- **Merge-tree preview**: clean (no text conflicts; still verify fork invariants).")
    elif report.conflict_preview_status == "conflicts":
        lines.append(f"- **Merge-tree preview**: {len(report.conflict_files)} conflicted file(s):")
        for path in report.conflict_files[:25]:
            lines.append(f"  - `{path}`")
        if len(report.conflict_files) > 25:
            lines.append(f"  - …and {len(report.conflict_files) - 25} more")
    elif report.conflict_preview_status == "unavailable":
        lines.append("- **Merge-tree preview**: unavailable in CI (run `upstream-merge` audit locally).")

    if report.open_merge_prs:
        lines.extend(["", "### Open `merge/upstream-*` PRs"])
        for pr in report.open_merge_prs:
            lines.append(f"- #{pr['number']} [{pr['title']}]({pr['url']}) (`{pr['headRefName']}`)")

    if report.commits:
        lines.extend(["", f"### Upstream Commits (showing up to {COMMIT_LIMIT})"])
        for commit in report.commits:
            lines.append(f"- `{commit}`")

    lines.extend([
        "",
        "### Recommended Next Steps",
        "1. Follow `~/.cc-switch/skills/upstream-merge/SKILL.md` in an isolated worktree.",
        "2. Run `bash scripts/preflight.sh` (or `.cc-switch/governance/templates/preflight.sh`) before pushing.",
        "3. Open a `merge/upstream-YYYY-MM-DD` PR and review fork invariants before merging.",
        "",
        "> Auto-generated by centralized `youxuanxue/cc-switch` fork sweep. Never merges or opens PRs automatically.",
    ])
    if run_url:
        lines.append(f"> Workflow run: {run_url}")

    return title, "\n".join(lines) + "\n"


def parse_excludes(raw: str) -> set[str]:
    return {item.strip().lower() for item in raw.split(",") if item.strip()}


def is_excluded(fork: ForkSpec, excludes: set[str]) -> bool:
    short = fork.full_name.split("/", 1)[-1].lower()
    return fork.full_name.lower() in excludes or short in excludes


def process_fork(
    host: GitHubHost,
    fork: ForkSpec,
    *,
    dry_run: bool = False,
    preview_conflicts: bool = True,
    run_url: str = "",
) -> str:
    if not fork.has_issues:
        return "skip (issues disabled)"

    behind_by, ahead_by, commits = host.compare_upstream(fork)
    existing = host.list_tracking_issues(fork.full_name)

    if behind_by == 0:
        if existing:
            for issue in existing:
                if not dry_run:
                    host.close_issue(
                        fork.full_name,
                        int(issue["number"]),
                        f"`{fork.default_branch}` is now up to date with `{fork.parent_full_name}:{fork.parent_default_branch}`. Closing tracking issue.",
                    )
            return f"closed ({len(existing)})"
        return "in-sync"

    status = "skipped"
    conflicts: list[str] = []
    if preview_conflicts:
        status, conflicts = preview_merge_conflicts(fork)

    open_prs = host.list_open_merge_prs(fork.full_name, fork.default_branch)
    report = DriftReport(
        fork=fork,
        behind_by=behind_by,
        ahead_by=ahead_by,
        commits=commits,
        conflict_files=conflicts,
        conflict_preview_status=status,
        open_merge_prs=open_prs,
    )
    title, body = render_issue(report, run_url=run_url)

    if dry_run:
        return f"dry-run behind={behind_by} conflicts={len(conflicts)} existing={len(existing)}"

    if existing:
        primary = int(existing[0]["number"])
        host.update_issue(fork.full_name, primary, title, body)
        for duplicate in existing[1:]:
            host.close_issue(
                fork.full_name,
                int(duplicate["number"]),
                f"Duplicate tracking issue superseded by #{primary}.",
            )
        return f"updated #{primary} (behind={behind_by})"

    created = host.create_issue(fork.full_name, title, body)
    return f"created #{created} (behind={behind_by})"


def run_selftest() -> int:
    class FakeHost:
        def __init__(self) -> None:
            self.issues: dict[str, list[dict[str, Any]]] = {}
            self.behind: dict[str, int] = {}
            self.actions: list[tuple[str, str, int]] = []

        def list_forks(self, owner: str) -> list[ForkSpec]:
            return []

        def get_fork(self, full_name: str) -> ForkSpec | None:
            return None

        def compare_upstream(self, fork: ForkSpec) -> tuple[int, int, list[str]]:
            n = self.behind.get(fork.full_name, 0)
            commits = [f"abc000{i} upstream commit {i}" for i in range(n)]
            return n, 2, commits

        def list_open_merge_prs(self, full_name: str, base: str) -> list[dict[str, Any]]:
            return []

        def list_tracking_issues(self, full_name: str) -> list[dict[str, Any]]:
            return list(self.issues.get(full_name, []))

        def ensure_label(self, full_name: str) -> None:
            pass

        def create_issue(self, full_name: str, title: str, body: str) -> int:
            num = len(self.issues.get(full_name, [])) + 1
            self.issues.setdefault(full_name, []).append({"number": num, "title": title, "body": body})
            self.actions.append(("create", full_name, num))
            return num

        def update_issue(self, full_name: str, number: int, title: str, body: str) -> None:
            for item in self.issues.get(full_name, []):
                if item["number"] == number:
                    item["title"] = title
                    item["body"] = body
            self.actions.append(("update", full_name, number))

        def close_issue(self, full_name: str, number: int, comment: str) -> None:
            self.issues[full_name] = [i for i in self.issues.get(full_name, []) if i["number"] != number]
            self.actions.append(("close", full_name, number))

    fork = ForkSpec(
        full_name="example/demo-fork",
        default_branch="main",
        parent_full_name="upstream/demo",
        parent_default_branch="main",
        clone_url="https://github.com/example/demo-fork.git",
        parent_clone_url="https://github.com/upstream/demo.git",
    )
    host = FakeHost()

    # 1. In sync -> no-op
    host.behind[fork.full_name] = 0
    assert process_fork(host, fork, preview_conflicts=False) == "in-sync"
    assert host.actions == []

    # 2. Behind -> creates tracking issue with new cc-switch skill path
    host.behind[fork.full_name] = 3
    res = process_fork(host, fork, preview_conflicts=False)
    assert res == "created #1 (behind=3)", res
    body = host.issues[fork.full_name][0]["body"]
    assert "~/.cc-switch/skills/upstream-merge/SKILL.md" in body
    assert "dev-rules" not in body

    # 3. Still behind -> updates existing issue rather than opening duplicate
    host.behind[fork.full_name] = 5
    res = process_fork(host, fork, preview_conflicts=False)
    assert res == "updated #1 (behind=5)", res
    assert len(host.issues[fork.full_name]) == 1

    # 4. Caught up -> closes tracking issue
    host.behind[fork.full_name] = 0
    res = process_fork(host, fork, preview_conflicts=False)
    assert res == "closed (1)", res
    assert host.issues[fork.full_name] == []

    # 5. Exclude filter matches both short and full names
    assert is_excluded(fork, parse_excludes("demo-fork"))
    assert is_excluded(fork, parse_excludes("example/demo-fork"))
    assert not is_excluded(fork, parse_excludes("other-repo"))

    # 6. Fork with issues disabled is skipped cleanly without failing
    no_issues_fork = ForkSpec(
        full_name="example/no-issues-fork",
        default_branch="main",
        parent_full_name="upstream/demo",
        parent_default_branch="main",
        clone_url="https://github.com/example/no-issues-fork.git",
        parent_clone_url="https://github.com/upstream/demo.git",
        has_issues=False,
    )
    assert process_fork(host, no_issues_fork, preview_conflicts=False) == "skip (issues disabled)"

    # 7. Workflow file sanity check (no direct ${{ inputs.* }} injection in run block)
    wf = Path(__file__).resolve().parents[2] / WORKFLOW_RELPATH
    wf_text = wf.read_text(encoding="utf-8")
    assert "sweep-forks.py" in wf_text
    assert "INPUT_REPO" in wf_text
    assert 'args=(--repo "${{' not in wf_text
    assert "git merge --no-ff" not in wf_text
    assert "dev-rules" not in wf_text

    print("sweep-forks selftest: PASS (7/7)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Centralized upstream drift monitor for GitHub forks.")
    parser.add_argument("--owner", help="GitHub owner whose active forks will be swept.")
    parser.add_argument("--repo", help="Check a single fork repository (owner/name).")
    parser.add_argument("--exclude", default=os.environ.get("FORK_SWEEP_EXCLUDE", ""), help="Comma-separated forks to skip.")
    parser.add_argument("--dry-run", action="store_true", help="Report drift without mutating GitHub issues.")
    parser.add_argument("--no-conflict-preview", action="store_true", help="Skip git merge-tree conflict preview.")
    parser.add_argument("--selftest", action="store_true", help="Run offline unit self-tests.")
    args = parser.parse_args(argv)

    if args.selftest:
        return run_selftest()

    host = LiveGitHubHost()
    excludes = parse_excludes(args.exclude)
    run_url = os.environ.get("RUN_URL", "")

    if args.repo:
        spec = host.get_fork(args.repo)
        if not spec:
            print(f"skip: {args.repo} is not an active fork", file=sys.stderr)
            return 0
        forks = [spec]
    else:
        owner = args.owner or os.environ.get("GITHUB_REPOSITORY_OWNER", "")
        if not owner:
            print("error: --owner or --repo is required", file=sys.stderr)
            return 2
        forks = [f for f in host.list_forks(owner) if not is_excluded(f, excludes)]

    failures = 0
    for fork in forks:
        try:
            outcome = process_fork(
                host,
                fork,
                dry_run=args.dry_run,
                preview_conflicts=not args.no_conflict_preview,
                run_url=run_url,
            )
            print(f"{fork.full_name} <- {fork.parent_full_name}: {outcome}")
        except Exception as exc:  # noqa: BLE001
            failures += 1
            print(f"ERROR {fork.full_name}: {exc}", file=sys.stderr)

    print(f"Swept {len(forks)} fork(s), {failures} failure(s).")
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
