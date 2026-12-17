#!/usr/bin/env python3
"""Build the frozen platform catalog/governance snapshot from local Git objects.

Source repositories are explicit CLI inputs only.  The emitted release never
contains those local paths and has no runtime dependency on the source clones.
"""
from __future__ import annotations

import argparse
import ctypes
import hashlib
import ipaddress
import json
import os
import re
from pathlib import Path, PurePosixPath
import stat
import struct
import subprocess
import sys
import tempfile

SKILLS = "388f19825be19637958855aff0c9d0d0699131c5"
RULES = "2a653460a02c23a3be652c9418db1cd5a3bb0e50"
INFRA = (
    "01d47721218d1c39b419f62783f6129401523d4c",
    "45f1b015a4145de2849ba4c73c6390e2baa36881",
    "83e3275635dfbd80e90b6a5a8be01e91f468c4d2",
)
VERSION = "2026-12-17-production.2"
ALGORITHM = "sha256-tree-v1"
GENERATOR_CONTRACT = "platform-generator-v1"
SELF_PACKAGES = ("git-worktree-submodule", "spec-pack", "upstream-merge", "xj-review")
INFRA_PACKAGES = {
    INFRA[0]: (
        "antigravity0-launcher",
        "cc0-claude0-launcher",
        "chatgpt0-launcher",
        "codex0-launcher",
        "lightsail-fingerprint-proxy",
        "wechat-multiopen",
    ),
    INFRA[1]: ("clash-overlay",),
    INFRA[2]: ("host-clean",),
}
# These source files implement the explicitly prohibited LaunchAgent or
# persistent-scheduling writers.  Other infra files are inert source evidence:
# the release sets execution_enabled=false and never installs or invokes them.
INFRA_EXCLUSIONS = {
    "clash-overlay/bootstrap.sh": "launchagent-orchestrator",
    "clash-overlay/scripts/install-clash-agents.sh": "persistent-scheduling",
    "host-clean/scripts/cargo_boundary/cli.py": "persistent-scheduling-frontend",
    "host-clean/scripts/cargo_boundary/schedule.py": "persistent-scheduling",
    "host-clean/scripts/go_boundary/install.py": "launchagent-writer",
    "host-clean/scripts/go_boundary/launchagent.py": "launchagent-writer",
    "host-clean/scripts/host_clean.py": "legacy-launchagent-writer",
    "host-clean/scripts/test_cargo_gc.py": "persistent-scheduling-tests",
    "host-clean/scripts/test_go_boundary.py": "launchagent-writer-tests",
    "host-clean/scripts/test_host.py": "legacy-launchagent-writer-tests",
    "clash-overlay/custom/overlay.yaml": "private-network-config",
}
# platform/ is published with the public repository.  Private identifiers (real
# host addresses, personal home paths, non-example e-mail addresses and the
# organisation names derived from their domains) are rewritten to documentation
# values; the provenance record keeps the original Git blob and declares this
# single approved transformation.
PRIVATE_REDACTION = "redact-private-identifiers"
IPV4_PATTERN = re.compile(r"(?<![\d.])(?:\d{1,3}\.){3}\d{1,3}(?!\.?\d)")
HOME_PATTERN = re.compile(
    r"/(Users|home)/(?!example(?![A-Za-z0-9._-])|Shared(?![A-Za-z0-9._-])|runner(?![A-Za-z0-9._-]))[A-Za-z0-9._-]+")
ENCODED_HOME_PATTERN = re.compile(
    r"(?<![A-Za-z0-9])([-_])(Users|home)\1(?!example(?![A-Za-z0-9.])|Shared(?![A-Za-z0-9.])|runner(?![A-Za-z0-9.]))[A-Za-z0-9.]+")
EMAIL_PATTERN = re.compile(r"[A-Za-z0-9._%+-]+@([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,})")
EXAMPLE_EMAIL_DOMAINS = re.compile(
    r"^(?:.+\.)?(?:example\.(?:com|org|net|invalid)|users\.noreply\.github\.com)$|\.(?:example|invalid|test)$")
DOCUMENTATION_NETWORKS = tuple(ipaddress.ip_network(n) for n in (
    "192.0.2.0/24", "198.51.100.0/24", "203.0.113.0/24"))
