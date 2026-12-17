#!/usr/bin/env python3
"""Verify platform content offline, or rebuild it from pinned Git objects."""
from __future__ import annotations

import argparse
import fnmatch
import hashlib
import ipaddress
import json
import os
from pathlib import Path, PurePosixPath
import re
import stat
import struct
import subprocess
import sys
import tempfile

REQUIRED_EXCLUSIONS = {
    "gemini0-launcher", "untracked-business-directories",
    "launchagent", "token-launcher", "auto-merge", "skill-reflect",
    "device-registration", "symlink-gitlink-escape", "persistent-scheduling",
    "legacy-sync-writer", "private-network-config",
}
FORBIDDEN_NAMES = {
    "gemini0-launcher", ".registered-projects",
    "claude-with-token", "auto-merge-low-risk", "sync.sh", "sync-stats.sh",
    "check_sync_pull_main.py", "check_preflight_stage_drift.py",
    "install-launchagent.sh", "launchagent.plist", "install-upstream-merge-notify.sh",
}
GENERATED_FILES = {
    "catalog/allowlist.json", "catalog/exclusions.json", "catalog/offline-report.json",
    "catalog/provenance.json", "catalog/release.json", "governance/governance.json",
    "governance/templates/preflight.sh",
}
HEX_40 = re.compile(r"^[0-9a-f]{40}$")
HEX_64 = re.compile(r"^[0-9a-f]{64}$")
SKILL_NAME = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
GIT_REPOSITORY = re.compile(r"^https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+\.git$")
MAX_FILES = 65536
MAX_TOTAL_BYTES = 4 * 1024**3
PRIVATE_REDACTION = "redact-private-identifiers"
IPV4_PATTERN = re.compile(r"(?<![\d.])(?:\d{1,3}\.){3}\d{1,3}(?!\.?\d)")
HOME_PATTERN = re.compile(
    r"/(Users|home)/(?!example(?![A-Za-z0-9._-])|Shared(?![A-Za-z0-9._-])|runner(?![A-Za-z0-9._-]))[A-Za-z0-9._-]+")
ENCODED_HOME_PATTERN = re.compile(
    r"(?<![A-Za-z0-9])([-_])(Users|home)\1(?!example(?![A-Za-z0-9.])|Shared(?![A-Za-z0-9.])|runner(?![A-Za-z0-9.]))[A-Za-z0-9.]+")
EMAIL_PATTERN = re.compile(r"[A-Za-z0-9._%+-]+@([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,})")
EXAMPLE_EMAIL_DOMAINS = re.compile(
    r"^(?:.+\.)?(?:example\.(?:com|org|net|invalid)|users\.noreply\.github\.com)$|\.(?:example|invalid|test)$")
LEGACY_GENERATOR_TRANSFORMATIONS = [
    "remove-legacy-sync-attribution", "remove-legacy-sync-remediation",
]
DOCUMENTATION_NETWORKS = tuple(ipaddress.ip_network(n) for n in (
    "192.0.2.0/24", "198.51.100.0/24", "203.0.113.0/24"))


def is_public_safe_ipv4(text: str) -> bool:
    try:
        address = ipaddress.IPv4Address(text)
    except ValueError:
        return True
    return (address.is_loopback or address.is_unspecified or address.is_multicast
            or text.startswith("255.")
            or any(address in network for network in DOCUMENTATION_NETWORKS))


def check_private_identifiers(root: Path, files: dict[str, dict[str, object]]) -> None:
    """The platform tree ships in a public repository: no real hosts or home paths."""
    for rel in files:
        try:
            text = (root / rel).read_bytes().decode("utf-8")
        except UnicodeDecodeError:
            continue
        for match in IPV4_PATTERN.finditer(text):
            require(is_public_safe_ipv4(match.group(0)),
                    f"private network address present: {rel}")
        require(not HOME_PATTERN.search(text), f"personal home path present: {rel}")
        require(not ENCODED_HOME_PATTERN.search(text), f"encoded personal home path present: {rel}")
        for match in EMAIL_PATTERN.finditer(text):
            require(bool(EXAMPLE_EMAIL_DOMAINS.search(match.group(1).lower())),
                    f"non-example e-mail address present: {rel}")


