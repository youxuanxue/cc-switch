#!/usr/bin/env python3
"""Isolated positive and negative self-tests for scripts/check-platform-content.py."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def run_checker(checker: Path, platform: Path, cwd: Path, expected: int = 0,
                with_self_contained: bool = False) -> subprocess.CompletedProcess:
    cwd.mkdir(parents=True, exist_ok=True)
    home = cwd / "home"
    home.mkdir(exist_ok=True)
    blocked_marker = cwd / "blocked-tool-invoked"
    blocked = cwd / "blocked-bin"
    blocked.mkdir(exist_ok=True)
    for tool in ("git", "curl", "wget"):
        stub = blocked / tool
        stub.write_text(f"#!/bin/sh\ntouch '{blocked_marker}'\nexit 97\n", encoding="utf-8")
        stub.chmod(0o755)
    env = dict(os.environ)
    env.update({
        "HOME": str(home),
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_TERMINAL_PROMPT": "0",
        "GIT_ALLOW_PROTOCOL": "",
        "PYTHONDONTWRITEBYTECODE": "1",
        "HTTP_PROXY": "http://127.0.0.1:9",
        "HTTPS_PROXY": "http://127.0.0.1:9",
        "ALL_PROXY": "http://127.0.0.1:9",
        "NO_PROXY": "",
        "PATH": str(blocked) + os.pathsep + os.environ.get("PATH", ""),
    })
    command = [sys.executable, "-I", "-B", str(checker), "--platform", str(platform)]
    if with_self_contained:
        command.append("--self-contained")
    result = subprocess.run(command, cwd=cwd, env=env, capture_output=True, timeout=60, check=False)
    if result.returncode != expected:
        raise RuntimeError(
            f"checker exit {result.returncode}, expected {expected}\n"
            f"stdout={result.stdout.decode(errors='replace')}\n"
            f"stderr={result.stderr.decode(errors='replace')}"
        )
    if list(home.iterdir()):
        raise RuntimeError("isolated HOME was modified")
    if blocked_marker.exists():
        raise RuntimeError("offline checker invoked a Git/network tool")
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", type=Path, default=Path("platform"))
    parser.add_argument("--checker", type=Path,
                        default=Path(__file__).with_name("check-platform-content.py"))
    parser.add_argument("--self-contained", action="store_true",
                        help="accepted for CLI compatibility (tests are always offline)")
    args = parser.parse_args()
    checker = args.checker.resolve(strict=True)
    baseline = args.platform.resolve(strict=True)
    checks: list[str] = []

    with tempfile.TemporaryDirectory(prefix="platform-content-test-") as temp:
        lab = Path(temp)

        # Positive checks on real platform/ (with and without --self-contained).
        res = run_checker(checker, baseline, lab / "positive")
        report = json.loads(res.stdout)
        assert report["status"] == "ok"
        assert report["file_count"] > 0
        assert report["catalog_skills"] >= 4
        assert report["governance_rules"] >= 1
        assert report["governance_version"]
        checks.append("real-platform-passes")

        compat = run_checker(checker, baseline, lab / "positive-compat", with_self_contained=True)
        assert json.loads(compat.stdout)["status"] == "ok"
        checks.append("self-contained-flag-compat")

        def fixture(name: str) -> tuple[Path, Path]:
            case = lab / name
            target = case / "platform"
            shutil.copytree(baseline, target)
            return case, target

        def reject(name: str, mutate, reason: str) -> None:
            case, target = fixture(name)
            mutate(target)
            result = run_checker(checker, target, case, expected=1)
            stderr = result.stderr.decode(errors="replace")
            assert reason in stderr, f"{name}: expected {reason!r} in stderr, got: {stderr}"
            checks.append(name)

        def accept(name: str, mutate) -> None:
            case, target = fixture(name)
            mutate(target)
            result = run_checker(checker, target, case, expected=0)
            assert json.loads(result.stdout)["status"] == "ok"
            checks.append(name)

        # Allowed public-repo documentation examples must pass.
        def add_safe_examples(root: Path) -> None:
            path = root / "catalog/spec-pack/SKILL.md"
            path.write_text(
                path.read_text(encoding="utf-8")
                + "\n/Users/example/work /home/example/work -Users-example-work "
                  "192.0.2.10 127.0.0.1 user@example.com bot@users.noreply.github.com\n",
                encoding="utf-8",
            )

        accept("safe-doc-examples-accepted", add_safe_examples)

        # Symlink & bytecode artifacts.
        outside = lab / "outside.txt"
        outside.write_text("outside\n", encoding="utf-8")

        def symlink_file(root: Path) -> None:
            path = root / "catalog/upstream-merge/SKILL.md"
            path.unlink()
            path.symlink_to(outside)

        reject("symlink-rejected", symlink_file, "symlink rejected")

        def pycache_artifact(root: Path) -> None:
            cache = root / "governance/scripts/__pycache__"
            cache.mkdir(parents=True)
            (cache / "preflight_common.cpython-312.pyc").write_bytes(b"\x00\x00")

        reject("pycache-rejected", pycache_artifact, "python bytecode artifact rejected")

        # Catalog & SKILL.md integrity.
        reject("missing-skill-dir-rejected",
               lambda r: shutil.rmtree(r / "catalog/upstream-merge"),
               "missing skill directory")

        reject("missing-skill-md-rejected",
               lambda r: (r / "catalog/upstream-merge/SKILL.md").unlink(),
               "missing SKILL.md")

        def overlong_description(root: Path) -> None:
            path = root / "catalog/xj-review/SKILL.md"
            path.write_text(
                f"---\nname: xj-review\ndescription: {'x' * 1025}\n---\nbody\n",
                encoding="utf-8",
            )

        reject("overlong-skill-description-rejected", overlong_description, "1024-char limit")

        def name_mismatch(root: Path) -> None:
            path = root / "catalog/xj-review/SKILL.md"
            path.write_text("---\nname: other-skill\ndescription: ok\n---\nbody\n", encoding="utf-8")

        reject("skill-name-mismatch-rejected", name_mismatch, "frontmatter name mismatch")

        def bad_catalog_schema(root: Path) -> None:
            path = root / "catalog/skills.yaml"
            path.write_text(path.read_text(encoding="utf-8").replace("schema: 1", "schema: 2", 1),
                            encoding="utf-8")

        reject("invalid-catalog-schema-rejected", bad_catalog_schema, "unsupported or duplicate catalog schema")

        # Public-repo privacy & forbidden filenames.
        def inject(root: Path, payload: str) -> None:
            path = root / "catalog/spec-pack/SKILL.md"
            path.write_text(path.read_text(encoding="utf-8") + f"\n{payload}\n", encoding="utf-8")

        reject("personal-macos-home-rejected", lambda r: inject(r, "path=/Users/alice/work"),
               "personal home path present")
        reject("personal-linux-home-rejected", lambda r: inject(r, "path=/home/alice/work"),
               "personal home path present")
        reject("encoded-home-path-rejected", lambda r: inject(r, "session=-Users-alice-work"),
               "encoded personal home path present")
        reject("private-ipv4-rejected", lambda r: inject(r, "host=10.0.0.1"),
               "private network address present")
        reject("non-example-email-rejected", lambda r: inject(r, "contact=alice@corp.com"),
               "non-example e-mail address present")

        def forbidden_file(root: Path) -> None:
            (root / "governance/scripts/sync.sh").write_text("#!/bin/sh\n", encoding="utf-8")

        reject("forbidden-filename-rejected", forbidden_file, "forbidden path present")

        def skill_reflect_dir(root: Path) -> None:
            d = root / "catalog/skill-reflect-legacy"
            d.mkdir(parents=True)
            (d / "SKILL.md").write_text("legacy\n", encoding="utf-8")

        reject("skill-reflect-rejected", skill_reflect_dir, "skill-reflect path present")

        # Governance & NOTICE checks.
        def bad_governance_schema(root: Path) -> None:
            (root / "governance/governance.json").write_text(
                json.dumps({"schema": "platform-governance-v1", "version": "2026-12-30"}) + "\n",
                encoding="utf-8",
            )

        reject("invalid-governance-schema-rejected", bad_governance_schema, "invalid governance schema")

        def empty_governance_version(root: Path) -> None:
            (root / "governance/governance.json").write_text(
                json.dumps({"schema": "platform-governance-v2", "version": ""}) + "\n",
                encoding="utf-8",
            )

        reject("empty-governance-version-rejected", empty_governance_version, "invalid governance version")

        reject("non-executable-preflight-rejected",
               lambda r: (r / "governance/templates/preflight.sh").chmod(0o644),
               "not executable")

        reject("missing-notice-rejected",
               lambda r: (r / "catalog/spec-pack/NOTICE").unlink(),
               "missing required NOTICE")

    print(json.dumps({"status": "ok", "checks": checks, "check_count": len(checks)},
                     indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (AssertionError, OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        print(f"platform-content-test: FAIL: {error}", file=sys.stderr)
        sys.exit(1)