GOVERNANCE_FILES = (
    "docs/agent-guides/high-risk-development.md",
    "docs/agent-guides/rules-operations.md",
    "docs/agent-guides/story-design.md",
    "docs/preflight-debt.md",
    "global/CLAUDE.md",
    "global/hooks/gh-pr-guard.py",
    "rules/dev-rules-convention.mdc",
    "rules/product-dev.mdc",
    "rules/test-philosophy.mdc",
    "schemas/review.schema.json",
    "schemas/skill.schema.json",
    "scripts/_schema_lite.py",
    "scripts/check_agent_context.py",
    "scripts/check_approved_docs.py",
    "scripts/check_codex_skill_limits.py",
    "scripts/check_deleted_file_refs.py",
    "scripts/check_existence_only_tests.py",
    "scripts/check_high_risk_anchor.py",
    "scripts/check_layer_dependency_inversion.py",
    "scripts/check_release_skip_ci_safety.py",
    "scripts/check_review_record.py",
    "scripts/check_silent_error_swallow.py",
    "scripts/check_skill_manifest.py",
    "scripts/check_web_surface_alignment.py",
    "scripts/check_workflow_yaml.py",
    "scripts/gen_codex_agents.py",
    "scripts/preflight_common.py",
    "scripts/review/__init__.py",
    "scripts/review/loop_state.py",
    "scripts/review/pipeline.py",
    "templates/install-hooks.sh",
)
EXCLUSIONS = (
    {"id": "gemini0-launcher", "paths": ["**/gemini0-launcher/**"]},
    {"id": "untracked-business-directories", "policy": "git-objects-only"},
    {"id": "launchagent", "paths": [
        "**/install-launchagent.sh", "**/launchagent.plist",
        *[f"**/{p}" for p, reason in INFRA_EXCLUSIONS.items()
          if "launchagent" in reason],
    ]},
    {"id": "token-launcher", "paths": ["**/claude-with-token"]},
    {"id": "auto-merge", "paths": ["**/auto-merge-low-risk"]},
    {"id": "skill-reflect", "paths": ["**/skill-reflect*"]},
    {"id": "device-registration", "paths": ["**/.registered-projects"]},
    {"id": "symlink-gitlink-escape", "policy": "only-100644-and-100755-blobs"},
    {"id": "persistent-scheduling", "paths": [
        "**/install-upstream-merge-notify.sh",
        *[f"**/{p}" for p, reason in INFRA_EXCLUSIONS.items()
          if "scheduling" in reason],
    ]},
    {"id": "private-network-config", "paths": [
        *[f"**/{p}" for p, reason in INFRA_EXCLUSIONS.items()
          if reason == "private-network-config"],
    ]},
    {"id": "legacy-sync-writer", "paths": [
        "**/sync.sh", "**/sync-stats.sh", "**/check_sync_pull_main.py",
        "**/check_preflight_stage_drift.py",
    ]},
)

MINIMAL_PREFLIGHT = r'''#!/usr/bin/env bash
# Platform governance preflight: no legacy sync, cloud bootstrap, or scheduler.
set -u
if [ -n "${PREFLIGHT_REPO_ROOT:-}" ] && [ -d "$PREFLIGHT_REPO_ROOT" ]; then
    REPO_ROOT="$PREFLIGHT_REPO_ROOT"
elif REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null)"; then
    :
else
    printf '%s\n' 'preflight: project root required' >&2
    exit 2
fi
GOVERNANCE_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PYTHON_BIN="${PYTHON_BIN:-$(command -v python3 2>/dev/null || command -v python 2>/dev/null)}"
[ -n "$PYTHON_BIN" ] || { printf '%s\n' 'preflight: Python not found' >&2; exit 2; }
cd "$REPO_ROOT" || exit 2
errors=0
run_check() {
    name="$1"
    shift
    if "$PYTHON_BIN" "$GOVERNANCE_ROOT/scripts/$name" "$@"; then
        printf 'ok: %s\n' "$name"
    else
        printf 'FAIL: %s\n' "$name" >&2
        errors=$((errors + 1))
    fi
}
run_check check_approved_docs.py
run_check check_workflow_yaml.py
run_check check_review_record.py
run_check check_skill_manifest.py
run_check check_codex_skill_limits.py --root "$REPO_ROOT"
run_check check_deleted_file_refs.py
run_check check_existence_only_tests.py
run_check check_high_risk_anchor.py --base "${PREFLIGHT_BASE:-origin/main}"
run_check check_silent_error_swallow.py --base "${PREFLIGHT_BASE:-origin/main}"
run_check review/loop_state.py selftest
run_check review/pipeline.py selftest
if [ "$errors" -ne 0 ]; then
    printf 'preflight: FAIL (%s checks)\n' "$errors" >&2
    exit 1
fi
printf '%s\n' 'preflight: PASS'
'''