def require(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError(message)


def exact_keys(value: dict, keys: set[str], label: str) -> None:
    require(set(value) == keys, f"{label} fields drift")


def canonical(path: object, label: str = "path") -> str:
    require(isinstance(path, str) and path and "\0" not in path and "\\" not in path,
            f"invalid {label}")
    p = PurePosixPath(path)
    require(not p.is_absolute() and str(p) == path, f"non-canonical {label}: {path}")
    require(all(part not in ("", ".", "..") for part in p.parts), f"escaping {label}: {path}")
    require(len(path.encode("utf-8")) <= 1024 and len(p.parts) <= 64,
            f"{label} limit exceeded: {path}")
    return path


def load_json(path: Path) -> dict:
    def unique_object(pairs: list[tuple[str, object]]) -> dict:
        value = {}
        for key, item in pairs:
            require(key not in value, f"duplicate JSON key in {path}: {key}")
            value[key] = item
        return value

    value = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_object)
    require(isinstance(value, dict), f"JSON object required: {path}")
    return value


def inventory(root: Path) -> dict[str, dict[str, object]]:
    require(root.is_dir() and not root.is_symlink(), f"missing platform directory: {root}")
    result: dict[str, dict[str, object]] = {}
    total = 0
    for path in root.rglob("*"):
        rel = canonical(path.relative_to(root).as_posix(), "release path")
        meta = path.lstat()
        require(not stat.S_ISLNK(meta.st_mode), f"symlink rejected: {rel}")
        require(meta.st_mode & 0o7000 == 0, f"special permission bits: {rel}")
        if stat.S_ISDIR(meta.st_mode):
            continue
        require(stat.S_ISREG(meta.st_mode), f"special file rejected: {rel}")
        mode = meta.st_mode & 0o777
        require(mode in (0o644, 0o755), f"non-release mode {mode:o}: {rel}")
        data = path.read_bytes()
        total += len(data)
        require(total <= MAX_TOTAL_BYTES, "release size limit exceeded")
        result[rel] = {
            "mode": "100755" if mode == 0o755 else "100644",
            "size": len(data), "sha256": hashlib.sha256(data).hexdigest(),
            "content_digest": hashlib.sha256(data).digest(),
            "executable": mode == 0o755,
        }
        require(len(result) <= MAX_FILES, "release file count limit exceeded")
    return result


def proof(files: dict[str, dict[str, object]], prefix: str = "",
          exclude: set[str] | None = None) -> dict[str, object]:
    selected = []
    for path, item in files.items():
        if prefix and not path.startswith(prefix.rstrip("/") + "/"):
            continue
        if exclude and path in exclude:
            continue
        rel = path[len(prefix.rstrip("/")) + 1:] if prefix else path
        selected.append((rel, item))
    selected.sort(key=lambda pair: pair[0].encode("utf-8"))
    h = hashlib.sha256(b"sha256-tree-v1\0D")
    h.update(struct.pack("<Q", len(selected)))
    for path, item in selected:
        encoded = path.encode("utf-8")
        h.update(b"F")
        h.update(struct.pack("<I", len(encoded)))
        h.update(encoded)
        h.update(struct.pack("<Q", int(item["size"])))
        h.update(item["content_digest"])
        h.update(b"\1" if item["executable"] else b"\0")
    return {"algorithm": "sha256-tree-v1", "digest": h.hexdigest(),
            "file_count": len(selected), "size": sum(int(i["size"]) for _, i in selected)}


def compare(expected: dict[str, dict[str, object]], actual: dict[str, dict[str, object]]) -> None:
    missing = sorted(set(expected) - set(actual))
    extra = sorted(set(actual) - set(expected))
    require(not missing, "missing files: " + ", ".join(missing[:8]))
    require(not extra, "unexpected files: " + ", ".join(extra[:8]))
    for path in sorted(expected):
        left, right = expected[path], actual[path]
        require(left["mode"] == right["mode"],
                f"mode mismatch: {path}: expected {left['mode']}, got {right['mode']}")
        require(left["size"] == right["size"] and left["sha256"] == right["sha256"],
                f"content mismatch: {path}")


def exclusion_match(path: str, pattern: str) -> bool:
    return (fnmatch.fnmatchcase(path, pattern) or
            (pattern.startswith("**/") and fnmatch.fnmatchcase(path, pattern[3:])))


