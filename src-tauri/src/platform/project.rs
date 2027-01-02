//! Deterministic project projection for bundled platform governance.
//!
//! `check_project` / `check` are read-only. `apply_with_device` audits all
//! prestate before a rollback-capable dirfd transaction writes any output.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::device::{create_private_dir_all, write_private_atomic};
use super::governance::{self, GovernanceError, GovernanceErrorKind};
use super::mirror;

pub const MANAGED_START: &str = "<!-- cc-switch-platform:managed:start -->";
pub const MANAGED_END: &str = "<!-- cc-switch-platform:managed:end -->";
const GIT_EXCLUDE_START: &str = "# cc-switch-platform:managed:start";
const GIT_EXCLUDE_END: &str = "# cc-switch-platform:managed:end";

const RULES_OUTPUT: &str = ".cursor/rules";
const AGY_RULES_OUTPUT: &str = ".agents/rules";
const SKILLS_OUTPUT: &str = ".agents/skills";
const LEGACY_SKILLS_OUTPUT: &str = ".cursor/skills";
const GOVERNANCE_OUTPUT: &str = ".cc-switch/governance";
const SUPPORT_DIRECTORIES: [&str; 2] = ["scripts", "templates"];
const SUPPORT_FILES: [&str; 1] = ["governance.json"];
const REQUIRED_SUPPORT_FILES: [&str; 2] = ["governance.json", "templates/preflight.sh"];
const MAX_AGENTS_BYTES: u64 = 4 * 1024 * 1024;
const MAX_RULE_BYTES: u64 = 1024 * 1024;
const MAX_RULES: usize = 1024;
const MAX_SKILLS: usize = 1024;
const MAX_CATALOG_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectErrorKind {
    Format,
    Conflict,
    Identity,
    Unsafe,
    Unavailable,
    Drift,
    Transaction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectError {
    pub kind: ProjectErrorKind,
    pub code: &'static str,
    pub detail: Option<String>,
}

impl ProjectError {
    pub(crate) fn wire_message(&self) -> String {
        match &self.detail {
            Some(detail) => format!("{}:{detail}", self.code),
            None => self.code.to_owned(),
        }
    }
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.detail {
            Some(detail) => write!(f, "{:?}: {} ({detail})", self.kind, self.code),
            None => write!(f, "{:?}: {}", self.kind, self.code),
        }
    }
}

impl std::error::Error for ProjectError {}

impl From<GovernanceError> for ProjectError {
    fn from(error: GovernanceError) -> Self {
        let kind = match error.kind {
            GovernanceErrorKind::Format => ProjectErrorKind::Format,
            GovernanceErrorKind::Conflict => ProjectErrorKind::Conflict,
            GovernanceErrorKind::Unsafe => ProjectErrorKind::Unsafe,
            GovernanceErrorKind::Unavailable => ProjectErrorKind::Unavailable,
        };
        Self {
            kind,
            code: error.code,
            detail: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectReport {
    pub version: String,
    pub rule_count: usize,
    pub skill_count: usize,
    pub changed: bool,
}

/// Device-local tracking state for a managed project.
/// Intentionally omits `deny_unknown_fields` so existing state files with
/// legacy `digest` / `generator_contract` fields upgrade seamlessly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ProjectState {
    version: String,
    /// Legacy committed `.cursor/rules/*.mdc` regular files (empty after migration).
    #[serde(default)]
    rules: Vec<ManagedRule>,
    /// Legacy committed `.agents/rules/*.md` regular files (empty after migration).
    #[serde(default)]
    agy_rules: Vec<ManagedRule>,
    /// Local-only `.cursor/rules/cc-switch-*.mdc` symlinks pointing into the local mirror.
    #[serde(default)]
    cursor_rule_links: Vec<ManagedSkill>,
    /// Committed offline CI support files under `.cc-switch/governance/`.
    support: Vec<ManagedRule>,
    /// Legacy managed block SHA-256 in `AGENTS.md` (`None` after migration).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agents_block_sha256: Option<String>,
    /// Local-only `.agents/skills/<name>` symlinks pointing into the local mirror.
    skills: Vec<ManagedSkill>,
    #[serde(default)]
    skills_dir: Option<String>,
}

fn effective_skills_dir(state: &ProjectState) -> &str {
    state.skills_dir.as_deref().unwrap_or(LEGACY_SKILLS_OUTPUT)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ManagedRule {
    path: String,
    sha256: String,
    executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ManagedSkill {
    name: String,
    target: String,
}

#[derive(Debug)]
struct Plan {
    report: ProjectReport,
    operations: Vec<Operation>,
    expected_state: ProjectState,
    state_changed: bool,
}

#[derive(Debug)]
enum Operation {
    Write {
        path: PathBuf,
        bytes: Vec<u8>,
        executable: bool,
    },
    Link {
        path: PathBuf,
        target: PathBuf,
    },
    Remove {
        path: PathBuf,
    },
}

impl Operation {
    fn path(&self) -> &Path {
        match self {
            Operation::Write { path, .. }
            | Operation::Link { path, .. }
            | Operation::Remove { path } => path,
        }
    }
}

/// Offline check whether a project's committed governance files are converged
/// against `platform_root`. Missing local symlinks are allowed when no device
/// state is supplied (e.g. a fresh CI checkout).
pub fn check_project(
    project_root: &Path,
    platform_root: &Path,
) -> Result<ProjectReport, ProjectError> {
    check_with_options(
        project_root,
        &platform_root.join("governance"),
        None,
        &mirror::mirror_dir(),
        false,
    )
}

/// Local check used by Desktop UI / CLI `status`: verifies both committed
/// `.cc-switch/governance/` files and local symlinks (`.cursor/rules/cc-switch-*.mdc`
/// and `.agents/skills/*`) pointing to `mirror_root`.
pub(crate) fn check_project_local(
    project_root: &Path,
    platform_root: &Path,
    device_root: &Path,
    mirror_root: &Path,
) -> Result<ProjectReport, ProjectError> {
    check_with_options(
        project_root,
        &platform_root.join("governance"),
        Some(device_root),
        mirror_root,
        true,
    )
}

/// Read-only offline projection check against `<platform>/governance`.
pub fn check(project_root: &Path, package_root: &Path) -> Result<ProjectReport, ProjectError> {
    check_with_options(
        project_root,
        package_root,
        None,
        &mirror::mirror_dir(),
        false,
    )
}

pub(crate) fn check_with_options(
    project_root: &Path,
    package_root: &Path,
    device_root: Option<&Path>,
    mirror_root: &Path,
    require_local_links: bool,
) -> Result<ProjectReport, ProjectError> {
    let (project_root, package_root) = canonical_roots(project_root, package_root)?;
    let plan = plan_canonical(
        &project_root,
        &package_root,
        device_root,
        mirror_root,
        true,
        require_local_links,
        false,
    )?;
    if !plan.operations.is_empty() {
        return Err(error(ProjectErrorKind::Drift, "projection_differs"));
    }
    Ok(plan.report)
}

/// Apply the bundled governance projection to `project_root`, writing offline CI
/// gates to `.cc-switch/governance/`, linking local `.cursor/rules/cc-switch-*.mdc`
/// and `.agents/skills/*` into `mirror_root`, cleaning up any legacy committed
/// rules / `AGENTS.md` managed block, recording device-local state, and updating
/// `.git/info/exclude`.
pub(crate) fn apply_with_device_and_mirror_options(
    project_root: &Path,
    package_root: &Path,
    device_root: Option<&Path>,
    mirror_root: &Path,
    force: bool,
) -> Result<ProjectReport, ProjectError> {
    let (project_root, package_root) = canonical_roots(project_root, package_root)?;
    let plan = plan_canonical(
        &project_root,
        &package_root,
        device_root,
        mirror_root,
        false,
        true,
        force,
    )?;
    if !plan.operations.is_empty() {
        apply_operations(&project_root, &plan.operations)?;
    }
    if let Some(device_root) = device_root {
        if plan.state_changed {
            write_device_state(device_root, &project_root, &plan.expected_state)?;
        }
    }
    sync_git_local_exclude(
        &project_root,
        &plan.expected_state.skills,
        &plan.expected_state.cursor_rule_links,
    )?;
    Ok(plan.report)
}

pub(crate) struct DeviceStateRollback {
    device_root: PathBuf,
    canonical_project: PathBuf,
    previous_raw: Option<Vec<u8>>,
    active: bool,
}

impl DeviceStateRollback {
    pub(crate) fn restore(self) {
        if !self.active {
            return;
        }
        match self.previous_raw {
            Some(bytes) => {
                let path = device_state_path(&self.device_root, &self.canonical_project);
                if let Some(parent) = path.parent() {
                    let _ = create_private_dir_all(parent);
                }
                let _ = write_private_atomic(&path, &bytes);
            }
            None => {
                let _ = remove_device_state(&self.device_root, &self.canonical_project);
            }
        }
    }
}

/// Ensures device-local state is aligned with the repository's on-disk
/// `governance.lock.json` before applying. If the repo was reverted or switched
/// to another branch with a different governance lock version, the stale device
/// snapshot is re-adopted from disk so normal upgrades are not blocked as drift.
pub(crate) fn prepare_device_state_for_apply(
    device_root: &Path,
    project_root: &Path,
    package_root: &Path,
) -> Result<DeviceStateRollback, ProjectError> {
    let (canonical_project, canonical_package) = canonical_roots(project_root, package_root)?;
    let state_path = device_state_path(device_root, &canonical_project);
    let previous_raw = match fs::symlink_metadata(&state_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(error(ProjectErrorKind::Unsafe, "unsafe_project_state"));
            }
            if meta.len() > MAX_AGENTS_BYTES {
                return Err(error(ProjectErrorKind::Format, "state_too_large"));
            }
            Some(
                fs::read(&state_path)
                    .map_err(|_| error(ProjectErrorKind::Unavailable, "state_unavailable"))?,
            )
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(error(ProjectErrorKind::Unavailable, "state_unavailable")),
    };

    if let Some(raw) = &previous_raw {
        let state: ProjectState = serde_json::from_slice(raw)
            .map_err(|_| error(ProjectErrorKind::Format, "invalid_project_state"))?;
        validate_state(&state)?;

        let lock_path = canonical_project.join(governance::PROJECT_LOCK_PATH);
        let on_disk_version = match fs::symlink_metadata(&lock_path) {
            Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() => {
                read_regular(&lock_path, MAX_RULE_BYTES, "governance_lock_missing")
                    .ok()
                    .and_then(|bytes| {
                        serde_json::from_slice::<governance::ProjectLock>(&bytes).ok()
                    })
                    .map(|lock| lock.version)
            }
            _ => None,
        };

        if let Some(disk_ver) = on_disk_version {
            if disk_ver != state.version {
                remove_device_state(device_root, &canonical_project)?;
                let adopted = adopt_existing_governance_if_untracked(
                    device_root,
                    &canonical_project,
                    &canonical_package,
                )?;
                if !adopted {
                    // Restore previous raw state if adoption did not apply (e.g. missing markers),
                    // or keep removed if no governance.json existed.
                    let _ = adopted;
                }
                return Ok(DeviceStateRollback {
                    device_root: device_root.to_path_buf(),
                    canonical_project,
                    previous_raw,
                    active: true,
                });
            }
        }

        return Ok(DeviceStateRollback {
            device_root: device_root.to_path_buf(),
            canonical_project,
            previous_raw: None,
            active: false,
        });
    }

    let adopted = adopt_existing_governance_if_untracked(
        device_root,
        &canonical_project,
        &canonical_package,
    )?;
    Ok(DeviceStateRollback {
        device_root: device_root.to_path_buf(),
        canonical_project,
        previous_raw: None,
        active: adopted,
    })
}

/// Adopts an existing untracked governance installation (e.g. from an older
/// one-click apply or a fresh git clone) into device-local state so upgrades
/// can update existing managed outputs and delete retired files safely.
pub(crate) fn adopt_existing_governance_if_untracked(
    device_root: &Path,
    project_root: &Path,
    package_root: &Path,
) -> Result<bool, ProjectError> {
    let (project_root, package_root) = canonical_roots(project_root, package_root)?;
    if read_device_state(Some(device_root), &project_root)?.is_some() {
        return Ok(false);
    }

    let lock_path = project_root.join(governance::PROJECT_LOCK_PATH);
    let gov_dir = project_root.join(GOVERNANCE_OUTPUT);
    let gov_json_path = gov_dir.join("governance.json");

    validate_project_root(&project_root)?;
    validate_output_parent(&project_root, &lock_path)?;
    validate_output_parent(&project_root, &gov_json_path)?;
    validate_output_parent(&project_root, &project_root.join("AGENTS.md"))?;
    validate_output_parent(
        &project_root,
        &project_root.join(RULES_OUTPUT).join("rule.mdc"),
    )?;
    validate_output_parent(
        &project_root,
        &project_root.join(AGY_RULES_OUTPUT).join("rule.md"),
    )?;

    let lock_bytes = match read_regular(&lock_path, MAX_RULE_BYTES, "governance_lock_missing") {
        Ok(bytes) => bytes,
        Err(err) if err.kind == ProjectErrorKind::Unavailable => return Ok(false),
        Err(err) => return Err(err),
    };
    let _ = match read_regular(&gov_json_path, MAX_RULE_BYTES, "governance_missing") {
        Ok(bytes) => bytes,
        Err(err) if err.kind == ProjectErrorKind::Unavailable => return Ok(false),
        Err(err) => return Err(err),
    };
    let Ok(existing_lock) = serde_json::from_slice::<governance::ProjectLock>(&lock_bytes) else {
        return Ok(false);
    };

    let current_agents = read_current_agents(&project_root)?;
    let starts: Vec<_> = current_agents.match_indices(MANAGED_START).collect();
    let ends: Vec<_> = current_agents.match_indices(MANAGED_END).collect();
    let agents_block_sha256 = match (starts.first(), ends.first()) {
        (None, None) => None,
        (Some(start), Some(end)) if starts.len() == 1 && ends.len() == 1 && start.0 < end.0 => {
            let block_end = end.0 + MANAGED_END.len();
            let block_end = if current_agents[block_end..].starts_with("\r\n") {
                block_end + 2
            } else if current_agents[block_end..].starts_with('\n') {
                block_end + 1
            } else {
                block_end
            };
            Some(sha256(&current_agents.as_bytes()[start.0..block_end]))
        }
        _ => return Ok(false),
    };

    let desired_legacy_rules = collect_rules(&package_root)?;
    let desired_legacy_agy_rules = collect_agy_rules(&desired_legacy_rules)?;
    let rules = collect_existing_managed_rules(&project_root, RULES_OUTPUT, &desired_legacy_rules)?;
    let agy_rules =
        collect_existing_managed_rules(&project_root, AGY_RULES_OUTPUT, &desired_legacy_agy_rules)?;

    let cursor_rule_names = mirror::expected_cursor_rule_filenames(&package_root)
        .map_err(|_| error(ProjectErrorKind::Format, "invalid_rules_inventory"))?;
    let mut cursor_rule_links = Vec::new();
    for name in &cursor_rule_names {
        let path = project_root.join(RULES_OUTPUT).join(name);
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() {
                if let Ok(target) = fs::read_link(&path) {
                    if let Some(target_str) = target.to_str() {
                        cursor_rule_links.push(ManagedSkill {
                            name: name.clone(),
                            target: target_str.to_owned(),
                        });
                    }
                }
            }
        }
    }

    let (skills, skills_dir) = adopt_existing_managed_skills(&project_root, &package_root)?;

    let mut support_paths = Vec::new();
    collect_regular_files(&gov_dir, 0, &mut support_paths)?;
    support_paths.sort();
    let mut support = Vec::with_capacity(support_paths.len());
    for path in support_paths {
        let relative = path
            .strip_prefix(&gov_dir)
            .map_err(|_| error(ProjectErrorKind::Unsafe, "unsafe_managed_path"))?
            .to_str()
            .ok_or_else(|| error(ProjectErrorKind::Unsafe, "non_utf8_governance_path"))?
            .replace('\\', "/");
        validate_managed_relative(&relative)?;
        let bytes = read_regular(&path, MAX_RULE_BYTES, "managed_governance_missing")?;
        let metadata = fs::symlink_metadata(&path)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "managed_governance_missing"))?;
        support.push(ManagedRule {
            path: relative,
            sha256: sha256(&bytes),
            executable: is_executable(&metadata),
        });
    }