def require(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError(message)


def canonical(path: str) -> str:
    require(path and "\0" not in path and "\\" not in path, "invalid source path")
    p = PurePosixPath(path)
    require(not p.is_absolute() and str(p) == path, "non-canonical source path")
    require(all(part not in ("", ".", "..") for part in p.parts), "escaping source path")
    require(len(path.encode("utf-8")) <= 1024 and len(p.parts) <= 64, "source path limit")
    return path


def json_bytes(value: object) -> bytes:
    return (json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode()


def write_bytes(root: Path, rel: str, data: bytes, mode: int = 0o644) -> None:
    canonical(rel)
    target = root / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    with target.open("xb") as out:
        out.write(data)
    target.chmod(mode)


class GitRepo:
    def __init__(self, path: Path, revision: str):
        self.path = path.resolve(strict=True)
        require(self.path.is_dir(), f"source repository is not a directory: {path}")
        self.revision = revision
        self.env = dict(os.environ)
        self.env.update({
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_TERMINAL_PROMPT": "0",
            "GIT_ALLOW_PROTOCOL": "",
            "GIT_OPTIONAL_LOCKS": "0",
        })
        require(self.git("rev-parse", f"{revision}^{{commit}}").strip() == revision,
                f"missing or non-commit pinned object: {revision}")

    def git(self, *args: str, check: bool = True) -> str:
        result = subprocess.run(
            ["git", "--no-replace-objects", "-C", str(self.path), *args],
            env=self.env, capture_output=True, timeout=60, check=False,
        )
        if check:
            require(result.returncode == 0,
                    f"git {args[0]} failed for {self.revision}: {result.stderr.decode(errors='replace')}")
        return result.stdout.decode("utf-8")

    def binary(self, *args: str) -> bytes:
        result = subprocess.run(
            ["git", "--no-replace-objects", "-C", str(self.path), *args],
            env=self.env, capture_output=True, timeout=60, check=False,
        )
        require(result.returncode == 0, f"git {args[0]} failed for {self.revision}")
        return result.stdout

    def parents(self) -> list[str]:
        return self.git("show", "-s", "--format=%P", self.revision).strip().split()

    def tree(self) -> str:
        return self.git("rev-parse", f"{self.revision}^{{tree}}").strip()

    def blobs(self, prefixes: tuple[str, ...]) -> list[dict[str, str]]:
        rows = self.binary("ls-tree", "-rz", "-r", self.revision, "--", *prefixes).split(b"\0")
        found: dict[str, dict[str, str]] = {}
        for row in rows:
            if not row:
                continue
            metadata, raw_name = row.split(b"\t", 1)
            mode, kind, oid = metadata.decode("ascii").split()
            name = canonical(raw_name.decode("utf-8"))
            require(any(name == p or name.startswith(p.rstrip("/") + "/") for p in prefixes),
                    f"non-allowlisted source path: {name}")
            require(kind == "blob" and mode in ("100644", "100755"),
                    f"symlink/gitlink/special source rejected: {name} ({mode} {kind})")
            require(name not in found, f"duplicate source path: {name}")
            found[name] = {"path": name, "mode": mode, "blob": oid}
        require(found, f"empty pinned source selection: {prefixes}")
        for prefix in prefixes:
            prefix = prefix.rstrip("/")
            require(any(name == prefix or name.startswith(prefix + "/") for name in found),
                    f"empty pinned source selection for include: {prefix}")
        return [found[name] for name in sorted(found)]

    def blob(self, oid: str) -> bytes:
        require(self.git("cat-file", "-t", oid).strip() == "blob", "source object is not a blob")
        return self.binary("cat-file", "blob", oid)


def source_record(repo: GitRepo, repository: str, item: dict[str, str], destination: str,
                  data: bytes, transformed: list[str] | None = None) -> dict[str, object]:
    record: dict[str, object] = {
        "repository": repository,
        "revision": repo.revision,
        "source_path": item["path"],
        "source_mode": item["mode"],
        "git_blob": item["blob"],
        "destination": destination,
        "size": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
        "executable": item["mode"] == "100755",
        "license": "NOASSERTION",
    }
    if transformed:
        record["transformations"] = transformed
    return record


def copy_selection(repo: GitRepo, repository: str, prefixes: tuple[str, ...], root: Path,
                   destination_prefix: str = "", exclusions: dict[str, str] | None = None,
                   transform=None) -> tuple[list[dict[str, object]], list[dict[str, str]]]:
    records: list[dict[str, object]] = []
    excluded: list[dict[str, str]] = []
    for item in repo.blobs(prefixes):
        source_path = item["path"]
        if exclusions and source_path in exclusions:
            excluded.append({"source_path": source_path, "reason": exclusions[source_path]})
            continue
        data = repo.blob(item["blob"])
        transformed: list[str] = []
        if transform:
            data, transformed = transform(source_path, data)
        destination = destination_prefix + source_path
        write_bytes(root, destination, data, 0o755 if item["mode"] == "100755" else 0o644)
        records.append(source_record(repo, repository, item, destination, data, transformed))
    for prefix in prefixes:
        prefix = prefix.rstrip("/")
        require(any(record["source_path"] == prefix or
                    str(record["source_path"]).startswith(prefix + "/") for record in records),
                f"empty copied source selection for include: {prefix}")
    return records, excluded


def parse_catalog(data: bytes) -> list[dict[str, object]]:
    """Strict parser for the frozen catalog's small, schema-declared YAML subset."""
    skills: list[dict[str, object]] = []
    current: dict[str, object] | None = None
    source: dict[str, object] | None = None
    seen_schema = seen_skills = False
    for raw in data.decode("utf-8").splitlines():
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        if raw == "schema: 1" and current is None:
            require(not seen_schema, "duplicate catalog schema")
            seen_schema = True
            continue
        if raw == "skills:" and current is None:
            require(seen_schema and not seen_skills, "invalid catalog header")
            seen_skills = True
            continue
        if raw.startswith("  - name: "):
            name = raw.removeprefix("  - name: ")
            current = {"name": name, "recommended": None}
            source = None
            skills.append(current)
            continue
        require(current is not None, "catalog field outside skill")
        if raw in ("    recommended: true", "    recommended: false"):
            require(current["recommended"] is None, "duplicate recommended field")
            current["recommended"] = raw.endswith("true")
        elif raw == "    source:":
            source = {}
            current["source"] = source
        elif raw.startswith("      ") and source is not None and ": " in raw:
            key, value = raw.strip().split(": ", 1)
            require(key in ("kind", "repo", "revision", "path") and key not in source,
                    f"invalid catalog source field: {key}")
            source[key] = value
        else:
            raise RuntimeError(f"unsupported frozen catalog syntax: {raw}")
    require(seen_schema and seen_skills and skills, "incomplete catalog")
    names = [str(skill["name"]) for skill in skills]
    require(names == sorted(names) and len(names) == len(set(names)), "catalog names not canonical")
    for skill in skills:
        source = skill.get("source")
        require(isinstance(skill.get("recommended"), bool) and isinstance(source, dict), "invalid skill")
        kind = source.get("kind")
        require(kind in ("self", "git"), "invalid source kind")
        require(set(source) == ({"kind", "path"} if kind == "self" else
                                {"kind", "repo", "revision", "path"}), "invalid source fields")
        canonical(str(source["path"]))
        if kind == "git":
            require(len(str(source["revision"])) == 40 and
                    all(c in "0123456789abcdef" for c in str(source["revision"])), "invalid Git pin")
    return skills


def walk_entries(root: Path, prefix: str = "", exclude: set[str] | None = None) -> list[tuple[str, int, bytes, bool]]:
    entries: list[tuple[str, int, bytes, bool]] = []
    for path in root.rglob("*"):
        rel = path.relative_to(root).as_posix()
        full_rel = prefix + rel
        if exclude and full_rel in exclude:
            continue
        meta = path.lstat()
        require(not stat.S_ISLNK(meta.st_mode), f"symlink in release: {full_rel}")
        require(meta.st_mode & 0o7000 == 0, f"special mode in release: {full_rel}")
        if stat.S_ISDIR(meta.st_mode):
            continue
        require(stat.S_ISREG(meta.st_mode), f"special file in release: {full_rel}")
        canonical(rel)
        data = path.read_bytes()
        entries.append((full_rel, len(data), hashlib.sha256(data).digest(),
                        bool(meta.st_mode & 0o111)))
    entries.sort(key=lambda entry: entry[0].encode("utf-8"))
    require(len(entries) <= 65536 and sum(e[1] for e in entries) <= 4 * 1024**3,
            "release proof limit exceeded")
    return entries


def proof_entries(entries: list[tuple[str, int, bytes, bool]]) -> dict[str, object]:
    h = hashlib.sha256(b"sha256-tree-v1\0D")
    h.update(struct.pack("<Q", len(entries)))
    for path, size, content, executable in entries:
        encoded = path.encode("utf-8")
        h.update(b"F")
        h.update(struct.pack("<I", len(encoded)))
        h.update(encoded)
        h.update(struct.pack("<Q", size))
        h.update(content)
        h.update(b"\1" if executable else b"\0")
    return {"algorithm": ALGORITHM, "digest": h.hexdigest(),
            "file_count": len(entries), "size": sum(e[1] for e in entries)}


def proof(root: Path, prefix: str = "", exclude: set[str] | None = None) -> dict[str, object]:
    return proof_entries(walk_entries(root, prefix, exclude))


def transform_governance(path: str, data: bytes) -> tuple[bytes, list[str]]:
    if path != "scripts/gen_codex_agents.py":
        return data, []
    replacements = {
        'f"本节由 `dev-rules/sync.sh` 经 `{gen_script_ref}` 确定性生成；"':
            'f"本节由 CC Switch 平台固定生成器经 `{gen_script_ref}` 确定性生成；"',
        '"run: dev-rules/sync.sh --project " + str(project),':
            '"run the approved CC Switch platform generator plan",',
    }
    text = data.decode("utf-8")
    for old, new in replacements.items():
        require(text.count(old) == 1, f"generator transform anchor changed: {old}")
        text = text.replace(old, new)
    return text.encode(), ["remove-legacy-sync-attribution", "remove-legacy-sync-remediation"]


def is_public_safe_ipv4(text: str) -> bool:
    try:
        address = ipaddress.IPv4Address(text)
    except ValueError:
        return True  # not an address (e.g. a four-part version string)
    return (address.is_loopback or address.is_unspecified or address.is_multicast
            or text.startswith("255.")
            or any(address in network for network in DOCUMENTATION_NETWORKS))


def documentation_ipv4(text: str) -> str:
    octet = hashlib.sha256(text.encode()).digest()[0] % 254 + 1
    return f"198.51.100.{octet}"


def redact_private(path: str, data: bytes) -> tuple[bytes, list[str]]:
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        return data, []
    redacted = IPV4_PATTERN.sub(
        lambda m: m.group(0) if is_public_safe_ipv4(m.group(0)) else documentation_ipv4(m.group(0)),
        text)
    redacted = HOME_PATTERN.sub(lambda m: f"/{m.group(1)}/example", redacted)
    redacted = ENCODED_HOME_PATTERN.sub(
        lambda m: f"{m.group(1)}{m.group(2)}{m.group(1)}example", redacted)
    private_labels = {m.group(1).lower().split(".")[-2] for m in EMAIL_PATTERN.finditer(redacted)
                      if not EXAMPLE_EMAIL_DOMAINS.search(m.group(1).lower())}
    redacted = EMAIL_PATTERN.sub(
        lambda m: m.group(0) if EXAMPLE_EMAIL_DOMAINS.search(m.group(1).lower())
        else "owner@example.com", redacted)
    for label in sorted(private_labels):
        redacted = re.sub(rf"(?i)\b{re.escape(label)}\b", "example", redacted)
    if redacted == text:
        return data, []
    return redacted.encode("utf-8"), [PRIVATE_REDACTION]


def transform_governance_public(path: str, data: bytes) -> tuple[bytes, list[str]]:
    data, legacy = transform_governance(path, data)
    data, private = redact_private(path, data)
    return data, legacy + private


def prepare_output(output: Path) -> Path:
    """Reject the original final symlink before resolving only its parent."""
    try:
        meta = output.lstat()
    except FileNotFoundError:
        pass
    else:
        require(not stat.S_ISLNK(meta.st_mode), "output platform must not be a symlink")
        require(stat.S_ISDIR(meta.st_mode), "existing output platform must be a directory")
    require(output.name == "platform", "--output must name the platform directory")
    output.parent.mkdir(parents=True, exist_ok=True)
    return output.parent.resolve(strict=True) / output.name


def exchange_directories(left: Path, right: Path) -> None:
    """Atomically exchange two directories without a missing-output interval."""
    libc = ctypes.CDLL(None, use_errno=True)
    if sys.platform == "darwin":
        rename = libc.renamex_np
        rename.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
        rename.restype = ctypes.c_int
        result = rename(os.fsencode(left), os.fsencode(right), 2)  # RENAME_EXCHANGE
    elif sys.platform.startswith("linux"):
        try:
            rename = libc.renameat2
        except AttributeError:
            syscall_numbers = {
                "x86_64": 316, "aarch64": 276, "armv7l": 382,
                "ppc64le": 357, "s390x": 347, "riscv64": 276,
            }
            require(os.uname().machine in syscall_numbers,
                    "atomic directory exchange unsupported on this Linux architecture")
            syscall = libc.syscall
            syscall.restype = ctypes.c_long
            result = syscall(syscall_numbers[os.uname().machine], -100, os.fsencode(left),
                             os.fsencode(right), 2)  # AT_FDCWD, RENAME_EXCHANGE
        else:
            rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p,
                               ctypes.c_uint]
            rename.restype = ctypes.c_int
            result = rename(-100, os.fsencode(left), -100, os.fsencode(right), 2)
    else:
        raise RuntimeError("atomic directory exchange unsupported on this platform")
    if result != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), f"{left} <-> {right}")


