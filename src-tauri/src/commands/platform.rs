//! Tauri commands for bundled platform skills, global CLAUDE.md sync, and
//! one-click project governance inspection/application.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{Manager, State};

use crate::config::get_app_config_dir;
use crate::platform::governance;
use crate::platform::lock::{LockRole, ProcessLock};
use crate::platform::project;
use crate::store::AppState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundledPlatformSkill {
    pub name: String,
    pub path: String,
    pub description: String,
    pub installed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundledPlatformCatalog {
    pub platform_root: String,
    pub library_root: String,
    pub installed_agents: Vec<String>,
    pub global_claude_md_synced: bool,
    pub skills: Vec<BundledPlatformSkill>,
}

#[derive(Debug, Deserialize)]
struct BundledSkillsYaml {
    skills: Vec<BundledSkillYamlEntry>,
}

#[derive(Debug, Deserialize)]
struct BundledSkillYamlEntry {
    name: String,
    source: BundledSkillSource,
}

#[derive(Debug, Deserialize)]
struct BundledSkillSource {
    kind: String,
    #[serde(default)]
    path: String,
}

pub(super) fn resolve_bundled_platform_root(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    if let Ok(resource_dir) = app.path().resource_dir() {
        let candidate = resource_dir.join("platform");
        if candidate.join("catalog/skills.yaml").is_file() {
            return Ok(candidate);
        }
    }
    if let Some(workspace) = Path::new(env!("CARGO_MANIFEST_DIR")).parent() {
        let candidate = workspace.join("platform");
        if candidate.join("catalog/skills.yaml").is_file() {
            return Ok(candidate);
        }
    }
    Err("bundled_platform_catalog_not_found".to_owned())
}

fn read_skill_md_description(skill_dir: &Path) -> String {
    let Ok(text) = fs::read_to_string(skill_dir.join("SKILL.md")) else {
        return String::new();
    };
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return String::new();
    };
    let Some((frontmatter, _)) = rest.split_once("\n---") else {
        return String::new();
    };
    let mut lines = frontmatter.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some(raw) = line.trim_start().strip_prefix("description:") {
            let val = raw.trim();
            if matches!(val, ">" | ">-" | "|" | "|-") {
                let mut parts = Vec::new();
                while let Some(next) = lines.peek() {
                    if next.starts_with(' ') || next.starts_with('\t') || next.trim().is_empty() {
                        let trimmed = next.trim();
                        if !trimmed.is_empty() {
                            parts.push(trimmed.to_owned());
                        }
                        lines.next();
                    } else {
                        break;
                    }
                }
                return parts.join(" ");
            }
            return val.trim_matches(|c| c == '"' || c == '\'').to_owned();
        }
    }
    String::new()
}

pub(crate) fn load_bundled_self_skills(
    platform_root: &Path,
) -> Result<Vec<(String, String, PathBuf)>, String> {
    let raw = fs::read_to_string(platform_root.join("catalog/skills.yaml"))
        .map_err(|_| "bundled_skills_yaml_unreadable".to_owned())?;
    let parsed: BundledSkillsYaml =
        serde_yaml::from_str(&raw).map_err(|_| "bundled_skills_yaml_invalid".to_owned())?;
    let mut out = Vec::new();
    for entry in parsed.skills {
        if entry.source.kind != "self" || entry.source.path.is_empty() {
            continue;
        }
        let dir = platform_root.join("catalog").join(&entry.source.path);
        if dir.join("SKILL.md").is_file() {
            out.push((entry.name, entry.source.path, dir));
        }
    }
    Ok(out)
}

