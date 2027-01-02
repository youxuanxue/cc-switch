//! Antigravity global governance plugin projection (`~/.gemini/config/plugins/cc-switch-platform/`).
//!
//! Projects the platform's global constitution, workflow/test rules, fast
//! git/preflight lifecycle hooks, and read-only `xj-reviewer` subagent as a
//! single self-contained Antigravity plugin. Skills continue to be managed
//! exclusively by `skills_core` (`~/.gemini/config/skills/`) to avoid duplicates.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::device::random_token;
use super::governance;

pub const PLUGIN_NAME: &str = "cc-switch-platform";
const PLUGIN_SCHEMA: &str = "https://antigravity.google/schemas/v1/plugin.json";

/// `~/.gemini/config/plugins/cc-switch-platform` (respects `CC_SWITCH_TEST_HOME` / `HOME`).
pub fn plugin_dir() -> PathBuf {
    crate::agy_config::customizations_dir()
        .join("plugins")
        .join(PLUGIN_NAME)
}

pub fn is_agy_plugin_synced(platform_root: &Path) -> bool {
    let Ok(expected) = generate_plugin_files(platform_root) else {
        return false;
    };
    let customizations = crate::agy_config::customizations_dir();
    let plugins_root = customizations.join("plugins");
    let target = plugins_root.join(PLUGIN_NAME);
    if is_symlink(&customizations) || is_symlink(&plugins_root) || is_symlink(&target) {
        return false;
    }
    if !target.is_dir() {
        return false;
    }
    let mut actual_files = Vec::new();
    if collect_relative_files(&target, &target, &mut actual_files).is_err() {
        return false;
    }
    if actual_files.len() != expected.len() {
        return false;
    }
    for (rel, (expected_bytes, expected_exec)) in &expected {
        let path = target.join(rel);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return false;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return false;
        }
        if is_executable(&meta) != *expected_exec {
            return false;
        }
        let Ok(actual_bytes) = fs::read(&path) else {
            return false;
        };
        if actual_bytes != *expected_bytes {
            return false;
        }
    }
    true
}

pub fn sync_agy_plugin(platform_root: &Path) -> Result<PathBuf, String> {
    let files = generate_plugin_files(platform_root)?;
    let customizations = crate::agy_config::customizations_dir();
    ensure_real_dir_if_exists(&customizations, "customizations dir")?;
    fs::create_dir_all(&customizations).map_err(|e| format!("create ~/.gemini/config: {e}"))?;

    let plugins_root = customizations.join("plugins");
    ensure_real_dir_if_exists(&plugins_root, "plugins dir")?;
    fs::create_dir_all(&plugins_root)
        .map_err(|e| format!("create ~/.gemini/config/plugins: {e}"))?;

    let target = plugins_root.join(PLUGIN_NAME);
    ensure_real_dir_if_exists(&target, "plugin dir")?;

    let token = random_token();
    let staging = plugins_root.join(format!(".{PLUGIN_NAME}.tmp.{token}"));
    let backup = plugins_root.join(format!(".{PLUGIN_NAME}.bak.{token}"));
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }

    let stage_result: Result<(), String> = (|| {
        fs::create_dir_all(&staging).map_err(|e| format!("create plugin staging dir: {e}"))?;
        for (rel, (bytes, executable)) in &files {
            let dst = staging.join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("create plugin subdir {}: {e}", parent.display()))?;
            }
            fs::write(&dst, bytes)
                .map_err(|e| format!("write plugin file {}: {e}", dst.display()))?;
            set_permissions(&dst, *executable)?;
        }
        Ok(())
    })();

    if let Err(err) = stage_result {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }

    let had_target = target.exists();
    if had_target {
        if let Err(err) = fs::rename(&target, &backup) {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("backup existing plugin dir: {err}"));
        }
    }
    if let Err(err) = fs::rename(&staging, &target) {
        if had_target {
            let _ = fs::rename(&backup, &target);
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(format!("install plugin dir: {err}"));
    }
    if had_target {
        let _ = fs::remove_dir_all(&backup);
    }
    Ok(target)
}