def check_exclusions(root: Path, files: dict[str, dict[str, object]], document: dict) -> int:
    exact_keys(document, {"schema", "exclusions", "infra_source_exclusions"}, "exclusions")
    require(document["schema"] == "platform-content-exclusions-v1", "exclusion schema drift")
    exclusions = document.get("exclusions")
    require(isinstance(exclusions, list), "exclusion list missing")
    ids = []
    patterns = []
    for item in exclusions:
        require(isinstance(item, dict) and set(item) in ({"id", "paths"}, {"id", "policy"}),
                "invalid exclusion entry")
        ids.append(item.get("id"))
        for pattern in item.get("paths", []):
            require(isinstance(pattern, str) and pattern, "invalid exclusion pattern")
            patterns.append(pattern)
    require(len(ids) == len(set(ids)), "duplicate exclusion policy")
    require(REQUIRED_EXCLUSIONS <= set(ids), "required exclusion policy missing")
    for rel in files:
        p = PurePosixPath(rel)
        names = set(p.parts)
        lower = rel.lower()
        require(not (names & FORBIDDEN_NAMES), f"excluded path present: {rel}")
        require(not any(name.startswith("skill-reflect") for name in names),
                f"skill-reflect path present: {rel}")
        require("launchagent" not in lower, f"LaunchAgent path present: {rel}")
        require(not any(exclusion_match(rel, pattern) for pattern in patterns),
                f"excluded path present: {rel}")
        require(not (root / rel).is_symlink(), f"symlink escape present: {rel}")
    return len(exclusions)


def parse_catalog(data: bytes) -> list[dict[str, object]]:
    """Parse the schema-declared YAML subset without importing release code."""
    skills: list[dict[str, object]] = []
    current: dict[str, object] | None = None
    source: dict[str, object] | None = None
    seen_schema = seen_skills = False
    for raw in data.decode("utf-8").splitlines():
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        if raw.startswith("schema:") and current is None:
            require(raw == "schema: 1" and not seen_schema, "unsupported or duplicate catalog schema")
            seen_schema = True
            continue
        if raw == "skills:" and current is None:
            require(seen_schema and not seen_skills, "invalid catalog header")
            seen_skills = True
            continue
        if raw.startswith("  - name: "):
            current = {"name": raw.removeprefix("  - name: "), "recommended": None}
            source = None
            skills.append(current)
            continue
        require(current is not None, "catalog field outside skill")
        if raw in ("    recommended: true", "    recommended: false"):
            require(current["recommended"] is None, "duplicate recommended field")
            current["recommended"] = raw.endswith("true")
        elif raw == "    source:":
            require("source" not in current, "duplicate catalog source")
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
    require(len({name.casefold() for name in names}) == len(names), "duplicate folded catalog name")
    for skill in skills:
        name = skill["name"]
        source = skill.get("source")
        require(isinstance(name, str) and SKILL_NAME.fullmatch(name), "invalid skill name")
        require(isinstance(skill.get("recommended"), bool) and isinstance(source, dict), "invalid skill")
        kind = source.get("kind")
        require(kind in ("self", "git"), "invalid source kind")
        require(set(source) == ({"kind", "path"} if kind == "self" else
                                {"kind", "repo", "revision", "path"}), "invalid source fields")
        path = canonical(source["path"], "catalog source path")
        require(PurePosixPath(path).name == name, f"package path identity mismatch: {name}")
        if kind == "git":
            require(isinstance(source["revision"], str) and HEX_40.fullmatch(source["revision"]) and
                    source["revision"] != "0" * 40, "invalid Git pin")
            require(isinstance(source["repo"], str) and GIT_REPOSITORY.fullmatch(source["repo"]),
                    "invalid Git repository")
    return skills


def validate_schema(value: object, schema: dict, root: dict, path: str = "$") -> list[str]:
    """Validate the committed catalog against its local JSON Schema, offline."""
    if "$ref" in schema:
        ref = schema["$ref"]
        require(isinstance(ref, str) and ref.startswith("#/"), "external schema reference rejected")
        target: object = root
        for part in ref[2:].split("/"):
            target = target[part.replace("~1", "/").replace("~0", "~")]
        return validate_schema(value, target, root, path)
    errors: list[str] = []
    expected = schema.get("type")
    matches = {
        "object": isinstance(value, dict), "array": isinstance(value, list),
        "string": isinstance(value, str), "boolean": isinstance(value, bool),
        "integer": isinstance(value, int) and not isinstance(value, bool),
    }
    if expected in matches and not matches[expected]:
        return [f"{path}: expected {expected}"]
    if "const" in schema and value != schema["const"]:
        errors.append(f"{path}: const mismatch")
    if isinstance(value, dict):
        for key in schema.get("required", []):
            if key not in value:
                errors.append(f"{path}: missing {key}")
        properties = schema.get("properties", {})
        if schema.get("additionalProperties") is False:
            errors.extend(f"{path}: unexpected {key}" for key in value if key not in properties)
        for key, child in properties.items():
            if key in value:
                errors.extend(validate_schema(value[key], child, root, f"{path}.{key}"))
    elif isinstance(value, list):
        if len(value) < schema.get("minItems", 0):
            errors.append(f"{path}: too few items")
        if schema.get("uniqueItems"):
            encoded = [json.dumps(item, sort_keys=True) for item in value]
            if len(encoded) != len(set(encoded)):
                errors.append(f"{path}: duplicate items")
        if isinstance(schema.get("items"), dict):
            for index, item in enumerate(value):
                errors.extend(validate_schema(item, schema["items"], root, f"{path}[{index}]"))
    elif isinstance(value, str) and "pattern" in schema:
        if re.search(schema["pattern"], value) is None:
            errors.append(f"{path}: pattern mismatch")
    if "oneOf" in schema:
        branches = [not validate_schema(value, branch, root, path) for branch in schema["oneOf"]]
        if sum(branches) != 1:
            errors.append(f"{path}: expected exactly one oneOf match")
    return errors


