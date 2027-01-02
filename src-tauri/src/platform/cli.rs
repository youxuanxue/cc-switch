//! CLI entrypoint for `cc-switch platform`: shares the exact same Core as Tauri commands.

use std::collections::{BTreeSet, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::commands::platform::{
    apply_project_with_bundle, detect_installed_skills_agents, inspect_project_sync,
    is_global_governance_synced, load_bundled_self_skills, sync_bundled_skills_with_db,
    sync_global_governance_from, ProjectGovernanceStatus,
};
use crate::config::get_app_config_dir;
use crate::database::Database;
use crate::platform::governance;
use crate::platform::lock::LockRole;
use crate::platform::registry;

const USAGE: &str = "\
Usage:
  cc-switch platform status [--json] [--platform-root <dir>]
  cc-switch platform sync-global [--json] [--platform-root <dir>]
  cc-switch platform sync-skills [<skill>... | --all] [--json] [--platform-root <dir>]
  cc-switch platform apply [<path>...] [--all] [--force] [--json] [--platform-root <dir>]
  cc-switch platform sync-all [--force] [--json] [--platform-root <dir>]
  cc-switch platform projects <list|add <path...>|remove <path...>> [--json]
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct CliSkillStatus {
    name: String,
    installed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct PlatformStatusReport {
    platform_root: String,
    bundled_version: String,
    global_governance_synced: bool,
    installed_agents: Vec<String>,
    skills: Vec<CliSkillStatus>,
    projects: Vec<ProjectGovernanceStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ApplyItemResult {
    path: String,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<ProjectGovernanceStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ApplySummary {
    bundled_version: String,
    applied: usize,
    failed: usize,
    results: Vec<ApplyItemResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SyncGlobalReport {
    platform_root: String,
    synced: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SyncSkillsReport {
    platform_root: String,
    skills: Vec<String>,
    in_use_agents: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SyncAllReport {
    platform_root: String,
    bundled_version: String,
    global_synced: bool,
    synced_skills: Vec<String>,
    projects: ApplySummary,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ProjectsListReport {
    projects: Vec<String>,
}

fn is_valid_platform_root(candidate: &Path) -> bool {
    candidate.join("catalog/skills.yaml").is_file()
        && candidate.join("governance/governance.json").is_file()
}

fn resolve_platform_root_from_exe(exe: &Path) -> Option<PathBuf> {
    let exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let exe_dir = exe.parent()?;
    let candidates = [
        // macOS .app bundle: Contents/MacOS/cc-switch -> Contents/Resources/platform
        exe_dir
            .parent()
            .map(|contents| contents.join("Resources/platform")),
        Some(exe_dir.join("platform")),
        Some(exe_dir.join("resources/platform")),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|candidate| is_valid_platform_root(candidate))
}

/// Resolve the bundled `platform/` directory without a Tauri `AppHandle`.
pub fn resolve_platform_root_cli(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = explicit {
        if is_valid_platform_root(dir) {
            return Ok(dir.to_path_buf());
        }
        return Err(format!(
            "invalid --platform-root (missing catalog/skills.yaml or governance/governance.json): {}",
            dir.display()
        ));
    }

    if let Ok(env_dir) = std::env::var("CC_SWITCH_PLATFORM_ROOT") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if is_valid_platform_root(&p) {
                return Ok(p);
            }
            return Err(format!(
                "invalid CC_SWITCH_PLATFORM_ROOT (missing catalog/skills.yaml or governance/governance.json): {}",
                p.display()
            ));
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(candidate) = resolve_platform_root_from_exe(&exe) {
            return Ok(candidate);
        }
    }

    if let Some(workspace) = Path::new(env!("CARGO_MANIFEST_DIR")).parent() {
        let candidate = workspace.join("platform");
        if is_valid_platform_root(&candidate) {
            return Ok(candidate);
        }
    }

    Err("bundled_platform_catalog_not_found".to_owned())
}

fn device_root() -> PathBuf {
    get_app_config_dir().join("platform/device")
}

#[derive(Default)]
struct ParsedFlags {
    json: bool,
    all: bool,
    force: bool,
    platform_root: Option<PathBuf>,
    positionals: Vec<String>,
}

fn parse_flags(
    args: &[String],
    allow_all: bool,
    allow_force: bool,
    allow_platform_root: bool,
) -> Result<ParsedFlags, String> {
    let mut parsed = ParsedFlags::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => parsed.json = true,
            "--all" if allow_all => parsed.all = true,
            "--force" if allow_force => parsed.force = true,
            "--platform-root" if allow_platform_root => {
                let Some(val) = args.get(i + 1) else {
                    return Err("missing value for --platform-root".to_owned());
                };
                parsed.platform_root = Some(PathBuf::from(val));
                i += 1;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option: {flag}"));
            }
            pos => parsed.positionals.push(pos.to_owned()),
        }
        i += 1;
    }
    Ok(parsed)
}

fn emit_json<T: Serialize>(value: &T, stdout: &mut impl Write) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| format!("json encode: {e}"))?;
    writeln!(stdout, "{text}").map_err(|e| format!("write stdout: {e}"))
}

fn active_agents_from_db() -> HashSet<String> {
    let Ok(db) = Database::init() else {
        return HashSet::new();
    };
    crate::skills_core::doctor(&db)
        .ok()
        .map(|doc| doc.in_use_agents.into_iter().collect())
        .unwrap_or_default()
}

fn run_status(args: &[String], stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    let flags = match parse_flags(args, false, false, true) {
        Ok(f) => f,
        Err(err) => {
            let _ = writeln!(stderr, "{err}\n{USAGE}");
            return 2;
        }
    };
    if !flags.positionals.is_empty() {
        let _ = writeln!(stderr, "unexpected arguments for status\n{USAGE}");
        return 2;
    }
    let platform_root = match resolve_platform_root_cli(flags.platform_root.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    };
    let bundled_version =
        match governance::read_bundled_governance(&platform_root.join("governance")) {
            Ok(m) => m.version,
            Err(err) => {
                let _ = writeln!(stderr, "read bundled governance: {}", err.code);
                return 1;
            }
        };
    let entries = match load_bundled_self_skills(&platform_root) {
        Ok(e) => e,
        Err(err) => {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    };
    let doctor_report = Database::init()
        .ok()
        .and_then(|db| crate::skills_core::doctor(&db).ok());
    let installed_names: HashSet<String> = doctor_report
        .as_ref()
        .map(|doc| {
            doc.library
                .iter()
                .map(|item| item.name.to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let active_set: HashSet<String> = doctor_report
        .as_ref()
        .map(|doc| doc.in_use_agents.iter().cloned().collect())
        .unwrap_or_default();
    let installed_agents = detect_installed_skills_agents(&active_set);
    let global_governance_synced = is_global_governance_synced(&platform_root, &installed_agents);
    let skills: Vec<CliSkillStatus> = entries
        .into_iter()
        .map(|(name, _, _)| CliSkillStatus {
            installed: installed_names.contains(&name.to_lowercase()),
            name,
        })
        .collect();
    let registered = match registry::list_managed_projects(&device_root()) {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    };
    let mut projects = Vec::with_capacity(registered.len());
    for proj in registered {
        match inspect_project_sync(&platform_root, Path::new(&proj)) {
            Ok(st) => projects.push(st),
            Err(_) => projects.push(ProjectGovernanceStatus {
                name: Path::new(&proj)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("project")
                    .to_owned(),
                path: proj,
                is_git: false,
                branch: None,
                status: "not_git".to_owned(),
                installed_version: None,
                bundled_version: bundled_version.clone(),
            }),
        }
    }

    let report = PlatformStatusReport {
        platform_root: platform_root.to_string_lossy().into_owned(),
        bundled_version,
        global_governance_synced,
        installed_agents,
        skills,
        projects,
    };

    if flags.json {
        if let Err(err) = emit_json(&report, stdout) {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    } else {
        let _ = writeln!(stdout, "platform_root: {}", report.platform_root);
        let _ = writeln!(stdout, "bundled_version: {}", report.bundled_version);
        let _ = writeln!(
            stdout,
            "global_governance_synced: {}",
            report.global_governance_synced
        );
        let _ = writeln!(
            stdout,
            "skills: {}",
            report
                .skills
                .iter()
                .map(|s| format!(
                    "{}({})",
                    s.name,
                    if s.installed {
                        "installed"
                    } else {
                        "available"
                    }
                ))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let _ = writeln!(stdout, "projects ({}):", report.projects.len());
        for p in &report.projects {
            let _ = writeln!(
                stdout,
                "  - {} [{}] ({} -> {})",
                p.path,
                p.status,
                p.installed_version.as_deref().unwrap_or("none"),
                p.bundled_version
            );
        }
    }
    0
}

fn run_sync_global(args: &[String], stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    let flags = match parse_flags(args, false, false, true) {
        Ok(f) => f,
        Err(err) => {
            let _ = writeln!(stderr, "{err}\n{USAGE}");
            return 2;
        }
    };
    if !flags.positionals.is_empty() {
        let _ = writeln!(stderr, "unexpected arguments for sync-global\n{USAGE}");
        return 2;
    }
    let platform_root = match resolve_platform_root_cli(flags.platform_root.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    };
    let active_set = active_agents_from_db();
    if let Err(err) = sync_global_governance_from(&platform_root, &active_set, LockRole::Cli) {
        let _ = writeln!(stderr, "{err}");
        return 1;
    }
    let report = SyncGlobalReport {
        platform_root: platform_root.to_string_lossy().into_owned(),
        synced: true,
    };
    if flags.json {
        if let Err(err) = emit_json(&report, stdout) {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    } else {
        let _ = writeln!(
            stdout,
            "synced global governance from {}",
            report.platform_root
        );
    }
    0
}

fn run_sync_skills(args: &[String], stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    let flags = match parse_flags(args, true, false, true) {
        Ok(f) => f,
        Err(err) => {
            let _ = writeln!(stderr, "{err}\n{USAGE}");
            return 2;
        }
    };
    if flags.all && !flags.positionals.is_empty() {
        let _ = writeln!(
            stderr,
            "cannot combine --all with explicit skill name(s)\n{USAGE}"
        );
        return 2;
    }
    let platform_root = match resolve_platform_root_cli(flags.platform_root.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    };
    let db = match Database::init() {
        Ok(db) => db,
        Err(err) => {
            let _ = writeln!(stderr, "open database failed: {err}");
            return 1;
        }
    };
    let (synced, doctor) =
        match sync_bundled_skills_with_db(&platform_root, &db, &flags.positionals, flags.all) {
            Ok(res) => res,
            Err(err) => {
                let _ = writeln!(stderr, "{err}");
                return 1;
            }
        };
    let report = SyncSkillsReport {
        platform_root: platform_root.to_string_lossy().into_owned(),
        skills: synced,
        in_use_agents: doctor.in_use_agents,
    };
    if flags.json {
        if let Err(err) = emit_json(&report, stdout) {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    } else if report.skills.is_empty() {
        let _ = writeln!(stdout, "no installed bundled skills to refresh");
    } else {
        let _ = writeln!(stdout, "synced skills: {}", report.skills.join(", "));
    }
    0
}

fn apply_targets(
    platform_root: &Path,
    targets: &[PathBuf],
    force: bool,
) -> Result<ApplySummary, String> {
    let bundled_version = governance::read_bundled_governance(&platform_root.join("governance"))
        .map_err(|e| format!("read bundled governance: {}", e.code))?
        .version;
    let mut results = Vec::with_capacity(targets.len());
    let mut applied = 0usize;
    let mut failed = 0usize;
    for target in targets {
        match apply_project_with_bundle(platform_root, target, force, LockRole::Cli) {
            Ok(status) => {
                applied += 1;
                results.push(ApplyItemResult {
                    path: status.path.clone(),
                    ok: true,
                    project: Some(status),
                    error: None,
                });
            }
            Err(err) => {
                failed += 1;
                results.push(ApplyItemResult {
                    path: target.to_string_lossy().into_owned(),
                    ok: false,
                    project: None,
                    error: Some(err),
                });
            }
        }
    }
    Ok(ApplySummary {
        bundled_version,
        applied,
        failed,
        results,
    })
}

fn run_apply(args: &[String], stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    let flags = match parse_flags(args, true, true, true) {
        Ok(f) => f,
        Err(err) => {
            let _ = writeln!(stderr, "{err}\n{USAGE}");
            return 2;
        }
    };
    if !flags.all && flags.positionals.is_empty() {
        let _ = writeln!(stderr, "specify project path(s) or --all\n{USAGE}");
        return 2;
    }
    let platform_root = match resolve_platform_root_cli(flags.platform_root.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    };
    let mut ordered = BTreeSet::new();
    for p in &flags.positionals {
        ordered.insert(registry::canonicalize_or_normalize(Path::new(p)));
    }
    if flags.all {
        match registry::list_managed_projects(&device_root()) {
            Ok(list) => {
                for p in list {
                    ordered.insert(registry::canonicalize_or_normalize(Path::new(&p)));
                }
            }
            Err(err) => {
                let _ = writeln!(stderr, "{err}");
                return 1;
            }
        }
    }
    let targets: Vec<PathBuf> = ordered.into_iter().map(PathBuf::from).collect();
    let summary = match apply_targets(&platform_root, &targets, flags.force) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    };
    if flags.json {
        if let Err(err) = emit_json(&summary, stdout) {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    } else if summary.results.is_empty() {
        let _ = writeln!(stdout, "no managed projects registered");
    } else {
        for item in &summary.results {
            if item.ok {
                let _ = writeln!(stdout, "OK   {} ({})", item.path, summary.bundled_version);
            } else {
                let _ = writeln!(
                    stdout,
                    "FAIL {} ({})",
                    item.path,
                    item.error.as_deref().unwrap_or("unknown")
                );
            }
        }
    }
    if summary.failed > 0 {
        1
    } else {
        0
    }
}

fn run_sync_all(args: &[String], stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    let flags = match parse_flags(args, false, true, true) {
        Ok(f) => f,
        Err(err) => {
            let _ = writeln!(stderr, "{err}\n{USAGE}");
            return 2;
        }
    };
    if !flags.positionals.is_empty() {
        let _ = writeln!(stderr, "unexpected arguments for sync-all\n{USAGE}");
        return 2;
    }
    let platform_root = match resolve_platform_root_cli(flags.platform_root.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    };
    let bundled_version =
        match governance::read_bundled_governance(&platform_root.join("governance")) {
            Ok(m) => m.version,
            Err(err) => {
                let _ = writeln!(stderr, "read bundled governance: {}", err.code);
                return 1;
            }
        };

    let mut errors = Vec::new();
    let active_set = active_agents_from_db();
    let global_synced =
        match sync_global_governance_from(&platform_root, &active_set, LockRole::Cli) {
            Ok(()) => true,
            Err(err) => {
                errors.push(format!("sync-global: {err}"));
                false
            }
        };

    let synced_skills = match Database::init() {
        Ok(db) => match sync_bundled_skills_with_db(&platform_root, &db, &[], false) {
            Ok((skills, _)) => skills,
            Err(err) => {
                errors.push(format!("sync-skills: {err}"));
                Vec::new()
            }
        },
        Err(err) => {
            errors.push(format!("sync-skills: open database failed: {err}"));
            Vec::new()
        }
    };

    let registered = match registry::list_managed_projects(&device_root()) {
        Ok(list) => list.into_iter().map(PathBuf::from).collect::<Vec<_>>(),
        Err(err) => {
            errors.push(format!("projects: {err}"));
            Vec::new()
        }
    };
    let projects = match apply_targets(&platform_root, &registered, flags.force) {
        Ok(summary) => summary,
        Err(err) => {
            errors.push(format!("apply: {err}"));
            ApplySummary {
                bundled_version: bundled_version.clone(),
                applied: 0,
                failed: registered.len(),
                results: Vec::new(),
            }
        }
    };

    let has_failure = !errors.is_empty() || projects.failed > 0;
    let report = SyncAllReport {
        platform_root: platform_root.to_string_lossy().into_owned(),
        bundled_version,
        global_synced,
        synced_skills,
        projects,
        errors,
    };

    if flags.json {
        if let Err(err) = emit_json(&report, stdout) {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    } else {
        let _ = writeln!(
            stdout,
            "sync-all ({}): global={}, skills={}, projects={}/{} ok",
            report.bundled_version,
            report.global_synced,
            if report.synced_skills.is_empty() {
                "none".to_owned()
            } else {
                report.synced_skills.join(",")
            },
            report.projects.applied,
            report.projects.applied + report.projects.failed
        );
        for item in &report.projects.results {
            if !item.ok {
                let _ = writeln!(
                    stdout,
                    "FAIL {} ({})",
                    item.path,
                    item.error.as_deref().unwrap_or("unknown")
                );
            }
        }
        for err in &report.errors {
            let _ = writeln!(stderr, "error: {err}");
        }
    }

    if has_failure {
        1
    } else {
        0
    }
}

fn run_projects(args: &[String], stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    let Some(sub) = args.first().map(String::as_str) else {
        let _ = writeln!(
            stderr,
            "missing projects subcommand (list|add|remove)\n{USAGE}"
        );
        return 2;
    };
    let flags = match parse_flags(&args[1..], false, false, false) {
        Ok(f) => f,
        Err(err) => {
            let _ = writeln!(stderr, "{err}\n{USAGE}");
            return 2;
        }
    };
    let dev_root = device_root();
    let list = match sub {
        "list" => {
            if !flags.positionals.is_empty() {
                let _ = writeln!(stderr, "unexpected arguments for projects list\n{USAGE}");
                return 2;
            }
            match registry::list_managed_projects(&dev_root) {
                Ok(l) => l,
                Err(err) => {
                    let _ = writeln!(stderr, "{err}");
                    return 1;
                }
            }
        }
        "add" => {
            if flags.positionals.is_empty() {
                let _ = writeln!(stderr, "projects add requires at least one path\n{USAGE}");
                return 2;
            }
            let paths: Vec<PathBuf> = flags.positionals.iter().map(PathBuf::from).collect();
            for p in &paths {
                if !p.join(".git").exists() {
                    let _ = writeln!(stderr, "not a Git repository: {}", p.display());
                    return 1;
                }
            }
            match registry::register_managed_projects(&dev_root, &paths, LockRole::Cli) {
                Ok(l) => l,
                Err(err) => {
                    let _ = writeln!(stderr, "{err}");
                    return 1;
                }
            }
        }
        "remove" => {
            if flags.positionals.is_empty() {
                let _ = writeln!(
                    stderr,
                    "projects remove requires at least one path\n{USAGE}"
                );
                return 2;
            }
            let paths: Vec<PathBuf> = flags.positionals.iter().map(PathBuf::from).collect();
            match registry::unregister_managed_projects(&dev_root, &paths, LockRole::Cli) {
                Ok(l) => l,
                Err(err) => {
                    let _ = writeln!(stderr, "{err}");
                    return 1;
                }
            }
        }
        other => {
            let _ = writeln!(stderr, "unknown projects subcommand: {other}\n{USAGE}");
            return 2;
        }
    };

    if flags.json {
        if let Err(err) = emit_json(&ProjectsListReport { projects: list }, stdout) {
            let _ = writeln!(stderr, "{err}");
            return 1;
        }
    } else {
        for p in list {
            let _ = writeln!(stdout, "{p}");
        }
    }
    0
}

/// Entrypoint for `cc-switch platform ...`.
pub fn run_cli(args: &[String], stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    let args = if args.first().map(String::as_str) == Some("platform") {
        &args[1..]
    } else {
        args
    };
    let Some(sub) = args.first().map(String::as_str) else {
        let _ = write!(stderr, "{USAGE}");
        return 2;
    };
    match sub {
        "-h" | "--help" | "help" => {
            let _ = write!(stdout, "{USAGE}");
            0
        }
        "status" => run_status(&args[1..], stdout, stderr),
        "sync-global" => run_sync_global(&args[1..], stdout, stderr),
        "sync-skills" => run_sync_skills(&args[1..], stdout, stderr),
        "apply" => run_apply(&args[1..], stdout, stderr),
        "sync-all" => run_sync_all(&args[1..], stdout, stderr),
        "projects" => run_projects(&args[1..], stdout, stderr),
        other => {
            let _ = writeln!(stderr, "unknown platform subcommand: {other}\n{USAGE}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::EnvVars;
    use serde_json::Value;
    use std::fs;

    fn bundled_platform_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("platform")
    }

    fn run_platform(args: &[&str]) -> (i32, String, String) {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_cli(&owned, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn rejects_unknown_subcommand_and_missing_apply_targets() {
        let (code, out, _) = run_platform(&["platform", "--help"]);
        assert_eq!(code, 0);
        assert!(out.contains("cc-switch platform sync-all"));

        let (code, _, err) = run_platform(&["platform", "bogus"]);
        assert_eq!(code, 2);
        assert!(err.contains("unknown platform subcommand"));

        let (code, _, err) = run_platform(&["platform", "apply"]);
        assert_eq!(code, 2);
        assert!(err.contains("specify project path(s) or --all"));

        let (code, _, err) = run_platform(&["platform", "status", "--nope"]);
        assert_eq!(code, 2);
        assert!(err.contains("unknown option"));
    }

    #[test]
    #[serial_test::serial]
    fn sync_global_writes_claude_md_and_agy_plugin() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(home.join(".gemini/antigravity")).unwrap();
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let platform = bundled_platform_root();
        let platform_str = platform.to_string_lossy().into_owned();

        let (code, out, err) = run_platform(&[
            "platform",
            "sync-global",
            "--json",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 0, "stderr={err}");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["synced"], true);
        assert!(home.join(".claude/CLAUDE.md").is_file());
        assert!(home
            .join(".gemini/config/plugins/cc-switch-platform/agents/xj-reviewer.md")
            .is_file());
    }

    #[test]
    #[serial_test::serial]
    fn projects_register_apply_all_drift_force_and_status() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let platform = bundled_platform_root();
        let platform_str = platform.to_string_lossy().into_owned();

        let repo_a = temp.path().join("repo-a");
        let repo_b = temp.path().join("repo-b");
        fs::create_dir_all(repo_a.join(".git")).unwrap();
        fs::create_dir_all(repo_b.join(".git")).unwrap();
        let a_str = repo_a.to_string_lossy().into_owned();
        let b_str = repo_b.to_string_lossy().into_owned();

        let (code, out, err) =
            run_platform(&["platform", "projects", "add", &a_str, &b_str, "--json"]);
        assert_eq!(code, 0, "stderr={err}");
        let added: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(added["projects"].as_array().unwrap().len(), 2);

        let (code, out, err) = run_platform(&[
            "platform",
            "apply",
            "--all",
            "--json",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 0, "stderr={err}");
        let applied: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(applied["applied"], 2);
        assert_eq!(applied["failed"], 0);

        let (code, out, err) = run_platform(&[
            "platform",
            "status",
            "--json",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 0, "stderr={err}");
        let status: Value = serde_json::from_str(&out).unwrap();
        let projects = status["projects"].as_array().unwrap();
        assert_eq!(projects.len(), 2);
        assert!(projects.iter().all(|p| p["status"] == "up_to_date"));

        // Introduce drift in repo-a: apply without --force must fail, with --force must recover
        fs::remove_file(repo_a.join(".cursor/rules/cc-switch-product-dev.mdc")).unwrap();
        fs::write(
            repo_a.join(".cursor/rules/cc-switch-product-dev.mdc"),
            b"drifted\n",
        )
        .unwrap();
        let (code, out, _) = run_platform(&[
            "platform",
            "apply",
            "--all",
            "--json",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 1);
        let drifted: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(drifted["applied"], 1);
        assert_eq!(drifted["failed"], 1);

        let (code, out, err) = run_platform(&[
            "platform",
            "apply",
            "--all",
            "--force",
            "--json",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 0, "stderr={err}");
        let forced: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(forced["applied"], 2);
        assert_eq!(forced["failed"], 0);

        let (code, out, err) = run_platform(&["platform", "projects", "remove", &b_str, "--json"]);
        assert_eq!(code, 0, "stderr={err}");
        let remaining: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(remaining["projects"].as_array().unwrap().len(), 1);
    }

    #[test]
    #[serial_test::serial]
    fn sync_skills_refreshes_installed_and_sync_all_converges_everything() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(home.join(".gemini/antigravity")).unwrap();
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let platform = bundled_platform_root();
        let platform_str = platform.to_string_lossy().into_owned();

        // Seed skills_core with antigravity + claude and an outdated local xj-review copy
        let db = Database::init().unwrap();
        crate::skills_core::open(&db, &["claude".to_owned(), "antigravity".to_owned()], &[])
            .unwrap();
        let old_skill = temp.path().join("old-skills/xj-review");
        fs::create_dir_all(&old_skill).unwrap();
        fs::write(
            old_skill.join("SKILL.md"),
            "---\nname: xj-review\ndescription: old version\n---\n# old\n",
        )
        .unwrap();
        crate::skills_core::import_paths(&db, &[old_skill]).unwrap();
        drop(db);

        let repo = temp.path().join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        let (code, _, err) = run_platform(&["platform", "projects", "add", &repo_str]);
        assert_eq!(code, 0, "stderr={err}");

        // sync-all refreshes global governance, installed xj-review (not uninstalled skills), and applies repo
        let (code, out, err) = run_platform(&[
            "platform",
            "sync-all",
            "--json",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 0, "stderr={err}");
        let report: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(report["global_synced"], true);
        assert_eq!(report["synced_skills"], serde_json::json!(["xj-review"]));
        assert_eq!(report["projects"]["applied"], 1);
        assert_eq!(report["projects"]["failed"], 0);

        let projected_skill =
            fs::read_to_string(home.join(".gemini/config/skills/xj-review/SKILL.md")).unwrap();
        assert!(projected_skill.contains("先对齐最新基线"));
        assert!(!home.join(".gemini/config/skills/spec-pack").exists());
        assert!(repo.join(".cc-switch/governance.lock.json").is_file());

        // Drift in repo: non-JSON sync-all must print per-project failure reason
        fs::remove_file(repo.join(".cursor/rules/cc-switch-product-dev.mdc")).unwrap();
        fs::write(
            repo.join(".cursor/rules/cc-switch-product-dev.mdc"),
            b"drifted\n",
        )
        .unwrap();
        let (code, out, _) =
            run_platform(&["platform", "sync-all", "--platform-root", &platform_str]);
        assert_eq!(code, 1);
        assert!(
            out.contains("FAIL ")
                && out.contains("managed_rule_modified:.cursor/rules/cc-switch-product-dev.mdc"),
            "expected failure details in human-readable sync-all output, got:\n{out}"
        );

        // Deduplicating canonical target paths in `apply <path> --all` must apply once, not twice
        let trailing_slash = format!("{}/", repo_str);
        let (code, out, err) = run_platform(&[
            "platform",
            "apply",
            &trailing_slash,
            "--all",
            "--force",
            "--json",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 0, "stderr={err}");
        let deduped: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(deduped["applied"], 1);
        assert_eq!(deduped["failed"], 0);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_platform_root_from_symlinked_macos_bundle_exe() {
        let temp = tempfile::tempdir().unwrap();
        let macos_dir = temp.path().join("CC Switch.app/Contents/MacOS");
        let platform_dir = temp
            .path()
            .join("CC Switch.app/Contents/Resources/platform");
        fs::create_dir_all(&macos_dir).unwrap();
        fs::create_dir_all(platform_dir.join("catalog")).unwrap();
        fs::create_dir_all(platform_dir.join("governance")).unwrap();
        let real_bin = macos_dir.join("cc-switch");
        fs::write(&real_bin, b"bin").unwrap();
        fs::write(platform_dir.join("catalog/skills.yaml"), b"schema: 1\n").unwrap();
        fs::write(
            platform_dir.join("governance/governance.json"),
            b"{\"schema\":\"platform-governance-v2\",\"version\":\"2027-01-02.1\"}\n",
        )
        .unwrap();

        let link_dir = temp.path().join("bin");
        fs::create_dir_all(&link_dir).unwrap();
        let symlink_bin = link_dir.join("cc-switch");
        std::os::unix::fs::symlink(&real_bin, &symlink_bin).unwrap();

        let resolved = resolve_platform_root_from_exe(&symlink_bin).unwrap();
        assert_eq!(resolved, fs::canonicalize(&platform_dir).unwrap());
    }

    #[test]
    #[serial_test::serial]
    fn sync_skills_cli_flags_dedup_isolation_and_projects_list_validation() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(home.join(".gemini/antigravity")).unwrap();
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let platform = bundled_platform_root();
        let platform_str = platform.to_string_lossy().into_owned();

        // Seed skills_core with claude + antigravity and an outdated xj-review
        let db = Database::init().unwrap();
        crate::skills_core::open(&db, &["claude".to_owned(), "antigravity".to_owned()], &[])
            .unwrap();
        let old_skill = temp.path().join("old-skills/xj-review");
        fs::create_dir_all(&old_skill).unwrap();
        fs::write(
            old_skill.join("SKILL.md"),
            "---\nname: xj-review\ndescription: old\n---\n# old\n",
        )
        .unwrap();
        crate::skills_core::import_paths(&db, &[old_skill]).unwrap();
        drop(db);

        // Combining --all with explicit skill names must exit 2
        let (code, _, err) = run_platform(&[
            "platform",
            "sync-skills",
            "xj-review",
            "--all",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 2);
        assert!(err.contains("cannot combine --all with explicit skill name(s)"));

        // Default `sync-skills` refreshes only installed skills and does NOT write global governance
        let (code, out, err) = run_platform(&[
            "platform",
            "sync-skills",
            "--json",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 0, "stderr={err}");
        let refreshed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(refreshed["skills"], serde_json::json!(["xj-review"]));
        assert!(!home.join(".claude/CLAUDE.md").exists());
        assert!(!home
            .join(".gemini/config/plugins/cc-switch-platform")
            .exists());
        assert!(!home.join(".gemini/config/skills/spec-pack").exists());

        // Duplicate positional skill names are deduplicated cleanly
        let (code, out, err) = run_platform(&[
            "platform",
            "sync-skills",
            "xj-review",
            "xj-review",
            "--json",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 0, "stderr={err}");
        let deduped: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(deduped["skills"], serde_json::json!(["xj-review"]));

        // `--all` installs all bundled skills
        let (code, out, err) = run_platform(&[
            "platform",
            "sync-skills",
            "--all",
            "--json",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 0, "stderr={err}");
        let all_report: Value = serde_json::from_str(&out).unwrap();
        let all_skills = all_report["skills"].as_array().unwrap();
        assert!(all_skills.len() >= 2);
        assert!(home
            .join(".gemini/config/skills/spec-pack/SKILL.md")
            .is_file());

        // `projects add` rejects non-git directories and `projects list --json` lists registered repos
        let not_git = temp.path().join("not-a-git-repo");
        fs::create_dir_all(&not_git).unwrap();
        let (code, _, _) =
            run_platform(&["platform", "projects", "add", &not_git.to_string_lossy()]);
        assert_eq!(code, 1);

        let git_repo = temp.path().join("git-repo");
        fs::create_dir_all(git_repo.join(".git")).unwrap();
        let (code, _, err) =
            run_platform(&["platform", "projects", "add", &git_repo.to_string_lossy()]);
        assert_eq!(code, 0, "stderr={err}");

        let (code, out, err) = run_platform(&["platform", "projects", "list", "--json"]);
        assert_eq!(code, 0, "stderr={err}");
        let listed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            listed["projects"],
            serde_json::json!([fs::canonicalize(&git_repo)
                .unwrap()
                .to_string_lossy()
                .into_owned()])
        );
    }

    #[test]
    #[serial_test::serial]
    fn sync_global_updates_rule_content_via_mirror_while_project_stays_up_to_date() {
        fn copy_dir_all(src: &Path, dst: &Path) {
            fs::create_dir_all(dst).unwrap();
            for entry in fs::read_dir(src).unwrap() {
                let entry = entry.unwrap();
                let ty = entry.file_type().unwrap();
                if ty.is_dir() {
                    copy_dir_all(&entry.path(), &dst.join(entry.file_name()));
                } else {
                    fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
                }
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);

        let copied_platform = temp.path().join("platform");
        copy_dir_all(&bundled_platform_root(), &copied_platform);
        let platform_str = copied_platform.to_string_lossy().into_owned();

        let repo = temp.path().join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        let (code, _, err) = run_platform(&["platform", "projects", "add", &repo_str]);
        assert_eq!(code, 0, "stderr={err}");
        let (code, _, err) = run_platform(&[
            "platform",
            "apply",
            "--all",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 0, "stderr={err}");

        // Edit product-dev.mdc in platform without changing governance.json version.
        let rule_path = copied_platform.join("governance/rules/product-dev.mdc");
        let updated = format!(
            "{}\n# zero-pr-rule-update\n",
            fs::read_to_string(&rule_path).unwrap()
        );
        fs::write(&rule_path, &updated).unwrap();

        let (code, _, err) =
            run_platform(&["platform", "sync-global", "--platform-root", &platform_str]);
        assert_eq!(code, 0, "stderr={err}");

        // Governed repo sees the updated rule immediately via symlink and stays up_to_date.
        assert_eq!(
            fs::read_to_string(repo.join(".cursor/rules/cc-switch-product-dev.mdc")).unwrap(),
            updated
        );
        let (code, out, err) = run_platform(&[
            "platform",
            "status",
            "--json",
            "--platform-root",
            &platform_str,
        ]);
        assert_eq!(code, 0, "stderr={err}");
        let status: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(status["projects"][0]["status"], "up_to_date");
    }
}