    let state = ProjectState {
        version: existing_lock.version,
        rules,
        agy_rules,
        cursor_rule_links,
        support,
        agents_block_sha256,
        skills,
        skills_dir,
    };
    validate_state(&state)?;
    write_device_state(device_root, &project_root, &state)?;
    Ok(true)
}

fn target_ends_with_catalog_skill(target: &Path, skill_name: &str) -> bool {
    let expected = Path::new("catalog").join(skill_name);
    target.ends_with(&expected)
}

fn scan_adopted_skills_in_dir(
    project_root: &Path,
    rel_dir: &str,
    skill_names: &[String],
) -> Result<Vec<ManagedSkill>, ProjectError> {
    let mut adopted = Vec::new();
    for name in skill_names {
        let path = project_root.join(rel_dir).join(name);
        validate_output_parent(project_root, &path)?;
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        let Ok(target) = fs::read_link(&path) else {
            continue;
        };
        if target_ends_with_catalog_skill(&target, name) {
            if let Some(target_str) = target.to_str() {
                adopted.push(ManagedSkill {
                    name: name.clone(),
                    target: target_str.to_owned(),
                });
            }
        }
    }
    Ok(adopted)
}

fn adopt_existing_managed_skills(
    project_root: &Path,
    package_root: &Path,
) -> Result<(Vec<ManagedSkill>, Option<String>), ProjectError> {
    let Some(platform_root) = package_root.parent() else {
        return Ok((Vec::new(), None));
    };
    let catalog_yaml = platform_root.join("catalog/skills.yaml");
    let Ok(bytes) = read_regular(
        &catalog_yaml,
        MAX_CATALOG_BYTES,
        "skills_catalog_unavailable",
    ) else {
        return Ok((Vec::new(), None));
    };
    let Ok(parsed) = serde_yaml::from_slice::<SkillsYaml>(&bytes) else {
        return Ok((Vec::new(), None));
    };
    let mut names: Vec<String> = parsed
        .skills
        .into_iter()
        .filter(|e| e.source.kind == "self" && valid_skill_name(&e.name))
        .map(|e| e.name)
        .collect();
    names.sort();

    let current = scan_adopted_skills_in_dir(project_root, SKILLS_OUTPUT, &names)?;
    if !current.is_empty() {
        return Ok((current, Some(SKILLS_OUTPUT.to_owned())));
    }
    let legacy = scan_adopted_skills_in_dir(project_root, LEGACY_SKILLS_OUTPUT, &names)?;
    if !legacy.is_empty() {
        return Ok((legacy, Some(LEGACY_SKILLS_OUTPUT.to_owned())));
    }
    Ok((Vec::new(), None))
}

pub(crate) fn write_project_lock_safely(
    project_root: &Path,
    lock_bytes: &[u8],
) -> Result<Option<Vec<u8>>, ProjectError> {
    let canonical = canonical_existing_root(project_root, "project_unavailable")?;
    let lock_path = canonical.join(governance::PROJECT_LOCK_PATH);
    validate_output_parent(&canonical, &lock_path)?;

    let prev_lock = match fs::symlink_metadata(&lock_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(error(ProjectErrorKind::Unsafe, "unsafe_lock_file"));
            }
            Some(read_regular(
                &lock_path,
                MAX_RULE_BYTES,
                "governance_lock_missing",
            )?)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => {
            return Err(error(
                ProjectErrorKind::Unavailable,
                "governance_lock_missing",
            ))
        }
    };

    if prev_lock.as_deref() != Some(lock_bytes) {
        let parent = lock_path
            .parent()
            .ok_or_else(|| error(ProjectErrorKind::Unsafe, "invalid_output_path"))?;
        fs::create_dir_all(parent)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "project_lock_write_failed"))?;
        validate_output_parent(&canonical, &lock_path)?;
        match fs::symlink_metadata(&lock_path) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                return Err(error(ProjectErrorKind::Unsafe, "unsafe_lock_file"));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(error(
                    ProjectErrorKind::Unavailable,
                    "project_lock_write_failed",
                ))
            }
        }
        fs::write(&lock_path, lock_bytes)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "project_lock_write_failed"))?;
    }

    Ok(prev_lock)
}

pub(crate) fn restore_project_lock_safely(
    project_root: &Path,
    prev_lock: Option<&[u8]>,
    remove_parent_if_empty: bool,
) {
    let Ok(canonical) = canonical_existing_root(project_root, "project_unavailable") else {
        return;
    };
    let lock_path = canonical.join(governance::PROJECT_LOCK_PATH);
    if validate_output_parent(&canonical, &lock_path).is_err() {
        return;
    }
    match fs::symlink_metadata(&lock_path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => return,
        Ok(_) | Err(_) => {}
    }
    match prev_lock {
        Some(bytes) => {
            let _ = fs::write(&lock_path, bytes);
        }
        None => {
            let _ = fs::remove_file(&lock_path);
            if remove_parent_if_empty {
                let _ = fs::remove_dir(canonical.join(".cc-switch"));
            }
        }
    }
}

fn plan_canonical(
    project_root: &Path,
    package_root: &Path,
    device_root: Option<&Path>,
    mirror_root: &Path,
    check_only: bool,
    require_local_links: bool,
    force: bool,
) -> Result<Plan, ProjectError> {
    let verified = governance::verify(project_root, package_root)?;
    validate_project_root(project_root)?;

    let platform_root = package_root
        .parent()
        .ok_or_else(|| error(ProjectErrorKind::Format, "invalid_governance_contract"))?;
    let desired_support = collect_support(verified.payload())?;
    let desired_cursor_rule_links = collect_cursor_rule_links(verified.payload(), mirror_root)?;
    let desired_skills = collect_skills(platform_root, mirror_root)?;
    let previous = read_device_state(device_root, project_root)?;

    validate_output_parent(project_root, &project_root.join("AGENTS.md"))?;
    for link in &desired_cursor_rule_links {
        validate_output_parent(
            project_root,
            &project_root.join(RULES_OUTPUT).join(&link.name),
        )?;
    }
    for file in &desired_support {
        validate_output_parent(
            project_root,
            &project_root
                .join(GOVERNANCE_OUTPUT)
                .join(&file.managed.path),
        )?;
    }
    for skill in &desired_skills {
        validate_output_parent(
            project_root,
            &project_root.join(SKILLS_OUTPUT).join(&skill.managed.name),
        )?;
    }
    if let Some(state) = &previous {
        for rule in &state.rules {
            validate_output_parent(
                project_root,
                &project_root.join(RULES_OUTPUT).join(&rule.path),
            )?;
        }
        for rule in &state.agy_rules {
            validate_output_parent(
                project_root,
                &project_root.join(AGY_RULES_OUTPUT).join(&rule.path),
            )?;
        }
        for link in &state.cursor_rule_links {
            validate_output_parent(
                project_root,
                &project_root.join(RULES_OUTPUT).join(&link.name),
            )?;
        }
        for file in &state.support {
            validate_output_parent(
                project_root,
                &project_root.join(GOVERNANCE_OUTPUT).join(&file.path),
            )?;
        }
        let prev_skills_dir = effective_skills_dir(state);
        for skill in &state.skills {
            validate_output_parent(
                project_root,
                &project_root.join(prev_skills_dir).join(&skill.name),
            )?;
        }
        if !force {
            audit_previous(project_root, state)?;
        }
    }

    let current_agents = read_current_agents(project_root)?;
    let agents_update = strip_managed_block(
        &current_agents,
        previous
            .as_ref()
            .and_then(|state| state.agents_block_sha256.as_deref())
            .filter(|h| !h.is_empty()),
        force,
    )?;

    let expected_state = ProjectState {
        version: verified.version().to_string(),
        rules: Vec::new(),
        agy_rules: Vec::new(),
        cursor_rule_links: desired_cursor_rule_links.clone(),
        support: desired_support
            .iter()
            .map(|file| file.managed.clone())
            .collect(),
        agents_block_sha256: None,
        skills: desired_skills
            .iter()
            .map(|skill| skill.managed.clone())
            .collect(),
        skills_dir: Some(SKILLS_OUTPUT.to_string()),
    };
    let report = ProjectReport {
        version: expected_state.version.clone(),
        rule_count: expected_state.cursor_rule_links.len(),
        skill_count: expected_state.skills.len(),
        changed: false,
    };

    let previous_support: HashMap<&str, &ManagedRule> = previous
        .as_ref()
        .map(|state| state.support.iter().map(|f| (f.path.as_str(), f)).collect())
        .unwrap_or_default();
    let previous_cursor_links: HashMap<&str, &ManagedSkill> = previous
        .as_ref()
        .map(|state| {
            state
                .cursor_rule_links
                .iter()
                .map(|l| (l.name.as_str(), l))
                .collect()
        })
        .unwrap_or_default();
    let previous_skills: HashMap<&str, &ManagedSkill> = previous
        .as_ref()
        .map(|state| state.skills.iter().map(|s| (s.name.as_str(), s)).collect())
        .unwrap_or_default();
    let desired_support_names: HashSet<&str> = desired_support
        .iter()
        .map(|f| f.managed.path.as_str())
        .collect();
    let desired_cursor_link_names: HashSet<&str> = desired_cursor_rule_links
        .iter()
        .map(|l| l.name.as_str())
        .collect();
    let desired_skill_names: HashSet<&str> = desired_skills
        .iter()
        .map(|s| s.managed.name.as_str())
        .collect();

    let mut operations = Vec::new();

    // Clean up legacy committed `.cursor/rules/*.mdc` and `.agents/rules/*.md` files.
    if let Some(state) = &previous {
        for rule in &state.rules {
            let path = project_root.join(RULES_OUTPUT).join(&rule.path);
            if fs::symlink_metadata(&path).is_ok() {
                operations.push(Operation::Remove { path });
            }
        }
        for rule in &state.agy_rules {
            let path = project_root.join(AGY_RULES_OUTPUT).join(&rule.path);
            if fs::symlink_metadata(&path).is_ok() {
                operations.push(Operation::Remove { path });
            }
        }
    }

    for file in &desired_support {
        let output = project_root
            .join(GOVERNANCE_OUTPUT)
            .join(&file.managed.path);
        let matches_desired = file_matches(&output, &file.bytes, file.managed.executable)?;
        if !force
            && !previous_support.contains_key(file.managed.path.as_str())
            && matches_desired == Some(false)
        {
            return Err(error_with_detail(
                ProjectErrorKind::Conflict,
                "foreign_governance_output",
                format!("{GOVERNANCE_OUTPUT}/{}", file.managed.path),
            ));
        }
        if matches_desired != Some(true) {
            operations.push(Operation::Write {
                path: output,
                bytes: file.bytes.clone(),
                executable: file.managed.executable,
            });
        }
    }
    if let Some(state) = &previous {
        for file in &state.support {
            if !desired_support_names.contains(file.path.as_str()) {
                let path = project_root.join(GOVERNANCE_OUTPUT).join(&file.path);
                if is_python_bytecode_artifact(Path::new(&file.path)) {
                    match fs::symlink_metadata(&path) {
                        Ok(_) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(_) => {
                            return Err(error(ProjectErrorKind::Unavailable, "output_unavailable"));
                        }
                    }
                }
                operations.push(Operation::Remove { path });
            }
        }
    }

    // Reconcile local-only `.cursor/rules/cc-switch-*.mdc` symlinks into mirror.
    for link in &desired_cursor_rule_links {
        let output = project_root.join(RULES_OUTPUT).join(&link.name);
        let desired_target = PathBuf::from(&link.target);
        let current_target = read_link_target(&output, force).map_err(|mut err| {
            if err.code == "foreign_skill_output" {
                err.code = "foreign_rule_output";
                if err.detail.is_none() {
                    err.detail = Some(format!("{RULES_OUTPUT}/{}", link.name));
                }
            }
            err
        })?;
        if !force && !previous_cursor_links.contains_key(link.name.as_str()) {
            match &current_target {
                Some(target) if target == &desired_target => {}
                Some(_) => {
                    return Err(error_with_detail(
                        ProjectErrorKind::Conflict,
                        "foreign_rule_output",
                        format!("{RULES_OUTPUT}/{}", link.name),
                    ))
                }
                None if check_only && !require_local_links && previous.is_none() => continue,
                None => {}
            }
        } else if check_only
            && !require_local_links
            && previous.is_none()
            && current_target.is_none()
        {
            continue;
        }
        if current_target != Some(desired_target.clone()) {
            operations.push(Operation::Link {
                path: output,
                target: desired_target,
            });
        }
    }
    if let Some(state) = &previous {
        for link in &state.cursor_rule_links {
            if !desired_cursor_link_names.contains(link.name.as_str()) {
                operations.push(Operation::Remove {
                    path: project_root.join(RULES_OUTPUT).join(&link.name),
                });
            }
        }
    }

    let previous_skills_dir = previous.as_ref().map(effective_skills_dir);
    let migrating_skills = previous_skills_dir.is_some_and(|dir| dir != SKILLS_OUTPUT);

    for skill in &desired_skills {
        let output = project_root.join(SKILLS_OUTPUT).join(&skill.managed.name);
        let desired_target = PathBuf::from(&skill.managed.target);
        let current_target = read_link_target(&output, force).map_err(|mut err| {
            if err.code == "foreign_skill_output" && err.detail.is_none() {
                err.detail = Some(format!("{SKILLS_OUTPUT}/{}", skill.managed.name));
            }
            err
        })?;
        if !force
            && (migrating_skills || !previous_skills.contains_key(skill.managed.name.as_str()))
        {
            match &current_target {
                Some(target) if target == &desired_target => {}
                Some(_) => {
                    return Err(error_with_detail(
                        ProjectErrorKind::Conflict,
                        "foreign_skill_output",
                        format!("{SKILLS_OUTPUT}/{}", skill.managed.name),
                    ))
                }
                None if check_only && !require_local_links && previous.is_none() => continue,
                None => {}
            }
        } else if check_only
            && !require_local_links
            && previous.is_none()
            && current_target.is_none()
        {
            continue;
        }
        if current_target != Some(desired_target.clone()) {
            operations.push(Operation::Link {
                path: output,
                target: desired_target,
            });
        }
    }
    if let Some(state) = &previous {
        let prev_dir = effective_skills_dir(state);
        for skill in &state.skills {
            if migrating_skills || !desired_skill_names.contains(skill.name.as_str()) {
                operations.push(Operation::Remove {
                    path: project_root.join(prev_dir).join(&skill.name),
                });
            }
        }
    }

    let agents_path = project_root.join("AGENTS.md");
    match agents_update {
        Some(None) => operations.push(Operation::Remove { path: agents_path }),
        Some(Some(next_agents)) if current_agents.as_bytes() != next_agents.as_bytes() => {
            operations.push(Operation::Write {
                path: agents_path,
                bytes: next_agents.into_bytes(),
                executable: false,
            });
        }
        _ => {}
    }

    let state_changed = previous.as_ref() != Some(&expected_state);
    let changed = !operations.is_empty();
    Ok(Plan {
        report: ProjectReport { changed, ..report },
        operations,
        expected_state,
        state_changed,
    })
}