def verify_catalog(root: Path, files: dict[str, dict[str, object]]) -> list[dict[str, object]]:
    raw = (root / "catalog/skills.yaml").read_bytes()
    skills = parse_catalog(raw)
    value = {"schema": 1, "skills": skills}
    schema = load_json(root / "catalog/schemas/skills.schema.json")
    errors = validate_schema(value, schema, schema)
    require(not errors, "catalog schema mismatch: " + "; ".join(errors[:4]))
    return skills


def verify_allowlist(document: dict) -> dict[tuple[str, str], dict]:
    exact_keys(document, {"schema", "sources", "generated"}, "allowlist")
    require(document["schema"] == "platform-content-allowlist-v1", "allowlist schema drift")
    require(document["generated"] == sorted(GENERATED_FILES), "generated file allowlist drift")
    sources = document["sources"]
    require(isinstance(sources, list) and sources, "allowlist sources missing")
    result = {}
    for source in sources:
        require(isinstance(source, dict), "invalid allowlist source")
        exact_keys(source, {"repository", "revision", "include", "exclude"}, "allowlist source")
        repository = source["repository"]
        revision = source["revision"]
        require(repository in ("cc-switch", "agent-skills", "dev-rules", "infra-skills") and
                isinstance(revision, str) and HEX_40.fullmatch(revision), "invalid allowlist source pin")
        key = (repository, revision)
        require(key not in result, "duplicate allowlist source")
        includes = source["include"]
        excludes = source["exclude"]
        require(isinstance(includes, list) and includes and isinstance(excludes, list), "invalid allowlist paths")
        includes = [canonical(path, "allowlist include") for path in includes]
        excludes = [canonical(path, "allowlist exclude") for path in excludes]
        require(len(includes) == len(set(includes)) and len(excludes) == len(set(excludes)),
                "duplicate allowlist path")
        require(all(any(path == include or path.startswith(include + "/") for include in includes)
                    for path in excludes), "allowlist exclude outside include")
        source["include"] = includes
        source["exclude"] = excludes
        result[key] = source
    repos = {repo for repo, _ in result}
    require(repos in ({"cc-switch"}, {"agent-skills", "dev-rules", "infra-skills"}),
            "required allowlist repository missing")
    return result


def source_destination(repository: str, revision: str, source_path: str) -> str:
    if repository == "cc-switch":
        return source_path
    if repository == "agent-skills":
        return "catalog/" + source_path
    if repository == "dev-rules":
        return "governance/" + source_path
    return f"catalog/source-snapshots/infra-skills/{revision}/{source_path}"