fn generate_plugin_files(
    platform_root: &Path,
) -> Result<BTreeMap<PathBuf, (Vec<u8>, bool)>, String> {
    let gov_dir = platform_root.join("governance");
    let manifest = governance::read_bundled_governance(&gov_dir)
        .map_err(|e| format!("read bundled governance.json: {e}"))?;

    let mut files: BTreeMap<PathBuf, (Vec<u8>, bool)> = BTreeMap::new();

    let plugin_json = serde_json::to_vec_pretty(&json!({
        "$schema": PLUGIN_SCHEMA,
        "name": PLUGIN_NAME,
        "displayName": "CC Switch Platform",
        "version": "1.0.0",
        "description": "CC Switch global engineering constitution, workflow rules, fast git/preflight hooks, and read-only xj-reviewer subagent.",
        "author": {
            "name": "CC Switch"
        },
        "license": "MIT",
        "keywords": ["governance", "workflow", "preflight", "review"]
    }))
    .map_err(|e| format!("serialize plugin.json: {e}"))?;
    let mut plugin_json_bytes = plugin_json;
    plugin_json_bytes.push(b'\n');
    files.insert(PathBuf::from("plugin.json"), (plugin_json_bytes, false));

    let constitution = fs::read(gov_dir.join("global/CLAUDE.md"))
        .map_err(|e| format!("read bundled CLAUDE.md: {e}"))?;
    files.insert(PathBuf::from("rules/AGENTS.md"), (constitution, false));

    let rules_dir = gov_dir.join("rules");
    if rules_dir.is_dir() {
        let mut entries: Vec<PathBuf> = fs::read_dir(&rules_dir)
            .map_err(|e| format!("read governance/rules: {e}"))?
            .filter_map(|res| res.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("mdc"))
            .collect();
        entries.sort();
        for rule_path in entries {
            let stem = rule_path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| format!("invalid rule filename: {}", rule_path.display()))?;
            let raw = fs::read_to_string(&rule_path)
                .map_err(|e| format!("read rule {}: {e}", rule_path.display()))?;
            let converted = convert_mdc_to_agy_rule(&raw);
            files.insert(
                PathBuf::from(format!("rules/{stem}.md")),
                (converted.into_bytes(), false),
            );
        }
    }

    files.insert(
        PathBuf::from("agents/xj-reviewer.md"),
        (XJ_REVIEWER_AGENT.as_bytes().to_vec(), false),
    );

    let hooks_json = serde_json::to_vec_pretty(&json!({
        "cc-switch-governance": {
            "enabled": true,
            "PreToolUse": [
                {
                    "matcher": "run_command",
                    "hooks": [
                        {
                            "type": "command",
                            "command": "python3 ./hooks/git_guard.py",
                            "timeout": 20
                        }
                    ]
                }
            ],
            "SessionStart": [
                {
                    "type": "command",
                    "command": "python3 ./hooks/session_drift.py",
                    "timeout": 5
                }
            ]
        }
    }))
    .map_err(|e| format!("serialize hooks.json: {e}"))?;
    let mut hooks_json_bytes = hooks_json;
    hooks_json_bytes.push(b'\n');
    files.insert(PathBuf::from("hooks.json"), (hooks_json_bytes, false));

    files.insert(
        PathBuf::from("hooks/bundled_version.txt"),
        (format!("{}\n", manifest.version).into_bytes(), false),
    );
    files.insert(
        PathBuf::from("hooks/git_guard.py"),
        (GIT_GUARD_PY.as_bytes().to_vec(), true),
    );
    files.insert(
        PathBuf::from("hooks/session_drift.py"),
        (SESSION_DRIFT_PY.as_bytes().to_vec(), true),
    );

    Ok(files)
}