#[derive(Debug)]
struct DesiredRule {
    managed: ManagedRule,
    bytes: Vec<u8>,
}

#[derive(Debug)]
struct DesiredSkill {
    managed: ManagedSkill,
}

#[derive(Debug, Deserialize)]
struct SkillsYaml {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    skills: Vec<SkillYamlEntry>,
}

#[derive(Debug, Deserialize)]
struct SkillYamlEntry {
    name: String,
    source: SkillYamlSource,
}

#[derive(Debug, Deserialize)]
struct SkillYamlSource {
    kind: String,
    #[serde(default)]
    path: String,
}

fn collect_rules(payload: &Path) -> Result<Vec<DesiredRule>, ProjectError> {
    let source = payload.join("rules");
    require_directory(&source, "rules_source_missing")?;
    let mut paths = Vec::new();
    collect_regular_files(&source, 0, &mut paths)?;
    if paths.is_empty() || paths.len() > MAX_RULES {
        return Err(error(ProjectErrorKind::Format, "invalid_rules_inventory"));
    }
    paths.sort();
    let mut output = Vec::new();
    for path in paths {
        let relative = path
            .strip_prefix(&source)
            .unwrap()
            .to_str()
            .ok_or_else(|| error(ProjectErrorKind::Unsafe, "non_utf8_rule_path"))?
            .replace('\\', "/");
        validate_managed_relative(&relative)?;
        let metadata = fs::symlink_metadata(&path)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "rule_unavailable"))?;
        if metadata.len() > MAX_RULE_BYTES {
            return Err(error(ProjectErrorKind::Format, "rule_too_large"));
        }
        let bytes = fs::read(&path)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "rule_unavailable"))?;
        output.push(DesiredRule {
            managed: ManagedRule {
                path: relative,
                sha256: sha256(&bytes),
                executable: is_executable(&metadata),
            },
            bytes,
        });
    }
    Ok(output)
}

fn collect_agy_rules(desired_rules: &[DesiredRule]) -> Result<Vec<DesiredRule>, ProjectError> {
    let mut seen = HashSet::new();
    let mut output = Vec::with_capacity(desired_rules.len());
    for rule in desired_rules {
        let raw = std::str::from_utf8(&rule.bytes)
            .map_err(|_| error(ProjectErrorKind::Format, "agy_rule_not_utf8"))?;
        let (path, bytes) = if let Some(stem) = rule.managed.path.strip_suffix(".mdc") {
            let converted = super::agy_plugin::convert_mdc_to_agy_rule(raw);
            (format!("{stem}.md"), converted.into_bytes())
        } else {
            (rule.managed.path.clone(), rule.bytes.clone())
        };
        validate_managed_relative(&path)?;
        if !seen.insert(path.clone()) {
            return Err(error(ProjectErrorKind::Format, "duplicate_agy_rule"));
        }
        output.push(DesiredRule {
            managed: ManagedRule {
                path,
                sha256: sha256(&bytes),
                executable: false,
            },
            bytes,
        });
    }
    Ok(output)
}

fn collect_existing_managed_rules(
    project_root: &Path,
    output_dir: &str,
    desired_rules: &[DesiredRule],
) -> Result<Vec<ManagedRule>, ProjectError> {
    let mut rules = Vec::new();
    for rule in desired_rules {
        let path = project_root.join(output_dir).join(&rule.managed.path);
        match read_regular(&path, MAX_RULE_BYTES, "managed_rule_missing") {
            Ok(bytes) => {
                let metadata = fs::symlink_metadata(&path)
                    .map_err(|_| error(ProjectErrorKind::Unavailable, "managed_rule_missing"))?;
                rules.push(ManagedRule {
                    path: rule.managed.path.clone(),
                    sha256: sha256(&bytes),
                    executable: is_executable(&metadata),
                });
            }
            Err(err) if err.kind == ProjectErrorKind::Unavailable => {}
            Err(err) => return Err(err),
        }
    }
    Ok(rules)
}

fn is_python_bytecode_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("pyc" | "pyo")
    )
}

fn is_python_bytecode_artifact(relative: &Path) -> bool {
    relative
        .components()
        .any(|c| c.as_os_str() == "__pycache__")
        || is_python_bytecode_file(relative)
}

fn collect_regular_files(
    directory: &Path,
    depth: usize,
    output: &mut Vec<PathBuf>,
) -> Result<(), ProjectError> {
    if depth > 64 || output.len() > MAX_RULES {
        return Err(error(ProjectErrorKind::Format, "rules_limit_exceeded"));
    }
    for entry in fs::read_dir(directory)
        .map_err(|_| error(ProjectErrorKind::Unavailable, "rules_unavailable"))?
    {
        let path = entry
            .map_err(|_| error(ProjectErrorKind::Unavailable, "rules_unavailable"))?
            .path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "rule_unavailable"))?;
        if metadata.file_type().is_symlink() {
            return Err(error(ProjectErrorKind::Unsafe, "rule_symlink"));
        }
        if metadata.is_dir() {
            if path.file_name().is_some_and(|name| name == "__pycache__") {
                continue;
            }
            collect_regular_files(&path, depth + 1, output)?;
        } else if metadata.is_file() {
            if is_python_bytecode_file(&path) {
                continue;
            }
            output.push(path);
        } else {
            return Err(error(ProjectErrorKind::Unsafe, "special_rule_file"));
        }
        if output.len() > MAX_RULES {
            return Err(error(ProjectErrorKind::Format, "rules_limit_exceeded"));
        }
    }
    Ok(())
}

fn collect_support(payload: &Path) -> Result<Vec<DesiredRule>, ProjectError> {
    require_directory(&payload.join("rules"), "rules_source_missing")?;
    require_directory(&payload.join("global"), "governance_source_missing")?;
    for directory in SUPPORT_DIRECTORIES {
        require_directory(&payload.join(directory), "governance_source_missing")?;
    }
    let mut paths = Vec::new();
    for directory in SUPPORT_DIRECTORIES {
        collect_regular_files(&payload.join(directory), 0, &mut paths)?;
    }
    for file in SUPPORT_FILES {
        paths.push(payload.join(file));
    }
    if paths.len() > MAX_RULES {
        return Err(error(ProjectErrorKind::Format, "rules_limit_exceeded"));
    }
    paths.sort();
    let mut output = Vec::new();
    for path in paths {
        let relative = path
            .strip_prefix(payload)
            .unwrap()
            .to_str()
            .ok_or_else(|| error(ProjectErrorKind::Unsafe, "non_utf8_governance_path"))?
            .replace('\\', "/");
        validate_managed_relative(&relative)?;
        let metadata = fs::symlink_metadata(&path)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "governance_file_unavailable"))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(error(ProjectErrorKind::Unsafe, "invalid_governance_file"));
        }
        if metadata.len() > MAX_RULE_BYTES {
            return Err(error(ProjectErrorKind::Format, "governance_file_too_large"));
        }
        let bytes = fs::read(&path)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "governance_file_unavailable"))?;
        output.push(DesiredRule {
            managed: ManagedRule {
                path: relative,
                sha256: sha256(&bytes),
                executable: is_executable(&metadata),
            },
            bytes,
        });
    }
    for required in REQUIRED_SUPPORT_FILES {
        if !output.iter().any(|file| file.managed.path == required) {
            return Err(error(
                ProjectErrorKind::Format,
                "invalid_governance_contract",
            ));
        }
    }
    Ok(output)
}

fn canonical_mirror_root(mirror_root: &Path) -> PathBuf {
    fs::canonicalize(mirror_root).unwrap_or_else(|_| mirror_root.to_path_buf())
}

fn collect_cursor_rule_links(
    payload: &Path,
    mirror_root: &Path,
) -> Result<Vec<ManagedSkill>, ProjectError> {
    let names = mirror::expected_cursor_rule_filenames(payload)
        .map_err(|_| error(ProjectErrorKind::Format, "invalid_rules_inventory"))?;
    let mirror = canonical_mirror_root(mirror_root);
    let mut output = Vec::with_capacity(names.len());
    for name in names {
        validate_managed_relative(&name)?;
        let target = mirror
            .join("cursor-rules")
            .join(&name)
            .to_str()
            .ok_or_else(|| error(ProjectErrorKind::Unsafe, "non_utf8_rule_path"))?
            .to_owned();
        output.push(ManagedSkill { name, target });
    }
    Ok(output)
}