def verify_provenance(root: Path, files: dict[str, dict[str, object]], provenance: dict,
                      sources: dict[tuple[str, str], dict]) -> int:
    exact_keys(provenance, {"schema", "version", "source_repositories", "infra_ancestry", "files",
                            "generated_files", "license_conclusion", "license_blocker",
                            "distribution_clearance"}, "provenance")
    require(provenance["schema"] == "platform-provenance-v1" and
            provenance["license_conclusion"] == "NOASSERTION" and
            provenance["distribution_clearance"] == "not_granted" and
            provenance["license_blocker"] is None, "provenance license/schema drift")
    require(provenance["generated_files"] == sorted(GENERATED_FILES), "provenance generated files drift")
    entries = provenance["files"]
    require(isinstance(entries, list) and entries, "provenance files missing")
    destinations = set()
    source_objects = set()
    for entry in entries:
        require(isinstance(entry, dict), "invalid provenance entry")
        required = {"repository", "revision", "source_path", "source_mode", "git_blob", "destination",
                    "size", "sha256", "executable", "license"}
        require(set(entry) in (required, required | {"transformations"}), "provenance entry fields drift")
        dest = canonical(entry["destination"], "provenance destination")
        require(dest not in destinations and dest in files, f"invalid provenance destination: {dest}")
        destinations.add(dest)
        actual = files[dest]
        require(entry["source_mode"] == actual["mode"] and entry["executable"] is actual["executable"],
                f"provenance mode mismatch: {dest}")
        require(entry["sha256"] == actual["sha256"] and entry["size"] == actual["size"],
                f"provenance content mismatch: {dest}")
        require(entry["license"] == "NOASSERTION", f"license conclusion missing: {dest}")
        repository = entry["repository"]
        revision = entry["revision"]
        key = (repository, revision)
        require(key in sources and isinstance(revision, str) and HEX_40.fullmatch(revision),
                f"provenance source not allowlisted: {dest}")
        source = canonical(entry["source_path"], "provenance source path")
        source_key = (repository, revision, source)
        require(source_key not in source_objects, "duplicate provenance source object")
        source_objects.add(source_key)
        allowed = sources[key]
        require(any(source == include or source.startswith(include + "/")
                    for include in allowed["include"]) and
                not any(source == exclude or source.startswith(exclude + "/")
                        for exclude in allowed["exclude"]), f"provenance source not allowlisted: {dest}")
        require(dest == source_destination(repository, revision, source),
                f"provenance destination mapping mismatch: {dest}")
        blob = entry["git_blob"]
        require(isinstance(blob, str) and HEX_40.fullmatch(blob) and blob != "0" * 40,
                f"invalid provenance Git blob: {dest}")
        transformations = entry.get("transformations")
        if transformations is None:
            data = (root / dest).read_bytes()
            git_blob = hashlib.sha1(f"blob {len(data)}\0".encode() + data).hexdigest()
            require(blob == git_blob, f"provenance Git blob mismatch: {dest}")
        else:
            require(transformations == [PRIVATE_REDACTION] or (
                dest == "governance/scripts/gen_codex_agents.py" and transformations in (
                    LEGACY_GENERATOR_TRANSFORMATIONS,
                    [*LEGACY_GENERATOR_TRANSFORMATIONS, PRIVATE_REDACTION])),
                f"unapproved provenance transformation: {dest}")
    for (repository, revision), allowed in sources.items():
        for include in allowed["include"]:
            require(any((entry["repository"], entry["revision"]) == (repository, revision) and
                        (entry["source_path"] == include or
                         entry["source_path"].startswith(include + "/")) for entry in entries),
                    f"allowlist include has no provenance source: {repository}@{revision}:{include}")
    expected = set(files) - GENERATED_FILES
    require(destinations == expected,
            "provenance coverage mismatch: missing=" + ",".join(sorted(expected - destinations)[:4]) +
            " extra=" + ",".join(sorted(destinations - expected)[:4]))

    repositories = provenance["source_repositories"]
    require(isinstance(repositories, list), "source repositories missing")
    seen = set()
    for repo in repositories:
        exact_keys(repo, {"name", "revision", "tree", "parents", "notice_paths", "license_conclusion"},
                   "source repository")
        key = (repo["name"], repo["revision"])
        require(key in sources and key not in seen, "source repository/allowlist mismatch")
        seen.add(key)
        require(HEX_40.fullmatch(repo["tree"]), "source tree pin missing")
        require(isinstance(repo["parents"], list) and
                all(isinstance(parent, str) and HEX_40.fullmatch(parent) for parent in repo["parents"]),
                "source ancestry missing")
        notices = sorted({entry["source_path"] for entry in entries
                          if (entry["repository"], entry["revision"]) == key and
                          PurePosixPath(entry["source_path"]).name.upper() in
                          ("NOTICE", "NOTICE.TXT", "NOTICE.MD")})
        require(repo["notice_paths"] == notices, f"NOTICE not preserved: {key[0]}")
        license_value = repo["license_conclusion"]
        exact_keys(license_value, {"spdx", "review_required", "distribution_clearance", "reason"},
                   "repository license")
        require(license_value["spdx"] == "NOASSERTION" and license_value["review_required"] is True and
                license_value["distribution_clearance"] == "not_granted" and
                isinstance(license_value["reason"], str) and license_value["reason"],
                "repository license drift")
    require(seen == set(sources), "source repository coverage mismatch")

    infra_revisions = sorted(revision for repository, revision in sources if repository == "infra-skills")
    expected_pairs = {(left, right) for index, left in enumerate(infra_revisions)
                      for right in infra_revisions[index + 1:]}
    ancestry = provenance["infra_ancestry"]
    require(isinstance(ancestry, list), "infra ancestry matrix missing")
    actual_pairs = set()
    for item in ancestry:
        exact_keys(item, {"ancestor", "descendant", "is_ancestor"}, "infra ancestry")
        pair = (item["ancestor"], item["descendant"])
        require(pair in expected_pairs and pair not in actual_pairs and isinstance(item["is_ancestor"], bool),
                "invalid infra ancestry entry")
        actual_pairs.add(pair)
    require(actual_pairs == expected_pairs, "infra ancestry matrix incomplete")
    return len(entries)