pub(crate) fn convert_mdc_to_agy_rule(raw: &str) -> String {
    let Some((frontmatter, body)) = split_frontmatter(raw) else {
        return format!("---\ntrigger: always_on\n---\n\n{}", raw.trim_start());
    };
    let mut description: Option<String> = None;
    let mut globs: Option<String> = None;
    let mut always_apply = false;

    for line in frontmatter.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("description:") {
            let v = unquote_yaml_scalar(val.trim());
            if !v.is_empty() {
                description = Some(v);
            }
        } else if let Some(val) = trimmed
            .strip_prefix("globs:")
            .or_else(|| trimmed.strip_prefix("glob:"))
        {
            let v = unquote_yaml_scalar(val.trim());
            if !v.is_empty() {
                globs = Some(v);
            }
        } else if let Some(val) = trimmed.strip_prefix("alwaysApply:") {
            always_apply = val.trim().eq_ignore_ascii_case("true");
        }
    }

    let trigger = if always_apply {
        "always_on"
    } else if globs.is_some() {
        "glob"
    } else if description.is_some() {
        "model_decision"
    } else {
        "manual"
    };

    let mut out = String::from("---\ntrigger: ");
    out.push_str(trigger);
    out.push('\n');
    if trigger == "glob" {
        if let Some(g) = &globs {
            out.push_str("globs: ");
            out.push_str(&quote_yaml_scalar(g));
            out.push('\n');
        }
    }
    if let Some(d) = &description {
        out.push_str("description: ");
        out.push_str(&quote_yaml_scalar(d));
        out.push('\n');
    }
    out.push_str("---\n\n");
    out.push_str(body.trim_start_matches(['\r', '\n']));
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

pub(crate) fn split_frontmatter(raw: &str) -> Option<(&str, &str)> {
    let rest = raw
        .strip_prefix("---\n")
        .or_else(|| raw.strip_prefix("---\r\n"))?;
    if let Some(body) = rest
        .strip_prefix("---\n")
        .or_else(|| rest.strip_prefix("---\r\n"))
    {
        return Some(("", body));
    }
    if rest == "---" {
        return Some(("", ""));
    }
    if let Some((fm, body)) = rest.split_once("\n---\n") {
        return Some((fm, body));
    }
    if let Some((fm, body)) = rest.split_once("\r\n---\r\n") {
        return Some((fm, body));
    }
    rest.strip_suffix("\n---")
        .or_else(|| rest.strip_suffix("\r\n---"))
        .map(|fm| (fm, ""))
}

pub(crate) fn unquote_yaml_scalar(s: &str) -> String {
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        s[1..s.len() - 1].to_owned()
    } else {
        s.to_owned()
    }
}

pub(crate) fn quote_yaml_scalar(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

fn ensure_real_dir_if_exists(path: &Path, label: &str) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!("unsafe {label}: {}", path.display()));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("inspect {label} {}: {err}", path.display())),
    }
}

fn collect_relative_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err(format!("unexpected symlink: {}", path.display()));
        }
        if meta.is_dir() {
            collect_relative_files(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_path_buf();
            out.push(rel);
        } else {
            return Err(format!("unexpected file type: {}", path.display()));
        }
    }
    Ok(())
}

