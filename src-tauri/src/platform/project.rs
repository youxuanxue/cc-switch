//! Built-in, deterministic project projection for verified governance packages.
//!
//! No package command, legacy `sync.sh`, global Skills database, or machine HOME
//! is consulted. `check` is read-only; `apply` audits all prestate before a
//! rollback-capable transaction writes any output.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::device::{canonical_json, create_private_dir_all, sha256_hex, write_private_atomic};
use super::governance::{self, GeneratorContract, GovernanceError, GovernanceErrorKind};
use super::release::ReleaseEnvelope;

pub const MANAGED_START: &str = "<!-- cc-switch-platform:managed:start -->";
pub const MANAGED_END: &str = "<!-- cc-switch-platform:managed:end -->";
const GIT_EXCLUDE_START: &str = "# cc-switch-platform:managed:start";
const GIT_EXCLUDE_END: &str = "# cc-switch-platform:managed:end";
/// Legacy in-repo state path (no longer written; kept only for regression checks).
#[cfg(test)]
pub const PROJECT_STATE_PATH: &str = ".cc-switch/project-state.json";

const RULES_OUTPUT: &str = ".cursor/rules";
const SKILLS_OUTPUT: &str = ".cursor/skills";
const GOVERNANCE_OUTPUT: &str = ".cc-switch/governance";
const AGENTS_SOURCE: &str = "global/CLAUDE.md";
const SUPPORT_DIRECTORIES: [&str; 2] = ["scripts", "templates"];
const SUPPORT_FILES: [&str; 1] = ["governance.json"];
const REQUIRED_SUPPORT_FILES: [&str; 2] = ["governance.json", "templates/preflight.sh"];
const MAX_AGENTS_BYTES: u64 = 4 * 1024 * 1024;
const MAX_RULE_BYTES: u64 = 1024 * 1024;
const MAX_RULES: usize = 1024;
const MAX_SKILLS: usize = 1024;
const MAX_RELEASE_BYTES: u64 = 4 * 1024 * 1024;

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
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.code)
    }
}

impl std::error::Error for ProjectError {}