def verify_package_identity(root: Path, path: str, name: str,
                            files: dict[str, dict[str, object]]) -> None:
    skill_path = f"{path}/SKILL.md"
    require(skill_path in files, f"package SKILL.md missing: {name}")
    text = (root / skill_path).read_text(encoding="utf-8")
    require(text.startswith("---\n"), f"package frontmatter missing: {name}")
    frontmatter = text.split("---", 2)[1]
    names = [line.removeprefix("name:").strip() for line in frontmatter.splitlines()
             if line.startswith("name:")]
    require(names == [name], f"package identity mismatch: {name}")


def verify_envelope(root: Path, files: dict[str, dict[str, object]], skills: list[dict[str, object]],
                    sources: dict[tuple[str, str], dict], provenance: dict) -> dict:
    release = load_json(root / "catalog/release.json")
    exact_keys(release, {"schema", "version", "digest_algorithm", "digest", "proof_scope",
                         "proof_file_count", "proof_size", "catalog", "governance",
                         "infra_source_snapshots", "execution_enabled", "provenance", "allowlist",
                         "exclusions"}, "release envelope")
    require(release["schema"] == "platform-release-envelope-v1", "release schema drift")
    require(release["digest_algorithm"] == "sha256-tree-v1" and
            isinstance(release["digest"], str) and HEX_64.fullmatch(release["digest"]),
            "release digest algorithm drift")
    require(release["proof_scope"] == {"root": "platform", "exclude": ["catalog/release.json"]},
            "release proof scope drift")
    require(release["execution_enabled"] is False and release["provenance"] == "catalog/provenance.json" and
            release["allowlist"] == "catalog/allowlist.json" and
            release["exclusions"] == "catalog/exclusions.json", "release execution/manifest reference drift")
    require(release["version"] == provenance["version"], "release/provenance version mismatch")
    actual_proof = proof(files, exclude={"catalog/release.json"})
    require(release["digest"] == actual_proof["digest"], "release digest mismatch")
    require(release["proof_file_count"] == actual_proof["file_count"] and
            release["proof_size"] == actual_proof["size"], "release proof counts mismatch")

    catalog = release["catalog"]
    exact_keys(catalog, {"path", "schema", "sha256", "size", "skill_count", "self_packages",
                         "git_packages_verified", "not_offline_verified_count"}, "release catalog")
    require(catalog["path"] == "catalog/skills.yaml" and catalog["schema"] == 1 and
            catalog["skill_count"] == len(skills), "release catalog identity mismatch")
    require(catalog["sha256"] == files["catalog/skills.yaml"]["sha256"] and
            catalog["size"] == files["catalog/skills.yaml"]["size"], "catalog raw hash mismatch")
    git_count = sum(skill["source"]["kind"] == "git" for skill in skills)
    require(catalog["git_packages_verified"] is False and
            catalog["not_offline_verified_count"] == git_count, "offline verification claim drift")
    expected_self = [skill for skill in skills if skill["source"]["kind"] == "self"]
    packages = catalog["self_packages"]
    require(isinstance(packages, list) and len(packages) == len(expected_self), "self package manifest mismatch")
    for package, skill in zip(packages, expected_self):
        exact_keys(package, {"name", "path", "proof"}, "self package")
        require(package["name"] == skill["name"] and
                package["path"] == "catalog/" + skill["source"]["path"], "self package identity mismatch")
        verify_package_identity(root, package["path"], package["name"], files)
        require(proof(files, package["path"] + "/") == package["proof"],
                f"self package proof mismatch: {package['name']}")

    governance = release["governance"]
    exact_keys(governance, {"path", "version", "generator_contract", "legacy_gitlink", "proof"},
               "release governance")
    require(governance["path"] == "governance" and governance["version"] == release["version"] and
            governance["generator_contract"] == "platform-generator-v1", "governance release identity drift")
    require(proof(files, "governance/") == governance["proof"], "governance proof mismatch")
    contract = load_json(root / "governance/governance.json")
    exact_keys(contract, {"schema", "version", "generator_contract", "legacy_gitlink", "legacy_sync_enabled",
                          "arbitrary_package_commands", "generated_preflight"}, "governance contract")
    require(contract["schema"] == "platform-governance-v1" and
            contract["version"] == release["version"] and
            contract["generator_contract"] == governance["generator_contract"] and
            contract["legacy_gitlink"] == governance["legacy_gitlink"] and
            contract["legacy_sync_enabled"] is False and
            contract["arbitrary_package_commands"] is False and
            contract["generated_preflight"] == "templates/preflight.sh", "governance lock mismatch")
    dev_rules = [revision for repository, revision in sources if repository == "dev-rules"]
    if dev_rules:
        require(dev_rules == [governance["legacy_gitlink"]], "governance source lock mismatch")
    else:
        require(isinstance(governance["legacy_gitlink"], str)
                and bool(HEX_40.fullmatch(governance["legacy_gitlink"])),
                "governance source lock mismatch")

    snapshots = release["infra_source_snapshots"]
    expected_snapshots = {(revision, package)
                          for (repository, revision), source in sources.items() if repository == "infra-skills"
                          for package in source["include"]}
    require(isinstance(snapshots, list), "infra snapshot manifest missing")
    actual_snapshots = set()
    for snapshot in snapshots:
        exact_keys(snapshot, {"package", "revision", "path", "complete_source_tree",
                              "excluded_source_paths", "execution_enabled", "proof"}, "infra snapshot")
        key = (snapshot["revision"], snapshot["package"])
        require(key in expected_snapshots and key not in actual_snapshots, "unexpected infra source snapshot")
        actual_snapshots.add(key)
        expected_path = f"catalog/source-snapshots/infra-skills/{key[0]}/{key[1]}"
        require(snapshot["path"] == expected_path and snapshot["execution_enabled"] is False,
                "infra executor/path activated")
        excluded = sorted(path for path in sources[("infra-skills", key[0])]["exclude"]
                          if path == key[1] or path.startswith(key[1] + "/"))
        require(snapshot["excluded_source_paths"] == excluded and
                snapshot["complete_source_tree"] is (not excluded), "infra snapshot exclusion drift")
        verify_package_identity(root, expected_path, key[1], files)
        require(proof(files, expected_path + "/") == snapshot["proof"],
                f"infra source snapshot proof mismatch: {snapshot['package']}")
    require(actual_snapshots == expected_snapshots, "infra source snapshot coverage mismatch")
    return release