fn collect_skills(
    platform_root: &Path,
    mirror_root: &Path,
) -> Result<Vec<DesiredSkill>, ProjectError> {
    let catalog_root = platform_root.join("catalog");
    let bytes = read_regular(
        &catalog_root.join("skills.yaml"),
        MAX_CATALOG_BYTES,
        "skills_catalog_unavailable",
    )?;
    let parsed: SkillsYaml = serde_yaml::from_slice(&bytes)
        .map_err(|_| error(ProjectErrorKind::Format, "invalid_skills_catalog"))?;
    if parsed.schema != 1 {
        return Err(error(ProjectErrorKind::Format, "invalid_skills_catalog"));
    }
    let self_entries: Vec<_> = parsed
        .skills
        .into_iter()
        .filter(|entry| entry.source.kind == "self")
        .collect();
    if self_entries.len() > MAX_SKILLS {
        return Err(error(ProjectErrorKind::Format, "skills_limit_exceeded"));
    }
    let canonical_catalog = fs::canonicalize(&catalog_root)
        .map_err(|_| error(ProjectErrorKind::Unavailable, "skills_catalog_unavailable"))?;
    let mirror = canonical_mirror_root(mirror_root);
    let mut output = Vec::new();
    for entry in self_entries {
        if !valid_skill_name(&entry.name) {
            return Err(error(ProjectErrorKind::Identity, "invalid_skill_name"));
        }
        validate_managed_relative(&entry.source.path)?;
        if Path::new(&entry.source.path)
            .file_name()
            .and_then(|name| name.to_str())
            != Some(entry.name.as_str())
        {
            return Err(error(ProjectErrorKind::Identity, "invalid_skill_source"));
        }
        let source = catalog_root.join(&entry.source.path);
        let metadata = fs::symlink_metadata(&source)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "skill_unavailable"))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(error(ProjectErrorKind::Unsafe, "invalid_skill_source"));
        }
        let resolved_source = fs::canonicalize(&source)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "skill_unavailable"))?;
        if !resolved_source.starts_with(&canonical_catalog) {
            return Err(error(
                ProjectErrorKind::Unsafe,
                "skill_target_escapes_platform",
            ));
        }
        let target = mirror
            .join("catalog")
            .join(&entry.name)
            .to_str()
            .ok_or_else(|| error(ProjectErrorKind::Unsafe, "non_utf8_skill_target"))?
            .to_string();
        output.push(DesiredSkill {
            managed: ManagedSkill {
                name: entry.name,
                target,
            },
        });
    }
    output.sort_by(|left, right| left.managed.name.cmp(&right.managed.name));
    let mut folded = HashSet::new();
    if output
        .iter()
        .any(|skill| !folded.insert(skill.managed.name.to_ascii_lowercase()))
    {
        return Err(error(ProjectErrorKind::Conflict, "duplicate_skill_name"));
    }
    Ok(output)
}

/// Strip a legacy `<!-- cc-switch-platform:managed:start --> ... end -->` block
/// from `AGENTS.md`.
///
/// Returns:
/// - `Ok(None)`: no managed markers present; leave `AGENTS.md` untouched.
/// - `Ok(Some(None))`: `AGENTS.md` only contained the managed block; remove it.
/// - `Ok(Some(Some(next)))`: write `next` (preserving all user text cleanly).
fn strip_managed_block(
    current: &str,
    previous_hash: Option<&str>,
    force: bool,
) -> Result<Option<Option<String>>, ProjectError> {
    let starts: Vec<_> = current.match_indices(MANAGED_START).collect();
    let ends: Vec<_> = current.match_indices(MANAGED_END).collect();
    if starts.len() > 1 || ends.len() > 1 {
        return Err(error(
            ProjectErrorKind::Conflict,
            "duplicate_agents_markers",
        ));
    }
    match (starts.first(), ends.first(), previous_hash) {
        (None, None, None) => Ok(None),
        (None, None, Some(_)) if force => Ok(None),
        (None, None, Some(_)) => Err(error_with_detail(
            ProjectErrorKind::Drift,
            "agents_managed_block_missing",
            "AGENTS.md",
        )),
        (Some(_), None, _) | (None, Some(_), _) => {
            Err(error(ProjectErrorKind::Conflict, "missing_agents_marker"))
        }
        (Some(start), Some(end), expected_opt) if start.0 < end.0 => {
            let block_end = end.0 + MANAGED_END.len();
            let block_end = if current[block_end..].starts_with("\r\n") {
                block_end + 2
            } else if current[block_end..].starts_with('\n') {
                block_end + 1
            } else {
                block_end
            };
            let old_block = &current[start.0..block_end];
            if !force {
                match expected_opt {
                    Some(expected_hash) => {
                        if sha256(old_block.as_bytes()) != expected_hash {
                            return Err(error_with_detail(
                                ProjectErrorKind::Drift,
                                "agents_managed_block_modified",
                                "AGENTS.md",
                            ));
                        }
                    }
                    None => {
                        return Err(error(ProjectErrorKind::Conflict, "unowned_agents_markers"));
                    }
                }
            }
            let before = &current[..start.0];
            let after = &current[block_end..];
            if before.trim().is_empty() && after.trim().is_empty() {
                return Ok(Some(None));
            }
            let result = if after.trim().is_empty() {
                format!("{}\n", before.trim_end_matches(['\r', '\n']))
            } else if before.trim().is_empty() {
                let trimmed = after.trim_start_matches(['\r', '\n']);
                if trimmed.ends_with('\n') {
                    trimmed.to_owned()
                } else {
                    format!("{trimmed}\n")
                }
            } else {
                let mut combined = format!(
                    "{}\n\n{}",
                    before.trim_end_matches(['\r', '\n']),
                    after.trim_start_matches(['\r', '\n'])
                );
                if !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined
            };
            Ok(Some(Some(result)))
        }
        (Some(_), Some(_), _) => Err(error(
            ProjectErrorKind::Conflict,
            "invalid_agents_marker_order",
        )),
    }
}

fn resolve_git_common_dir(project_root: &Path) -> Option<PathBuf> {
    let dot_git = project_root.join(".git");
    let meta = fs::symlink_metadata(&dot_git).ok()?;
    let git_dir = if meta.is_dir() {
        dot_git
    } else if meta.is_file() {
        let raw = fs::read_to_string(&dot_git).ok()?;
        let line = raw.lines().next()?.trim();
        let target = line.strip_prefix("gitdir:")?.trim();
        if target.is_empty() {
            return None;
        }
        let candidate = PathBuf::from(target);
        if candidate.is_absolute() {
            candidate
        } else {
            project_root.join(candidate)
        }
    } else {
        return None;
    };
    let commondir_file = git_dir.join("commondir");
    if let Ok(raw) = fs::read_to_string(&commondir_file) {
        let rel = raw.trim();
        if !rel.is_empty() {
            let candidate = PathBuf::from(rel);
            return Some(if candidate.is_absolute() {
                candidate
            } else {
                git_dir.join(candidate)
            });
        }
    }
    Some(git_dir)
}

/// Keep machine-local `.agents/skills/<name>` and `.cursor/rules/cc-switch-*.mdc`
/// symlinks out of `git status` without mutating the project's committed `.gitignore`.
fn sync_git_local_exclude(
    project_root: &Path,
    skills: &[ManagedSkill],
    cursor_rule_links: &[ManagedSkill],
) -> Result<(), ProjectError> {
    let Some(common_dir) = resolve_git_common_dir(project_root) else {
        return Ok(());
    };
    let info_dir = common_dir.join("info");
    if !info_dir.exists() {
        fs::create_dir_all(&info_dir)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "git_exclude_write_failed"))?;
    }
    let exclude_path = info_dir.join("exclude");
    let existing = match fs::read_to_string(&exclude_path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => {
            return Err(error(
                ProjectErrorKind::Unavailable,
                "git_exclude_read_failed",
            ))
        }
    };

    let mut managed = String::new();
    if !skills.is_empty() || !cursor_rule_links.is_empty() {
        managed.push_str(GIT_EXCLUDE_START);
        managed.push('\n');
        for skill in skills {
            managed.push('/');
            managed.push_str(SKILLS_OUTPUT);
            managed.push('/');
            managed.push_str(&skill.name);
            managed.push('\n');
        }
        for link in cursor_rule_links {
            managed.push('/');
            managed.push_str(RULES_OUTPUT);
            managed.push('/');
            managed.push_str(&link.name);
            managed.push('\n');
        }
        managed.push_str(GIT_EXCLUDE_END);
        managed.push('\n');
    }

    let updated = match (
        existing.find(GIT_EXCLUDE_START),
        existing.find(GIT_EXCLUDE_END),
    ) {
        (Some(start), Some(end)) if start < end => {
            let mut block_end = end + GIT_EXCLUDE_END.len();
            if existing[block_end..].starts_with("\r\n") {
                block_end += 2;
            } else if existing[block_end..].starts_with('\n') {
                block_end += 1;
            }
            let mut out = String::with_capacity(existing.len() + managed.len());
            out.push_str(&existing[..start]);
            out.push_str(&managed);
            out.push_str(&existing[block_end..]);
            out
        }
        _ if managed.is_empty() => existing.clone(),
        _ => {
            let mut out = existing.clone();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&managed);
            out
        }
    };

    if updated != existing {
        fs::write(&exclude_path, updated)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "git_exclude_write_failed"))?;
    }
    Ok(())
}

fn device_state_path(device_root: &Path, canonical_project_root: &Path) -> PathBuf {
    let key = sha256(canonical_project_root.to_string_lossy().as_bytes());
    device_root
        .join("project-states")
        .join(format!("{key}.json"))
}

fn read_device_state(
    device_root: Option<&Path>,
    project_root: &Path,
) -> Result<Option<ProjectState>, ProjectError> {
    let Some(device_root) = device_root else {
        return Ok(None);
    };
    let path = device_state_path(device_root, project_root);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(error(ProjectErrorKind::Unavailable, "state_unavailable")),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(error(ProjectErrorKind::Unsafe, "unsafe_project_state"));
    }
    if metadata.len() > MAX_AGENTS_BYTES {
        return Err(error(ProjectErrorKind::Format, "state_too_large"));
    }
    let bytes =
        fs::read(&path).map_err(|_| error(ProjectErrorKind::Unavailable, "state_unavailable"))?;
    let state: ProjectState = serde_json::from_slice(&bytes)
        .map_err(|_| error(ProjectErrorKind::Format, "invalid_project_state"))?;
    validate_state(&state)?;
    Ok(Some(state))
}

fn write_device_state(
    device_root: &Path,
    project_root: &Path,
    state: &ProjectState,
) -> Result<(), ProjectError> {
    let path = device_state_path(device_root, project_root);
    let parent = path
        .parent()
        .ok_or_else(|| error(ProjectErrorKind::Unavailable, "state_unavailable"))?;
    create_private_dir_all(parent)
        .map_err(|_| error(ProjectErrorKind::Unavailable, "state_unavailable"))?;
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|_| error(ProjectErrorKind::Format, "state_encoding_failed"))?;
    write_private_atomic(&path, &bytes)
        .map_err(|_| error(ProjectErrorKind::Unavailable, "state_unavailable"))
}

fn remove_device_state(device_root: &Path, project_root: &Path) -> Result<(), ProjectError> {
    let path = device_state_path(device_root, project_root);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(error(ProjectErrorKind::Unavailable, "state_unavailable")),
    }
}

fn validate_state(state: &ProjectState) -> Result<(), ProjectError> {
    if state.version.is_empty() {
        return Err(error(ProjectErrorKind::Format, "invalid_project_state"));
    }
    if let Some(hash) = &state.agents_block_sha256 {
        if !hash.is_empty() && !valid_hex(hash) {
            return Err(error(ProjectErrorKind::Format, "invalid_project_state"));
        }
    }
    let mut rules = HashSet::new();
    for rule in &state.rules {
        validate_managed_relative(&rule.path)?;
        if !valid_hex(&rule.sha256) || !rules.insert(&rule.path) {
            return Err(error(ProjectErrorKind::Format, "invalid_state_rules"));
        }
    }
    let mut agy_rules = HashSet::new();
    for rule in &state.agy_rules {
        validate_managed_relative(&rule.path)?;
        if !valid_hex(&rule.sha256) || !agy_rules.insert(&rule.path) {
            return Err(error(ProjectErrorKind::Format, "invalid_state_agy_rules"));
        }
    }
    let mut cursor_rule_links = HashSet::new();
    for link in &state.cursor_rule_links {
        validate_managed_relative(&link.name)?;
        if link.target.is_empty() || !cursor_rule_links.insert(&link.name) {
            return Err(error(ProjectErrorKind::Format, "invalid_state_rules"));
        }
    }
    let mut support = HashSet::new();
    for file in &state.support {
        validate_managed_relative(&file.path)?;
        if !valid_hex(&file.sha256) || !support.insert(&file.path) {
            return Err(error(ProjectErrorKind::Format, "invalid_state_support"));
        }
    }
    let mut skills = HashSet::new();
    for skill in &state.skills {
        if !valid_skill_name(&skill.name) || skill.target.is_empty() || !skills.insert(&skill.name)
        {
            return Err(error(ProjectErrorKind::Format, "invalid_state_skills"));
        }
    }
    if let Some(dir) = &state.skills_dir {
        if dir != SKILLS_OUTPUT && dir != LEGACY_SKILLS_OUTPUT {
            return Err(error(ProjectErrorKind::Format, "invalid_state_skills_dir"));
        }
    }
    Ok(())
}

