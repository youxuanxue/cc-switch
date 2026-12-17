#!/usr/bin/env python3
"""Seal the self-authored platform/ catalog and governance tree with deterministic proofs."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import stat
import struct
import sys

RULES_LEGACY_GITLINK = "2a653460a02c23a3be652c9418db1cd5a3bb0e50"
VERSION = "2026-12-17-production.2"
ALGORITHM = "sha256-tree-v1"
GENERATOR_CONTRACT = "platform-generator-v1"

GENERATED_FILES = (
    "catalog/allowlist.json",
    "catalog/exclusions.json",
    "catalog/offline-report.json",
    "catalog/provenance.json",
    "catalog/release.json",
    "governance/governance.json",
    "governance/templates/preflight.sh",
)

EXCLUSIONS = (
    {"id": "gemini0-launcher", "paths": ["**/gemini0-launcher/**"]},
    {"id": "untracked-business-directories", "policy": "git-objects-only"},
    {"id": "launchagent", "paths": ["**/install-launchagent.sh", "**/launchagent.plist"]},
    {"id": "token-launcher", "paths": ["**/claude-with-token"]},
    {"id": "auto-merge", "paths": ["**/auto-merge-low-risk"]},
    {"id": "skill-reflect", "paths": ["**/skill-reflect*"]},
    {"id": "device-registration", "paths": ["**/.registered-projects"]},
    {"id": "symlink-gitlink-escape", "policy": "only-100644-and-100755-blobs"},
    {"id": "persistent-scheduling", "paths": ["**/install-upstream-merge-notify.sh"]},
    {"id": "private-network-config", "paths": ["**/clash-overlay/custom/overlay.yaml"]},
    {"id": "legacy-sync-writer", "paths": [
        "**/sync.sh", "**/sync-stats.sh", "**/check_sync_pull_main.py",
        "**/check_preflight_stage_drift.py",
    ]},
)

MINIMAL_PREFLIGHT = r'''#!/usr/bin/env bash
# Platform governance preflight: offline, self-contained, no legacy sync or scheduler.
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
run_check check_codex_skill_limits.py --root "$REPO_ROOT"
run_check check_deleted_file_refs.py
run_check check_existence_only_tests.py
run_check check_high_risk_anchor.py --base "${PREFLIGHT_BASE:-origin/main}"
run_check check_silent_error_swallow.py --base "${PREFLIGHT_BASE:-origin/main}"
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
    if target.exists():
        target.unlink()
    with target.open("xb") as out:
        out.write(data)
    target.chmod(mode)


def parse_catalog(data: bytes) -> list[dict[str, object]]:
    """Strict parser for the catalog's small, schema-declared YAML subset."""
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
            raise RuntimeError(f"unsupported catalog syntax: {raw}")
    require(seen_schema and seen_skills and skills, "incomplete catalog")
    names = [str(skill["name"]) for skill in skills]
    require(names == sorted(names) and len(names) == len(set(names)), "catalog names not canonical")
    for skill in skills:
        source = skill.get("source")
        require(isinstance(skill.get("recommended"), bool) and isinstance(source, dict), "invalid skill")
        kind = source.get("kind")
        require(kind == "self" and set(source) == {"kind", "path"}, "self-authored catalog requires kind=self")
        canonical(str(source["path"]))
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


def prepare_output(output: Path) -> Path:
    meta = output.lstat()
    require(not stat.S_ISLNK(meta.st_mode), "output platform must not be a symlink")
    require(stat.S_ISDIR(meta.st_mode), "output platform must be a directory")
    require(output.name == "platform", "--output must name the platform directory")
    return output.parent.resolve(strict=True) / output.name


def seal_self_authored(output: Path) -> dict[str, object]:
    """Seal the self-authored platform/ directory in-place with deterministic proofs."""
    output = prepare_output(output)
    catalog = output / "catalog"
    governance = output / "governance"
    require(catalog.is_dir() and governance.is_dir(), "platform/catalog and platform/governance required")

    catalog_data = (catalog / "skills.yaml").read_bytes()
    parsed = parse_catalog(catalog_data)
    self_packages = sorted(s["source"]["path"] for s in parsed)

    write_bytes(governance, "templates/preflight.sh", MINIMAL_PREFLIGHT.encode(), 0o755)
    write_bytes(governance, "governance.json", json_bytes({
        "schema": "platform-governance-v1",
        "version": VERSION,
        "generator_contract": GENERATOR_CONTRACT,
        "legacy_gitlink": RULES_LEGACY_GITLINK,
        "legacy_sync_enabled": False,
        "arbitrary_package_commands": False,
        "generated_preflight": "templates/preflight.sh",
    }))

    authored_entries = walk_entries(output, exclude=set(GENERATED_FILES))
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
    write_bytes(catalog, "allowlist.json", json_bytes({
        "schema": "platform-content-allowlist-v1",
        "sources": [{
            "repository": "cc-switch",
            "revision": revision,
            "include": includes,
            "exclude": [],
        }],
        "generated": list(GENERATED_FILES),
    }))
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
    write_bytes(catalog, "provenance.json", json_bytes({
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
    }))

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
            "legacy_gitlink": RULES_LEGACY_GITLINK,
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
    parser.add_argument("--output", type=Path, default=Path("platform"))
    args = parser.parse_args()
    try:
        report = seal_self_authored(args.output)
    except (OSError, RuntimeError) as error:
        print(f"platform-content-build: FAIL: {error}", file=sys.stderr)
        return 1
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