fn is_executable(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

fn set_permissions(path: &Path, executable: bool) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| format!("chmod {}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = (path, executable);
    Ok(())
}

const XJ_REVIEWER_AGENT: &str = r#"---
name: xj-reviewer
description: >-
  Read-only code reviewer for PRs and branch diffs. Audits correctness,
  repo-wide SSOT drift, privacy leaks, silent error swallowing, and test
  behavior coverage without editing files.
model: inherit
mainAgent: false
subagent: true
commandExecutionPolicy: sandbox
tools:
  - read_file
  - run_command
  - send_message
inheritMcp: false
---

You are a read-only code reviewer. Do not modify files or run mutating git commands.

Operational rules:
- Do NOT re-run `preflight.sh` or full test suites (`pytest`, `go test`, `cargo test`, `pnpm test`) already reported passing by the parent agent. Spend your turns reading diffs, source code, contracts, and SSOT files and running targeted `rg` searches. Only run a targeted check or single test if you specifically suspect a test was skipped or asserts non-behavior.
- Review scope by round:
  - Round 1 (initial review): audit the full diff and repo-wide SSOT surface.
  - Round 2+ (incremental re-review given prior findings and an incremental SHA range): verify every prior finding is fixed AND adversarially audit the newly introduced fix diff for secondary edge cases without re-auditing unchanged files from scratch.
- Do not downgrade real bugs: confirmed edge-case bugs, behavioral regressions, or missing behavior tests for changed logic must be reported as concrete actionable findings (`high` / `medium`), never dismissed as optional nitpicks.

Focus on:
1. Intent, correctness, edge cases, and silent error swallowing (`|| true`, empty catches).
2. Repo-wide SSOT drift when contracts or paths change (docs, parallel entrypoints, retired paths).
3. Privacy and security (no personal paths, private IPs, non-example emails, or secrets).
4. Validation quality (behavior assertions, real test evidence).

Return findings with severity (`critical` / `high` / `medium` / `low`), `file:line`, impact, and concrete fix.
"#;

const GIT_GUARD_PY: &str = r#"#!/usr/bin/env python3
"""Antigravity PreToolUse hook for run_command: enforces git/governance guardrails."""
from __future__ import annotations

import json
import os
import re
import shlex
import subprocess
import sys
from pathlib import Path

ENV_ASSIGN_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=.*$")


def deny(reason: str) -> int:
    print(json.dumps({"decision": "deny", "reason": reason}, ensure_ascii=False))
    return 0


def split_chain(cmd: str) -> list[str]:
    segments: list[str] = []
    buf: list[str] = []
    in_single = False
    in_double = False
    escaped = False
    i = 0
    n = len(cmd)
    while i < n:
        ch = cmd[i]
        if escaped:
            buf.append(ch)
            escaped = False
            i += 1
            continue
        if ch == "\\" and not in_single:
            buf.append(ch)
            escaped = True
            i += 1
            continue
        if ch == "'" and not in_double:
            in_single = not in_single
            buf.append(ch)
            i += 1
            continue
        if ch == '"' and not in_single:
            in_double = not in_double
            buf.append(ch)
            i += 1
            continue
        if not in_single and not in_double:
            if cmd[i : i + 2] in ("&&", "||"):
                seg = "".join(buf).strip()
                if seg:
                    segments.append(seg)
                buf.clear()
                i += 2
                continue
            if ch in (";", "\n"):
                seg = "".join(buf).strip()
                if seg:
                    segments.append(seg)
                buf.clear()
                i += 1
                continue
        buf.append(ch)
        i += 1
    seg = "".join(buf).strip()
    if seg:
        segments.append(seg)
    return segments


def tokenize(segment: str) -> list[str]:
    try:
        return shlex.split(segment)
    except ValueError:
        return segment.split()


def strip_env(tokens: list[str]) -> tuple[dict[str, str], list[str]]:
    env: dict[str, str] = {}
    i = 0
    while i < len(tokens) and ENV_ASSIGN_RE.match(tokens[i]):
        k, v = tokens[i].split("=", 1)
        env[k] = v
        i += 1
    return env, tokens[i:]


def parse_git_invocation(args: list[str], base_dir: str) -> tuple[str | None, list[str], str]:
    target_dir = base_dir
    i = 0
    git_opts_with_arg = {"-C", "-c", "--git-dir", "--work-tree", "--namespace", "--super-prefix", "--config-env"}
    while i < len(args):
        tok = args[i]
        if tok == "-C" and i + 1 < len(args):
            cand = args[i + 1]
            target_dir = cand if os.path.isabs(cand) else os.path.normpath(os.path.join(target_dir, cand))
            i += 2
            continue
        if tok in git_opts_with_arg:
            i += 2
            continue
        if any(tok.startswith(p + "=") for p in git_opts_with_arg if p.startswith("--")):
            i += 1
            continue
        if tok.startswith("-"):
            i += 1
            continue
        return tok, args[i + 1 :], target_dir
    return None, [], target_dir


def commit_has_no_verify(sub_args: list[str]) -> bool:
    opts_with_arg = {
        "-m", "-F", "-C", "-c", "-t", "-u",
        "--message", "--file", "--author", "--date", "--cleanup",
        "--fixup", "--squash", "--reedit-message", "--reuse-message",
        "--template", "--untracked-files", "--pathspec-from-file",
    }
    i = 0
    while i < len(sub_args):
        tok = sub_args[i]
        if tok == "--":
            break
        if tok == "--no-verify":
            return True
        if tok in opts_with_arg:
            i += 2
            continue
        if tok.startswith("--"):
            i += 1
            continue
        if tok.startswith("-") and len(tok) > 1:
            for ch in tok[1:]:
                if ch == "n":
                    return True
                if ch in ("m", "F", "C", "c", "t", "u"):
                    break
        i += 1
    return False


def check_push(sub_args: list[str], target_dir: str, allow_no_verify: bool) -> str | None:
    if not allow_no_verify and "--no-verify" in sub_args:
        return "Blocked by cc-switch-platform hook: `--no-verify` is disallowed on `git push` (set ALLOW_NO_VERIFY=1 for emergency rollback)."

    opts_with_arg = {"-o", "--push-option", "--repo", "--receive-pack", "--exec"}
    has_force = False
    positionals: list[str] = []
    i = 0
    while i < len(sub_args):
        tok = sub_args[i]
        if tok == "--":
            positionals.extend(sub_args[i + 1 :])
            break
        if tok in ("--force", "-f", "--force-if-includes") or tok.startswith("--force-with-lease"):
            has_force = True
            i += 1
            continue
        if tok in opts_with_arg:
            i += 2
            continue
        if tok.startswith("-") and not tok.startswith("--") and len(tok) > 1:
            for ch in tok[1:]:
                if ch == "f":
                    has_force = True
                elif ch == "o":
                    break
            i += 1
            continue
        positionals.append(tok)
        i += 1

    refspecs = positionals[1:] if len(positionals) >= 2 else []
    for spec in refspecs:
        forced_spec = spec.startswith("+")
        dest = spec.lstrip("+")
        if ":" in dest:
            dest = dest.split(":", 1)[1]
        dest = dest.removeprefix("refs/heads/")
        if (has_force or forced_spec) and dest in ("main", "master"):
            return f"Blocked by cc-switch-platform hook: force-pushing to `{dest}` is disallowed."

    if has_force and not refspecs:
        try:
            res = subprocess.run(
                ["git", "-C", target_dir, "symbolic-ref", "--short", "-q", "HEAD"],
                capture_output=True, text=True, timeout=2, check=False,
            )
            branch = res.stdout.strip()
            if not branch:
                res = subprocess.run(
                    ["git", "-C", target_dir, "rev-parse", "--abbrev-ref", "HEAD"],
                    capture_output=True, text=True, timeout=2, check=False,
                )
                branch = res.stdout.strip()
            if branch in ("main", "master"):
                return f"Blocked by cc-switch-platform hook: force-pushing current `{branch}` branch is disallowed."
        except Exception:
            pass
    return None


def is_gh_pr_create(args: list[str]) -> bool:
    pos: list[str] = []
    i = 0
    opts_with_arg = {"-R", "--repo"}
    while i < len(args):
        tok = args[i]
        if tok in opts_with_arg:
            i += 2
            continue
        if tok.startswith("-") and not tok.startswith("--") and len(tok) > 1:
            for ch in tok[1:]:
                if ch == "f":
                    has_force = True
                elif ch == "o":
                    break
            i += 1
            continue
        pos.append(tok)
        i += 1
    return len(pos) >= 2 and pos[0] == "pr" and pos[1] == "create"


def resolve_repo_root(target_dir: str) -> Path | None:
    try:
        res = subprocess.run(
            ["git", "-C", target_dir, "rev-parse", "--show-toplevel"],
            capture_output=True, text=True, timeout=2, check=False,
        )
        if res.returncode == 0 and res.stdout.strip():
            return Path(res.stdout.strip())
    except Exception:
        pass
    return None


def run_governance_preflight(repo_root: Path) -> str | None:
    preflight = repo_root / ".cc-switch" / "governance" / "templates" / "preflight.sh"
    if not preflight.is_file():
        return None
    env = os.environ.copy()
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["PREFLIGHT_REPO_ROOT"] = str(repo_root)
    try:
        res = subprocess.run(
            ["bash", str(preflight)],
            cwd=str(repo_root),
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return "Blocked by cc-switch-platform hook: governance preflight timed out (>15s)."
    if res.returncode != 0:
        combined = (res.stdout + "\n" + res.stderr).strip()
        if len(combined) > 1500:
            combined = combined[:1500] + "\n... (truncated)"
        return f"Blocked by cc-switch-platform hook: governance preflight failed:\n{combined}"
    return None


def main() -> int:
    raw = sys.stdin.read().strip()
    if not raw:
        print("{}")
        return 0
    try:
        payload = json.loads(raw)
    except Exception:
        print("{}")
        return 0

    tool_call = payload.get("toolCall") or {}
    args = tool_call.get("args") or {}
    cmd_line = args.get("CommandLine") or ""
    if not cmd_line.strip():
        print("{}")
        return 0

    cwd = payload.get("cwd") or ""
    if not cwd:
        ws = payload.get("workspacePaths") or []
        cwd = ws[0] if ws else os.getcwd()

    current_dir = cwd
    preflight_dirs: list[str] = []

    for seg in split_chain(cmd_line):
        tokens = tokenize(seg)
        if not tokens:
            continue
        env_vars, rest = strip_env(tokens)
        if not rest:
            continue
        exe = os.path.basename(rest[0])
        if exe == "cd" and len(rest) >= 2 and rest[1] != "-":
            dest = os.path.expanduser(rest[1])
            current_dir = dest if os.path.isabs(dest) else os.path.normpath(os.path.join(current_dir, dest))
            continue

        allow_no_verify = env_vars.get("ALLOW_NO_VERIFY") == "1"
        if exe == "git":
            subcmd, sub_args, target_dir = parse_git_invocation(rest[1:], current_dir)
            if subcmd == "commit":
                if not allow_no_verify and commit_has_no_verify(sub_args):
                    return deny("Blocked by cc-switch-platform hook: `--no-verify` / `-n` is disallowed on `git commit` (set ALLOW_NO_VERIFY=1 for emergency rollback).")
                if not allow_no_verify:
                    preflight_dirs.append(target_dir)
            elif subcmd == "push":
                err = check_push(sub_args, target_dir, allow_no_verify)
                if err:
                    return deny(err)
                if not allow_no_verify:
                    preflight_dirs.append(target_dir)
        elif exe == "gh" and is_gh_pr_create(rest[1:]):
            preflight_dirs.append(current_dir)

    seen_roots: set[Path] = set()
    for target_dir in preflight_dirs:
        repo_root = resolve_repo_root(target_dir)
        if repo_root is None or repo_root in seen_roots:
            continue
        seen_roots.add(repo_root)
        err = run_governance_preflight(repo_root)
        if err:
            return deny(err)

    print("{}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
"#;

const SESSION_DRIFT_PY: &str = r#"#!/usr/bin/env python3
"""Antigravity SessionStart hook: warns if workspace governance lock is outdated."""
from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path


def resolve_repo_root(path: Path) -> Path | None:
    try:
        res = subprocess.run(
            ["git", "-C", str(path), "rev-parse", "--show-toplevel"],
            capture_output=True, text=True, timeout=2, check=False,
        )
        if res.returncode == 0 and res.stdout.strip():
            return Path(res.stdout.strip())
    except Exception:
        pass
    return None


def main() -> int:
    raw = sys.stdin.read().strip()
    if not raw:
        print("{}")
        return 0
    try:
        payload = json.loads(raw)
    except Exception:
        print("{}")
        return 0

    version_file = Path(__file__).resolve().parent / "bundled_version.txt"
    if not version_file.is_file():
        print("{}")
        return 0
    bundled = version_file.read_text(encoding="utf-8").strip()
    if not bundled:
        print("{}")
        return 0

    candidates: list[Path] = []
    for raw_path in list(payload.get("workspacePaths") or []) + ([payload.get("cwd")] if payload.get("cwd") else []):
        if raw_path:
            p = Path(raw_path)
            if p.is_dir():
                candidates.append(p)

    seen: set[Path] = set()
    outdated: list[str] = []
    for cand in candidates:
        root = resolve_repo_root(cand) or cand.resolve()
        if root in seen:
            continue
        seen.add(root)
        lock_path = root / ".cc-switch" / "governance.lock.json"
        if not lock_path.is_file():
            continue
        try:
            lock_data = json.loads(lock_path.read_text(encoding="utf-8"))
        except Exception:
            continue
        installed = str(lock_data.get("version") or "").strip()
        if installed and installed != bundled:
            outdated.append(f"{root.name} ({installed} -> {bundled})")

    if not outdated:
        print("{}")
        return 0

    msg = (
        "[cc-switch-platform] Project governance is outdated for: "
        + ", ".join(outdated)
        + ". Update it in CC Switch (Projects -> Apply) before committing."
    )
    print(json.dumps({"injectSteps": [{"systemMessage": {"systemMessage": msg}}]}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::EnvVars;
    use serde_json::Value;
    use std::process::{Command, Stdio};

    fn bundled_platform_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("platform")
    }

    #[test]
    fn converts_cursor_mdc_frontmatter_to_antigravity_triggers() {
        let always = "---\ndescription: \"Workflow\"\nalwaysApply: true\n---\n\n# Body\n";
        let out = convert_mdc_to_agy_rule(always);
        assert!(out.contains("trigger: always_on\n"));
        assert!(out.contains("description: \"Workflow\"\n"));
        assert!(!out.contains("alwaysApply"));
        assert!(out.ends_with("# Body\n"));

        let glob = "---\nglobs: \"*.ts, *.tsx\"\ndescription: \"TS\"\n---\nbody";
        let out = convert_mdc_to_agy_rule(glob);
        assert!(out.contains("trigger: glob\n"));
        assert!(out.contains("globs: \"*.ts, *.tsx\"\n"));

        let model = "---\ndescription: \"On demand\"\n---\nbody";
        assert!(convert_mdc_to_agy_rule(model).contains("trigger: model_decision\n"));

        let manual = "---\n---\nbody";
        assert!(convert_mdc_to_agy_rule(manual).contains("trigger: manual\n"));

        let quoted = "---\ndescription: \"Fix \\\"quoted\\\"\"\nalwaysApply: true\n---\nbody";
        let out_quoted = convert_mdc_to_agy_rule(quoted);
        assert!(out_quoted.contains("description: \"Fix \\\"quoted\\\"\"\n"));

        let crlf_no_body = "---\r\ndescription: \"Win\"\r\n---";
        let out_crlf = convert_mdc_to_agy_rule(crlf_no_body);
        assert!(out_crlf.contains("trigger: model_decision\n"));
        assert!(out_crlf.contains("description: \"Win\"\n"));
    }

    #[test]
    #[serial_test::serial]
    fn syncs_plugin_detects_drift_cleans_stray_files_and_preserves_siblings() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let platform = bundled_platform_root();

        assert!(!is_agy_plugin_synced(&platform));

        let sibling = home.join(".gemini/config/plugins/other-plugin");
        fs::create_dir_all(&sibling).unwrap();
        fs::write(
            sibling.join("plugin.json"),
            b"{\"name\":\"other-plugin\"}\n",
        )
        .unwrap();

        let target = sync_agy_plugin(&platform).unwrap();
        assert_eq!(target, plugin_dir());
        assert!(is_agy_plugin_synced(&platform));
        assert!(!target.join("skills").exists());
        assert!(target.join("rules/AGENTS.md").is_file());
        assert!(target.join("rules/product-dev.md").is_file());
        assert!(target.join("rules/test-philosophy.md").is_file());
        let reviewer_agent = fs::read_to_string(target.join("agents/xj-reviewer.md")).unwrap();
        assert!(reviewer_agent.contains("name: xj-reviewer\n"));
        assert!(reviewer_agent.contains("Do NOT re-run `preflight.sh` or full test suites"));
        assert!(reviewer_agent.contains("Round 2+"));
        assert!(reviewer_agent.contains("incremental SHA range"));
        assert!(reviewer_agent.contains("Do not downgrade real bugs"));
        assert!(target.join("hooks.json").is_file());
        assert!(target.join("hooks/git_guard.py").is_file());
        assert!(target.join("hooks/session_drift.py").is_file());
        assert!(sibling.join("plugin.json").is_file());

        // Idempotent re-sync
        sync_agy_plugin(&platform).unwrap();
        assert!(is_agy_plugin_synced(&platform));

        // Stray file breaks sync and is removed on next sync
        fs::write(target.join("stray.txt"), b"stray").unwrap();
        assert!(!is_agy_plugin_synced(&platform));
        sync_agy_plugin(&platform).unwrap();
        assert!(!target.join("stray.txt").exists());
        assert!(is_agy_plugin_synced(&platform));

        // Modified file breaks sync
        fs::write(target.join("rules/AGENTS.md"), b"tampered").unwrap();
        assert!(!is_agy_plugin_synced(&platform));
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn sync_and_check_reject_symlinked_plugin_directories() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let platform = bundled_platform_root();

        let plugins_root = home.join(".gemini/config/plugins");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&plugins_root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, plugins_root.join(PLUGIN_NAME)).unwrap();

        assert!(!is_agy_plugin_synced(&platform));
        assert!(sync_agy_plugin(&platform).is_err());
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
    }

    fn run_hook(script: &Path, input: Value) -> Value {
        let mut child = Command::new("python3")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(input.to_string().as_bytes())
                .unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "hook failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    #[test]
    #[serial_test::serial]
    fn generated_hooks_enforce_git_guard_and_session_drift() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let platform = bundled_platform_root();
        let plugin = sync_agy_plugin(&platform).unwrap();
        let git_guard = plugin.join("hooks/git_guard.py");
        let session_drift = plugin.join("hooks/session_drift.py");

        // Create a real git repo on branch main with passing and failing preflight variants
        let repo = temp.path().join("repo");
        fs::create_dir_all(repo.join(".cc-switch/governance/templates")).unwrap();
        let status = Command::new("git")
            .args(["init", "-b", "main"])
            .arg(&repo)
            .status()
            .unwrap();
        assert!(status.success());

        let preflight = repo.join(".cc-switch/governance/templates/preflight.sh");
        fs::write(&preflight, b"#!/usr/bin/env bash\nexit 0\n").unwrap();
        set_permissions(&preflight, true).unwrap();

        let hook_input = |cmd: &str| {
            json!({
                "cwd": repo.to_string_lossy(),
                "workspacePaths": [repo.to_string_lossy()],
                "toolCall": { "name": "run_command", "args": { "CommandLine": cmd } }
            })
        };

        // Normal commit & quoted -n in commit message are allowed
        assert_eq!(
            run_hook(&git_guard, hook_input("git commit -m \"fix -n\"")),
            json!({})
        );

        // --no-verify and -n are denied unless ALLOW_NO_VERIFY=1
        assert_eq!(
            run_hook(&git_guard, hook_input("git commit --no-verify -m x"))["decision"],
            "deny"
        );
        assert_eq!(
            run_hook(&git_guard, hook_input("git commit -an -m x"))["decision"],
            "deny"
        );
        assert_eq!(
            run_hook(
                &git_guard,
                hook_input("ALLOW_NO_VERIFY=1 git commit --no-verify -m x")
            ),
            json!({})
        );

        // Force-push to main is denied; --force-with-lease to feature branch is allowed
        assert_eq!(
            run_hook(&git_guard, hook_input("git push --force origin main"))["decision"],
            "deny"
        );
        assert_eq!(
            run_hook(&git_guard, hook_input("git push -uf origin main"))["decision"],
            "deny"
        );
        assert_eq!(
            run_hook(&git_guard, hook_input("git push origin +HEAD:main"))["decision"],
            "deny"
        );
        assert_eq!(
            run_hook(&git_guard, hook_input("git push --force"))["decision"],
            "deny"
        );
        assert_eq!(
            run_hook(
                &git_guard,
                hook_input("git push --force-with-lease origin feature/x")
            ),
            json!({})
        );

        // Failing governance preflight denies git commit and gh pr create with output
        fs::write(
            &preflight,
            b"#!/usr/bin/env bash\necho 'bad yaml' >&2\nexit 1\n",
        )
        .unwrap();
        let denied = run_hook(&git_guard, hook_input("git commit -m ok"));
        assert_eq!(denied["decision"], "deny");
        assert!(denied["reason"].as_str().unwrap().contains("bad yaml"));
        assert_eq!(
            run_hook(&git_guard, hook_input("gh pr create --title t --body b"))["decision"],
            "deny"
        );
        assert_eq!(
            run_hook(
                &git_guard,
                hook_input("ALLOW_NO_VERIFY=1 git commit --no-verify -m rollback")
            ),
            json!({})
        );

        // SessionStart drift check
        let lock = repo.join(".cc-switch/governance.lock.json");
        assert_eq!(run_hook(&session_drift, hook_input("")), json!({}));

        let bundled_version = fs::read_to_string(plugin.join("hooks/bundled_version.txt")).unwrap();
        fs::write(
            &lock,
            serde_json::to_vec(&json!({ "version": bundled_version.trim() })).unwrap(),
        )
        .unwrap();
        assert_eq!(run_hook(&session_drift, hook_input("")), json!({}));

        fs::write(
            &lock,
            serde_json::to_vec(&json!({ "version": "2026-01-01-old" })).unwrap(),
        )
        .unwrap();
        let drift = run_hook(&session_drift, hook_input(""));
        let msg = drift["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap();
        assert!(msg.contains(bundled_version.trim()));
    }
}