impl From<GovernanceError> for ProjectError {
    fn from(error: GovernanceError) -> Self {
        let kind = match error.kind {
            GovernanceErrorKind::Format => ProjectErrorKind::Format,
            GovernanceErrorKind::Conflict => ProjectErrorKind::Conflict,
            GovernanceErrorKind::Identity => ProjectErrorKind::Identity,
            GovernanceErrorKind::Unsafe => ProjectErrorKind::Unsafe,
            GovernanceErrorKind::Unavailable => ProjectErrorKind::Unavailable,
            GovernanceErrorKind::Drift => ProjectErrorKind::Drift,
        };
        Self {
            kind,
            code: error.code,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectReport {
    pub version: String,
    pub digest: String,
    pub generator_contract: GeneratorContract,
    pub rule_count: usize,
    pub skill_count: usize,
    pub changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectState {
    version: String,
    digest: String,
    generator_contract: GeneratorContract,
    rules: Vec<ManagedRule>,
    support: Vec<ManagedRule>,
    agents_block_sha256: String,
    skills: Vec<ManagedSkill>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedRule {
    path: String,
    sha256: String,
    executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedSkill {
    name: String,
    /// Local derived state, never part of the reviewed project lock/profile.
    target: String,
}

#[derive(Debug)]
struct Plan {
    report: ProjectReport,
    operations: Vec<Operation>,
    expected_state: ProjectState,
    state_changed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProjectRestoreOutcome {
    pub preserved_directories: Vec<String>,
}

/// Operation-pinned before/after images for the exact generator outputs. The
/// service persists this beside its journal so crash recovery can restore real
/// project content without adopting or overwriting a foreign edit. Its digest
/// is also the approved-operation proof: changing only an after image, release
/// identity, or canonical root therefore changes the approval binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectPrestate {
    project_root: PathBuf,
    package_root: PathBuf,
    version: String,
    digest: String,
    generator_contract: GeneratorContract,
    entries: Vec<ProjectEntryPrestate>,
    absent_directories: Vec<String>,
    #[serde(default)]
    device_state_before: Option<ProjectState>,
    #[serde(default)]
    device_state_after: Option<ProjectState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectEntryPrestate {
    path: String,
    before: ProjectFileState,
    after: ProjectFileState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ProjectFileState {
    Absent,
    File { bytes: Vec<u8>, executable: bool },
    Link { target: PathBuf },
}

impl ProjectPrestate {
    pub(crate) fn digest(&self) -> Result<String, ProjectError> {
        self.validate_roots()?;
        let entries = self
            .entries
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "path": entry.path,
                    "before": entry.before,
                    "after": entry.after,
                })
            })
            .collect::<Vec<_>>();
        let proof = serde_json::json!({
            "project_root": self.project_root,
            "package_root": self.package_root,
            "version": self.version,
            "digest": self.digest,
            "generator_contract": self.generator_contract,
            // Retired field kept as null so approved-operation digests stay stable.
            "legacy_gitlink": serde_json::Value::Null,
            "entries": entries,
            "absent_directories": self.absent_directories,
        });
        let mut bytes = b"cc-switch-platform-project-prestate-v2\0".to_vec();
        bytes.extend(
            canonical_json(&proof)
                .map_err(|_| error(ProjectErrorKind::Format, "state_encoding_failed"))?,
        );
        Ok(sha256_hex(&bytes))
    }

    pub(crate) fn matches_before(&self, project_root: &Path) -> Result<bool, ProjectError> {
        let project_root = canonical_existing_root(project_root, "project_unavailable")?;
        self.validate(&project_root)?;
        for entry in &self.entries {
            validate_output_parent(&project_root, &project_root.join(&entry.path))?;
        }
        for directory in &self.absent_directories {
            validate_output_parent(&project_root, &project_root.join(directory))?;
        }
        for entry in &self.entries {
            if capture_project_file(&project_root.join(&entry.path))? != entry.before {
                return Ok(false);
            }
        }
        for directory in &self.absent_directories {
            let dir_path = project_root.join(directory);
            if path_exists(&dir_path)? {
                let meta = fs::symlink_metadata(&dir_path)
                    .map_err(|_| error(ProjectErrorKind::Unavailable, "output_unavailable"))?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Ok(false);
                }
                // Rollback preserves directories that now contain foreign files
                // (e.g. IDE metadata written after a crash); an empty directory
                // that should have been removed still fails verification.
                let has_foreign = fs::read_dir(&dir_path)
                    .map_err(|_| error(ProjectErrorKind::Unavailable, "output_unavailable"))?
                    .next()
                    .is_some();
                if !has_foreign {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn matches_after(
        &self,
        project_root: &Path,
        package_root: &Path,
    ) -> Result<bool, ProjectError> {
        self.matches_after_with_device(project_root, package_root, None)
    }

    pub(crate) fn matches_after_with_device(
        &self,
        project_root: &Path,
        package_root: &Path,
        device_root: Option<&Path>,
    ) -> Result<bool, ProjectError> {
        let (project_root, package_root) = canonical_roots(project_root, package_root)?;
        self.validate(&project_root)?;
        if self.package_root != package_root {
            return Ok(false);
        }
        let planned = plan_canonical(&project_root, &package_root, device_root, false)?;
        Ok(planned.operations.is_empty()
            && planned.report.version == self.version
            && planned.report.digest == self.digest
            && planned.report.generator_contract == self.generator_contract)
    }

    fn validate_roots(&self) -> Result<(), ProjectError> {
        for root in [&self.project_root, &self.package_root] {
            if !root.is_absolute()
                || root
                    .components()
                    .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
            {
                return Err(error(ProjectErrorKind::Identity, "project_prestate_root"));
            }
        }
        if self.version.is_empty()
            || !valid_hex(&self.digest)
            || self.generator_contract != governance::builtin_generator_contract()
        {
            return Err(error(
                ProjectErrorKind::Identity,
                "project_prestate_identity",
            ));
        }
        Ok(())
    }

    fn validate(&self, project_root: &Path) -> Result<(), ProjectError> {
        self.validate_roots()?;
        if self.project_root != project_root {
            return Err(error(ProjectErrorKind::Identity, "project_prestate_root"));
        }
        let mut paths = HashSet::new();
        for entry in &self.entries {
            validate_managed_relative(&entry.path)?;
            if !paths.insert(&entry.path) {
                return Err(error(ProjectErrorKind::Format, "invalid_project_prestate"));
            }
        }
        for directory in &self.absent_directories {
            validate_managed_relative(directory)?;
        }
        Ok(())
    }
}

/// Capture all outputs the real generator intends to change. This is read-only
/// and uses the same verified package/plan as `check` and `apply`.
#[cfg(test)]
pub(crate) fn capture_prestate(
    project_root: &Path,
    package_root: &Path,
) -> Result<ProjectPrestate, ProjectError> {
    capture_prestate_with_device(project_root, package_root, None)
}

pub(crate) fn capture_prestate_with_device(
    project_root: &Path,
    package_root: &Path,
    device_root: Option<&Path>,
) -> Result<ProjectPrestate, ProjectError> {
    let (project_root, package_root) = canonical_roots(project_root, package_root)?;
    let previous = read_device_state(device_root, &project_root)?;
    let planned = plan_canonical(&project_root, &package_root, device_root, false)?;
    prestate_from_plan(&project_root, &package_root, &planned, previous)
}

fn prestate_from_plan(
    project_root: &Path,
    package_root: &Path,
    planned: &Plan,
    device_state_before: Option<ProjectState>,
) -> Result<ProjectPrestate, ProjectError> {
    let mut entries = Vec::with_capacity(planned.operations.len());
    let mut absent = HashSet::new();
    for operation in &planned.operations {
        let absolute = operation.path();
        let relative = absolute
            .strip_prefix(project_root)
            .map_err(|_| error(ProjectErrorKind::Unsafe, "output_escapes_project"))?
            .to_str()
            .ok_or_else(|| error(ProjectErrorKind::Unsafe, "non_utf8_output_path"))?
            .replace('\\', "/");
        validate_managed_relative(&relative)?;
        let mut parent = absolute.parent();
        while let Some(directory) = parent {
            if directory == project_root {
                break;
            }
            if !path_exists(directory)? {
                let relative = directory
                    .strip_prefix(project_root)
                    .map_err(|_| error(ProjectErrorKind::Unsafe, "output_escapes_project"))?
                    .to_str()
                    .ok_or_else(|| error(ProjectErrorKind::Unsafe, "non_utf8_output_path"))?
                    .replace('\\', "/");
                absent.insert(relative);
            }
            parent = directory.parent();
        }
        let after = match operation {
            Operation::Write {
                bytes, executable, ..
            } => ProjectFileState::File {
                bytes: bytes.clone(),
                executable: *executable,
            },
            Operation::Link { target, .. } => ProjectFileState::Link {
                target: target.clone(),
            },
            Operation::Remove { .. } => ProjectFileState::Absent,
        };
        entries.push(ProjectEntryPrestate {
            path: relative,
            before: capture_project_file(absolute)?,
            after,
        });
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let mut absent_directories = absent.into_iter().collect::<Vec<_>>();
    absent_directories.sort();
    let snapshot = ProjectPrestate {
        project_root: project_root.to_path_buf(),
        package_root: package_root.to_path_buf(),
        version: planned.report.version.clone(),
        digest: planned.report.digest.clone(),
        generator_contract: planned.report.generator_contract.clone(),
        entries,
        absent_directories,
        device_state_before,
        device_state_after: Some(planned.expected_state.clone()),
    };
    snapshot.validate(project_root)?;
    Ok(snapshot)
}

/// Restore an exact project prestate. Every current output must still equal its
/// approved before or after image; an external third state is never overwritten.
/// Directories created by apply that now contain foreign files are preserved
/// and reported rather than blocking rollback.
#[cfg(test)]
pub(crate) fn restore_prestate(
    project_root: &Path,
    snapshot: &ProjectPrestate,
) -> Result<ProjectRestoreOutcome, ProjectError> {
    restore_prestate_with_device(project_root, snapshot, None)
}

pub(crate) fn restore_prestate_with_device(
    project_root: &Path,
    snapshot: &ProjectPrestate,
    device_root: Option<&Path>,
) -> Result<ProjectRestoreOutcome, ProjectError> {
    let project_root = canonical_existing_root(project_root, "project_unavailable")?;
    snapshot.validate(&project_root)?;
    for entry in &snapshot.entries {
        validate_output_parent(&project_root, &project_root.join(&entry.path))?;
    }
    for entry in &snapshot.entries {
        let current = capture_project_file(&project_root.join(&entry.path))?;
        if current != entry.before && current != entry.after {
            return Err(error(ProjectErrorKind::Drift, "project_output_changed"));
        }
    }
    #[cfg(unix)]
    {
        let mut transaction = Transaction::new(&project_root)?;
        for entry in snapshot.entries.iter().rev() {
            let relative = Path::new(&entry.path);
            let parent = transaction.parent(relative, true)?;
            transaction.revalidate(&parent)?;
            match &entry.before {
                ProjectFileState::Absent => transaction.remove(&parent)?,
                ProjectFileState::File { bytes, executable } => {
                    parent.write(bytes, if *executable { 0o755 } else { 0o644 })?
                }
                ProjectFileState::Link { target } => parent.symlink(target)?,
            }
        }
        let mut directories = snapshot.absent_directories.clone();
        directories.sort_by_key(|path| std::cmp::Reverse(path.matches('/').count()));
        let mut preserved_directories = Vec::new();
        for directory in directories {
            if !transaction.remove_directory(Path::new(&directory))? {
                preserved_directories.push(directory);
            }
        }
        if let Some(device_root) = device_root {
            match &snapshot.device_state_before {
                Some(state) => write_device_state(device_root, &project_root, state)?,
                None => remove_device_state(device_root, &project_root)?,
            }
        }
        preserved_directories.sort();
        Ok(ProjectRestoreOutcome {
            preserved_directories,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = device_root;
        Err(error(
            ProjectErrorKind::Unsafe,
            "secure_projection_requires_dir_handles",
        ))
    }
}

/// Paths whose proofs are recorded at the service's writes-complete boundary.
pub(crate) fn committed_output_paths(
    project_root: &Path,
    package_root: &Path,
) -> Result<Vec<PathBuf>, ProjectError> {
    let (project_root, package_root) = canonical_roots(project_root, package_root)?;
    check(&project_root, &package_root)?;
    let verified = governance::verify(&project_root, &package_root)?;
    let platform_root = package_root
        .parent()
        .ok_or_else(|| error(ProjectErrorKind::Format, "invalid_governance_contract"))?;
    let desired_rules = collect_rules(verified.payload())?;
    let desired_support = collect_support(verified.payload())?;
    let desired_skills = collect_skills(platform_root)?;
    let mut paths = vec![project_root.join("AGENTS.md")];
    paths.extend(
        desired_rules
            .iter()
            .map(|rule| project_root.join(RULES_OUTPUT).join(&rule.managed.path)),
    );
    paths.extend(desired_support.iter().map(|file| {
        project_root
            .join(GOVERNANCE_OUTPUT)
            .join(&file.managed.path)
    }));
    for skill in &desired_skills {
        let link_path = project_root.join(SKILLS_OUTPUT).join(&skill.managed.name);
        if path_exists(&link_path)? {
            paths.push(link_path);
        }
    }
    // All generator writes are complete, while the service has not yet run its
    // final project::check and verified/cleaned the journal. The debug executor
    // uses this exact boundary for a real SIGKILL recovery test.
    super::transaction::test_failpoint("project_writes_complete");
    Ok(paths)
}

fn capture_project_file(path: &Path) -> Result<ProjectFileState, ProjectError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Ok(ProjectFileState::Link {
            target: fs::read_link(path)
                .map_err(|_| error(ProjectErrorKind::Unavailable, "output_unavailable"))?,
        }),
        Ok(metadata) if metadata.is_file() => Ok(ProjectFileState::File {
            bytes: fs::read(path)
                .map_err(|_| error(ProjectErrorKind::Unavailable, "output_unavailable"))?,
            executable: is_executable(&metadata),
        }),
        Ok(_) => Err(error(ProjectErrorKind::Unsafe, "unsafe_output_type")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(ProjectFileState::Absent),
        Err(_) => Err(error(ProjectErrorKind::Unavailable, "output_unavailable")),
    }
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

/// Check the exact projection without creating directories, temporary files or
/// state. Any missing or different managed output is a drift error.
pub fn check(project_root: &Path, package_root: &Path) -> Result<ProjectReport, ProjectError> {
    check_with_device(project_root, package_root, None)
}

pub(crate) fn check_with_device(
    project_root: &Path,
    package_root: &Path,
    device_root: Option<&Path>,
) -> Result<ProjectReport, ProjectError> {
    let (project_root, package_root) = canonical_roots(project_root, package_root)?;
    let plan = plan_canonical(&project_root, &package_root, device_root, true)?;
    if !plan.operations.is_empty() {
        return Err(error(ProjectErrorKind::Drift, "projection_differs"));
    }
    Ok(plan.report)
}

/// Strict convergence check for `PlatformService::apply_project`. Unlike
/// `check_with_device` (which allows a fresh clone/worktree without local skill
/// symlinks or device state to pass CI check), this requires every local skill
/// symlink and device-state entry to be present and aligned before returning
/// `Ok(true)`.
pub(crate) fn is_fully_applied_with_device(
    project_root: &Path,
    package_root: &Path,
    device_root: Option<&Path>,
) -> Result<bool, ProjectError> {
    let (project_root, package_root) = canonical_roots(project_root, package_root)?;
    let plan = plan_canonical(&project_root, &package_root, device_root, false)?;
    Ok(plan.operations.is_empty() && !plan.state_changed)
}

/// Test-only unapproved apply helper. Production code must go through
/// `PlatformService` and `apply_approved`.
#[cfg(test)]
fn apply(project_root: &Path, package_root: &Path) -> Result<ProjectReport, ProjectError> {
    apply_with_device(project_root, package_root, None)
}

#[cfg(test)]
fn apply_with_device(
    project_root: &Path,
    package_root: &Path,
    device_root: Option<&Path>,
) -> Result<ProjectReport, ProjectError> {
    let (project_root, package_root) = canonical_roots(project_root, package_root)?;
    let plan = plan_canonical(&project_root, &package_root, device_root, false)?;
    if !plan.operations.is_empty() {
        apply_operations(&project_root, &plan.operations)?;
    }
    if let Some(device_root) = device_root {
        if plan.state_changed {
            write_device_state(device_root, &project_root, &plan.expected_state)?;
        }
    }
    sync_git_local_exclude(&project_root, &plan.expected_state.skills)?;
    Ok(plan.report)
}

/// Apply the exact operation images captured at approval time. The regenerated
/// plan and its before/after snapshot are compared before any write, and the
/// same in-memory plan is then executed; a release swap between validation and
/// generation therefore cannot substitute different bytes under the same paths.
#[cfg(test)]
pub(crate) fn apply_approved(
    project_root: &Path,
    package_root: &Path,
    approved: &ProjectPrestate,
) -> Result<ProjectReport, ProjectError> {
    apply_approved_with_device(project_root, package_root, approved, None)
}

pub(crate) fn apply_approved_with_device(
    project_root: &Path,
    package_root: &Path,
    approved: &ProjectPrestate,
    device_root: Option<&Path>,
) -> Result<ProjectReport, ProjectError> {
    let (project_root, package_root) = canonical_roots(project_root, package_root)?;
    let previous = read_device_state(device_root, &project_root)?;
    let plan = plan_canonical(&project_root, &package_root, device_root, false)?;
    let current = prestate_from_plan(&project_root, &package_root, &plan, previous)?;
    if current.digest()? != approved.digest()? || current != *approved {
        return Err(error(
            ProjectErrorKind::Conflict,
            "approved_projection_changed",
        ));
    }
    if !plan.operations.is_empty() {
        apply_operations(&project_root, &plan.operations)?;
    }
    if let Some(device_root) = device_root {
        if plan.state_changed {
            write_device_state(device_root, &project_root, &plan.expected_state)?;
        }
    }
    sync_git_local_exclude(&project_root, &plan.expected_state.skills)?;
    Ok(plan.report)
}

/// Adopts an existing untracked governance installation (e.g. from the legacy
/// one-click apply or a fresh git clone) into device-local state so
/// `PlatformService` can upgrade it transactionally without falsely flagging
/// its own prior managed outputs as foreign conflicts.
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
        (Some(start), Some(end)) if starts.len() == 1 && ends.len() == 1 && start.0 < end.0 => {
            let block_end = end.0 + MANAGED_END.len();
            let block_end = if current_agents[block_end..].starts_with("\r\n") {
                block_end + 2
            } else if current_agents[block_end..].starts_with('\n') {
                block_end + 1
            } else {
                block_end
            };
            sha256(&current_agents.as_bytes()[start.0..block_end])
        }
        _ => return Ok(false),
    };

    let desired_rules = collect_rules(&package_root)?;
    let mut rules = Vec::new();
    for rule in &desired_rules {
        let path = project_root.join(RULES_OUTPUT).join(&rule.managed.path);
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
        digest: existing_lock.digest,
        generator_contract: existing_lock.generator_contract,
        rules,
        support,
        agents_block_sha256,
        skills: Vec::new(),
    };
    validate_state(&state)?;
    write_device_state(device_root, &project_root, &state)?;
    Ok(true)
}

pub(crate) fn remove_device_state_for_project(
    device_root: &Path,
    project_root: &Path,
) -> Result<(), ProjectError> {
    let project_root = canonical_existing_root(project_root, "project_unavailable")?;
    remove_device_state(device_root, &project_root)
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
    check_only: bool,
) -> Result<Plan, ProjectError> {
    // This must remain the first package-facing operation. Nothing in the
    // package is executed or used to generate output before this succeeds.
    let verified = governance::verify(project_root, package_root)?;
    validate_project_root(project_root)?;

    let platform_root = package_root
        .parent()
        .ok_or_else(|| error(ProjectErrorKind::Format, "invalid_governance_contract"))?;
    let desired_rules = collect_rules(verified.payload())?;
    let desired_support = collect_support(verified.payload())?;
    let desired_skills = collect_skills(platform_root)?;
    let agents_body = read_agents_body(verified.payload())?;
    let new_block = managed_block(&agents_body)?;
    let previous = read_device_state(device_root, project_root)?;

    // Validate every existing managed ancestor before any managed output is
    // read, including a converged/no-op plan. A symlinked parent must never be
    // used to turn a check, apply, or recovery into an out-of-project access.
    validate_output_parent(project_root, &project_root.join("AGENTS.md"))?;
    for rule in &desired_rules {
        validate_output_parent(
            project_root,
            &project_root.join(RULES_OUTPUT).join(&rule.managed.path),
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
        for file in &state.support {
            validate_output_parent(
                project_root,
                &project_root.join(GOVERNANCE_OUTPUT).join(&file.path),
            )?;
        }
        for skill in &state.skills {
            validate_output_parent(
                project_root,
                &project_root.join(SKILLS_OUTPUT).join(&skill.name),
            )?;
        }
        audit_previous(project_root, state)?;
    }
    let current_agents = read_current_agents(project_root)?;
    let desired_agents = replace_managed_block(
        &current_agents,
        &new_block,
        previous
            .as_ref()
            .map(|state| state.agents_block_sha256.as_str()),
    )?;

    let expected_state = ProjectState {
        version: verified.version().to_string(),
        digest: verified.digest().to_string(),
        generator_contract: verified.generator_contract().clone(),
        rules: desired_rules
            .iter()
            .map(|rule| rule.managed.clone())
            .collect(),
        support: desired_support
            .iter()
            .map(|file| file.managed.clone())
            .collect(),
        agents_block_sha256: sha256(new_block.as_bytes()),
        skills: desired_skills
            .iter()
            .map(|skill| skill.managed.clone())
            .collect(),
    };
    let report = ProjectReport {
        version: expected_state.version.clone(),
        digest: expected_state.digest.clone(),
        generator_contract: expected_state.generator_contract.clone(),
        rule_count: expected_state.rules.len(),
        skill_count: expected_state.skills.len(),
        changed: false,
    };

    let previous_rules: HashMap<&str, &ManagedRule> = previous
        .as_ref()
        .map(|state| {
            state
                .rules
                .iter()
                .map(|rule| (rule.path.as_str(), rule))
                .collect()
        })
        .unwrap_or_default();
    let previous_support: HashMap<&str, &ManagedRule> = previous
        .as_ref()
        .map(|state| {
            state
                .support
                .iter()
                .map(|file| (file.path.as_str(), file))
                .collect()
        })
        .unwrap_or_default();
    let previous_skills: HashMap<&str, &ManagedSkill> = previous
        .as_ref()
        .map(|state| {
            state
                .skills
                .iter()
                .map(|skill| (skill.name.as_str(), skill))
                .collect()
        })
        .unwrap_or_default();
    let desired_rule_names: HashSet<&str> = desired_rules
        .iter()
        .map(|rule| rule.managed.path.as_str())
        .collect();
    let desired_support_names: HashSet<&str> = desired_support
        .iter()
        .map(|file| file.managed.path.as_str())
        .collect();
    let desired_skill_names: HashSet<&str> = desired_skills
        .iter()
        .map(|skill| skill.managed.name.as_str())
        .collect();

    let mut operations = Vec::new();
    for rule in &desired_rules {
        let output = project_root.join(RULES_OUTPUT).join(&rule.managed.path);
        let matches_desired = file_matches(&output, &rule.bytes, rule.managed.executable)?;
        if !previous_rules.contains_key(rule.managed.path.as_str())
            && matches_desired == Some(false)
        {
            return Err(error(ProjectErrorKind::Conflict, "foreign_rule_output"));
        }
        if matches_desired != Some(true) {
            operations.push(Operation::Write {
                path: output,
                bytes: rule.bytes.clone(),
                executable: rule.managed.executable,
            });
        }
    }
    if let Some(state) = &previous {
        for rule in &state.rules {
            if !desired_rule_names.contains(rule.path.as_str()) {
                operations.push(Operation::Remove {
                    path: project_root.join(RULES_OUTPUT).join(&rule.path),
                });
            }
        }
    }

    for file in &desired_support {
        let output = project_root
            .join(GOVERNANCE_OUTPUT)
            .join(&file.managed.path);
        let matches_desired = file_matches(&output, &file.bytes, file.managed.executable)?;
        if !previous_support.contains_key(file.managed.path.as_str())
            && matches_desired == Some(false)
        {
            return Err(error(
                ProjectErrorKind::Conflict,
                "foreign_governance_output",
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
                operations.push(Operation::Remove {
                    path: project_root.join(GOVERNANCE_OUTPUT).join(&file.path),
                });
            }
        }
    }

    for skill in &desired_skills {
        let output = project_root.join(SKILLS_OUTPUT).join(&skill.managed.name);
        let desired_target = PathBuf::from(&skill.managed.target);
        let current_target = read_link_target(&output)?;
        if !previous_skills.contains_key(skill.managed.name.as_str()) {
            match &current_target {
                Some(target) if target == &desired_target => {}
                Some(_) => return Err(error(ProjectErrorKind::Conflict, "foreign_skill_output")),
                None if check_only && previous.is_none() => {
                    // Fresh clone / worktree without local machine state: skill
                    // symlinks are machine-derived and not committed to the repo.
                    continue;
                }
                None => {}
            }
        }
        if current_target != Some(desired_target.clone()) {
            operations.push(Operation::Link {
                path: output,
                target: desired_target,
            });
        }
    }
    if let Some(state) = &previous {
        for skill in &state.skills {
            if !desired_skill_names.contains(skill.name.as_str()) {
                operations.push(Operation::Remove {
                    path: project_root.join(SKILLS_OUTPUT).join(&skill.name),
                });
            }
        }
    }

    let agents_path = project_root.join("AGENTS.md");
    if current_agents.as_bytes() != desired_agents.as_bytes() {
        operations.push(Operation::Write {
            path: agents_path,
            bytes: desired_agents.into_bytes(),
            executable: false,
        });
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
        let executable = is_executable(&metadata);
        output.push(DesiredRule {
            managed: ManagedRule {
                path: relative,
                sha256: sha256(&bytes),
                executable,
            },
            bytes,
        });
    }
    Ok(output)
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
            collect_regular_files(&path, depth + 1, output)?;
        } else if metadata.is_file() {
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
    validate_governance_layout(payload)?;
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

fn validate_governance_layout(payload: &Path) -> Result<(), ProjectError> {
    const ROOT_ENTRIES: [&str; 6] = [
        "global",
        "governance.json",
        "rules",
        "schemas",
        "scripts",
        "templates",
    ];
    for entry in fs::read_dir(payload)
        .map_err(|_| error(ProjectErrorKind::Unavailable, "governance_unavailable"))?
    {
        let entry =
            entry.map_err(|_| error(ProjectErrorKind::Unavailable, "governance_unavailable"))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| error(ProjectErrorKind::Unsafe, "non_utf8_governance_path"))?;
        if !ROOT_ENTRIES.contains(&name.as_str()) {
            return Err(error(
                ProjectErrorKind::Format,
                "unsupported_governance_layout",
            ));
        }
    }
    require_directory(&payload.join("rules"), "rules_source_missing")?;
    for directory in SUPPORT_DIRECTORIES {
        require_directory(&payload.join(directory), "governance_source_missing")?;
    }
    let global = payload.join("global");
    for entry in fs::read_dir(&global)
        .map_err(|_| error(ProjectErrorKind::Unavailable, "governance_unavailable"))?
    {
        let entry =
            entry.map_err(|_| error(ProjectErrorKind::Unavailable, "governance_unavailable"))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| error(ProjectErrorKind::Unsafe, "non_utf8_governance_path"))?;
        if !matches!(name.as_str(), "CLAUDE.md" | "hooks") {
            return Err(error(
                ProjectErrorKind::Format,
                "unsupported_governance_layout",
            ));
        }
    }
    Ok(())
}

fn collect_skills(platform_root: &Path) -> Result<Vec<DesiredSkill>, ProjectError> {
    // governance::verify has already authenticated this envelope and every self
    // package. Git entries and source snapshots are deliberately not candidates.
    let bytes = read_regular(
        &platform_root.join("catalog/release.json"),
        MAX_RELEASE_BYTES,
        "release_envelope_unavailable",
    )?;
    let envelope: ReleaseEnvelope = serde_json::from_slice(&bytes)
        .map_err(|_| error(ProjectErrorKind::Format, "invalid_release_envelope"))?;
    if envelope.catalog.self_packages.len() > MAX_SKILLS {
        return Err(error(ProjectErrorKind::Format, "skills_limit_exceeded"));
    }
    let canonical_platform = fs::canonicalize(platform_root)
        .map_err(|_| error(ProjectErrorKind::Unavailable, "release_unavailable"))?;
    let mut output = Vec::new();
    for package in envelope.catalog.self_packages {
        if !valid_skill_name(&package.name) {
            return Err(error(ProjectErrorKind::Identity, "invalid_skill_name"));
        }
        validate_managed_relative(&package.path)?;
        if !package.path.starts_with("catalog/")
            || Path::new(&package.path)
                .file_name()
                .and_then(|name| name.to_str())
                != Some(package.name.as_str())
        {
            return Err(error(ProjectErrorKind::Identity, "invalid_skill_source"));
        }
        let source = platform_root.join(&package.path);
        let metadata = fs::symlink_metadata(&source)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "skill_unavailable"))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(error(ProjectErrorKind::Unsafe, "invalid_skill_source"));
        }
        let target = fs::canonicalize(&source)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "skill_unavailable"))?;
        if !target.starts_with(&canonical_platform) {
            return Err(error(
                ProjectErrorKind::Unsafe,
                "skill_target_escapes_release",
            ));
        }
        let target = target
            .to_str()
            .ok_or_else(|| error(ProjectErrorKind::Unsafe, "non_utf8_skill_target"))?
            .to_string();
        output.push(DesiredSkill {
            managed: ManagedSkill {
                name: package.name,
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

fn read_agents_body(payload: &Path) -> Result<String, ProjectError> {
    let path = payload.join(AGENTS_SOURCE);
    let bytes = read_regular(&path, MAX_AGENTS_BYTES, "agents_source_unavailable")?;
    let body = String::from_utf8(bytes)
        .map_err(|_| error(ProjectErrorKind::Format, "agents_source_not_utf8"))?;
    if body.contains(MANAGED_START) || body.contains(MANAGED_END) {
        return Err(error(ProjectErrorKind::Conflict, "marker_in_agents_source"));
    }
    Ok(body)
}

fn managed_block(body: &str) -> Result<String, ProjectError> {
    if body.len() > MAX_AGENTS_BYTES as usize {
        return Err(error(ProjectErrorKind::Format, "agents_source_too_large"));
    }
    let mut block = String::new();
    block.push_str(MANAGED_START);
    block.push('\n');
    block.push_str(body);
    if !body.ends_with('\n') {
        block.push('\n');
    }
    block.push_str(MANAGED_END);
    block.push('\n');
    Ok(block)
}

fn replace_managed_block(
    current: &str,
    block: &str,
    previous_hash: Option<&str>,
) -> Result<String, ProjectError> {
    let starts: Vec<_> = current.match_indices(MANAGED_START).collect();
    let ends: Vec<_> = current.match_indices(MANAGED_END).collect();
    if starts.len() > 1 || ends.len() > 1 {
        return Err(error(
            ProjectErrorKind::Conflict,
            "duplicate_agents_markers",
        ));
    }
    match (starts.first(), ends.first(), previous_hash) {
        (None, None, None) => {
            if current.is_empty() {
                return Ok(block.to_string());
            }
            let mut result = current.to_string();
            if !result.ends_with('\n') {
                result.push('\n');
            }
            if !result.ends_with("\n\n") {
                result.push('\n');
            }
            result.push_str(block);
            Ok(result)
        }
        (Some(start), Some(end), Some(expected_hash)) if start.0 < end.0 => {
            let block_end = end.0 + MANAGED_END.len();
            let block_end = if current[block_end..].starts_with("\r\n") {
                block_end + 2
            } else if current[block_end..].starts_with('\n') {
                block_end + 1
            } else {
                block_end
            };
            let old_block = &current[start.0..block_end];
            if sha256(old_block.as_bytes()) != expected_hash {
                return Err(error(
                    ProjectErrorKind::Drift,
                    "agents_managed_block_modified",
                ));
            }
            let mut result = String::with_capacity(current.len() + block.len());
            result.push_str(&current[..start.0]);
            result.push_str(block);
            result.push_str(&current[block_end..]);
            Ok(result)
        }
        (Some(_), None, _) | (None, Some(_), _) => {
            Err(error(ProjectErrorKind::Conflict, "missing_agents_marker"))
        }
        (None, None, Some(_)) => Err(error(
            ProjectErrorKind::Drift,
            "agents_managed_block_missing",
        )),
        (Some(start), Some(end), None) if start.0 < end.0 => {
            let block_end = end.0 + MANAGED_END.len();
            let block_end = if current[block_end..].starts_with("\r\n") {
                block_end + 2
            } else if current[block_end..].starts_with('\n') {
                block_end + 1
            } else {
                block_end
            };
            let existing_block = &current[start.0..block_end];
            if existing_block == block {
                Ok(current.to_string())
            } else {
                Err(error(ProjectErrorKind::Conflict, "unowned_agents_markers"))
            }
        }
        (Some(_), Some(_), None) => Err(error(
            ProjectErrorKind::Conflict,
            "invalid_agents_marker_order",
        )),
        (Some(_), Some(_), Some(_)) => Err(error(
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

/// Keep machine-local `.cursor/skills/<name>` symlinks out of `git status`
/// without mutating the project's committed `.gitignore`.
fn sync_git_local_exclude(
    project_root: &Path,
    skills: &[ManagedSkill],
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
    if !skills.is_empty() {
        managed.push_str(GIT_EXCLUDE_START);
        managed.push('\n');
        for skill in skills {
            managed.push('/');
            managed.push_str(SKILLS_OUTPUT);
            managed.push('/');
            managed.push_str(&skill.name);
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
    if state.generator_contract != governance::builtin_generator_contract() {
        return Err(error(
            ProjectErrorKind::Identity,
            "state_generator_mismatch",
        ));
    }
    if state.version.is_empty()
        || !valid_hex(&state.digest)
        || !valid_hex(&state.agents_block_sha256)
    {
        return Err(error(ProjectErrorKind::Format, "invalid_project_state"));
    }
    let mut rules = HashSet::new();
    for rule in &state.rules {
        validate_managed_relative(&rule.path)?;
        if !valid_hex(&rule.sha256) || !rules.insert(&rule.path) {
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
    Ok(())
}

fn audit_previous(project_root: &Path, state: &ProjectState) -> Result<(), ProjectError> {
    for rule in &state.rules {
        let path = project_root.join(RULES_OUTPUT).join(&rule.path);
        let bytes = read_regular(&path, MAX_RULE_BYTES, "managed_rule_missing")?;
        if sha256(&bytes) != rule.sha256 {
            return Err(error(ProjectErrorKind::Drift, "managed_rule_modified"));
        }
        let metadata = fs::symlink_metadata(&path)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "managed_rule_missing"))?;
        if is_executable(&metadata) != rule.executable {
            return Err(error(ProjectErrorKind::Drift, "managed_rule_mode_modified"));
        }
    }
    for file in &state.support {
        let path = project_root.join(GOVERNANCE_OUTPUT).join(&file.path);
        let bytes = read_regular(&path, MAX_RULE_BYTES, "managed_governance_missing")?;
        if sha256(&bytes) != file.sha256 {
            return Err(error(
                ProjectErrorKind::Drift,
                "managed_governance_modified",
            ));
        }
        let metadata = fs::symlink_metadata(&path)
            .map_err(|_| error(ProjectErrorKind::Unavailable, "managed_governance_missing"))?;
        if is_executable(&metadata) != file.executable {
            return Err(error(
                ProjectErrorKind::Drift,
                "managed_governance_mode_modified",
            ));
        }
    }
    for skill in &state.skills {
        let path = project_root.join(SKILLS_OUTPUT).join(&skill.name);
        if read_link_target(&path)? != Some(PathBuf::from(&skill.target)) {
            return Err(error(ProjectErrorKind::Drift, "managed_skill_modified"));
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

fn read_link_target(path: &Path) -> Result<Option<PathBuf>, ProjectError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.file_type().is_symlink() {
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

fn path_exists(path: &Path) -> Result<bool, ProjectError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(error(ProjectErrorKind::Unavailable, "output_unavailable")),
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

pub(crate) fn canonical_roots(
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

impl Operation {
    fn path(&self) -> &Path {
        match self {
            Operation::Write { path, .. }
            | Operation::Link { path, .. }
            | Operation::Remove { path } => path,
        }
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
    pub struct Backup {
        path: PathBuf,
        before: BackupState,
        after: BackupState,
    }

    pub struct Transaction {
        root: File,
        backups: Vec<Backup>,
        created_directories: Vec<PathBuf>,
    }

    impl Transaction {
        pub fn new(root: &Path) -> Result<Self, ProjectError> {
            Ok(Self {
                root: open_root(root)?,
                backups: Vec::new(),
                created_directories: Vec::new(),
            })
        }

        pub fn parent(&mut self, path: &Path, create: bool) -> Result<Parent, ProjectError> {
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

        pub fn revalidate(&self, parent: &Parent) -> Result<(), ProjectError> {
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

        pub fn backup(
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

        pub fn remove(&self, parent: &Parent) -> Result<(), ProjectError> {
            parent.remove()
        }

        /// Returns `Ok(true)` if the directory was removed (or already absent),
        /// and `Ok(false)` if it was preserved because it contains foreign files.
        pub fn remove_directory(&mut self, path: &Path) -> Result<bool, ProjectError> {
            let parent = self.parent(path, false)?;
            parent.revalidate(&self.root)?;
            let name = c_string(&parent.name)?;
            if unsafe {
                libc::unlinkat(
                    parent.directory.as_raw_fd(),
                    name.as_ptr(),
                    libc::AT_REMOVEDIR,
                )
            } != 0
            {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::NotFound {
                    return Ok(true);
                }
                if matches!(
                    err.raw_os_error(),
                    Some(libc::ENOTEMPTY) | Some(libc::EEXIST)
                ) {
                    return Ok(false);
                }
                return Err(error(
                    ProjectErrorKind::Conflict,
                    "project_directory_changed",
                ));
            }
            Ok(true)
        }

        pub fn rollback(&mut self) -> Result<(), ProjectError> {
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
            let result = (|| {
                let relative = operation
                    .path()
                    .strip_prefix(root)
                    .map_err(|_| error(ProjectErrorKind::Unsafe, "output_escapes_project"))?;
                let parent = transaction.parent(relative, true)?;
                super::super::transaction::test_failpoint("project_parent_validated");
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
                super::super::transaction::test_failpoint("project_first_publish");
                if super::super::transaction::test_error("project_after_first_write") {
                    return Err(error(
                        ProjectErrorKind::Transaction,
                        "injected_project_write_failure",
                    ));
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
use secure::Transaction;

#[cfg(not(unix))]
struct Transaction;

#[cfg(not(unix))]
impl Transaction {
    fn new(_root: &Path) -> Result<Self, ProjectError> {
        Err(error(
            ProjectErrorKind::Unsafe,
            "secure_projection_requires_dir_handles",
        ))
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

#[cfg(all(test, unix))]
fn create_symlink(target: &Path, path: &Path) -> Result<(), ProjectError> {
    std::os::unix::fs::symlink(target, path)
        .map_err(|_| error(ProjectErrorKind::Unavailable, "skill_link_failed"))
}

#[cfg(all(test, windows))]
fn create_symlink(target: &Path, path: &Path) -> Result<(), ProjectError> {
    std::os::windows::fs::symlink_dir(target, path)
        .map_err(|_| error(ProjectErrorKind::Unavailable, "skill_link_failed"))
}

fn error(kind: ProjectErrorKind, code: &'static str) -> ProjectError {
    ProjectError { kind, code }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::governance::{builtin_generator_contract, ProjectLock, PROJECT_LOCK_PATH};
    use crate::platform::release::ReleaseEnvelope;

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

    struct Fixture {
        _temp: tempfile::TempDir,
        project: PathBuf,
        package: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_platform(real_platform())
        }

        fn with_platform(platform: PathBuf) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let project = temp.path().join("project");
            let package = platform.join("governance");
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
            };
            fixture.update_lock();
            fixture
        }

        fn update_lock(&self) {
            let platform = self.package.parent().unwrap();
            let envelope: ReleaseEnvelope =
                serde_json::from_slice(&fs::read(platform.join("catalog/release.json")).unwrap())
                    .unwrap();
            let lock = ProjectLock {
                version: envelope.governance.version,
                digest: envelope.governance.proof.digest,
                generator_contract: builtin_generator_contract(),
            };
            write(
                &self.project.join(PROJECT_LOCK_PATH),
                serde_json::to_vec_pretty(&lock).unwrap().as_slice(),
            );
        }
    }

    #[test]
    fn check_is_readonly_then_apply_converges() {
        let fixture = Fixture::new();
        assert_eq!(
            check(&fixture.project, &fixture.package).unwrap_err().code,
            "projection_differs"
        );
        assert!(!fixture.project.join(PROJECT_STATE_PATH).exists());
        assert!(!fixture.project.join(GOVERNANCE_OUTPUT).exists());
        assert!(!fixture.project.join(SKILLS_OUTPUT).exists());
        assert!(!fixture
            .project
            .join(".cursor/rules/product-dev.mdc")
            .exists());

        let first = apply(&fixture.project, &fixture.package).unwrap();
        assert!(first.changed);
        assert_eq!(first.rule_count, 2);
        assert_eq!(first.skill_count, 4);
        assert_eq!(
            fs::read(fixture.project.join(".cursor/rules/product-dev.mdc")).unwrap(),
            fs::read(fixture.package.join("rules/product-dev.mdc")).unwrap()
        );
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
        let agents = fs::read_to_string(fixture.project.join("AGENTS.md")).unwrap();
        assert!(agents.starts_with("User introduction.\n"));
        assert!(agents.contains(&fs::read_to_string(fixture.package.join(AGENTS_SOURCE)).unwrap()));
        assert_eq!(agents.matches(MANAGED_START).count(), 1);
        assert_eq!(agents.matches(MANAGED_END).count(), 1);
        for name in [
            "git-worktree-submodule",
            "spec-pack",
            "upstream-merge",
            "xj-review",
        ] {
            assert_eq!(
                fs::read_link(fixture.project.join(".cursor/skills").join(name)).unwrap(),
                fs::canonicalize(fixture.package.parent().unwrap().join("catalog").join(name))
                    .unwrap()
            );
        }

        let second = apply(&fixture.project, &fixture.package).unwrap();
        assert!(!second.changed);
        check(&fixture.project, &fixture.package).unwrap();
    }

    #[test]
    fn preserves_user_text_wrapper_and_foreign_files() {
        let fixture = Fixture::new();
        apply(&fixture.project, &fixture.package).unwrap();
        let managed = managed_block(&read_agents_body(&fixture.package).unwrap()).unwrap();
        write(
            &fixture.project.join("AGENTS.md"),
            format!("Before.\n{managed}After user text.\n").as_bytes(),
        );
        apply(&fixture.project, &fixture.package).unwrap();
        assert_eq!(
            fs::read_to_string(fixture.project.join("AGENTS.md")).unwrap(),
            format!("Before.\n{managed}After user text.\n")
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
    fn rejects_external_rule_and_agents_modifications() {
        let fixture = Fixture::new();
        let device = fixture._temp.path().join("device");
        apply_with_device(&fixture.project, &fixture.package, Some(&device)).unwrap();
        write(
            &fixture.project.join(".cursor/rules/product-dev.mdc"),
            b"externally changed\n",
        );
        assert_eq!(
            apply_with_device(&fixture.project, &fixture.package, Some(&device))
                .unwrap_err()
                .code,
            "managed_rule_modified"
        );

        let fixture = Fixture::new();
        let device = fixture._temp.path().join("device");
        apply_with_device(&fixture.project, &fixture.package, Some(&device)).unwrap();
        let agents = fs::read_to_string(fixture.project.join("AGENTS.md")).unwrap();
        write(
            &fixture.project.join("AGENTS.md"),
            agents
                .replace("# 全局工作宪法", "# Edited managed")
                .as_bytes(),
        );
        assert_eq!(
            check_with_device(&fixture.project, &fixture.package, Some(&device))
                .unwrap_err()
                .code,
            "agents_managed_block_modified"
        );
    }

    #[test]
    fn rejects_external_governance_modification() {
        let fixture = Fixture::new();
        let device = fixture._temp.path().join("device");
        apply_with_device(&fixture.project, &fixture.package, Some(&device)).unwrap();
        write(
            &fixture
                .project
                .join(GOVERNANCE_OUTPUT)
                .join("scripts/preflight_common.py"),
            b"externally changed\n",
        );
        assert_eq!(
            check_with_device(&fixture.project, &fixture.package, Some(&device))
                .unwrap_err()
                .code,
            "managed_governance_modified"
        );
        assert_eq!(
            apply_with_device(&fixture.project, &fixture.package, Some(&device))
                .unwrap_err()
                .code,
            "managed_governance_modified"
        );
    }

    #[test]
    fn foreign_governance_output_aborts_before_any_write() {
        let fixture = Fixture::new();
        write(
            &fixture
                .project
                .join(GOVERNANCE_OUTPUT)
                .join("templates/preflight.sh"),
            b"foreign\n",
        );
        assert_eq!(
            apply(&fixture.project, &fixture.package).unwrap_err().code,
            "foreign_governance_output"
        );
        assert!(!fixture.project.join(PROJECT_STATE_PATH).exists());
        assert!(!fixture
            .project
            .join(".cursor/rules/product-dev.mdc")
            .exists());
        assert_eq!(
            fs::read_to_string(fixture.project.join("AGENTS.md")).unwrap(),
            "User introduction.\n"
        );
    }

    #[test]
    fn rejects_duplicate_and_missing_markers() {
        let fixture = Fixture::new();
        apply(&fixture.project, &fixture.package).unwrap();
        let agents = fs::read_to_string(fixture.project.join("AGENTS.md")).unwrap();
        write(
            &fixture.project.join("AGENTS.md"),
            format!("{agents}{MANAGED_START}\nduplicate\n{MANAGED_END}\n").as_bytes(),
        );
        assert_eq!(
            apply(&fixture.project, &fixture.package).unwrap_err().code,
            "duplicate_agents_markers"
        );

        let fixture = Fixture::new();
        apply(&fixture.project, &fixture.package).unwrap();
        let agents = fs::read_to_string(fixture.project.join("AGENTS.md")).unwrap();
        write(
            &fixture.project.join("AGENTS.md"),
            agents.replace(MANAGED_END, "").as_bytes(),
        );
        assert_eq!(
            apply(&fixture.project, &fixture.package).unwrap_err().code,
            "missing_agents_marker"
        );
    }

    #[test]
    fn foreign_same_name_skill_aborts_before_any_output() {
        let fixture = Fixture::new();
        write(
            &fixture
                .project
                .join(".cursor/skills/git-worktree-submodule/SKILL.md"),
            b"foreign",
        );
        assert_eq!(
            apply(&fixture.project, &fixture.package).unwrap_err().code,
            "foreign_skill_output"
        );
        assert!(!fixture.project.join(PROJECT_STATE_PATH).exists());
        assert!(!fixture
            .project
            .join(".cursor/rules/product-dev.mdc")
            .exists());
        assert_eq!(
            fs::read_to_string(fixture.project.join("AGENTS.md")).unwrap(),
            "User introduction.\n"
        );
    }

    #[test]
    fn foreign_same_name_symlink_is_not_adopted() {
        let fixture = Fixture::new();
        let foreign = fixture.project.join("foreign-skill");
        write(&foreign.join("SKILL.md"), b"foreign");
        fs::create_dir_all(fixture.project.join(".cursor/skills")).unwrap();
        create_symlink(
            &foreign,
            &fixture
                .project
                .join(".cursor/skills/git-worktree-submodule"),
        )
        .unwrap();
        assert_eq!(
            apply(&fixture.project, &fixture.package).unwrap_err().code,
            "foreign_skill_output"
        );
        assert_eq!(
            fs::read_link(
                fixture
                    .project
                    .join(".cursor/skills/git-worktree-submodule")
            )
            .unwrap(),
            foreign
        );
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
    fn digest_drift_is_rejected_before_package_script_sentinel() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let platform = temp.path().join("platform");
        copy_tree(&real_platform(), &platform);
        let fixture = Fixture::with_platform(platform);
        apply(&fixture.project, &fixture.package).unwrap();
        let sentinel = fixture.project.join("package-code-executed");
        let script = fixture.package.join("scripts/check_workflow_yaml.py");
        write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\n", sentinel.display()).as_bytes(),
        );
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        // Deliberately do not update the envelope or lock: validation stops first.
        let before = fs::read(fixture.project.join(".cursor/rules/product-dev.mdc")).unwrap();
        assert_eq!(
            apply(&fixture.project, &fixture.package).unwrap_err().code,
            "provenance_content_mismatch"
        );
        assert!(!sentinel.exists());
        assert_eq!(
            fs::read(fixture.project.join(".cursor/rules/product-dev.mdc")).unwrap(),
            before
        );
    }

    #[test]
    fn prestate_digest_binds_every_after_image_and_governance_identity() {
        let fixture = Fixture::new();
        let approved = capture_prestate(&fixture.project, &fixture.package).unwrap();
        assert!(approved.project_root.is_absolute());
        assert!(approved.package_root.is_absolute());
        assert!(!approved.entries.is_empty());
        let digest = approved.digest().unwrap();

        let mut changed_after = approved.clone();
        changed_after.entries[0].after = ProjectFileState::File {
            bytes: b"same inventory, different approved content".to_vec(),
            executable: false,
        };
        assert_ne!(changed_after.digest().unwrap(), digest);

        let mut changed_identity = approved.clone();
        changed_identity.version.push_str("-swapped");
        assert_ne!(changed_identity.digest().unwrap(), digest);
        let mut changed_root = approved;
        changed_root.project_root.push("another-project");
        assert_ne!(changed_root.digest().unwrap(), digest);
    }

    #[test]
    fn approved_apply_executes_only_the_approved_operation_images() {
        let fixture = Fixture::new();
        let approved = capture_prestate(&fixture.project, &fixture.package).unwrap();
        let mut substituted = approved.clone();
        let first = substituted
            .entries
            .iter_mut()
            .find(|entry| entry.path == ".cursor/rules/product-dev.mdc")
            .unwrap();
        first.after = ProjectFileState::File {
            bytes: b"release-swapped bytes".to_vec(),
            executable: false,
        };
        assert_eq!(
            apply_approved(&fixture.project, &fixture.package, &substituted)
                .unwrap_err()
                .code,
            "approved_projection_changed"
        );
        assert!(!fixture
            .project
            .join(".cursor/rules/product-dev.mdc")
            .exists());

        apply_approved(&fixture.project, &fixture.package, &approved).unwrap();
        assert!(approved
            .matches_after(&fixture.project, &fixture.package)
            .unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn noop_and_recovery_reject_a_managed_parent_symlink() {
        let fixture = Fixture::new();
        let snapshot = capture_prestate(&fixture.project, &fixture.package).unwrap();
        apply(&fixture.project, &fixture.package).unwrap();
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
            check(&fixture.project, &fixture.package).unwrap_err().code,
            "unsafe_output_parent"
        );
        assert_eq!(
            apply(&fixture.project, &fixture.package).unwrap_err().code,
            "unsafe_output_parent"
        );
        assert_eq!(
            snapshot.matches_before(&fixture.project).unwrap_err().code,
            "unsafe_output_parent"
        );
        assert_eq!(
            restore_prestate(&fixture.project, &snapshot)
                .unwrap_err()
                .code,
            "unsafe_output_parent"
        );
        assert_eq!(
            fs::read(outside.join("product-dev.mdc")).unwrap(),
            fs::read(fixture.package.join("rules/product-dev.mdc")).unwrap()
        );
    }

    #[test]
    fn rollback_preserves_a_third_state() {
        let fixture = Fixture::new();
        let snapshot = capture_prestate(&fixture.project, &fixture.package).unwrap();
        apply(&fixture.project, &fixture.package).unwrap();
        let output = fixture.project.join(".cursor/rules/product-dev.mdc");
        write(&output, b"external third state\n");
        assert_eq!(
            restore_prestate(&fixture.project, &snapshot)
                .unwrap_err()
                .code,
            "project_output_changed"
        );
        assert_eq!(fs::read(output).unwrap(), b"external third state\n");
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn ordinary_rollback_preserves_external_third_state_after_publish() {
        use std::time::{Duration, Instant};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let ready = temp.path().join("ready");
        let release = temp.path().join("release");
        std::env::set_var("CC_SWITCH_TEST_HOME", temp.path());
        std::env::set_var("CC_SWITCH_PLATFORM_TEST_FAILPOINT", "project_first_publish");
        std::env::set_var("CC_SWITCH_PLATFORM_TEST_ERROR", "project_after_first_write");
        std::env::set_var("CC_SWITCH_PLATFORM_TEST_READY", &ready);
        std::env::set_var("CC_SWITCH_PLATFORM_TEST_RELEASE", &release);
        let worker_root = root.clone();
        let worker = std::thread::spawn(move || {
            apply_operations(
                &worker_root,
                &[Operation::Write {
                    path: worker_root.join("output.txt"),
                    bytes: b"approved after".to_vec(),
                    executable: false,
                }],
            )
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "post-publish failpoint timeout");
            std::thread::sleep(Duration::from_millis(5));
        }
        let output = root.join("output.txt");
        fs::write(&output, b"external third state").unwrap();
        fs::write(&release, b"continue").unwrap();
        assert!(worker.join().unwrap().is_err());
        for name in [
            "CC_SWITCH_PLATFORM_TEST_FAILPOINT",
            "CC_SWITCH_PLATFORM_TEST_ERROR",
            "CC_SWITCH_PLATFORM_TEST_READY",
            "CC_SWITCH_PLATFORM_TEST_RELEASE",
            "CC_SWITCH_TEST_HOME",
        ] {
            std::env::remove_var(name);
        }
        assert_eq!(fs::read(output).unwrap(), b"external third state");
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial]
    fn parent_swap_failpoint_never_follows_replacement_symlink() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};

        static ENV: Mutex<()> = Mutex::new(());
        let _guard = ENV.lock().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let managed = root.join("managed");
        fs::create_dir_all(managed.join("nested")).unwrap();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let ready = temp.path().join("ready");
        let release = temp.path().join("release");
        std::env::set_var("CC_SWITCH_TEST_HOME", temp.path());
        std::env::set_var(
            "CC_SWITCH_PLATFORM_TEST_FAILPOINT",
            "project_parent_validated",
        );
        std::env::set_var("CC_SWITCH_PLATFORM_TEST_READY", &ready);
        std::env::set_var("CC_SWITCH_PLATFORM_TEST_RELEASE", &release);

        let worker_root = root.clone();
        let worker = std::thread::spawn(move || {
            apply_operations(
                &worker_root,
                &[Operation::Write {
                    path: worker_root.join("managed/nested/output.txt"),
                    bytes: b"must not escape".to_vec(),
                    executable: false,
                }],
            )
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "parent-swap failpoint timeout");
            std::thread::sleep(Duration::from_millis(5));
        }
        let moved = root.join("managed-original");
        fs::rename(&managed, &moved).unwrap();
        create_symlink(&outside, &managed).unwrap();
        fs::write(&release, b"continue").unwrap();
        assert!(worker.join().unwrap().is_err());

        for name in [
            "CC_SWITCH_PLATFORM_TEST_FAILPOINT",
            "CC_SWITCH_PLATFORM_TEST_READY",
            "CC_SWITCH_PLATFORM_TEST_RELEASE",
            "CC_SWITCH_TEST_HOME",
        ] {
            std::env::remove_var(name);
        }
        assert!(!outside.join("nested/output.txt").exists());
        assert!(!moved.join("nested/output.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn fresh_clone_worktree_passes_check_without_local_state_or_skill_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = Fixture::new();
        let device_a = temp.path().join("device-a");
        let report =
            apply_with_device(&fixture.project, &fixture.package, Some(&device_a)).unwrap();
        assert!(report.changed);
        // Machine-derived state must live in device_a, never in the project repo.
        assert!(!fixture.project.join(PROJECT_STATE_PATH).exists());
        assert!(device_a.join("project-states").is_dir());

        // Simulate a fresh git clone / worktree containing only committable outputs
        // (lock, rules, governance support, AGENTS.md) and NO .cursor/skills or local state.
        let worktree = temp.path().join("worktree");
        fs::create_dir(&worktree).unwrap();
        copy_tree(
            &fixture.project.join(".cc-switch"),
            &worktree.join(".cc-switch"),
        );
        fs::create_dir_all(worktree.join(".cursor")).unwrap();
        copy_tree(
            &fixture.project.join(".cursor/rules"),
            &worktree.join(".cursor/rules"),
        );
        fs::copy(
            fixture.project.join("AGENTS.md"),
            worktree.join("AGENTS.md"),
        )
        .unwrap();

        // Check without local device state must pass on a fresh clone / worktree.
        let checked = check(&worktree, &fixture.package).unwrap();
        assert!(!checked.changed);

        // Applying on the fresh worktree materializes local skill symlinks and device state
        // without altering any committable files.
        let device_b = temp.path().join("device-b");
        let applied = apply_with_device(&worktree, &fixture.package, Some(&device_b)).unwrap();
        assert!(applied.changed);
        assert!(worktree.join(".cursor/skills/spec-pack").is_symlink());
        assert!(!worktree.join(PROJECT_STATE_PATH).exists());
        check_with_device(&worktree, &fixture.package, Some(&device_b)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn relocated_release_converges_skill_links_without_project_state_in_repo() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = Fixture::new();
        let device = temp.path().join("device");
        apply_with_device(&fixture.project, &fixture.package, Some(&device)).unwrap();
        assert!(!fixture.project.join(PROJECT_STATE_PATH).exists());

        // Copy the release tree to a new location (simulating a relocated release checkout).
        let relocated_platform = temp.path().join("relocated/platform");
        fs::create_dir_all(relocated_platform.parent().unwrap()).unwrap();
        copy_tree(fixture.package.parent().unwrap(), &relocated_platform);
        let relocated_package = relocated_platform.join("governance");

        // Check detects stale skill symlink targets pointing to the old release.
        assert_eq!(
            check_with_device(&fixture.project, &relocated_package, Some(&device))
                .unwrap_err()
                .code,
            "projection_differs"
        );

        // Apply converges skill symlinks to the relocated release without error.
        let updated =
            apply_with_device(&fixture.project, &relocated_package, Some(&device)).unwrap();
        assert!(updated.changed);
        let target = fs::read_link(fixture.project.join(".cursor/skills/spec-pack")).unwrap();
        assert!(target.starts_with(fs::canonicalize(&relocated_platform).unwrap()));
        assert!(!fixture.project.join(PROJECT_STATE_PATH).exists());
        check_with_device(&fixture.project, &relocated_package, Some(&device)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rollback_tolerates_foreign_files_in_created_directories_and_matches_before() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = Fixture::new();
        let device = temp.path().join("device");
        fs::remove_dir_all(fixture.project.join(".cursor")).unwrap();
        assert!(!fixture.project.join(".cursor").exists());

        let snapshot =
            capture_prestate_with_device(&fixture.project, &fixture.package, Some(&device))
                .unwrap();
        apply_approved_with_device(&fixture.project, &fixture.package, &snapshot, Some(&device))
            .unwrap();

        // Simulate Cursor IDE writing a foreign file into the newly created .cursor/ dir.
        let foreign = fixture.project.join(".cursor/ide-cache.json");
        fs::write(&foreign, br#"{"ide":"cursor"}"#).unwrap();

        let outcome =
            restore_prestate_with_device(&fixture.project, &snapshot, Some(&device)).unwrap();
        assert!(
            outcome.preserved_directories.iter().any(|d| d == ".cursor"),
            "expected .cursor in preserved_directories, got {:?}",
            outcome.preserved_directories
        );
        // Foreign file is preserved intact; all managed outputs are gone.
        assert_eq!(fs::read(&foreign).unwrap(), br#"{"ide":"cursor"}"#);
        assert!(!fixture.project.join(".cursor/rules").exists());
        assert!(!fixture.project.join(".cursor/skills").exists());
        assert!(snapshot.matches_before(&fixture.project).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn syncs_managed_skill_symlinks_into_git_info_exclude_for_repo_and_worktree() {
        let fixture = Fixture::new();
        // Regular repo layout: .git/info/exclude
        let git_dir = fixture.project.join(".git");
        fs::create_dir_all(git_dir.join("info")).unwrap();
        fs::write(
            git_dir.join("info/exclude"),
            "# existing user rule\n*.tmp\n",
        )
        .unwrap();

        apply(&fixture.project, &fixture.package).unwrap();
        let exclude = fs::read_to_string(git_dir.join("info/exclude")).unwrap();
        assert!(exclude.contains("# existing user rule\n*.tmp\n"));
        assert!(exclude.contains(GIT_EXCLUDE_START));
        assert!(exclude.contains("/.cursor/skills/spec-pack\n"));
        assert!(exclude.contains(GIT_EXCLUDE_END));

        // Worktree layout: .git file -> gitdir -> commondir
        let wt_temp = tempfile::tempdir().unwrap();
        let common_git = wt_temp.path().join("common.git");
        let wt_git = common_git.join("worktrees/pilot");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        fs::remove_dir_all(&git_dir).unwrap();
        fs::write(&git_dir, format!("gitdir: {}\n", wt_git.display())).unwrap();

        apply(&fixture.project, &fixture.package).unwrap();
        let wt_exclude = fs::read_to_string(common_git.join("info/exclude")).unwrap();
        assert!(wt_exclude.contains("/.cursor/skills/spec-pack\n"));
        assert_eq!(wt_exclude.matches(GIT_EXCLUDE_START).count(), 1);
    }
}
