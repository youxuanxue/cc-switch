#!/usr/bin/env python3
"""Verify platform/ content hygiene, structure, skill limits, and public-repo privacy."""
from __future__ import annotations

import argparse
import ipaddress
import json
from pathlib import Path, PurePosixPath
import re
import stat
import sys

DESCRIPTION_MAX = 1024
SKILL_NAME = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
HEX_40 = re.compile(r"^[0-9a-f]{40}$")
GIT_REPO = re.compile(r"^https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+\.git$")
FRONTMATTER_RE = re.compile(r"\A---\r?\n(.*?)\r?\n---(?:\r?\n|\Z)", re.DOTALL)
FORBIDDEN_NAMES = {
    "gemini0-launcher", ".registered-projects", "claude-with-token", "auto-merge-low-risk",
    "sync.sh", "sync-stats.sh", "check_sync_pull_main.py", "check_preflight_stage_drift.py",
    "install-launchagent.sh", "launchagent.plist", "install-upstream-merge-notify.sh",
}
IPV4_RE = re.compile(r"(?<![\d.])(?:\d{1,3}\.){3}\d{1,3}(?!\.?\d)")
HOME_RE = re.compile(
    r"/(Users|home)/(?!example(?![A-Za-z0-9._-])|Shared(?![A-Za-z0-9._-])|runner(?![A-Za-z0-9._-]))[A-Za-z0-9._-]+"
)
ENCODED_HOME_RE = re.compile(
    r"(?<![A-Za-z0-9])([-_])(Users|home)\1(?!example(?![A-Za-z0-9.])|Shared(?![A-Za-z0-9.])|runner(?![A-Za-z0-9.]))[A-Za-z0-9.]+"
)
EMAIL_RE = re.compile(r"([A-Za-z0-9._%+-]+)@([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,})")
SAFE_EMAIL_DOMAIN_RE = re.compile(
    r"^(?:.+\.)?(?:example\.(?:com|org|net|invalid)|users\.noreply\.github\.com)$|\.(?:example|invalid|test)$"
)
DOC_NETS = tuple(ipaddress.ip_network(n) for n in ("192.0.2.0/24", "198.51.100.0/24", "203.0.113.0/24"))


def require(cond: bool, msg: str) -> None:
    if not cond:
        raise RuntimeError(msg)


def canonical(path: object, label: str = "path") -> str:
    require(isinstance(path, str) and bool(path) and "\0" not in path and "\\" not in path, f"invalid {label}")
    p = PurePosixPath(path)
    require(not p.is_absolute() and str(p) == path and all(x not in ("", ".", "..") for x in p.parts),
            f"non-canonical {label}: {path}")
    return path


def load_json(path: Path) -> dict:
    def no_dups(pairs: list[tuple[str, object]]) -> dict:
        out: dict = {}
        for k, v in pairs:
            require(k not in out, f"duplicate JSON key in {path}: {k}")
            out[k] = v
        return out

    val = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=no_dups)
    require(isinstance(val, dict), f"JSON object required: {path}")
    return val


def is_public_safe_ipv4(text: str) -> bool:
    try:
        addr = ipaddress.IPv4Address(text)
    except ValueError:
        return True
    return (addr.is_loopback or addr.is_unspecified or addr.is_multicast
            or text.startswith("255.") or any(addr in net for net in DOC_NETS))


def scan_tree(root: Path) -> list[str]:
    require(root.exists() and not root.is_symlink() and root.is_dir(), f"missing platform directory: {root}")
    files: list[str] = []
    for path in sorted(root.rglob("*")):
        rel = canonical(path.relative_to(root).as_posix(), "platform path")
        parts = PurePosixPath(rel).parts
        require("__pycache__" not in parts and not path.name.endswith(".pyc"),
                f"python bytecode artifact rejected: {rel}")
        require(not (set(parts) & FORBIDDEN_NAMES), f"forbidden path present: {rel}")
        require(not any(p.startswith("skill-reflect") for p in parts), f"skill-reflect path present: {rel}")
        require("launchagent" not in rel.lower(), f"LaunchAgent path present: {rel}")
        meta = path.lstat()
        require(not stat.S_ISLNK(meta.st_mode), f"symlink rejected: {rel}")
        require(meta.st_mode & 0o7000 == 0, f"special permission bits: {rel}")
        if stat.S_ISDIR(meta.st_mode):
            continue
        require(stat.S_ISREG(meta.st_mode), f"special file rejected: {rel}")
        files.append(rel)
    return files