def publish_output(staging: Path, output: Path, release_proof: dict[str, object]) -> dict[str, object]:
    """Publish the whole tree, then prove that the final directory is the staged tree."""
    output = prepare_output(output)
    expected_entries = walk_entries(staging)
    exchanged = False
    try:
        meta = output.lstat()
    except FileNotFoundError:
        os.replace(staging, output)
    else:
        require(not stat.S_ISLNK(meta.st_mode), "output platform must not be a symlink")
        require(stat.S_ISDIR(meta.st_mode), "existing output platform must be a directory")
        exchange_directories(staging, output)
        exchanged = True
    try:
        final_entries = walk_entries(output)
        require(final_entries == expected_entries, "final output differs from staged release")
        require(proof(output, exclude={"catalog/release.json"}) == release_proof,
                "final output release proof mismatch")
    except (OSError, RuntimeError):
        if exchanged:
            exchange_directories(output, staging)
        raise
    return proof_entries(final_entries)


def build(skills_path: Path, rules_path: Path, infra_path: Path, output: Path) -> dict[str, object]:
    skills = GitRepo(skills_path, SKILLS)
    rules = GitRepo(rules_path, RULES)
    infra = {revision: GitRepo(infra_path, revision) for revision in INFRA}
    output = prepare_output(output)
    records: list[dict[str, object]] = []
    excluded_infra: list[dict[str, object]] = []
    with tempfile.TemporaryDirectory(prefix=".platform-build-", dir=output.parent) as temp:
        staging = Path(temp) / "platform"
        catalog = staging / "catalog"
        governance = staging / "governance"
        catalog.mkdir(parents=True)
        governance.mkdir(parents=True)

        copied, _ = copy_selection(
            skills, "agent-skills", ("skills.yaml", "schemas/skills.schema.json", *SELF_PACKAGES),
            staging, "catalog/", transform=redact_private)
        records.extend(copied)
        catalog_data = (catalog / "skills.yaml").read_bytes()
        parsed = parse_catalog(catalog_data)
        actual_self = {s["source"]["path"] for s in parsed if s["source"]["kind"] == "self"}
        require(actual_self == set(SELF_PACKAGES), "frozen self package set changed")

        snapshot_manifest: list[dict[str, object]] = []
        for revision in INFRA:
            repo = infra[revision]
            packages = INFRA_PACKAGES[revision]
            copied, excluded = copy_selection(
                repo, "infra-skills", packages, staging,
                f"catalog/source-snapshots/infra-skills/{revision}/", INFRA_EXCLUSIONS,
                transform=redact_private,
            )
            records.extend(copied)
            for item in excluded:
                excluded_infra.append({"revision": revision, **item})
            for package in packages:
                source_root = f"catalog/source-snapshots/infra-skills/{revision}/{package}"
                package_exclusions = [p for p in INFRA_EXCLUSIONS
                                      if p == package or p.startswith(package + "/")]
                snapshot_manifest.append({
                    "package": package, "revision": revision, "path": source_root,
                    "complete_source_tree": not package_exclusions,
                    "excluded_source_paths": sorted(package_exclusions),
                    "execution_enabled": False,
                    "proof": proof(staging / source_root),
                })

        copied, _ = copy_selection(rules, "dev-rules", GOVERNANCE_FILES, staging, "governance/",
                                   transform=transform_governance_public)
        records.extend(copied)
        write_bytes(governance, "templates/preflight.sh", MINIMAL_PREFLIGHT.encode(), 0o755)
        governance_contract = {
            "schema": "platform-governance-v1",
            "version": VERSION,
            "generator_contract": GENERATOR_CONTRACT,
            "legacy_gitlink": RULES,
            "legacy_sync_enabled": False,
            "arbitrary_package_commands": False,
            "generated_preflight": "templates/preflight.sh",
        }
        write_bytes(governance, "governance.json", json_bytes(governance_contract))

        repositories = []
        for name, repo in (("agent-skills", skills), ("dev-rules", rules),
                           *[("infra-skills", infra[rev]) for rev in INFRA]):
            notices = sorted({r["source_path"] for r in records
                              if r["repository"] == name and r["revision"] == repo.revision
                              and PurePosixPath(str(r["source_path"])).name.upper() in
                              ("NOTICE", "NOTICE.TXT", "NOTICE.MD")})
            repositories.append({
                "name": name, "revision": repo.revision, "tree": repo.tree(),
                "parents": repo.parents(), "notice_paths": notices,
                "license_conclusion": {
                    "spdx": "NOASSERTION", "review_required": True,
                    "distribution_clearance": "not_granted",
                    "reason": "No machine-verifiable license grant was concluded; NOTICE files are preserved.",
                },
            })
        ancestry = []
        for left in INFRA:
            for right in INFRA:
                if left >= right:
                    continue
                result = subprocess.run(
                    ["git", "--no-replace-objects", "-C", str(infra[left].path),
                     "merge-base", "--is-ancestor", left, right],
                    env=infra[left].env, capture_output=True, timeout=60, check=False,
                )
                require(result.returncode in (0, 1), "infra ancestry query failed")
                ancestry.append({"ancestor": left, "descendant": right,
                                 "is_ancestor": result.returncode == 0})
        allowlist = {
            "schema": "platform-content-allowlist-v1",
            "sources": [
                {"repository": "agent-skills", "revision": SKILLS,
                 "include": ["skills.yaml", "schemas/skills.schema.json", *SELF_PACKAGES],
                 "exclude": []},
                {"repository": "dev-rules", "revision": RULES,
                 "include": list(GOVERNANCE_FILES), "exclude": []},
                *[{"repository": "infra-skills", "revision": rev,
                   "include": list(INFRA_PACKAGES[rev]),
                   "exclude": sorted(p for p in INFRA_EXCLUSIONS
                                     if any(p == pkg or p.startswith(pkg + "/")
                                            for pkg in INFRA_PACKAGES[rev]))}
                  for rev in INFRA],
            ],
            "generated": [
                "catalog/allowlist.json", "catalog/exclusions.json", "catalog/offline-report.json",
                "catalog/provenance.json", "catalog/release.json",
                "governance/governance.json", "governance/templates/preflight.sh",
            ],
        }
        write_bytes(catalog, "allowlist.json", json_bytes(allowlist))
        write_bytes(catalog, "exclusions.json", json_bytes({
            "schema": "platform-content-exclusions-v1", "exclusions": EXCLUSIONS,
            "infra_source_exclusions": excluded_infra,
        }))

        infra_pins = {(s["source"]["path"], s["source"]["revision"])
                      for s in parsed if s["source"]["kind"] == "git"}
        expected_infra_pins = {(package, revision) for revision, packages in INFRA_PACKAGES.items()
                               for package in packages}
        require(expected_infra_pins <= infra_pins, "catalog infra pins changed")
        snapshots_by_pin = {(s["package"], s["revision"]): s for s in snapshot_manifest}
        external = []
        for skill in parsed:
            source = skill["source"]
            if source["kind"] != "git":
                continue
            key = (source["path"], source["revision"])
            snapshot = snapshots_by_pin.get(key)
            external.append({
                "name": skill["name"], "repo": source["repo"], "revision": source["revision"],
                "path": source["path"], "offline_package_verified": False,
                "reason": ("filtered-or-inert-source-snapshot-only" if snapshot else
                           "external-repository-not-read"),
                **({"source_snapshot": snapshot["path"]} if snapshot else {}),
            })
        not_read = [e for e in external if e["reason"] == "external-repository-not-read"]
        require(len(not_read) + len(snapshot_manifest) == len(external),
                "offline external package accounting mismatch")
        offline = {
            "schema": "platform-offline-verification-v1",
            "git_packages_verified": False,
            "git_package_count": len(external),
            "not_offline_verified_count": len(external),
            "external_packages_not_read_count": len(not_read),
            "infra_source_snapshots_only_count": len(snapshot_manifest),
            "packages": external,
        }
        write_bytes(catalog, "offline-report.json", json_bytes(offline))
        provenance = {
            "schema": "platform-provenance-v1",
            "version": VERSION,
            "source_repositories": repositories,
            "infra_ancestry": ancestry,
            "files": sorted(records, key=lambda r: str(r["destination"])),
            "generated_files": allowlist["generated"],
            "license_conclusion": "NOASSERTION",
            "license_blocker": None,
            "distribution_clearance": "not_granted",
        }
        write_bytes(catalog, "provenance.json", json_bytes(provenance))

        package_proofs = [{"name": name, "path": f"catalog/{name}",
                           "proof": proof(catalog / name)} for name in SELF_PACKAGES]
        release_proof = proof(staging, exclude={"catalog/release.json"})
        release = {
            "schema": "platform-release-envelope-v1",
            "version": VERSION, "digest_algorithm": ALGORITHM,
            "digest": release_proof["digest"],
            "proof_scope": {"root": "platform", "exclude": ["catalog/release.json"]},
            "proof_file_count": release_proof["file_count"],
            "proof_size": release_proof["size"],
            "catalog": {
                "path": "catalog/skills.yaml", "schema": 1,
                "sha256": hashlib.sha256(catalog_data).hexdigest(),
                "size": len(catalog_data), "skill_count": len(parsed),
                "self_packages": package_proofs,
                "git_packages_verified": False,
                "not_offline_verified_count": len(external),
            },
            "governance": {
                "path": "governance", "version": VERSION,
                "generator_contract": GENERATOR_CONTRACT, "legacy_gitlink": RULES,
                "proof": proof(governance),
            },
            "infra_source_snapshots": snapshot_manifest,
            "execution_enabled": False,
            "provenance": "catalog/provenance.json",
            "allowlist": "catalog/allowlist.json",
            "exclusions": "catalog/exclusions.json",
        }
        write_bytes(catalog, "release.json", json_bytes(release))
        total = publish_output(staging, output, release_proof)
        return {
            "status": "ok", "version": VERSION, "digest": release["digest"],
            "file_count": total["file_count"], "proof_file_count": release_proof["file_count"],
            "catalog_skills": len(parsed), "self_packages": len(SELF_PACKAGES),
            "infra_source_snapshots": len(snapshot_manifest),
            "external_packages_not_read": len(not_read),
            "git_packages_verified": False, "license_conclusion": "NOASSERTION",
            "license_blocker": None, "execution_enabled": False,
        }


