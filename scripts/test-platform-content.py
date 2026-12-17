#!/usr/bin/env python3
"""Isolated offline/rebuild positive and tamper tests for platform content."""
from __future__ import annotations

import argparse
import errno
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def import_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run_checker(checker: Path, platform: Path, args: argparse.Namespace,
                cwd: Path, expected: int = 0, offline: bool = False,
                explicit: bool = True) -> subprocess.CompletedProcess:
    cwd.mkdir(parents=True, exist_ok=True)
    home = cwd / "home"
    home.mkdir(exist_ok=True)
    env = dict(os.environ)
    env.update({"HOME": str(home), "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0",
                "GIT_ALLOW_PROTOCOL": "", "PYTHONDONTWRITEBYTECODE": "1",
                "HTTP_PROXY": "http://127.0.0.1:9", "HTTPS_PROXY": "http://127.0.0.1:9",
                "ALL_PROXY": "http://127.0.0.1:9", "NO_PROXY": ""})
    command = [sys.executable, "-I", "-B", str(checker), "--platform", str(platform)]
    blocked_marker = cwd / "blocked-tool-invoked"
    if offline:
        blocked = cwd / "blocked-bin"
        blocked.mkdir(exist_ok=True)
        for tool in ("git", "curl", "wget"):
            path = blocked / tool
            path.write_text(f"#!/bin/sh\ntouch '{blocked_marker}'\nexit 97\n", encoding="utf-8")
            path.chmod(0o755)
        env["PATH"] = str(blocked) + os.pathsep + os.environ.get("PATH", "")
        if explicit:
            command.append("--self-contained")
    else:
        command.extend(["--builder", str(args.builder), "--skills", str(args.skills),
                        "--rules", str(args.rules), "--infra", str(args.infra)])
    result = subprocess.run(command, cwd=cwd, env=env, capture_output=True,
                            timeout=300, check=False)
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
    parser.add_argument("--self-contained", action="store_true",
                        help="test the committed release without any authoring checkout")
    parser.add_argument("--skills", type=Path)
    parser.add_argument("--rules", type=Path)
    parser.add_argument("--infra", type=Path)
    parser.add_argument("--builder", type=Path,
                        default=Path(__file__).with_name("build-platform-release.py"))
    parser.add_argument("--checker", type=Path,
                        default=Path(__file__).with_name("check-platform-content.py"))
    args = parser.parse_args()
    supplied = [args.skills, args.rules, args.infra]
    if args.self_contained and any(supplied):
        raise RuntimeError("--self-contained cannot be combined with source checkouts")
    if any(supplied) and not all(supplied):
        raise RuntimeError("--skills, --rules and --infra must be supplied together")
    rebuild = all(supplied) and not args.self_contained
    args.builder = args.builder.resolve(strict=True)
    args.checker = args.checker.resolve(strict=True)
    if rebuild:
        for key in ("skills", "rules", "infra"):
            setattr(args, key, getattr(args, key).resolve(strict=True))
    else:
        args.platform = args.platform.resolve(strict=True)
    checker_module = import_module("platform_release_checker", args.checker)
    builder_module = import_module("platform_release_builder", args.builder)
    checks: list[str] = []

    with tempfile.TemporaryDirectory(prefix="platform-content-test-") as temp:
        lab = Path(temp)
        env = dict(os.environ)
        env.update({"HOME": str(lab / "builder-home"), "GIT_CONFIG_GLOBAL": os.devnull,
                    "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0",
                    "GIT_ALLOW_PROTOCOL": "", "PYTHONDONTWRITEBYTECODE": "1"})
        (lab / "builder-home").mkdir()

        def run_builder(output: Path) -> subprocess.CompletedProcess:
            return subprocess.run([
                sys.executable, "-I", "-B", str(args.builder),
                "--skills", str(args.skills), "--rules", str(args.rules),
                "--infra", str(args.infra), "--output", str(output),
            ], cwd=lab, env=env, capture_output=True, timeout=300, check=False)

        if rebuild:
            baseline = lab / "baseline" / "platform"
            built = run_builder(baseline)
            if built.returncode:
                raise RuntimeError(built.stderr.decode(errors="replace"))
            build_report = json.loads(built.stdout)
            assert build_report["catalog_skills"] == 40
            assert build_report["self_packages"] == 4
            assert build_report["infra_source_snapshots"] == 8
            assert build_report["external_packages_not_read"] == 28
            assert build_report["git_packages_verified"] is False
            assert not list((lab / "builder-home").iterdir())
            checks.append("isolated-build")

            # Exercise the complete builder against a final-component symlink.
            # The external target and its sentinel must survive byte-for-byte.
            symlink_case = lab / "real-build-final-symlink"
            symlink_target = symlink_case / "target"
            symlink_target.mkdir(parents=True)
            sentinel = symlink_target / "sentinel"
            sentinel.write_bytes(b"do-not-touch\n")
            symlink_output = symlink_case / "platform"
            symlink_output.symlink_to(symlink_target, target_is_directory=True)
            rejected = run_builder(symlink_output)
            assert rejected.returncode == 1
            assert "output platform must not be a symlink" in rejected.stderr.decode(errors="replace")
            assert symlink_output.is_symlink() and sentinel.read_bytes() == b"do-not-touch\n"
            assert list(symlink_target.iterdir()) == [sentinel]
            checks.append("real-build-final-symlink-rejected")

            # A successful rebuild replaces the complete output, not just the
            # generated subdirectories. Compare all bytes and exact modes.
            expected_baseline = checker_module.inventory(baseline)
            (baseline / "stale-top-level").write_bytes(b"stale\n")
            stale_excluded = baseline / "catalog/source-snapshots/gemini0-launcher/stale"
            stale_excluded.parent.mkdir(parents=True)
            stale_excluded.write_bytes(b"excluded\n")
            rebuilt = run_builder(baseline)
            if rebuilt.returncode:
                raise RuntimeError(rebuilt.stderr.decode(errors="replace"))
            assert checker_module.inventory(baseline) == expected_baseline
            checks.append("real-build-replaces-stale-excluded-and-top-level-files")

            positive = run_checker(args.checker, baseline, args, lab / "positive-rebuild")
            report = json.loads(positive.stdout)
            assert report["mode"] == "rebuild"
            assert report["rebuilt_and_compared"] is True
            assert report["file_count"] == build_report["file_count"]
            checks.append("real-rebuild-and-compare")
        else:
            baseline = args.platform

        # Explicit offline mode has no source checkout arguments. Git and common
        # network tools are replaced by fail-and-record stubs, and HOME is empty.
        positive = run_checker(args.checker, baseline, args, lab / "positive-offline", offline=True)
        report = json.loads(positive.stdout)
        assert report["mode"] == "self-contained"
        assert report["rebuilt_and_compared"] is False
        assert report["source_checkouts_required"] is False
        assert report["network_access_required"] is False
        assert report["file_count"] > 0 and report["provenance_files_checked"] > 0
        checks.append("self-contained-no-checkouts-network-or-home")
        if not rebuild:
            implicit = run_checker(args.checker, baseline, args, lab / "positive-default-offline",
                                   offline=True, explicit=False)
            assert json.loads(implicit.stdout)["mode"] == "self-contained"
            checks.append("no-source-arguments-default-to-self-contained")

        if rebuild:
            # No authoring clone path may leak into the portable release.
            for source in (args.skills, args.rules, args.infra):
                needle = str(source).encode()
                for path in baseline.rglob("*"):
                    if path.is_file():
                        assert needle not in path.read_bytes(), f"local source path leaked in {path}"
            checks.append("runtime-source-path-independence")

        # Cross-check the Python writer against the Rust Core golden vector.
        golden = lab / "golden"
        (golden / "sub").mkdir(parents=True)
        (golden / "a.txt").write_bytes(b"hello\n")
        (golden / "sub/b.sh").write_bytes(b"#!/bin/sh\necho hi\n")
        (golden / "sub/b.sh").chmod(0o755)
        assert builder_module.proof(golden)["digest"] == \
            "45fd21899a5e8afe0e4fef94b2c01b2f72ddb3786b21735a40deb03fa5a7647a"
        checks.append("core-sha256-tree-golden-vector")

        def fixture(name: str) -> tuple[Path, Path]:
            case = lab / name
            target = case / "platform"
            shutil.copytree(baseline, target)
            return case, target

        def write_json(path: Path, value: dict) -> None:
            path.write_text(json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
                            encoding="utf-8")

        def reseal(root: Path) -> None:
            path = root / "catalog/release.json"
            release = json.loads(path.read_text(encoding="utf-8"))
            actual = checker_module.inventory(root)
            release_proof = checker_module.proof(actual, exclude={"catalog/release.json"})
            release["digest"] = release_proof["digest"]
            release["proof_file_count"] = release_proof["file_count"]
            release["proof_size"] = release_proof["size"]
            write_json(path, release)

        def reject(name: str, mutate, offline_reason: str, rebuild_reason: str = "content mismatch",
                   offline_only: bool = False) -> None:
            case, target = fixture(name)
            mutate(target)
            use_offline = not rebuild or offline_only
            result = run_checker(args.checker, target, args, case, expected=1, offline=use_offline)
            stderr = result.stderr.decode(errors="replace")
            reason = offline_reason if use_offline else rebuild_reason
            assert reason in stderr, f"{name}: unexpected rejection: {stderr}"
            checks.append(name)

        def one_byte(root: Path) -> None:
            path = root / "catalog/spec-pack/SKILL.md"
            data = path.read_bytes()
            path.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
            reseal(root)  # Provenance, rather than only the envelope, must catch this.

        reject("one-byte-content-rejected", one_byte, "provenance content mismatch")

        def executable_bit(root: Path) -> None:
            (root / "catalog/git-worktree-submodule/scripts/wtree.py").chmod(0o644)
            reseal(root)

        reject("executable-bit-rejected", executable_bit, "provenance mode mismatch", "mode mismatch")

        def provenance(root: Path) -> None:
            path = root / "catalog/provenance.json"
            value = json.loads(path.read_text(encoding="utf-8"))
            value["files"][0]["git_blob"] = "1" * 40
            write_json(path, value)
            reseal(root)

        reject("provenance-rejected", provenance, "provenance Git blob mismatch")

        def exclusions(root: Path) -> None:
            path = root / "catalog/exclusions.json"
            value = json.loads(path.read_text(encoding="utf-8"))
            value["exclusions"].pop()
            write_json(path, value)

        reject("exclusion-list-rejected", exclusions, "required exclusion policy missing",
               "required exclusion policy missing")

        def forbidden(root: Path) -> None:
            path = root / "catalog/source-snapshots/gemini0-launcher/SKILL.md"
            path.parent.mkdir(parents=True)
            path.write_text("forbidden\n", encoding="utf-8")
            reseal(root)

        reject("forbidden-package-rejected", forbidden, "excluded path present", "excluded path present")

        outside = lab / "outside.txt"
        outside.write_text("outside\n", encoding="utf-8")

        def symlink(root: Path) -> None:
            path = root / "catalog/upstream-merge/SKILL.md"
            path.unlink()
            path.symlink_to(outside)

        reject("symlink-escape-rejected", symlink, "symlink rejected", "symlink rejected")

        def extra(root: Path) -> None:
            (root / "catalog/unexpected.txt").write_text("drift\n", encoding="utf-8")
            reseal(root)  # A resealed extra file still lacks source provenance.

        reject("unexpected-file-rejected", extra, "provenance coverage mismatch", "unexpected files")

        def release_manifest(root: Path) -> None:
            path = root / "catalog/release.json"
            value = json.loads(path.read_text(encoding="utf-8"))
            value["digest"] = "0" * 64
            write_json(path, value)

        reject("release-manifest-rejected", release_manifest, "release digest mismatch")

        def allowlist(root: Path) -> None:
            path = root / "catalog/allowlist.json"
            value = json.loads(path.read_text(encoding="utf-8"))
            includes = value["sources"][0]["include"]
            includes.remove("catalog/spec-pack" if "catalog/spec-pack" in includes else "spec-pack")
            write_json(path, value)
            reseal(root)

        reject("allowlist-rejected", allowlist, "provenance source not allowlisted")

        def deleted_include(root: Path) -> None:
            destination = "governance/docs/agent-guides/high-risk-development.md"
            (root / destination).unlink()
            path = root / "catalog/provenance.json"
            value = json.loads(path.read_text(encoding="utf-8"))
            original_count = len(value["files"])
            value["files"] = [entry for entry in value["files"]
                              if entry["destination"] != destination]
            assert len(value["files"]) == original_count - 1
            write_json(path, value)
            reseal(root)  # A valid replacement root proof must not restore deleted coverage.

        reject("deleted-include-and-provenance-resealed-rejected", deleted_include,
               "allowlist include has no provenance source", offline_only=True)

        def empty_include(root: Path) -> None:
            path = root / "catalog/allowlist.json"
            value = json.loads(path.read_text(encoding="utf-8"))
            value["sources"][0]["include"] = []
            write_json(path, value)
            reseal(root)

        reject("empty-include-rejected", empty_include, "invalid allowlist paths", offline_only=True)

        def duplicate_version(root: Path, nested: bool) -> None:
            path = root / "catalog/release.json"
            lines = path.read_text(encoding="utf-8").splitlines()
            prefix = ("    " if nested else "  ") + '"version":'
            matches = [index for index, line in enumerate(lines) if line.startswith(prefix)]
            assert len(matches) == 1
            index = matches[0]
            duplicate = lines[index]
            if not duplicate.endswith(","):
                duplicate += ","
            lines.insert(index, duplicate)
            path.write_text("\n".join(lines) + "\n", encoding="utf-8")
            # release.json is outside the root proof, so duplicate-key rejection
            # must come from recursive JSON parsing rather than digest drift.

        def duplicate_top_level_version(root: Path) -> None:
            duplicate_version(root, nested=False)

        reject("duplicate-top-level-version-rejected", duplicate_top_level_version,
               "duplicate JSON key", offline_only=True)

        def duplicate_nested_version(root: Path) -> None:
            duplicate_version(root, nested=True)

        reject("duplicate-nested-version-rejected", duplicate_nested_version,
               "duplicate JSON key", offline_only=True)

        def governance_proof(root: Path) -> None:
            path = root / "catalog/release.json"
            value = json.loads(path.read_text(encoding="utf-8"))
            value["governance"]["proof"]["digest"] = "0" * 64
            write_json(path, value)

        reject("governance-proof-rejected", governance_proof, "governance proof mismatch")

        def missing(root: Path) -> None:
            (root / "catalog/spec-pack/SKILL.md").unlink()

        reject("missing-file-rejected", missing, "invalid provenance destination", "missing files")

        def schema(root: Path) -> None:
            path = root / "catalog/skills.yaml"
            path.write_text(path.read_text(encoding="utf-8").replace("schema: 1", "schema: 2", 1),
                            encoding="utf-8")

        reject("catalog-schema-rejected", schema, "unsupported or duplicate catalog schema")

        def inject_private(root: Path, payload: str) -> None:
            path = root / "catalog/spec-pack/SKILL.md"
            path.write_text(path.read_text(encoding="utf-8") + f"\n{payload}\n", encoding="utf-8")
            reseal(root)

        reject("private-ipv4-rejected", lambda r: inject_private(r, "host=10.0.0.1"),
               "private network address present", offline_only=True)
        reject("personal-home-path-rejected", lambda r: inject_private(r, "path=/Users/alice/work"),
               "personal home path present", offline_only=True)
        reject("linux-home-path-rejected", lambda r: inject_private(r, "path=/home/alice/work"),
               "personal home path present", offline_only=True)
        reject("encoded-home-path-rejected", lambda r: inject_private(r, "session=-Users-alice-work"),
               "encoded personal home path present", offline_only=True)
        reject("private-email-rejected", lambda r: inject_private(r, "contact=alice@corp.com"),
               "non-example e-mail address present", offline_only=True)

        # Legacy dev-rules/sync.sh generator is retired; governance constitution
        # and contract must not reference legacy sync semantics.
        assert not (baseline / "governance/scripts/gen_codex_agents.py").exists()
        constitution = (baseline / "governance/global/CLAUDE.md").read_text(encoding="utf-8")
        assert "dev-rules/sync.sh" not in constitution
        governance = json.loads((baseline / "governance/governance.json").read_text())
        assert governance["legacy_sync_enabled"] is False
        checks.append("legacy-sync-semantics-disabled")

        notices = [p for p in baseline.rglob("NOTICE") if p.is_file()]
        assert notices == [baseline / "catalog/spec-pack/NOTICE"]
        provenance = json.loads((baseline / "catalog/provenance.json").read_text())
        assert provenance["license_conclusion"] == "NOASSERTION"
        assert all(r["license_conclusion"]["spdx"] == "NOASSERTION"
                   for r in provenance["source_repositories"])
        checks.append("notice-and-noassertion")

    print(json.dumps({"status": "ok", "mode": "rebuild+self-contained" if rebuild else "self-contained",
                      "checks": checks, "check_count": len(checks)}, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (AssertionError, OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        print(f"platform-content-test: FAIL: {error}", file=sys.stderr)
        sys.exit(1)