fn audit_managed_rules(
    project_root: &Path,
    output_dir: &str,
    rules: &[ManagedRule],
    missing_code: &'static str,
    modified_code: &'static str,
    mode_code: &'static str,
) -> Result<(), ProjectError> {
    for rule in rules {
        let rel = format!("{output_dir}/{}", rule.path);
        let path = project_root.join(output_dir).join(&rule.path);
        let bytes = read_regular(&path, MAX_RULE_BYTES, missing_code).map_err(|mut err| {
            if err.detail.is_none() {
                err.detail = Some(rel.clone());
            }
            err
        })?;
        if sha256(&bytes) != rule.sha256 {
            return Err(error_with_detail(
                ProjectErrorKind::Drift,
                modified_code,
                rel,
            ));
        }
        let metadata = fs::symlink_metadata(&path).map_err(|_| {
            error_with_detail(ProjectErrorKind::Unavailable, missing_code, rel.as_str())
        })?;
        if is_executable(&metadata) != rule.executable {
            return Err(error_with_detail(ProjectErrorKind::Drift, mode_code, rel));
        }
    }
    Ok(())
}

fn audit_previous(project_root: &Path, state: &ProjectState) -> Result<(), ProjectError> {
    audit_managed_rules(
        project_root,
        RULES_OUTPUT,
        &state.rules,
        "managed_rule_missing",
        "managed_rule_modified",
        "managed_rule_mode_modified",
    )?;
    audit_managed_rules(
        project_root,
        AGY_RULES_OUTPUT,
        &state.agy_rules,
        "managed_rule_missing",
        "managed_rule_modified",
        "managed_rule_mode_modified",
    )?;
    let audited_support: Vec<ManagedRule> = state
        .support
        .iter()
        .filter(|rule| !is_python_bytecode_artifact(Path::new(&rule.path)))
        .cloned()
        .collect();
    audit_managed_rules(
        project_root,
        GOVERNANCE_OUTPUT,
        &audited_support,
        "managed_governance_missing",
        "managed_governance_modified",
        "managed_governance_mode_modified",
    )?;
    for link in &state.cursor_rule_links {
        let path = project_root.join(RULES_OUTPUT).join(&link.name);
        let current = read_link_target(&path, false).map_err(|mut err| {
            if err.code == "foreign_skill_output" {
                err.code = "managed_rule_modified";
                err.kind = ProjectErrorKind::Drift;
                err.detail = Some(format!("{RULES_OUTPUT}/{}", link.name));
            }
            err
        })?;
        if current != Some(PathBuf::from(&link.target)) {
            return Err(error_with_detail(
                ProjectErrorKind::Drift,
                "managed_rule_modified",
                format!("{RULES_OUTPUT}/{}", link.name),
            ));
        }
    }
    let skills_dir = effective_skills_dir(state);
    for skill in &state.skills {
        let path = project_root.join(skills_dir).join(&skill.name);
        if read_link_target(&path, false)? != Some(PathBuf::from(&skill.target)) {
            return Err(error_with_detail(
                ProjectErrorKind::Drift,
                "managed_skill_modified",
                format!("{skills_dir}/{}", skill.name),
            ));
        }
    }
    Ok(())
}

fn read_current_agents(project_root: &Path) -> Result<String, ProjectError> {
    let path = project_root.join("AGENTS.md");
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(error(ProjectErrorKind::Unsafe, "unsafe_agents_file"));
            }
            if metadata.len() > MAX_AGENTS_BYTES {
                return Err(error(ProjectErrorKind::Format, "agents_too_large"));
            }
            let bytes = fs::read(&path)
                .map_err(|_| error(ProjectErrorKind::Unavailable, "agents_unavailable"))?;
            String::from_utf8(bytes).map_err(|_| error(ProjectErrorKind::Format, "agents_not_utf8"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(_) => Err(error(ProjectErrorKind::Unavailable, "agents_unavailable")),
    }
}

fn file_matches(
    path: &Path,
    expected: &[u8],
    executable: bool,
) -> Result<Option<bool>, ProjectError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(error(ProjectErrorKind::Unsafe, "unsafe_rule_output"));
            }
            let bytes = fs::read(path)
                .map_err(|_| error(ProjectErrorKind::Unavailable, "rule_output_unavailable"))?;
            Ok(Some(
                bytes == expected && is_executable(&metadata) == executable,
            ))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(error(
            ProjectErrorKind::Unavailable,
            "rule_output_unavailable",
        )),
    }
}

fn read_link_target(
    path: &Path,
    allow_regular_file: bool,
) -> Result<Option<PathBuf>, ProjectError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.file_type().is_symlink() {
                if allow_regular_file && metadata.is_file() {
                    return Ok(None);
                }
                return Err(error(ProjectErrorKind::Conflict, "foreign_skill_output"));
            }
            fs::read_link(path)
                .map(Some)
                .map_err(|_| error(ProjectErrorKind::Unavailable, "skill_link_unavailable"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(error(
            ProjectErrorKind::Unavailable,
            "skill_link_unavailable",
        )),
    }
}

fn validate_output_parent(root: &Path, path: &Path) -> Result<(), ProjectError> {
    let parent = path
        .parent()
        .ok_or_else(|| error(ProjectErrorKind::Unsafe, "invalid_output_path"))?;
    let relative = parent
        .strip_prefix(root)
        .map_err(|_| error(ProjectErrorKind::Unsafe, "output_escapes_project"))?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(component) = component else {
            return Err(error(ProjectErrorKind::Unsafe, "output_escapes_project"));
        };
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => return Err(error(ProjectErrorKind::Unsafe, "unsafe_output_parent")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(error(ProjectErrorKind::Unavailable, "output_unavailable")),
        }
    }
    Ok(())
}

fn canonical_existing_root(root: &Path, code: &'static str) -> Result<PathBuf, ProjectError> {
    let metadata =
        fs::symlink_metadata(root).map_err(|_| error(ProjectErrorKind::Unavailable, code))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(error(ProjectErrorKind::Unsafe, "unsafe_project_root"));
    }
    fs::canonicalize(root).map_err(|_| error(ProjectErrorKind::Unavailable, code))
}

fn canonical_roots(
    project_root: &Path,
    package_root: &Path,
) -> Result<(PathBuf, PathBuf), ProjectError> {
    let project = canonical_existing_root(project_root, "project_unavailable")?;
    let package = canonical_existing_root(package_root, "governance_unavailable")?;
    Ok((project, package))
}

fn validate_project_root(root: &Path) -> Result<(), ProjectError> {
    let metadata = fs::symlink_metadata(root)
        .map_err(|_| error(ProjectErrorKind::Unavailable, "project_unavailable"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(error(ProjectErrorKind::Unsafe, "unsafe_project_root"));
    }
    Ok(())
}

fn require_directory(path: &Path, code: &'static str) -> Result<(), ProjectError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| error(ProjectErrorKind::Unavailable, code))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(error(ProjectErrorKind::Unsafe, "unsafe_generator_source"));
    }
    Ok(())
}

fn read_regular(path: &Path, maximum: u64, code: &'static str) -> Result<Vec<u8>, ProjectError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| error(ProjectErrorKind::Unavailable, code))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(error(ProjectErrorKind::Unsafe, "expected_regular_file"));
    }
    if metadata.len() > maximum {
        return Err(error(ProjectErrorKind::Format, "input_too_large"));
    }
    fs::read(path).map_err(|_| error(ProjectErrorKind::Unavailable, code))
}

fn validate_managed_relative(path: &str) -> Result<(), ProjectError> {
    if path.is_empty()
        || path.len() > 1024
        || path.contains(['\\', ':', '\0'])
        || Path::new(path).is_absolute()
        || !Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(error(ProjectErrorKind::Unsafe, "unsafe_managed_path"));
    }
    Ok(())
}

fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn valid_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn is_executable(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

#[cfg(unix)]
mod secure {
    use std::ffi::{CString, OsStr, OsString};
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::MetadataExt;
    use std::path::{Component, Path, PathBuf};

    use super::{error, ProjectError, ProjectErrorKind};

    fn c_string(value: &OsStr) -> Result<CString, ProjectError> {
        CString::new(value.as_bytes())
            .map_err(|_| error(ProjectErrorKind::Unsafe, "invalid_output_path"))
    }

    fn io_error(code: &'static str) -> ProjectError {
        error(ProjectErrorKind::Unavailable, code)
    }

    pub struct Parent {
        directory: File,
        name: OsString,
        relative: PathBuf,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum EntryKind {
        Absent,
        File,
        Directory,
        Symlink,
        Other,
    }

    fn entry_kind(directory: &File, name: &OsStr) -> Result<EntryKind, ProjectError> {
        let name = c_string(name)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        let result = unsafe {
            libc::fstatat(
                directory.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                return Ok(EntryKind::Absent);
            }
            return Err(io_error("output_unavailable"));
        }
        let mode = unsafe { stat.assume_init() }.st_mode;
        Ok(if mode & libc::S_IFMT == libc::S_IFREG {
            EntryKind::File
        } else if mode & libc::S_IFMT == libc::S_IFDIR {
            EntryKind::Directory
        } else if mode & libc::S_IFMT == libc::S_IFLNK {
            EntryKind::Symlink
        } else {
            EntryKind::Other
        })
    }

    fn open_root(path: &Path) -> Result<File, ProjectError> {
        let path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| error(ProjectErrorKind::Unsafe, "invalid_output_path"))?;
        let fd = unsafe {
            libc::open(
                path.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            Err(error(ProjectErrorKind::Unsafe, "unsafe_project_root"))
        } else {
            Ok(unsafe { File::from_raw_fd(fd) })
        }
    }

    fn open_child(
        directory: &File,
        name: &OsStr,
        create: bool,
    ) -> Result<(File, bool), ProjectError> {
        let name = c_string(name)?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let mut fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        let mut created = false;
        if fd < 0 && create && io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
            if unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EEXIST) {
                    return Err(io_error("create_output_directory_failed"));
                }
            } else {
                created = true;
            }
            fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        }
        if fd < 0 {
            return Err(error(ProjectErrorKind::Unsafe, "unsafe_output_parent"));
        }
        Ok((unsafe { File::from_raw_fd(fd) }, created))
    }

    fn split_relative(path: &Path) -> Result<(PathBuf, OsString), ProjectError> {
        if path.is_absolute() || path.as_os_str().is_empty() {
            return Err(error(ProjectErrorKind::Unsafe, "output_escapes_project"));
        }
        let mut components = path.components().peekable();
        let mut parent = PathBuf::new();
        let mut name = None;
        while let Some(component) = components.next() {
            let Component::Normal(component) = component else {
                return Err(error(ProjectErrorKind::Unsafe, "output_escapes_project"));
            };
            if components.peek().is_none() {
                name = Some(component.to_os_string());
            } else {
                parent.push(component);
            }
        }
        Ok((
            parent,
            name.ok_or_else(|| error(ProjectErrorKind::Unsafe, "invalid_output_path"))?,
        ))
    }

    fn open_parent(
        root: &File,
        relative: &Path,
        create: bool,
        mut created: Option<&mut Vec<PathBuf>>,
    ) -> Result<File, ProjectError> {
        let mut directory = root
            .try_clone()
            .map_err(|_| io_error("output_unavailable"))?;
        let mut traversed = PathBuf::new();
        for component in relative.components() {
            let Component::Normal(component) = component else {
                return Err(error(ProjectErrorKind::Unsafe, "output_escapes_project"));
            };
            let (next, was_created) = open_child(&directory, component, create)?;
            directory = next;
            traversed.push(component);
            if was_created {
                if let Some(directories) = created.as_deref_mut() {
                    directories.push(traversed.clone());
                }
            }
        }
        Ok(directory)
    }

    fn same_directory(left: &File, right: &File) -> Result<bool, ProjectError> {
        let left = left
            .metadata()
            .map_err(|_| io_error("output_unavailable"))?;
        let right = right
            .metadata()
            .map_err(|_| io_error("output_unavailable"))?;
        Ok(left.dev() == right.dev() && left.ino() == right.ino())
    }

    impl Parent {
        pub fn revalidate(&self, root: &File) -> Result<(), ProjectError> {
            let current = open_parent(root, &self.relative, false, None)?;
            if same_directory(&current, &self.directory)? {
                Ok(())
            } else {
                Err(error(ProjectErrorKind::Unsafe, "output_parent_changed"))
            }
        }

        fn temporary_name(&self) -> OsString {
            OsString::from(format!(
                ".cc-switch-{}-{}.tmp",
                std::process::id(),
                uuid::Uuid::new_v4()
            ))
        }

        fn read_link(&self) -> Result<PathBuf, ProjectError> {
            let name = c_string(&self.name)?;
            let mut capacity = 256_usize;
            loop {
                let mut buffer = vec![0_u8; capacity];
                let read = unsafe {
                    libc::readlinkat(
                        self.directory.as_raw_fd(),
                        name.as_ptr(),
                        buffer.as_mut_ptr().cast(),
                        buffer.len(),
                    )
                };
                if read < 0 {
                    return Err(io_error("backup_failed"));
                }
                let read = read as usize;
                if read < buffer.len() {
                    buffer.truncate(read);
                    return Ok(PathBuf::from(OsString::from_vec(buffer)));
                }
                capacity = capacity
                    .checked_mul(2)
                    .filter(|capacity| *capacity <= 1024 * 1024)
                    .ok_or_else(|| error(ProjectErrorKind::Unsafe, "invalid_output_path"))?;
            }
        }

        fn remove(&self) -> Result<(), ProjectError> {
            match entry_kind(&self.directory, &self.name)? {
                EntryKind::Absent => Ok(()),
                EntryKind::File | EntryKind::Symlink => {
                    let name = c_string(&self.name)?;
                    if unsafe { libc::unlinkat(self.directory.as_raw_fd(), name.as_ptr(), 0) } == 0
                    {
                        Ok(())
                    } else {
                        Err(io_error("output_remove_failed"))
                    }
                }
                _ => Err(error(ProjectErrorKind::Unsafe, "unsafe_output_type")),
            }
        }

        pub fn write(&self, bytes: &[u8], mode: u32) -> Result<(), ProjectError> {
            let temporary = self.temporary_name();
            let c_temporary = c_string(&temporary)?;
            let fd = unsafe {
                libc::openat(
                    self.directory.as_raw_fd(),
                    c_temporary.as_ptr(),
                    libc::O_WRONLY
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    0o600,
                )
            };
            if fd < 0 {
                return Err(io_error("staging_failed"));
            }
            let mut file = unsafe { File::from_raw_fd(fd) };
            let mut guard = UnlinkGuard::new(&self.directory, temporary.clone());
            file.write_all(bytes)
                .map_err(|_| io_error("staging_failed"))?;
            if unsafe { libc::fchmod(file.as_raw_fd(), mode as libc::mode_t) } != 0 {
                return Err(io_error("staging_failed"));
            }
            file.sync_all().map_err(|_| io_error("staging_failed"))?;
            let name = c_string(&self.name)?;
            if unsafe {
                libc::renameat(
                    self.directory.as_raw_fd(),
                    c_temporary.as_ptr(),
                    self.directory.as_raw_fd(),
                    name.as_ptr(),
                )
            } != 0
            {
                return Err(io_error("output_write_failed"));
            }
            guard.disarm();
            sync_directory(&self.directory)
        }

        pub fn symlink(&self, target: &Path) -> Result<(), ProjectError> {
            let temporary = self.temporary_name();
            let c_temporary = c_string(&temporary)?;
            let target = c_string(target.as_os_str())?;
            if unsafe {
                libc::symlinkat(
                    target.as_ptr(),
                    self.directory.as_raw_fd(),
                    c_temporary.as_ptr(),
                )
            } != 0
            {
                return Err(io_error("skill_link_failed"));
            }
            let mut guard = UnlinkGuard::new(&self.directory, temporary.clone());
            let name = c_string(&self.name)?;
            if unsafe {
                libc::renameat(
                    self.directory.as_raw_fd(),
                    c_temporary.as_ptr(),
                    self.directory.as_raw_fd(),
                    name.as_ptr(),
                )
            } != 0
            {
                return Err(io_error("skill_link_failed"));
            }
            guard.disarm();
            sync_directory(&self.directory)
        }
    }

    fn sync_directory(directory: &File) -> Result<(), ProjectError> {
        if unsafe { libc::fsync(directory.as_raw_fd()) } == 0 {
            Ok(())
        } else {
            Err(io_error("output_sync_failed"))
        }
    }

    struct UnlinkGuard<'a> {
        directory: &'a File,
        name: OsString,
        armed: bool,
    }

    impl<'a> UnlinkGuard<'a> {
        fn new(directory: &'a File, name: OsString) -> Self {
            Self {
                directory,
                name,
                armed: true,
            }
        }

        fn disarm(&mut self) {
            self.armed = false;
        }
    }

    impl Drop for UnlinkGuard<'_> {
        fn drop(&mut self) {
            if self.armed {
                if let Ok(name) = c_string(&self.name) {
                    unsafe {
                        libc::unlinkat(self.directory.as_raw_fd(), name.as_ptr(), 0);
                    }
                }
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum BackupState {
        Absent,
        File { bytes: Vec<u8>, mode: u32 },
        Link(PathBuf),
    }

    #[derive(Debug)]
    struct Backup {
        path: PathBuf,
        before: BackupState,
        after: BackupState,
    }

    struct Transaction {
        root: File,
        backups: Vec<Backup>,
        created_directories: Vec<PathBuf>,
    }

    impl Transaction {
        fn new(root: &Path) -> Result<Self, ProjectError> {
            Ok(Self {
                root: open_root(root)?,
                backups: Vec::new(),
                created_directories: Vec::new(),
            })
        }

        fn parent(&mut self, path: &Path, create: bool) -> Result<Parent, ProjectError> {
            let (relative, name) = split_relative(path)?;
            let directory = open_parent(
                &self.root,
                &relative,
                create,
                Some(&mut self.created_directories),
            )?;
            Ok(Parent {
                directory,
                name,
                relative,
            })
        }

        fn revalidate(&self, parent: &Parent) -> Result<(), ProjectError> {
            parent.revalidate(&self.root)
        }

        fn capture_state(parent: &Parent) -> Result<BackupState, ProjectError> {
            match entry_kind(&parent.directory, &parent.name)? {
                EntryKind::Absent => Ok(BackupState::Absent),
                EntryKind::Symlink => Ok(BackupState::Link(parent.read_link()?)),
                EntryKind::File => {
                    let name = c_string(&parent.name)?;
                    let fd = unsafe {
                        libc::openat(
                            parent.directory.as_raw_fd(),
                            name.as_ptr(),
                            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                        )
                    };
                    if fd < 0 {
                        return Err(io_error("backup_failed"));
                    }
                    let mut file = unsafe { File::from_raw_fd(fd) };
                    let mode = file
                        .metadata()
                        .map_err(|_| io_error("backup_failed"))?
                        .mode()
                        & 0o777;
                    let mut bytes = Vec::new();
                    file.read_to_end(&mut bytes)
                        .map_err(|_| io_error("backup_failed"))?;
                    Ok(BackupState::File { bytes, mode })
                }
                _ => Err(error(ProjectErrorKind::Unsafe, "unsafe_output_type")),
            }
        }

        fn backup(
            &mut self,
            path: &Path,
            parent: &Parent,
            after: BackupState,
        ) -> Result<(), ProjectError> {
            let before = Self::capture_state(parent)?;
            self.backups.push(Backup {
                path: path.to_path_buf(),
                before,
                after,
            });
            Ok(())
        }

        fn rollback(&mut self) -> Result<(), ProjectError> {
            let mut failed = false;
            let mut backups = std::mem::take(&mut self.backups);
            backups.reverse();
            for backup in backups {
                let result = (|| {
                    let parent = self.parent(&backup.path, false)?;
                    parent.revalidate(&self.root)?;
                    let current = Self::capture_state(&parent)?;
                    if current != backup.before && current != backup.after {
                        return Err(error(ProjectErrorKind::Drift, "project_output_changed"));
                    }
                    if current == backup.before {
                        return Ok(());
                    }
                    parent.remove()?;
                    match &backup.before {
                        BackupState::Absent => Ok(()),
                        BackupState::File { bytes, mode } => parent.write(bytes, *mode),
                        BackupState::Link(target) => parent.symlink(target),
                    }
                })();
                failed |= result.is_err();
            }
            let mut directories = std::mem::take(&mut self.created_directories);
            directories.reverse();
            for directory in directories {
                let result = (|| {
                    let parent = self.parent(&directory, false)?;
                    let name = c_string(&parent.name)?;
                    if unsafe {
                        libc::unlinkat(
                            parent.directory.as_raw_fd(),
                            name.as_ptr(),
                            libc::AT_REMOVEDIR,
                        )
                    } != 0
                        && io::Error::last_os_error().kind() != io::ErrorKind::NotFound
                    {
                        return Err(io_error("rollback_failed"));
                    }
                    Ok(())
                })();
                failed |= result.is_err();
            }
            if failed {
                Err(error(ProjectErrorKind::Transaction, "rollback_failed"))
            } else {
                Ok(())
            }
        }
    }

    pub fn apply_operations(
        root: &Path,
        operations: &[super::Operation],
    ) -> Result<(), ProjectError> {
        let mut transaction = Transaction::new(root)?;
        for operation in operations {
            let result: Result<(), ProjectError> = (|| {
                let relative = operation
                    .path()
                    .strip_prefix(root)
                    .map_err(|_| error(ProjectErrorKind::Unsafe, "output_escapes_project"))?;
                let parent = transaction.parent(relative, true)?;
                transaction.revalidate(&parent)?;
                let after = match operation {
                    super::Operation::Write {
                        bytes, executable, ..
                    } => BackupState::File {
                        bytes: bytes.clone(),
                        mode: if *executable { 0o755 } else { 0o644 },
                    },
                    super::Operation::Link { target, .. } => BackupState::Link(target.clone()),
                    super::Operation::Remove { .. } => BackupState::Absent,
                };
                transaction.backup(relative, &parent, after)?;
                match operation {
                    super::Operation::Write {
                        bytes, executable, ..
                    } => parent.write(bytes, if *executable { 0o755 } else { 0o644 })?,
                    super::Operation::Link { target, .. } => parent.symlink(target)?,
                    super::Operation::Remove { .. } => parent.remove()?,
                }
                Ok(())
            })();
            if result.is_err() {
                return match transaction.rollback() {
                    Ok(()) => Err(error(
                        ProjectErrorKind::Transaction,
                        "projection_write_rolled_back",
                    )),
                    Err(_) => Err(error(ProjectErrorKind::Transaction, "rollback_failed")),
                };
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
fn apply_operations(root: &Path, operations: &[Operation]) -> Result<(), ProjectError> {
    secure::apply_operations(root, operations)
}

#[cfg(not(unix))]
fn apply_operations(_root: &Path, _operations: &[Operation]) -> Result<(), ProjectError> {
    Err(error(
        ProjectErrorKind::Unsafe,
        "secure_projection_requires_dir_handles",
    ))
}

fn error(kind: ProjectErrorKind, code: &'static str) -> ProjectError {
    ProjectError {
        kind,
        code,
        detail: None,
    }
}

fn error_with_detail(
    kind: ProjectErrorKind,
    code: &'static str,
    detail: impl Into<String>,
) -> ProjectError {
    ProjectError {
        kind,
        code,
        detail: Some(detail.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::governance::{ProjectLock, PROJECT_LOCK_PATH};

    const LEGACY_PROJECT_STATE_PATH: &str = ".cc-switch/project-state.json";

    fn real_platform() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("platform")
    }

    fn copy_tree(source: &Path, target: &Path) {
        let metadata = fs::symlink_metadata(source).unwrap();
        assert!(!metadata.file_type().is_symlink());
        if metadata.is_dir() {
            fs::create_dir(target).unwrap();
            for child in fs::read_dir(source).unwrap() {
                let child = child.unwrap();
                copy_tree(&child.path(), &target.join(child.file_name()));
            }
        } else {
            fs::copy(source, target).unwrap();
            fs::set_permissions(target, metadata.permissions()).unwrap();
        }
    }

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    #[cfg(unix)]
    fn create_symlink(target: &Path, path: &Path) -> Result<(), ProjectError> {
        std::os::unix::fs::symlink(target, path)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "skill_link_failed"))
    }

    #[cfg(windows)]
    fn create_symlink(target: &Path, path: &Path) -> Result<(), ProjectError> {
        std::os::windows::fs::symlink_dir(target, path)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "skill_link_failed"))
    }

    struct Fixture {
        _temp: tempfile::TempDir,
        project: PathBuf,
        package: PathBuf,
        mirror: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_platform(real_platform())
        }

        fn with_platform(platform: PathBuf) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let project = temp.path().join("project");
            let package = platform.join("governance");
            let mirror =
                mirror::sync_platform_mirror_to(&platform, &temp.path().join("mirror/current"))
                    .unwrap();
            write(&project.join("README.md"), b"project\n");
            write(&project.join("AGENTS.md"), b"User introduction.\n");
            write(
                &project.join(".cursor/rules/project.mdc"),
                b"project wrapper\n",
            );
            write(&project.join(".cursor/rules/foreign.mdc"), b"foreign\n");
            write(&project.join("scripts/preflight.sh"), b"project wrapper\n");
            let fixture = Self {
                _temp: temp,
                project,
                package,
                mirror,
            };
            fixture.update_lock();
            fixture
        }

        fn update_lock(&self) {
            let manifest = governance::read_bundled_governance(&self.package).unwrap();
            let lock = ProjectLock::for_version(manifest.version);
            write(
                &self.project.join(PROJECT_LOCK_PATH),
                serde_json::to_vec_pretty(&lock).unwrap().as_slice(),
            );
        }

        fn apply(&self) -> Result<ProjectReport, ProjectError> {
            apply_with_device_and_mirror_options(
                &self.project,
                &self.package,
                None,
                &self.mirror,
                false,
            )
        }

        fn apply_with_device(&self, device: &Path) -> Result<ProjectReport, ProjectError> {
            apply_with_device_and_mirror_options(
                &self.project,
                &self.package,
                Some(device),
                &self.mirror,
                false,
            )
        }

        fn check_offline(&self) -> Result<ProjectReport, ProjectError> {
            check_with_options(&self.project, &self.package, None, &self.mirror, false)
        }

        fn check_local(&self, device: Option<&Path>) -> Result<ProjectReport, ProjectError> {
            check_with_options(&self.project, &self.package, device, &self.mirror, true)
        }
    }

    #[test]
    fn check_is_readonly_then_apply_converges_without_touching_agents_md() {
        let fixture = Fixture::new();
        assert_eq!(
            fixture.check_offline().unwrap_err().code,
            "projection_differs"
        );
        assert!(!fixture.project.join(LEGACY_PROJECT_STATE_PATH).exists());
        assert!(!fixture.project.join(GOVERNANCE_OUTPUT).exists());
        assert!(!fixture.project.join(SKILLS_OUTPUT).exists());
        assert!(!fixture
            .project
            .join(".cursor/rules/cc-switch-product-dev.mdc")
            .exists());
        assert!(!fixture.project.join(".agents/rules").exists());

        let first = fixture.apply().unwrap();
        assert!(first.changed);
        assert_eq!(first.rule_count, 3);
        assert_eq!(first.skill_count, 4);

        // Local cursor rules are symlinks into mirror (never legacy committed copies).
        assert!(!fixture
            .project
            .join(".cursor/rules/product-dev.mdc")
            .exists());
        assert!(!fixture.project.join(".agents/rules").exists());
        for name in [
            mirror::CONSTITUTION_CURSOR_RULE,
            "cc-switch-product-dev.mdc",
            "cc-switch-test-philosophy.mdc",
        ] {
            let link_path = fixture.project.join(".cursor/rules").join(name);
            assert_eq!(
                fs::read_link(&link_path).unwrap(),
                fixture.mirror.join("cursor-rules").join(name)
            );
            assert!(link_path.is_file());
        }
        let constitution_text = fs::read_to_string(
            fixture
                .project
                .join(".cursor/rules")
                .join(mirror::CONSTITUTION_CURSOR_RULE),
        )
        .unwrap();
        assert!(constitution_text.contains("alwaysApply: true"));
        assert!(constitution_text.contains("# 全局工作宪法"));

        // Offline CI gate files are committed regular files.
        for path in [
            "templates/preflight.sh",
            "scripts/preflight_common.py",
            "scripts/check_workflow_yaml.py",
        ] {
            assert_eq!(
                fs::read(fixture.project.join(GOVERNANCE_OUTPUT).join(path)).unwrap(),
                fs::read(fixture.package.join(path)).unwrap(),
                "{path}"
            );
        }
        assert!(is_executable(
            &fs::symlink_metadata(
                fixture
                    .project
                    .join(GOVERNANCE_OUTPUT)
                    .join("templates/preflight.sh")
            )
            .unwrap()
        ));

        // Project AGENTS.md is untouched (no managed markers inserted).
        assert_eq!(
            fs::read_to_string(fixture.project.join("AGENTS.md")).unwrap(),
            "User introduction.\n"
        );

        // Skills symlink into mirror/catalog/<name>.
        for name in [
            "git-worktree-submodule",
            "spec-pack",
            "upstream-merge",
            "xj-review",
        ] {
            assert_eq!(
                fs::read_link(fixture.project.join(".agents/skills").join(name)).unwrap(),
                fixture.mirror.join("catalog").join(name)
            );
        }

        let second = fixture.apply().unwrap();
        assert!(!second.changed);
        fixture.check_offline().unwrap();
        fixture.check_local(None).unwrap();
    }

    #[test]
    fn updating_mirror_updates_rules_and_skills_without_dirtying_project() {
        let bundle_temp = tempfile::tempdir().unwrap();
        let copied_platform = bundle_temp.path().join("platform");
        copy_tree(&real_platform(), &copied_platform);
        let fixture = Fixture::with_platform(copied_platform.clone());
        let device = fixture._temp.path().join("device");

        fixture.apply_with_device(&device).unwrap();
        fixture.check_local(Some(&device)).unwrap();

        // Update a global rule and a built-in skill without bumping governance.json version.
        let rule_src = copied_platform.join("governance/rules/product-dev.mdc");
        let updated_rule = format!(
            "{}\n<!-- updated rule line -->\n",
            fs::read_to_string(&rule_src).unwrap()
        );
        fs::write(&rule_src, &updated_rule).unwrap();
        let skill_src = copied_platform.join("catalog/xj-review/SKILL.md");
        let updated_skill = format!(
            "{}\n<!-- updated skill line -->\n",
            fs::read_to_string(&skill_src).unwrap()
        );
        fs::write(&skill_src, &updated_skill).unwrap();

        // Refresh mirror only (no project apply needed!).
        mirror::sync_platform_mirror_to(&copied_platform, &fixture.mirror).unwrap();

        // Project immediately reads new rule & skill content through symlinks and stays up_to_date.
        assert_eq!(
            fs::read_to_string(
                fixture
                    .project
                    .join(".cursor/rules/cc-switch-product-dev.mdc")
            )
            .unwrap(),
            updated_rule
        );
        assert_eq!(
            fs::read_to_string(fixture.project.join(".agents/skills/xj-review/SKILL.md")).unwrap(),
            updated_skill
        );
        fixture.check_local(Some(&device)).unwrap();
        assert!(!fixture.apply_with_device(&device).unwrap().changed);
    }

    #[test]
    fn preserves_user_text_wrapper_and_foreign_files() {
        let fixture = Fixture::new();
        fixture.apply().unwrap();
        assert_eq!(
            fs::read_to_string(fixture.project.join("AGENTS.md")).unwrap(),
            "User introduction.\n"
        );
        assert_eq!(
            fs::read(fixture.project.join(".cursor/rules/project.mdc")).unwrap(),
            b"project wrapper\n"
        );
        assert_eq!(
            fs::read(fixture.project.join(".cursor/rules/foreign.mdc")).unwrap(),
            b"foreign\n"
        );
        assert_eq!(
            fs::read(fixture.project.join("scripts/preflight.sh")).unwrap(),
            b"project wrapper\n"
        );
    }

    #[test]
    fn rejects_external_rule_symlink_governance_and_legacy_agents_modifications() {
        let fixture = Fixture::new();
        let device = fixture._temp.path().join("device");
        fixture.apply_with_device(&device).unwrap();
        let rule_link = fixture
            .project
            .join(".cursor/rules/cc-switch-product-dev.mdc");
        fs::remove_file(&rule_link).unwrap();
        write(&rule_link, b"externally changed\n");
        assert_eq!(
            fixture.apply_with_device(&device).unwrap_err().code,
            "managed_rule_modified"
        );

        let fixture = Fixture::new();
        let device = fixture._temp.path().join("device");
        fixture.apply_with_device(&device).unwrap();
        write(
            &fixture
                .project
                .join(GOVERNANCE_OUTPUT)
                .join("scripts/preflight_common.py"),
            b"externally changed\n",
        );
        assert_eq!(
            fixture.apply_with_device(&device).unwrap_err().code,
            "managed_governance_modified"
        );

        // Legacy state with tracked AGENTS.md managed block rejects tampering unless forced.
        let fixture = Fixture::new();
        let device = fixture._temp.path().join("device");
        let legacy_block = format!("{MANAGED_START}\n# Old Constitution\n{MANAGED_END}\n");
        write(
            &fixture.project.join("AGENTS.md"),
            format!("User intro.\n\n{legacy_block}").as_bytes(),
        );
        let canonical_project = fs::canonicalize(&fixture.project).unwrap();
        let manifest = governance::read_bundled_governance(&fixture.package).unwrap();
        let legacy_state = ProjectState {
            version: manifest.version,
            rules: Vec::new(),
            agy_rules: Vec::new(),
            cursor_rule_links: Vec::new(),
            support: Vec::new(),
            agents_block_sha256: Some(sha256(legacy_block.as_bytes())),
            skills: Vec::new(),
            skills_dir: None,
        };
        write_device_state(&device, &canonical_project, &legacy_state).unwrap();
        write(
            &fixture.project.join("AGENTS.md"),
            format!("User intro.\n\n{MANAGED_START}\n# Edited\n{MANAGED_END}\n").as_bytes(),
        );
        assert_eq!(
            fixture.check_local(Some(&device)).unwrap_err().code,
            "agents_managed_block_modified"
        );
    }

    #[test]
    fn foreign_outputs_and_corrupt_markers_abort_before_any_write() {
        let fixture = Fixture::new();
        write(
            &fixture
                .project
                .join(GOVERNANCE_OUTPUT)
                .join("templates/preflight.sh"),
            b"foreign\n",
        );
        assert_eq!(
            fixture.apply().unwrap_err().code,
            "foreign_governance_output"
        );
        assert!(!fixture
            .project
            .join(".cursor/rules/cc-switch-product-dev.mdc")
            .exists());

        let fixture = Fixture::new();
        write(
            &fixture
                .project
                .join(".cursor/rules/cc-switch-product-dev.mdc"),
            b"foreign rule",
        );
        assert_eq!(fixture.apply().unwrap_err().code, "foreign_rule_output");

        let fixture = Fixture::new();
        write(
            &fixture
                .project
                .join(".agents/skills/git-worktree-submodule/SKILL.md"),
            b"foreign",
        );
        assert_eq!(fixture.apply().unwrap_err().code, "foreign_skill_output");

        let fixture = Fixture::new();
        write(
            &fixture.project.join("AGENTS.md"),
            format!("{MANAGED_START}\na\n{MANAGED_END}\n{MANAGED_START}\nb\n{MANAGED_END}\n")
                .as_bytes(),
        );
        assert_eq!(
            fixture.apply().unwrap_err().code,
            "duplicate_agents_markers"
        );

        let fixture = Fixture::new();
        write(
            &fixture.project.join("AGENTS.md"),
            format!("{MANAGED_START}\nunclosed\n").as_bytes(),
        );
        assert_eq!(fixture.apply().unwrap_err().code, "missing_agents_marker");
    }

    #[test]
    fn failed_transaction_rolls_back_prior_writes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let first = root.join("first/output.txt");
        write(&root.join("blocker"), b"not a directory");
        let operations = vec![
            Operation::Write {
                path: first.clone(),
                bytes: b"must roll back".to_vec(),
                executable: false,
            },
            Operation::Write {
                path: root.join("blocker/child.txt"),
                bytes: b"cannot write".to_vec(),
                executable: false,
            },
        ];
        assert!(apply_operations(root, &operations).is_err());
        assert!(!first.exists());
        assert!(!root.join("first").exists());
        assert_eq!(fs::read(root.join("blocker")).unwrap(), b"not a directory");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_managed_parent_symlink_and_foreign_skill_symlink() {
        let fixture = Fixture::new();
        let foreign = fixture.project.join("foreign-skill");
        write(&foreign.join("SKILL.md"), b"foreign");
        fs::create_dir_all(fixture.project.join(".agents/skills")).unwrap();
        create_symlink(
            &foreign,
            &fixture
                .project
                .join(".agents/skills/git-worktree-submodule"),
        )
        .unwrap();
        assert_eq!(fixture.apply().unwrap_err().code, "foreign_skill_output");

        let fixture = Fixture::new();
        fixture.apply().unwrap();
        let outside = fixture.project.parent().unwrap().join("outside-rules");
        fs::create_dir(&outside).unwrap();
        let managed = fixture.project.join(".cursor/rules");
        for entry in fs::read_dir(&managed).unwrap() {
            let entry = entry.unwrap();
            fs::rename(entry.path(), outside.join(entry.file_name())).unwrap();
        }
        fs::remove_dir(&managed).unwrap();
        create_symlink(&outside, &managed).unwrap();

        assert_eq!(
            fixture.check_offline().unwrap_err().code,
            "unsafe_output_parent"
        );
        assert_eq!(fixture.apply().unwrap_err().code, "unsafe_output_parent");
    }

    #[cfg(unix)]
    #[test]
    fn fresh_clone_offline_ci_vs_local_check_and_git_exclude_work() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = Fixture::new();
        let device_a = temp.path().join("device-a");
        let git_dir = fixture.project.join(".git");
        fs::create_dir_all(git_dir.join("info")).unwrap();
        fs::write(
            git_dir.join("info/exclude"),
            "# existing user rule\n*.tmp\n",
        )
        .unwrap();

        let report = fixture.apply_with_device(&device_a).unwrap();
        assert!(report.changed);
        assert!(!fixture.project.join(LEGACY_PROJECT_STATE_PATH).exists());
        let exclude = fs::read_to_string(git_dir.join("info/exclude")).unwrap();
        assert!(exclude.contains("# existing user rule\n*.tmp\n"));
        assert!(exclude.contains("/.agents/skills/spec-pack\n"));
        assert!(exclude.contains("/.cursor/rules/cc-switch-constitution.mdc\n"));
        assert!(exclude.contains("/.cursor/rules/cc-switch-product-dev.mdc\n"));
        assert!(exclude.contains("/.cursor/rules/cc-switch-test-philosophy.mdc\n"));

        // Fresh git clone with ONLY committed `.cc-switch/` (no local symlinks) passes offline check
        // (CI mode), while local check flags missing symlinks until applied.
        let worktree = temp.path().join("worktree");
        fs::create_dir(&worktree).unwrap();
        copy_tree(
            &fixture.project.join(".cc-switch"),
            &worktree.join(".cc-switch"),
        );
        let checked_offline =
            check_with_options(&worktree, &fixture.package, None, &fixture.mirror, false).unwrap();
        assert!(!checked_offline.changed);
        assert_eq!(
            check_with_options(&worktree, &fixture.package, None, &fixture.mirror, true)
                .unwrap_err()
                .code,
            "projection_differs"
        );

        // Applying on the fresh clone creates local symlinks and passes local check.
        let applied_wt = apply_with_device_and_mirror_options(
            &worktree,
            &fixture.package,
            Some(&device_a),
            &fixture.mirror,
            false,
        )
        .unwrap();
        assert!(applied_wt.changed);
        check_with_options(
            &worktree,
            &fixture.package,
            Some(&device_a),
            &fixture.mirror,
            true,
        )
        .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn migrates_legacy_committed_rules_and_agents_block_preserving_user_files() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = Fixture::new();
        let device = temp.path().join("device");
        let git_dir = fixture.project.join(".git");
        fs::create_dir_all(git_dir.join("info")).unwrap();
        fs::write(
            git_dir.join("info/exclude"),
            format!("{GIT_EXCLUDE_START}\n/.cursor/skills/spec-pack\n{GIT_EXCLUDE_END}\n"),
        )
        .unwrap();

        // Populate a legacy projection: committed `.cursor/rules/{product-dev,test-philosophy}.mdc`,
        // committed `.agents/rules/{product-dev,test-philosophy}.md`, `AGENTS.md` managed block,
        // and legacy `.cursor/skills/<name>` symlinks.
        let desired_rules = collect_rules(&fixture.package).unwrap();
        let desired_agy_rules = collect_agy_rules(&desired_rules).unwrap();
        let desired_support = collect_support(&fixture.package).unwrap();
        let desired_skills =
            collect_skills(fixture.package.parent().unwrap(), &fixture.mirror).unwrap();
        let legacy_block = format!("{MANAGED_START}\n# Old Constitution\n{MANAGED_END}\n");
        write(
            &fixture.project.join("AGENTS.md"),
            format!("User introduction.\n\n{legacy_block}").as_bytes(),
        );
        for rule in &desired_rules {
            write(
                &fixture.project.join(RULES_OUTPUT).join(&rule.managed.path),
                &rule.bytes,
            );
        }
        for rule in &desired_agy_rules {
            write(
                &fixture
                    .project
                    .join(AGY_RULES_OUTPUT)
                    .join(&rule.managed.path),
                &rule.bytes,
            );
        }
        // User-owned `.agents/rules/custom.md` that must NOT be removed.
        write(
            &fixture.project.join(AGY_RULES_OUTPUT).join("custom.md"),
            b"user agy rule\n",
        );
        for file in &desired_support {
            let path = fixture
                .project
                .join(GOVERNANCE_OUTPUT)
                .join(&file.managed.path);
            write(&path, &file.bytes);
            if file.managed.executable {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        fs::create_dir_all(fixture.project.join(LEGACY_SKILLS_OUTPUT)).unwrap();
        for skill in &desired_skills {
            create_symlink(
                Path::new(&skill.managed.target),
                &fixture
                    .project
                    .join(LEGACY_SKILLS_OUTPUT)
                    .join(&skill.managed.name),
            )
            .unwrap();
        }
        write(
            &fixture
                .project
                .join(LEGACY_SKILLS_OUTPUT)
                .join("custom-skill/SKILL.md"),
            b"user owned\n",
        );

        let manifest = governance::read_bundled_governance(&fixture.package).unwrap();
        let legacy_state = serde_json::json!({
            "version": manifest.version,
            "rules": desired_rules.iter().map(|r| &r.managed).collect::<Vec<_>>(),
            "agy_rules": desired_agy_rules.iter().map(|r| &r.managed).collect::<Vec<_>>(),
            "support": desired_support.iter().map(|f| &f.managed).collect::<Vec<_>>(),
            "agents_block_sha256": sha256(legacy_block.as_bytes()),
            "skills": desired_skills.iter().map(|s| &s.managed).collect::<Vec<_>>(),
        });
        let canonical_project = fs::canonicalize(&fixture.project).unwrap();
        let state_path = device_state_path(&device, &canonical_project);
        write(
            &state_path,
            serde_json::to_vec_pretty(&legacy_state).unwrap().as_slice(),
        );

        // Migrate via apply_with_device.
        let report = fixture.apply_with_device(&device).unwrap();
        assert!(report.changed);

        // (a) Legacy committed `.cursor/rules/{product-dev,test-philosophy}.mdc` and
        //     `.agents/rules/{product-dev,test-philosophy}.md` are removed.
        assert!(!fixture
            .project
            .join(".cursor/rules/product-dev.mdc")
            .exists());
        assert!(!fixture
            .project
            .join(".cursor/rules/test-philosophy.mdc")
            .exists());
        assert!(!fixture
            .project
            .join(".agents/rules/product-dev.md")
            .exists());
        assert!(!fixture
            .project
            .join(".agents/rules/test-philosophy.md")
            .exists());

        // (b) User-owned `.agents/rules/custom.md` and `.cursor/rules/project.mdc` remain untouched.
        assert_eq!(
            fs::read_to_string(fixture.project.join(".agents/rules/custom.md")).unwrap(),
            "user agy rule\n"
        );
        assert_eq!(
            fs::read_to_string(fixture.project.join(".cursor/rules/project.mdc")).unwrap(),
            "project wrapper\n"
        );

        // (c) `AGENTS.md` managed block is stripped while user content is preserved cleanly.
        assert_eq!(
            fs::read_to_string(fixture.project.join("AGENTS.md")).unwrap(),
            "User introduction.\n"
        );

        // (d) New local symlinks `.cursor/rules/cc-switch-*.mdc` and `.agents/skills/*` exist.
        for name in [
            mirror::CONSTITUTION_CURSOR_RULE,
            "cc-switch-product-dev.mdc",
            "cc-switch-test-philosophy.mdc",
        ] {
            assert_eq!(
                fs::read_link(fixture.project.join(".cursor/rules").join(name)).unwrap(),
                fixture.mirror.join("cursor-rules").join(name)
            );
        }
        for skill in &desired_skills {
            assert_eq!(
                fs::read_link(
                    fixture
                        .project
                        .join(".agents/skills")
                        .join(&skill.managed.name)
                )
                .unwrap(),
                PathBuf::from(&skill.managed.target)
            );
            assert!(fs::symlink_metadata(
                fixture
                    .project
                    .join(LEGACY_SKILLS_OUTPUT)
                    .join(&skill.managed.name)
            )
            .is_err());
        }

        // (e) User-owned `.cursor/skills/custom-skill/SKILL.md` is untouched.
        assert_eq!(
            fs::read_to_string(fixture.project.join(".cursor/skills/custom-skill/SKILL.md"))
                .unwrap(),
            "user owned\n"
        );

        // (f) `.git/info/exclude` lists both `.agents/skills/*` and `.cursor/rules/cc-switch-*.mdc`.
        let exclude = fs::read_to_string(git_dir.join("info/exclude")).unwrap();
        assert!(exclude.contains("/.agents/skills/spec-pack\n"));
        assert!(exclude.contains("/.cursor/rules/cc-switch-product-dev.mdc\n"));
        assert!(!exclude.contains("/.cursor/skills/spec-pack\n"));

        // (g) Second apply is idempotent and local check passes.
        let second = fixture.apply_with_device(&device).unwrap();
        assert!(!second.changed);
        fixture.check_local(Some(&device)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn strip_managed_block_deletes_agents_md_when_only_managed_block_existed() {
        let fixture = Fixture::new();
        let device = fixture._temp.path().join("device");
        let legacy_block = format!("{MANAGED_START}\n# Only Managed\n{MANAGED_END}\n");
        write(&fixture.project.join("AGENTS.md"), legacy_block.as_bytes());
        let canonical_project = fs::canonicalize(&fixture.project).unwrap();
        let manifest = governance::read_bundled_governance(&fixture.package).unwrap();
        let legacy_state = ProjectState {
            version: manifest.version,
            rules: Vec::new(),
            agy_rules: Vec::new(),
            cursor_rule_links: Vec::new(),
            support: Vec::new(),
            agents_block_sha256: Some(sha256(legacy_block.as_bytes())),
            skills: Vec::new(),
            skills_dir: None,
        };
        write_device_state(&device, &canonical_project, &legacy_state).unwrap();

        fixture.apply_with_device(&device).unwrap();
        assert!(!fixture.project.join("AGENTS.md").exists());
    }

    #[cfg(unix)]
    #[test]
    fn force_apply_still_rejects_symlink_escape() {
        let fixture = Fixture::new();
        let device = fixture._temp.path().join("device");
        let outside = fixture._temp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let rules_dir = fixture.project.join(".cursor/rules");
        if rules_dir.exists() {
            fs::remove_dir_all(&rules_dir).unwrap();
        }
        std::os::unix::fs::symlink(&outside, &rules_dir).unwrap();

        let err = apply_with_device_and_mirror_options(
            &fixture.project,
            &fixture.package,
            Some(&device),
            &fixture.mirror,
            true,
        )
        .unwrap_err();
        assert_eq!(err.kind, ProjectErrorKind::Unsafe);
        assert_eq!(err.code, "unsafe_output_parent");
    }

    #[cfg(unix)]
    #[test]
    fn ignores_python_bytecode_artifacts_in_bundle_and_project() {
        let bundle_temp = tempfile::tempdir().unwrap();
        let copied_platform = bundle_temp.path().join("platform");
        copy_tree(&real_platform(), &copied_platform);
        let fixture = Fixture::with_platform(copied_platform);
        let device = fixture._temp.path().join("device");

        // Pollute both the bundled governance package and the target project with
        // conflicting Python bytecode artifacts.
        write(
            &fixture
                .package
                .join("scripts/__pycache__/preflight_common.cpython-312.pyc"),
            b"bundle-pyc-bytes",
        );
        write(
            &fixture.package.join("scripts/preflight_common.pyo"),
            b"bundle-pyo-bytes",
        );
        write(
            &fixture
                .project
                .join(".cc-switch/governance/scripts/__pycache__/preflight_common.cpython-312.pyc"),
            b"project-pyc-bytes",
        );

        let report = fixture.apply_with_device(&device).unwrap();
        assert!(report.changed);

        let canonical_project = fs::canonicalize(&fixture.project).unwrap();
        let state = read_device_state(Some(&device), &canonical_project)
            .unwrap()
            .expect("device state saved");
        assert!(
            state
                .support
                .iter()
                .all(|f| !is_python_bytecode_artifact(Path::new(&f.path))),
            "device state must not track Python bytecode artifacts: {:?}",
            state.support
        );

        // Applying the same dirty bundle to a fresh project must not copy __pycache__/.pyc.
        let clean_project = fixture._temp.path().join("clean-project");
        fs::create_dir_all(&clean_project).unwrap();
        let manifest = governance::read_bundled_governance(&fixture.package).unwrap();
        write(
            &clean_project.join(PROJECT_LOCK_PATH),
            serde_json::to_vec(&ProjectLock::for_version(&manifest.version))
                .unwrap()
                .as_slice(),
        );
        apply_with_device_and_mirror_options(
            &clean_project,
            &fixture.package,
            Some(&device),
            &fixture.mirror,
            false,
        )
        .unwrap();
        assert!(!clean_project
            .join(".cc-switch/governance/scripts/__pycache__")
            .exists());
        assert!(!clean_project
            .join(".cc-switch/governance/scripts/preflight_common.pyo")
            .exists());
    }

    #[cfg(unix)]
    #[test]
    fn recovers_from_previously_tracked_python_bytecode_in_state() {
        let fixture = Fixture::new();
        let device = fixture._temp.path().join("device");

        fixture.apply_with_device(&device).unwrap();
        let canonical_project = fs::canonicalize(&fixture.project).unwrap();

        let pyc_rel = "scripts/__pycache__/preflight_common.cpython-312.pyc";
        let pyc_disk = fixture.project.join(GOVERNANCE_OUTPUT).join(pyc_rel);

        let mut state = read_device_state(Some(&device), &canonical_project)
            .unwrap()
            .unwrap();
        state.support.push(ManagedRule {
            path: pyc_rel.to_string(),
            sha256: sha256(b"old-bundled-pyc"),
            executable: false,
        });
        write_device_state(&device, &canonical_project, &state).unwrap();
        write(&pyc_disk, b"regenerated-local-pyc");

        fixture.apply_with_device(&device).unwrap();
        assert!(!pyc_disk.exists());
        let cleaned = read_device_state(Some(&device), &canonical_project)
            .unwrap()
            .unwrap();
        assert!(cleaned
            .support
            .iter()
            .all(|f| !is_python_bytecode_artifact(Path::new(&f.path))));

        let pycache_dir = fixture
            .project
            .join(".cc-switch/governance/scripts/__pycache__");
        if pycache_dir.exists() {
            fs::remove_dir_all(&pycache_dir).unwrap();
        }
        let mut state2 = cleaned;
        state2.support.push(ManagedRule {
            path: pyc_rel.to_string(),
            sha256: sha256(b"old-bundled-pyc"),
            executable: false,
        });
        write_device_state(&device, &canonical_project, &state2).unwrap();

        fixture.apply_with_device(&device).unwrap();
        assert!(!pycache_dir.exists());
        let cleaned2 = read_device_state(Some(&device), &canonical_project)
            .unwrap()
            .unwrap();
        assert!(cleaned2
            .support
            .iter()
            .all(|f| !is_python_bytecode_artifact(Path::new(&f.path))));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_pycache_still_fails_closed() {
        let bundle_temp = tempfile::tempdir().unwrap();
        let copied_platform = bundle_temp.path().join("platform");
        copy_tree(&real_platform(), &copied_platform);
        let outside = bundle_temp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(
            &outside,
            copied_platform.join("governance/scripts/__pycache__"),
        )
        .unwrap();

        let fixture = Fixture::with_platform(copied_platform);
        let device = fixture._temp.path().join("device");
        let err = fixture.apply_with_device(&device).unwrap_err();
        assert_eq!(err.kind, ProjectErrorKind::Unsafe);
        assert_eq!(err.code, "rule_symlink");
    }
}