GENERATED_FILES = (
    "catalog/allowlist.json",
    "catalog/exclusions.json",
    "catalog/offline-report.json",
    "catalog/provenance.json",
    "catalog/release.json",
    "governance/governance.json",
    "governance/templates/preflight.sh",
)


def seal_self_authored(output: Path) -> dict[str, object]:
    """Seal the self-authored platform/ directory in-place with deterministic proofs."""
    output = prepare_output(output)
    catalog = output / "catalog"
    governance = output / "governance"
    require(catalog.is_dir() and governance.is_dir(), "platform/catalog and platform/governance required")

    catalog_data = (catalog / "skills.yaml").read_bytes()
    parsed = parse_catalog(catalog_data)
    self_packages = sorted(s["source"]["path"] for s in parsed if s["source"]["kind"] == "self")
    external = [s for s in parsed if s["source"]["kind"] == "git"]
    require(not external, "self-authored release must not contain unverified external git packages")

    # Regenerate governance contract and preflight template deterministically.
    for path in (governance / "templates/preflight.sh", governance / "governance.json"):
        if path.exists():
            path.unlink()
    write_bytes(governance, "templates/preflight.sh", MINIMAL_PREFLIGHT.encode(), 0o755)
    governance_contract = {
        "schema": "platform-governance-v1",
        "version": VERSION,
        "generator_contract": GENERATOR_CONTRACT,
        "legacy_gitlink": RULES,
        "legacy_sync_enabled": False,
        "arbitrary_package_commands": False,
        "generated_preflight": "templates/preflight.sh",
    }
    write_bytes(governance, "governance.json", json_bytes(governance_contract))

    generated_set = set(GENERATED_FILES)
    authored_entries = walk_entries(output, exclude=generated_set)
    # Deterministic 40-hex revision & tree digest derived strictly from authored content.
    authored_proof = proof_entries(authored_entries)
    revision = hashlib.sha1(f"cc-switch-platform:{VERSION}:{authored_proof['digest']}".encode()).hexdigest()
    tree_hash = hashlib.sha1(f"cc-switch-tree:{authored_proof['digest']}".encode()).hexdigest()

    records: list[dict[str, object]] = []
    for rel, size, digest_bytes, executable in authored_entries:
        data = (output / rel).read_bytes()
        git_blob = hashlib.sha1(f"blob {len(data)}\0".encode() + data).hexdigest()
        records.append({
            "repository": "cc-switch",
            "revision": revision,
            "source_path": rel,
            "source_mode": "100755" if executable else "100644",
            "git_blob": git_blob,
            "destination": rel,
            "size": size,
            "sha256": digest_bytes.hex(),
            "executable": executable,
            "license": "NOASSERTION",
        })

    includes = sorted({
        "catalog/skills.yaml",
        "catalog/schemas/skills.schema.json",
        *(f"catalog/{pkg}" for pkg in self_packages),
        *(rel for rel, _, _, _ in authored_entries if rel.startswith("governance/")),
    })
    allowlist = {
        "schema": "platform-content-allowlist-v1",
        "sources": [{
            "repository": "cc-switch",
            "revision": revision,
            "include": includes,
            "exclude": [],
        }],
        "generated": list(GENERATED_FILES),
    }
    for name in ("allowlist.json", "exclusions.json", "offline-report.json", "provenance.json", "release.json"):
        target = catalog / name
        if target.exists():
            target.unlink()
    write_bytes(catalog, "allowlist.json", json_bytes(allowlist))
    write_bytes(catalog, "exclusions.json", json_bytes({
        "schema": "platform-content-exclusions-v1",
        "exclusions": EXCLUSIONS,
        "infra_source_exclusions": [],
    }))
    write_bytes(catalog, "offline-report.json", json_bytes({
        "schema": "platform-offline-verification-v1",
        "git_packages_verified": False,
        "git_package_count": 0,
        "not_offline_verified_count": 0,
        "external_packages_not_read_count": 0,
        "infra_source_snapshots_only_count": 0,
        "packages": [],
    }))
    notices = sorted({
        r["source_path"] for r in records
        if PurePosixPath(str(r["source_path"])).name.upper() in ("NOTICE", "NOTICE.TXT", "NOTICE.MD")
    })
    provenance = {
        "schema": "platform-provenance-v1",
        "version": VERSION,
        "source_repositories": [{
            "name": "cc-switch",
            "revision": revision,
            "tree": tree_hash,
            "parents": [],
            "notice_paths": notices,
            "license_conclusion": {
                "spdx": "NOASSERTION",
                "review_required": True,
                "distribution_clearance": "not_granted",
                "reason": "Self-authored CC Switch platform release; NOTICE files preserved where present.",
            },
        }],
        "infra_ancestry": [],
        "files": sorted(records, key=lambda r: str(r["destination"])),
        "generated_files": list(GENERATED_FILES),
        "license_conclusion": "NOASSERTION",
        "license_blocker": None,
        "distribution_clearance": "not_granted",
    }
    write_bytes(catalog, "provenance.json", json_bytes(provenance))

    package_proofs = [
        {"name": name, "path": f"catalog/{name}", "proof": proof(catalog / name)}
        for name in self_packages
    ]
    release_proof = proof(output, exclude={"catalog/release.json"})
    release = {
        "schema": "platform-release-envelope-v1",
        "version": VERSION,
        "digest_algorithm": ALGORITHM,
        "digest": release_proof["digest"],
        "proof_scope": {"root": "platform", "exclude": ["catalog/release.json"]},
        "proof_file_count": release_proof["file_count"],
        "proof_size": release_proof["size"],
        "catalog": {
            "path": "catalog/skills.yaml",
            "schema": 1,
            "sha256": hashlib.sha256(catalog_data).hexdigest(),
            "size": len(catalog_data),
            "skill_count": len(parsed),
            "self_packages": package_proofs,
            "git_packages_verified": False,
            "not_offline_verified_count": 0,
        },
        "governance": {
            "path": "governance",
            "version": VERSION,
            "generator_contract": GENERATOR_CONTRACT,
            "legacy_gitlink": RULES,
            "proof": proof(governance),
        },
        "infra_source_snapshots": [],
        "execution_enabled": False,
        "provenance": "catalog/provenance.json",
        "allowlist": "catalog/allowlist.json",
        "exclusions": "catalog/exclusions.json",
    }
    write_bytes(catalog, "release.json", json_bytes(release))
    total = proof(output)
    return {
        "status": "ok",
        "mode": "self-authored",
        "version": VERSION,
        "digest": release["digest"],
        "file_count": total["file_count"],
        "proof_file_count": release_proof["file_count"],
        "catalog_skills": len(parsed),
        "self_packages": len(self_packages),
        "infra_source_snapshots": 0,
        "external_packages_not_read": 0,
        "git_packages_verified": False,
        "license_conclusion": "NOASSERTION",
        "license_blocker": None,
        "execution_enabled": False,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--skills", type=Path, help="legacy local agent-skills Git repository")
    parser.add_argument("--rules", type=Path, help="legacy local dev-rules Git repository")
    parser.add_argument("--infra", type=Path, help="legacy local infra-skills Git repository")
    parser.add_argument("--output", type=Path, default=Path("platform"))
    args = parser.parse_args()
    try:
        if args.skills or args.rules or args.infra:
            require(bool(args.skills and args.rules and args.infra),
                    "--skills, --rules and --infra must be supplied together")
            report = build(args.skills, args.rules, args.infra, args.output)
        else:
            report = seal_self_authored(args.output)
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"platform-content-build: FAIL: {error}", file=sys.stderr)
        return 1
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