def check_privacy(root: Path, files: list[str]) -> None:
    for rel in files:
        try:
            text = (root / rel).read_bytes().decode("utf-8")
        except UnicodeDecodeError:
            continue
        for m in IPV4_RE.finditer(text):
            require(is_public_safe_ipv4(m.group(0)), f"private network address present: {rel}")
        require(not HOME_RE.search(text), f"personal home path present: {rel}")
        require(not ENCODED_HOME_RE.search(text), f"encoded personal home path present: {rel}")
        for m in EMAIL_RE.finditer(text):
            require(m.group(1).lower() == "noreply" or bool(SAFE_EMAIL_DOMAIN_RE.search(m.group(2).lower())),
                    f"non-example e-mail address present: {rel}")


def parse_catalog(data: bytes) -> list[dict[str, object]]:
    skills: list[dict[str, object]] = []
    cur: dict[str, object] | None = None
    src: dict[str, object] | None = None
    seen_schema = seen_skills = False
    for raw in data.decode("utf-8").splitlines():
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        if raw.startswith("schema:") and cur is None:
            require(raw == "schema: 1" and not seen_schema, "unsupported or duplicate catalog schema")
            seen_schema = True
        elif raw == "skills:" and cur is None:
            require(seen_schema and not seen_skills, "invalid catalog header")
            seen_skills = True
        elif raw.startswith("  - name: "):
            cur, src = {"name": raw.removeprefix("  - name: "), "recommended": None}, None
            skills.append(cur)
        elif cur is not None and raw in ("    recommended: true", "    recommended: false"):
            require(cur["recommended"] is None, "duplicate recommended field")
            cur["recommended"] = raw.endswith("true")
        elif cur is not None and raw == "    source:":
            require("source" not in cur, "duplicate catalog source")
            src = {}
            cur["source"] = src
        elif cur is not None and raw.startswith("      ") and src is not None and ": " in raw:
            k, v = raw.strip().split(": ", 1)
            require(k in ("kind", "repo", "revision", "path") and k not in src, f"invalid source field: {k}")
            src[k] = v
        else:
            raise RuntimeError(f"unsupported catalog syntax: {raw}")
    require(seen_schema and seen_skills and bool(skills), "incomplete catalog")
    names = [str(s["name"]) for s in skills]
    require(names == sorted(names) and len({n.casefold() for n in names}) == len(names), "catalog names not canonical")
    for s in skills:
        name, src = s["name"], s.get("source")
        require(isinstance(name, str) and bool(SKILL_NAME.fullmatch(name)), f"invalid skill name: {name}")
        require(isinstance(s.get("recommended"), bool) and isinstance(src, dict), f"invalid skill: {name}")
        kind = src.get("kind")
        require(kind in ("self", "git"), f"invalid source kind: {name}")
        require(set(src) == ({"kind", "path"} if kind == "self" else {"kind", "repo", "revision", "path"}),
                f"invalid source fields: {name}")
        require(PurePosixPath(canonical(src["path"], "source path")).name == name, f"skill path mismatch: {name}")
        if kind == "git":
            require(isinstance(src["revision"], str) and bool(HEX_40.fullmatch(src["revision"]))
                    and src["revision"] != "0" * 40, f"invalid Git pin: {name}")
            require(isinstance(src["repo"], str) and bool(GIT_REPO.fullmatch(src["repo"])), f"invalid Git repo: {name}")
    return skills