#[tauri::command]
pub async fn platform_bundled_skills(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<BundledPlatformCatalog, String> {
    let platform_root = resolve_bundled_platform_root(&app)?;
    let entries = load_bundled_self_skills(&platform_root)?;
    let library_root = get_app_config_dir().join("skills");
    super::run_db_task::<_, String, _>(&state, move |state| {
        let doctor_report = crate::skills_core::doctor(&state.db).ok();
        let installed_names: std::collections::HashSet<String> = doctor_report
            .as_ref()
            .map(|doc| {
                doc.library
                    .iter()
                    .map(|item| item.name.to_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        let active_set: std::collections::HashSet<String> = doctor_report
            .as_ref()
            .map(|doc| doc.in_use_agents.iter().cloned().collect())
            .unwrap_or_default();
        let installed_agents = detect_installed_skills_agents(&active_set);
        let global_claude_md_synced =
            is_global_governance_synced(&platform_root, &installed_agents);
        let skills = entries
            .into_iter()
            .map(|(name, rel_path, dir)| {
                let installed = installed_names.contains(&name.to_lowercase());
                let description = read_skill_md_description(&dir);
                BundledPlatformSkill {
                    name,
                    path: rel_path,
                    description,
                    installed,
                }
            })
            .collect();
        Ok(BundledPlatformCatalog {
            platform_root: platform_root.to_string_lossy().into_owned(),
            library_root: library_root.to_string_lossy().into_owned(),
            installed_agents,
            global_claude_md_synced,
            skills,
        })
    })
    .await
}

fn find_cli_binary(names: &[&str]) -> bool {
    let home = crate::config::get_home_dir();
    let mut search_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for extra in [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        home.join(".local/bin"),
        home.join(".npm-global/bin"),
        home.join(".cargo/bin"),
        home.join(".opencode/bin"),
    ] {
        if !search_dirs.contains(&extra) {
            search_dirs.push(extra);
        }
    }
    for dir in &search_dirs {
        for bin in names {
            let candidate = dir.join(bin);
            if candidate.is_file() {
                return true;
            }
        }
    }
    false
}

pub(crate) fn detect_installed_skills_agents(
    active_set: &std::collections::HashSet<String>,
) -> Vec<String> {
    const ALL_TOKENS: [&str; 19] = [
        "claude",
        "codex",
        "gemini",
        "grokbuild",
        "opencode",
        "hermes",
        "pi",
        "mcode",
        "kimi",
        "dsh",
        "antigravity",
        "omp",
        "copilot",
        "workbuddy",
        "workbuddy-ai",
        "codebuddy",
        "zcode",
        "qoder",
        "cursor",
    ];
    let home = crate::config::get_home_dir();
    let mut out = Vec::new();
    for token in ALL_TOKENS {
        if active_set.contains(token) {
            out.push(token.to_owned());
            continue;
        }
        let detected = match token {
            "claude" => find_cli_binary(&["claude"]),
            "codex" => find_cli_binary(&["codex"]),
            "gemini" => find_cli_binary(&["gemini"]),
            "grokbuild" => find_cli_binary(&["grok", "grokbuild"]),
            "opencode" => {
                find_cli_binary(&["opencode"]) || Path::new("/Applications/OpenCode.app").is_dir()
            }
            "hermes" => find_cli_binary(&["hermes"]),
            "pi" => find_cli_binary(&["pi"]),
            "mcode" => find_cli_binary(&["mcode"]),
            "kimi" => find_cli_binary(&["kimi"]),
            "dsh" => find_cli_binary(&["dsh"]),
            "omp" => find_cli_binary(&["omp"]),
            "copilot" => find_cli_binary(&["copilot"]),
            "codebuddy" => find_cli_binary(&["codebuddy"]),
            "zcode" => find_cli_binary(&["zcode"]) || Path::new("/Applications/ZCode.app").is_dir(),
            "qoder" => find_cli_binary(&["qoder"]) || Path::new("/Applications/Qoder.app").is_dir(),
            "cursor" => {
                Path::new("/Applications/Cursor.app").is_dir() || find_cli_binary(&["cursor"])
            }
            "antigravity" => {
                Path::new("/Applications/Antigravity.app").is_dir()
                    || home.join(".gemini/antigravity").is_dir()
                    || find_cli_binary(&["agy", "antigravity"])
            }
            "workbuddy" => Path::new("/Applications/WorkBuddy.app").is_dir(),
            "workbuddy-ai" => Path::new("/Applications/WorkBuddy AI.app").is_dir(),
            _ => false,
        };
        if detected {
            out.push(token.to_owned());
        }
    }
    out
}

fn is_global_claude_md_synced(platform_root: &Path) -> bool {
    let Ok(expected) = fs::read_to_string(platform_root.join("governance/global/CLAUDE.md")) else {
        return false;
    };
    let target = crate::config::get_home_dir().join(".claude/CLAUDE.md");
    let Ok(actual) = fs::read_to_string(&target) else {
        return false;
    };
    actual.contains(expected.trim())
}

fn sync_global_claude_md_from(platform_root: &Path) -> Result<(), String> {
    const START: &str = "<!-- cc-switch-platform:managed:start -->";
    const END: &str = "<!-- cc-switch-platform:managed:end -->";
    let expected = fs::read_to_string(platform_root.join("governance/global/CLAUDE.md"))
        .map_err(|e| format!("read bundled CLAUDE.md: {e}"))?;
    let block = format!("{START}\n{}\n{END}", expected.trim());
    let claude_dir = crate::config::get_home_dir().join(".claude");
    fs::create_dir_all(&claude_dir).map_err(|e| format!("create ~/.claude: {e}"))?;
    let target = claude_dir.join("CLAUDE.md");
    let next = match fs::read_to_string(&target) {
        Ok(existing) => {
            if let (Some(s), Some(e)) = (existing.find(START), existing.find(END)) {
                let after = &existing[e + END.len()..];
                format!("{}{}{}", &existing[..s], block, after)
            } else {
                format!("{block}\n\n{existing}")
            }
        }
        Err(_) => format!("{block}\n"),
    };
    fs::write(&target, next).map_err(|e| format!("write ~/.claude/CLAUDE.md: {e}"))
}

pub(crate) fn is_global_governance_synced(
    platform_root: &Path,
    installed_agents: &[String],
) -> bool {
    let has_claude = installed_agents.iter().any(|a| a == "claude");
    let has_agy = installed_agents.iter().any(|a| a == "antigravity");
    if !has_claude && !has_agy {
        return is_global_claude_md_synced(platform_root);
    }
    let claude_ok = !has_claude || is_global_claude_md_synced(platform_root);
    let agy_ok = !has_agy || crate::platform::agy_plugin::is_agy_plugin_synced(platform_root);
    claude_ok && agy_ok
}

pub(crate) fn sync_global_governance_from(
    platform_root: &Path,
    active_agents: &std::collections::HashSet<String>,
    role: LockRole,
) -> Result<(), String> {
    let device_root = get_app_config_dir().join("platform/device");
    let _lock = ProcessLock::new(device_root.join("locks/platform.lock"), role)
        .acquire()
        .map_err(|_| "operation_lock_busy".to_owned())?;
    sync_global_claude_md_from(platform_root)?;
    let agy_detected = detect_installed_skills_agents(active_agents)
        .iter()
        .any(|a| a == "antigravity")
        || crate::agy_config::customizations_dir().exists();
    if agy_detected {
        crate::platform::agy_plugin::sync_agy_plugin(platform_root)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn platform_sync_global_claude_md(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    let platform_root = resolve_bundled_platform_root(&app)?;
    let active_set = super::run_db_task::<_, String, _>(&state, move |state| {
        let active_set = crate::skills_core::doctor(&state.db)
            .ok()
            .map(|doc| {
                doc.in_use_agents
                    .into_iter()
                    .collect::<std::collections::HashSet<_>>()
            })
            .unwrap_or_default();
        Ok(active_set)
    })
    .await?;
    tokio::task::spawn_blocking(move || {
        sync_global_governance_from(&platform_root, &active_set, LockRole::Desktop)
    })
    .await
    .map_err(|e| format!("task join error: {e}"))??;
    Ok(true)
}

pub(crate) fn sync_bundled_skills_with_db(
    platform_root: &Path,
    db: &crate::database::Database,
    names: &[String],
    all_bundled: bool,
) -> Result<(Vec<String>, crate::skills_core::DoctorReport), String> {
    let entries = load_bundled_self_skills(platform_root)?;
    let by_name: BTreeMap<String, PathBuf> = entries
        .into_iter()
        .map(|(name, _, dir)| (name, dir))
        .collect();
    let current = crate::skills_core::doctor(db).map_err(|e| e.to_string())?;
    let existing: std::collections::HashSet<String> = current
        .library
        .iter()
        .map(|item| item.name.to_lowercase())
        .collect();
    let requested: Vec<String> = if !names.is_empty() {
        let mut seen = std::collections::HashSet::new();
        names
            .iter()
            .filter(|name| seen.insert(name.to_lowercase()))
            .cloned()
            .collect()
    } else if all_bundled {
        by_name.keys().cloned().collect()
    } else {
        by_name
            .keys()
            .filter(|name| existing.contains(&name.to_lowercase()))
            .cloned()
            .collect()
    };
    let mut to_import = Vec::new();
    let mut to_refresh = Vec::new();
    let mut synced = Vec::new();
    for name in requested {
        let dir = by_name
            .get(&name)
            .ok_or_else(|| format!("unknown_bundled_skill:{name}"))?;
        synced.push(name.clone());
        if existing.contains(&name.to_lowercase()) {
            to_refresh.push((name, dir.clone()));
            continue;
        }
        to_import.push(dir.clone());
    }
    if !to_import.is_empty() {
        crate::skills_core::import_paths(db, &to_import).map_err(|e| e.to_string())?;
    }
    if !to_refresh.is_empty() {
        crate::skills_core::refresh_bundled_skills(db, &to_refresh).map_err(|e| e.to_string())?;
    }
    let doctor = crate::skills_core::doctor(db).map_err(|e| e.to_string())?;
    Ok((synced, doctor))
}

#[tauri::command]
pub async fn platform_install_bundled_skills(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    names: Vec<String>,
) -> Result<crate::skills_core::DoctorReport, String> {
    let platform_root = resolve_bundled_platform_root(&app)?;
    let platform_for_skills = platform_root.clone();
    let report = super::run_db_task::<_, String, _>(&state, move |state| {
        let (_, report) =
            sync_bundled_skills_with_db(&platform_for_skills, &state.db, &names, true)?;
        Ok(report)
    })
    .await?;

    let sync_claude = report.in_use_agents.iter().any(|a| a == "claude");
    let sync_agy = report.in_use_agents.iter().any(|a| a == "antigravity");
    if sync_claude || sync_agy {
        let _ = tokio::task::spawn_blocking(move || {
            let device_root = get_app_config_dir().join("platform/device");
            let _lock = match ProcessLock::new(
                device_root.join("locks/platform.lock"),
                LockRole::Desktop,
            )
            .acquire()
            {
                Ok(lock) => lock,
                Err(err) => {
                    log::warn!(
                        "failed to acquire platform lock for global governance sync after bundled skills install: {err:?}"
                    );
                    return;
                }
            };
            if sync_claude {
                if let Err(err) = sync_global_claude_md_from(&platform_root) {
                    log::warn!(
                        "failed to sync global CLAUDE.md after bundled skills install: {err}"
                    );
                }
            }
            if sync_agy {
                if let Err(err) = crate::platform::agy_plugin::sync_agy_plugin(&platform_root) {
                    log::warn!(
                        "failed to sync Antigravity platform plugin after bundled skills install: {err}"
                    );
                }
            }
        })
        .await;
    }

    Ok(report)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectGovernanceStatus {
    pub path: String,
    pub name: String,
    pub is_git: bool,
    pub branch: Option<String>,
    /// "not_applied" | "outdated" | "up_to_date" | "not_git"
    pub status: String,
    pub installed_version: Option<String>,
    pub bundled_version: String,
}

fn read_git_branch(project_root: &Path) -> (bool, Option<String>) {
    let dot_git = project_root.join(".git");
    if !dot_git.exists() {
        return (false, None);
    }
    let head_path = if dot_git.is_dir() {
        dot_git.join("HEAD")
    } else if let Ok(text) = fs::read_to_string(&dot_git) {
        if let Some(gitdir) = text.trim().strip_prefix("gitdir:") {
            let p = PathBuf::from(gitdir.trim());
            if p.is_absolute() {
                p.join("HEAD")
            } else {
                project_root.join(p).join("HEAD")
            }
        } else {
            return (true, None);
        }
    } else {
        return (true, None);
    };
    let branch = fs::read_to_string(head_path).ok().and_then(|head| {
        let trimmed = head.trim();
        trimmed
            .strip_prefix("ref: refs/heads/")
            .map(str::to_owned)
            .or_else(|| Some(trimmed.chars().take(10).collect()))
    });
    (true, branch)
}

pub(crate) fn inspect_project_sync(
    platform_root: &Path,
    project_root: &Path,
) -> Result<ProjectGovernanceStatus, String> {
    let bundled_version = governance::read_bundled_governance(&platform_root.join("governance"))
        .map_err(|e| e.code.to_owned())?
        .version;
    let name = project_root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("project")
        .to_owned();
    let (is_git, branch) = read_git_branch(project_root);
    if !is_git {
        return Ok(ProjectGovernanceStatus {
            path: project_root.to_string_lossy().into_owned(),
            name,
            is_git: false,
            branch: None,
            status: "not_git".to_owned(),
            installed_version: None,
            bundled_version,
        });
    }
    let lock_path = project_root.join(governance::PROJECT_LOCK_PATH);
    let installed_version = fs::read_to_string(&lock_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<governance::ProjectLock>(&raw).ok())
        .map(|lock| lock.version);
    let status = if !lock_path.is_file() {
        "not_applied"
    } else if project::check_project(project_root, platform_root).is_ok() {
        "up_to_date"
    } else {
        "outdated"
    };
    Ok(ProjectGovernanceStatus {
        path: project_root.to_string_lossy().into_owned(),
        name,
        is_git: true,
        branch,
        status: status.to_owned(),
        installed_version,
        bundled_version,
    })
}

/// One-click project governance apply. Acquires the cross-process lock,
/// aligns/adopts device-local state with the repository's on-disk lock
/// version, writes the minimal version lock safely, and runs the
/// rollback-capable dirfd projection.
pub(crate) fn apply_project_with_bundle(
    platform_root: &Path,
    project_root: &Path,
    force: bool,
    role: LockRole,
) -> Result<ProjectGovernanceStatus, String> {
    if !project_root.join(".git").exists() {
        return Err("所选目录不是 Git 仓库".to_owned());
    }
    let governance_root = platform_root.join("governance");
    let manifest =
        governance::read_bundled_governance(&governance_root).map_err(|e| e.code.to_owned())?;
    let device_root = get_app_config_dir().join("platform/device");
    let _lock = ProcessLock::new(device_root.join("locks/platform.lock"), role)
        .acquire()
        .map_err(|_| "operation_lock_busy".to_owned())?;

    let cc_switch_existed = project_root.join(".cc-switch").exists();

    let state_rollback =
        project::prepare_device_state_for_apply(&device_root, project_root, &governance_root)
            .map_err(|e| e.wire_message())?;

    let lock = governance::ProjectLock::for_version(&manifest.version);
    let mut lock_bytes =
        serde_json::to_vec_pretty(&lock).map_err(|_| "project_lock_encoding_failed")?;
    lock_bytes.push(b'\n');
    let prev_lock = match project::write_project_lock_safely(project_root, &lock_bytes) {
        Ok(prev) => prev,
        Err(err) => {
            state_rollback.restore();
            return Err(err.wire_message());
        }
    };

    if let Err(err) = project::apply_with_device_options(
        project_root,
        &governance_root,
        Some(&device_root),
        force,
    ) {
        project::restore_project_lock_safely(
            project_root,
            prev_lock.as_deref(),
            !cc_switch_existed,
        );
        state_rollback.restore();
        return Err(err.wire_message());
    }

    if let Err(err) = crate::platform::registry::register_managed_projects_unlocked(
        &device_root,
        &[project_root.to_path_buf()],
    ) {
        log::warn!("failed to record managed project in device registry: {err}");
    }

    inspect_project_sync(platform_root, project_root)
}

#[tauri::command]
pub async fn platform_list_managed_projects() -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(move || {
        let device_root = get_app_config_dir().join("platform/device");
        crate::platform::registry::list_managed_projects(&device_root)
    })
    .await
    .map_err(|e| format!("task join failed: {e}"))?
}

#[tauri::command]
pub async fn platform_register_managed_projects(paths: Vec<String>) -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(move || {
        let device_root = get_app_config_dir().join("platform/device");
        let buf_paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        crate::platform::registry::register_managed_projects(
            &device_root,
            &buf_paths,
            LockRole::Desktop,
        )
    })
    .await
    .map_err(|e| format!("task join failed: {e}"))?
}

#[tauri::command]
pub async fn platform_unregister_managed_project(path: String) -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(move || {
        let device_root = get_app_config_dir().join("platform/device");
        crate::platform::registry::unregister_managed_projects(
            &device_root,
            &[PathBuf::from(path)],
            LockRole::Desktop,
        )
    })
    .await
    .map_err(|e| format!("task join failed: {e}"))?
}

#[tauri::command]
pub async fn platform_inspect_project(
    app: tauri::AppHandle,
    path: String,
) -> Result<ProjectGovernanceStatus, String> {
    let platform_root = resolve_bundled_platform_root(&app)?;
    let project_root = PathBuf::from(&path);
    inspect_project_sync(&platform_root, &project_root)
}

#[tauri::command]
pub async fn platform_apply_project(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    path: String,
    force: Option<bool>,
) -> Result<ProjectGovernanceStatus, String> {
    let platform_root = resolve_bundled_platform_root(&app)?;
    let project_root = PathBuf::from(&path);
    let force = force.unwrap_or(false);
    super::run_db_task::<_, String, _>(&state, move |_state| {
        apply_project_with_bundle(&platform_root, &project_root, force, LockRole::Desktop)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::governance::PROJECT_LOCK_PATH;
    use crate::test_support::EnvVars;
    use serde_json::{json, Value};

    fn bundled_platform_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("platform")
    }

    #[test]
    #[serial_test::serial]
    fn one_click_project_apply_converges_and_writes_minimal_lock() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let project = temp.path().join("project");
        fs::create_dir_all(project.join(".git")).unwrap();
        fs::write(project.join("AGENTS.md"), b"User project text.\n").unwrap();
        fs::create_dir_all(project.join(".cursor/rules")).unwrap();
        fs::write(project.join(".cursor/rules/custom.mdc"), b"custom\n").unwrap();
        let platform = bundled_platform_root();

        let before = inspect_project_sync(&platform, &project).unwrap();
        assert_eq!(before.status, "not_applied");

        let applied =
            apply_project_with_bundle(&platform, &project, false, LockRole::Desktop).unwrap();
        assert_eq!(applied.status, "up_to_date");
        assert_eq!(
            applied.installed_version.as_deref(),
            Some(applied.bundled_version.as_str())
        );
        let registered = crate::platform::registry::list_managed_projects(
            &home.join(".cc-switch/platform/device"),
        )
        .unwrap();
        assert_eq!(
            registered,
            vec![fs::canonicalize(&project)
                .unwrap()
                .to_string_lossy()
                .into_owned()]
        );

        let lock_json: Value =
            serde_json::from_slice(&fs::read(project.join(PROJECT_LOCK_PATH)).unwrap()).unwrap();
        assert_eq!(lock_json, json!({ "version": applied.bundled_version }));

        let agents = fs::read_to_string(project.join("AGENTS.md")).unwrap();
        assert!(agents.contains(project::MANAGED_START));
        assert!(agents.contains("User project text."));
        assert_eq!(
            fs::read(project.join(".cursor/rules/product-dev.mdc")).unwrap(),
            fs::read(platform.join("governance/rules/product-dev.mdc")).unwrap()
        );
        assert_eq!(
            fs::read_to_string(project.join(".cursor/rules/custom.mdc")).unwrap(),
            "custom\n"
        );
        assert!(project
            .join(".cc-switch/governance/templates/preflight.sh")
            .is_file());

        // Re-applying is a no-op and stays converged.
        let again =
            apply_project_with_bundle(&platform, &project, false, LockRole::Desktop).unwrap();
        assert_eq!(again.status, "up_to_date");

        // Drift in a managed output is reported as outdated and refuses to overwrite silently.
        fs::write(project.join(".cursor/rules/product-dev.mdc"), b"edited\n").unwrap();
        assert_eq!(
            inspect_project_sync(&platform, &project).unwrap().status,
            "outdated"
        );
        let lock_before = fs::read(project.join(PROJECT_LOCK_PATH)).unwrap();
        assert_eq!(
            apply_project_with_bundle(&platform, &project, false, LockRole::Desktop).unwrap_err(),
            "managed_rule_modified:.cursor/rules/product-dev.mdc"
        );
        assert_eq!(
            fs::read(project.join(PROJECT_LOCK_PATH)).unwrap(),
            lock_before
        );
    }

    #[test]
    #[serial_test::serial]
    fn one_click_project_apply_upgrades_untracked_legacy_one_click_project() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let project = temp.path().join("project");
        fs::create_dir_all(project.join(".git")).unwrap();
        fs::create_dir_all(project.join(".cc-switch/governance/global")).unwrap();
        fs::create_dir_all(project.join(".cc-switch/governance/scripts")).unwrap();
        fs::create_dir_all(project.join(".cursor/rules")).unwrap();

        // Legacy lock with extra digest and generator_contract fields.
        let old_lock = json!({
            "version": "2026-12-01-old.1",
            "digest": "0".repeat(64),
            "generator_contract": {
                "id": "platform-generator",
                "version": "1",
                "contract_digest": "a".repeat(64),
            }
        });
        fs::write(
            project.join(PROJECT_LOCK_PATH),
            serde_json::to_vec_pretty(&old_lock).unwrap(),
        )
        .unwrap();
        fs::write(
            project.join(".cc-switch/governance/governance.json"),
            b"{\"version\":\"2026-12-01-old.1\"}\n",
        )
        .unwrap();
        fs::write(
            project.join(".cc-switch/governance/global/CLAUDE.md"),
            b"# Old Constitution\n",
        )
        .unwrap();
        fs::write(
            project.join(".cc-switch/governance/scripts/retired.py"),
            b"# retired script\n",
        )
        .unwrap();
        fs::write(project.join(".cursor/rules/product-dev.mdc"), b"old rule\n").unwrap();
        fs::write(project.join(".cursor/rules/custom.mdc"), b"custom rule\n").unwrap();
        fs::write(
            project.join("AGENTS.md"),
            format!(
                "{}\n# Old Managed\n{}\n\n# Project Notes\nKeep me.\n",
                project::MANAGED_START,
                project::MANAGED_END
            ),
        )
        .unwrap();

        let platform = bundled_platform_root();
        let before = inspect_project_sync(&platform, &project).unwrap();
        assert_eq!(before.status, "outdated");
        assert_eq!(
            before.installed_version.as_deref(),
            Some("2026-12-01-old.1")
        );

        let upgraded =
            apply_project_with_bundle(&platform, &project, false, LockRole::Desktop).unwrap();
        assert_eq!(upgraded.status, "up_to_date");
        assert_eq!(
            upgraded.installed_version.as_deref(),
            Some(upgraded.bundled_version.as_str())
        );
        assert_eq!(
            fs::read(project.join(".cursor/rules/product-dev.mdc")).unwrap(),
            fs::read(platform.join("governance/rules/product-dev.mdc")).unwrap()
        );
        assert_eq!(
            fs::read_to_string(project.join(".cursor/rules/custom.mdc")).unwrap(),
            "custom rule\n"
        );
        assert!(!project
            .join(".cc-switch/governance/global/CLAUDE.md")
            .exists());
        assert!(!project
            .join(".cc-switch/governance/scripts/retired.py")
            .exists());
        let agents = fs::read_to_string(project.join("AGENTS.md")).unwrap();
        assert!(agents.contains("# Project Notes\nKeep me."));
        assert!(!agents.contains("# Old Managed"));
    }

    #[test]
    #[serial_test::serial]
    fn one_click_project_apply_rolls_back_lock_on_foreign_conflict() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let project = temp.path().join("project");
        fs::create_dir_all(project.join(".git")).unwrap();
        fs::create_dir_all(project.join(".cursor/rules")).unwrap();
        fs::write(
            project.join(".cursor/rules/product-dev.mdc"),
            b"foreign rule\n",
        )
        .unwrap();

        let err =
            apply_project_with_bundle(&bundled_platform_root(), &project, false, LockRole::Desktop)
                .unwrap_err();
        assert_eq!(err, "foreign_rule_output:.cursor/rules/product-dev.mdc");
        assert_eq!(
            fs::read_to_string(project.join(".cursor/rules/product-dev.mdc")).unwrap(),
            "foreign rule\n"
        );
        assert!(!project.join(PROJECT_LOCK_PATH).exists());
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn one_click_project_apply_rejects_symlinked_lock_and_parent() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let platform = bundled_platform_root();

        // Case 1: symlinked .cc-switch parent directory
        let project1 = temp.path().join("project1");
        let outside_dir = temp.path().join("outside-dir");
        fs::create_dir_all(project1.join(".git")).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();
        std::os::unix::fs::symlink(&outside_dir, project1.join(".cc-switch")).unwrap();
        assert_eq!(
            apply_project_with_bundle(&platform, &project1, false, LockRole::Desktop).unwrap_err(),
            "unsafe_output_parent"
        );
        assert!(fs::read_dir(&outside_dir).unwrap().next().is_none());

        // Case 2: symlinked .cc-switch/governance.lock.json file
        let project2 = temp.path().join("project2");
        let outside_file = temp.path().join("outside-lock.json");
        fs::create_dir_all(project2.join(".git")).unwrap();
        fs::create_dir_all(project2.join(".cc-switch")).unwrap();
        fs::write(&outside_file, b"untouched").unwrap();
        std::os::unix::fs::symlink(&outside_file, project2.join(PROJECT_LOCK_PATH)).unwrap();
        assert_eq!(
            apply_project_with_bundle(&platform, &project2, false, LockRole::Desktop).unwrap_err(),
            "expected_regular_file"
        );
        assert_eq!(fs::read_to_string(&outside_file).unwrap(), "untouched");
    }

    #[test]
    fn one_click_project_apply_rejects_non_git_directory() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            apply_project_with_bundle(
                &bundled_platform_root(),
                temp.path(),
                false,
                LockRole::Desktop,
            )
            .unwrap_err(),
            "所选目录不是 Git 仓库"
        );
    }

    #[test]
    #[serial_test::serial]
    fn one_click_project_apply_recovers_when_repo_reverted_to_older_lock_version() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let project = temp.path().join("project");
        fs::create_dir_all(project.join(".git")).unwrap();
        fs::write(project.join("AGENTS.md"), b"User notes.\n").unwrap();
        let platform = bundled_platform_root();

        let applied =
            apply_project_with_bundle(&platform, &project, false, LockRole::Desktop).unwrap();
        assert_eq!(applied.status, "up_to_date");

        // Simulate git checkout / revert back to an older committed governance snapshot.
        let old_lock = json!({ "version": "2026-12-25-production.7" });
        fs::write(
            project.join(PROJECT_LOCK_PATH),
            serde_json::to_vec_pretty(&old_lock).unwrap(),
        )
        .unwrap();
        fs::write(
            project.join(".cursor/rules/product-dev.mdc"),
            b"older committed rule\n",
        )
        .unwrap();
        fs::remove_dir_all(project.join(".agents/rules")).unwrap();

        let recovered =
            apply_project_with_bundle(&platform, &project, false, LockRole::Desktop).unwrap();
        assert_eq!(recovered.status, "up_to_date");
        assert_eq!(
            fs::read(project.join(".cursor/rules/product-dev.mdc")).unwrap(),
            fs::read(platform.join("governance/rules/product-dev.mdc")).unwrap()
        );
        assert!(project.join(".agents/rules/product-dev.md").is_file());
    }

    #[test]
    #[serial_test::serial]
    fn one_click_project_apply_force_overwrites_drifted_rule_and_agents_block() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let project = temp.path().join("project");
        fs::create_dir_all(project.join(".git")).unwrap();
        fs::write(project.join("AGENTS.md"), b"User notes.\n").unwrap();
        let platform = bundled_platform_root();

        let applied =
            apply_project_with_bundle(&platform, &project, false, LockRole::Desktop).unwrap();
        assert_eq!(applied.status, "up_to_date");

        // Hand-edit managed rule and managed AGENTS.md block while keeping lock version unchanged.
        fs::write(
            project.join(".cursor/rules/product-dev.mdc"),
            b"manual edit\n",
        )
        .unwrap();
        let agents = fs::read_to_string(project.join("AGENTS.md")).unwrap();
        fs::write(
            project.join("AGENTS.md"),
            agents.replace(
                project::MANAGED_END,
                "extra line\n<!-- cc-switch-platform:managed:end -->",
            ),
        )
        .unwrap();

        assert_eq!(
            apply_project_with_bundle(&platform, &project, false, LockRole::Desktop).unwrap_err(),
            "managed_rule_modified:.cursor/rules/product-dev.mdc"
        );

        let forced =
            apply_project_with_bundle(&platform, &project, true, LockRole::Desktop).unwrap();
        assert_eq!(forced.status, "up_to_date");
        assert_eq!(
            fs::read(project.join(".cursor/rules/product-dev.mdc")).unwrap(),
            fs::read(platform.join("governance/rules/product-dev.mdc")).unwrap()
        );
        let restored_agents = fs::read_to_string(project.join("AGENTS.md")).unwrap();
        assert!(!restored_agents.contains("extra line"));
        assert!(restored_agents.contains("User notes."));
    }

    #[test]
    #[serial_test::serial]
    fn global_governance_sync_writes_claude_md_and_agy_plugin_when_present() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let platform = bundled_platform_root();

        let agents = vec!["claude".to_owned(), "antigravity".to_owned()];
        assert!(!is_global_governance_synced(&platform, &agents));

        let active_set: std::collections::HashSet<String> = agents.iter().cloned().collect();
        sync_global_governance_from(&platform, &active_set, LockRole::Desktop).unwrap();
        assert!(home.join(".claude/CLAUDE.md").is_file());
        assert!(home
            .join(".gemini/config/plugins/cc-switch-platform/plugin.json")
            .is_file());
        assert!(is_global_governance_synced(&platform, &agents));
    }
}