def verify_exclusion_provenance(exclusions: dict, sources: dict[tuple[str, str], dict]) -> None:
    expected = {(revision, path) for (repository, revision), source in sources.items()
                if repository == "infra-skills" for path in source["exclude"]}
    records = exclusions["infra_source_exclusions"]
    require(isinstance(records, list), "infra exclusion provenance missing")
    actual = set()
    for record in records:
        exact_keys(record, {"revision", "source_path", "reason"}, "infra exclusion provenance")
        key = (record["revision"], record["source_path"])
        require(key in expected and key not in actual and isinstance(record["reason"], str) and record["reason"],
                "infra exclusion provenance drift")
        actual.add(key)
    require(actual == expected, "infra exclusion provenance coverage mismatch")


def verify_offline_report(document: dict, skills: list[dict[str, object]], release: dict) -> None:
    snapshots = {(snapshot["package"], snapshot["revision"]): snapshot
                 for snapshot in release["infra_source_snapshots"]}
    external = []
    for skill in skills:
        source = skill["source"]
        if source["kind"] != "git":
            continue
        snapshot = snapshots.get((source["path"], source["revision"]))
        external.append({
            "name": skill["name"], "repo": source["repo"], "revision": source["revision"],
            "path": source["path"], "offline_package_verified": False,
            "reason": ("filtered-or-inert-source-snapshot-only" if snapshot else
                       "external-repository-not-read"),
            **({"source_snapshot": snapshot["path"]} if snapshot else {}),
        })
    not_read = [entry for entry in external if entry["reason"] == "external-repository-not-read"]
    expected = {
        "schema": "platform-offline-verification-v1", "git_packages_verified": False,
        "git_package_count": len(external), "not_offline_verified_count": len(external),
        "external_packages_not_read_count": len(not_read),
        "infra_source_snapshots_only_count": len(release["infra_source_snapshots"]),
        "packages": external,
    }
    require(document == expected, "offline report drift")
    return len(external), len(not_read)