def parse_frontmatter(text: str) -> dict[str, str]:
    m = FRONTMATTER_RE.match(text)
    if not m:
        return {}
    out: dict[str, str] = {}
    lines, i = m.group(1).splitlines(), 0
    while i < len(lines):
        line = lines[i]
        if ":" not in line or line.startswith((" ", "\t", "#")):
            i += 1
            continue
        k, raw_v = line.split(":", 1)
        k, v = k.strip(), raw_v.strip()
        if v in (">", ">-", "|", "|-"):
            folded, block, i = v.startswith(">"), [], i + 1
            while i < len(lines) and (lines[i].startswith((" ", "\t")) or not lines[i].strip()):
                block.append(lines[i].strip())
                i += 1
            out[k] = (" ".join(p for p in block if p) if folded else "\n".join(block)).strip()
            continue
        if len(v) >= 2 and v[0] == v[-1] and v[0] in ("'", '"'):
            v = v[1:-1]
        out[k], i = v, i + 1
    return out


def check_catalog(root: Path) -> list[dict[str, object]]:
    skills = parse_catalog((root / "catalog/skills.yaml").read_bytes())
    load_json(root / "catalog/schemas/skills.schema.json")
    for s in skills:
        src = s["source"]
        if src["kind"] != "self":
            continue
        name = str(s["name"])
        skill_dir = root / "catalog" / str(src["path"])
        require(skill_dir.is_dir() and not skill_dir.is_symlink(), f"missing skill directory: {name}")
        skill_md = skill_dir / "SKILL.md"
        require(skill_md.is_file() and not skill_md.is_symlink(), f"missing SKILL.md: {name}")
        raw = skill_md.read_bytes()
        require(not raw.startswith(b"\xef\xbb\xbf"), f"SKILL.md has UTF-8 BOM: {name}")
        text = raw.decode("utf-8")
        require(bool(FRONTMATTER_RE.match(text)), f"missing SKILL.md frontmatter: {name}")
        fm = parse_frontmatter(text)
        require(fm.get("name", "").strip() == name, f"SKILL.md frontmatter name mismatch: {name}")
        desc = fm.get("description", "").strip()
        require(bool(desc), f"SKILL.md frontmatter description missing: {name}")
        require(len(desc) <= DESCRIPTION_MAX,
                f"SKILL.md description exceeds Codex {DESCRIPTION_MAX}-char limit ({len(desc)}): {name}")
    require((root / "catalog/spec-pack/NOTICE").is_file(), "missing required NOTICE: catalog/spec-pack/NOTICE")
    return skills


def check_governance(root: Path) -> tuple[str, int]:
    gov = load_json(root / "governance/governance.json")
    require(set(gov) == {"schema", "version"}, "governance.json fields drift")
    require(gov["schema"] == "platform-governance-v2", "invalid governance schema")
    version = gov["version"]
    require(isinstance(version, str) and bool(version.strip()), "invalid governance version")
    require((root / "governance/global/CLAUDE.md").is_file(), "missing governance/global/CLAUDE.md")
    rules = sorted(p for p in (root / "governance/rules").glob("*.mdc") if p.is_file())
    require(bool(rules), "missing governance/rules/*.mdc")
    preflight = root / "governance/templates/preflight.sh"
    require(preflight.is_file() and bool(preflight.lstat().st_mode & 0o111),
            "governance/templates/preflight.sh missing or not executable")
    return version, len(rules)


def verify(platform: Path) -> dict[str, object]:
    require(not platform.is_symlink(), "platform root must not be a symlink")
    root = platform.resolve(strict=True)
    files = scan_tree(root)
    check_privacy(root, files)
    skills = check_catalog(root)
    version, rule_count = check_governance(root)
    return {
        "status": "ok", "file_count": len(files), "catalog_skills": len(skills),
        "governance_version": version, "governance_rules": rule_count,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", type=Path, default=Path("platform"))
    parser.add_argument("--self-contained", action="store_true",
                        help="accepted for CLI compatibility (checks are always offline)")
    args = parser.parse_args()
    try:
        report = verify(args.platform)
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, json.JSONDecodeError) as error:
        print(f"platform-content-check: FAIL: {error}", file=sys.stderr)
        return 1
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