def verify_committed(platform: Path, actual: dict[str, dict[str, object]] | None = None) -> dict[str, object]:
    require(not platform.is_symlink(), "platform root must not be a symlink")
    platform = platform.resolve(strict=True)
    files = inventory(platform) if actual is None else actual
    exclusions = load_json(platform / "catalog/exclusions.json")
    exclusion_count = check_exclusions(platform, files, exclusions)
    check_private_identifiers(platform, files)
    skills = verify_catalog(platform, files)
    sources = verify_allowlist(load_json(platform / "catalog/allowlist.json"))
    provenance_count = verify_provenance(
        platform, files, load_json(platform / "catalog/provenance.json"), sources)
    release = verify_envelope(
        platform, files, skills, sources, load_json(platform / "catalog/provenance.json"))
    verify_exclusion_provenance(exclusions, sources)
    not_offline_verified, external_not_read = verify_offline_report(
        load_json(platform / "catalog/offline-report.json"), skills, release)
    return {
        "status": "ok", "file_count": len(files), "modes_checked": len(files),
        "catalog_entries_checked": len(skills), "provenance_files_checked": provenance_count,
        "allowlist_sources_checked": len(sources), "exclusion_policies_checked": exclusion_count,
        "release_digest": release["digest"], "git_packages_verified": False,
        "not_offline_verified": not_offline_verified,
        "external_packages_not_read": external_not_read,
        "license_conclusion": "NOASSERTION",
    }


def check_self_contained(platform: Path) -> dict[str, object]:
    report = verify_committed(platform)
    return {**report, "mode": "self-contained", "rebuilt_and_compared": False,
            "source_checkouts_required": False, "network_access_required": False}


def check(platform: Path, builder: Path, skills: Path, rules: Path, infra: Path) -> dict[str, object]:
    require(not platform.is_symlink(), "platform root must not be a symlink")
    platform = platform.resolve(strict=True)
    builder = builder.resolve(strict=True)
    actual = inventory(platform)
    exclusions = load_json(platform / "catalog/exclusions.json")
    check_exclusions(platform, actual, exclusions)

    with tempfile.TemporaryDirectory(prefix="platform-content-check-") as temp:
        lab = Path(temp)
        home = lab / "home"
        home.mkdir()
        rebuilt = lab / "rebuilt" / "platform"
        env = dict(os.environ)
        env.update({"HOME": str(home), "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_CONFIG_GLOBAL": os.devnull, "GIT_TERMINAL_PROMPT": "0",
                    "GIT_ALLOW_PROTOCOL": "", "PYTHONDONTWRITEBYTECODE": "1"})
        result = subprocess.run([
            sys.executable, "-I", "-B", str(builder),
            "--skills", str(skills.resolve(strict=True)),
            "--rules", str(rules.resolve(strict=True)),
            "--infra", str(infra.resolve(strict=True)),
            "--output", str(rebuilt),
        ], cwd=lab, env=env, capture_output=True, timeout=300, check=False)
        require(result.returncode == 0,
                "real rebuild failed: " + result.stderr.decode(errors="replace"))
        expected = inventory(rebuilt)
        # Full bytes/modes are compared first, then the security metadata is
        # parsed independently so provenance/exclusion regressions are explicit.
        compare(expected, actual)
        require(load_json(rebuilt / "catalog/provenance.json") ==
                load_json(platform / "catalog/provenance.json"), "provenance rebuild mismatch")
        require(load_json(rebuilt / "catalog/exclusions.json") == exclusions,
                "exclusion rebuild mismatch")
        require(not list(home.iterdir()), "checker/builder modified its isolated HOME")
    report = verify_committed(platform, actual)
    return {**report, "mode": "rebuild", "rebuilt_and_compared": True,
            "source_checkouts_required": True, "network_access_required": False}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", type=Path, default=Path("platform"))
    parser.add_argument("--builder", type=Path,
                        default=Path(__file__).with_name("build-platform-release.py"))
    parser.add_argument("--self-contained", action="store_true",
                        help="verify committed content and proofs without source checkouts or Git/network")
    parser.add_argument("--skills", type=Path, help="agent-skills checkout; enables deep rebuild mode")
    parser.add_argument("--rules", type=Path, help="dev-rules checkout; enables deep rebuild mode")
    parser.add_argument("--infra", type=Path, help="infra-skills checkout; enables deep rebuild mode")
    args = parser.parse_args()
    supplied = [args.skills, args.rules, args.infra]
    try:
        if args.self_contained:
            require(not any(supplied), "--self-contained cannot be combined with source checkouts")
            report = check_self_contained(args.platform)
        elif any(supplied):
            require(all(supplied), "--skills, --rules and --infra must be supplied together")
            report = check(args.platform, args.builder, args.skills, args.rules, args.infra)
        else:
            report = check_self_contained(args.platform)
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, json.JSONDecodeError,
            subprocess.SubprocessError) as error:
        print(f"platform-content-check: FAIL: {error}", file=sys.stderr)
        return 1
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
