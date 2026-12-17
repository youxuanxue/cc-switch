//! Target-machine adapter for the existing Skills Core paths and state.
//!
//! Planning and doctoring use this read-only snapshot. It stores neither Agent
//! selections nor a second library; the only persistent workset remains
//! `skills_core_v1` in the existing database.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::database::Database;
use crate::error::AppError;
use crate::services::skill::SkillService;
use crate::skills_core::{self, AgentToken};

use super::device::{canonical_json, sha256_hex};
use super::profile::{plan_profile, PortablePlan, PortableProfile};
use super::proof::prove_path;

#[derive(Debug, thiserror::Error)]
pub enum MachineError {
    #[error("machine I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("machine path proof failed: {0}")]
    Proof(String),
    #[error("machine state encoding failed")]
    Json(#[from] serde_json::Error),
    #[error("Skills Core failed: {0}")]
    Core(#[from] AppError),
    #[error("machine path is not portable UTF-8: {0}")]
    NonUtf8(PathBuf),
    #[error("unsupported special file: {0}")]
    SpecialFile(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeProof {
    pub digest: String,
    pub size: u64,
    pub file_count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionEntryKind {
    File,
    Directory,
    Symlink,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionEntry {
    pub path: String,
    pub kind: ProjectionEntryKind,
    pub digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionPrestate {
    pub agent: String,
    pub root: PathBuf,
    pub root_existed: bool,
    pub entries: Vec<ProjectionEntry>,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachinePrestate {
    pub core_state: serde_json::Value,
    pub core_empty: bool,
    pub library_root: PathBuf,
    pub library_root_existed: bool,
    pub library_proof: Option<TreeProof>,
    pub projections: Vec<ProjectionPrestate>,
    pub marker_proof: Option<TreeProof>,
}

impl MachinePrestate {
    pub fn digest(&self) -> Result<String, MachineError> {
        let mut bytes = b"cc-switch-platform-machine-v1\0".to_vec();
        bytes.extend(canonical_json(self)?);
        Ok(sha256_hex(&bytes))
    }

    pub fn rollback_layout(&self) -> skills_core::PortableRollbackLayout {
        skills_core::PortableRollbackLayout {
            library_root_existed: self.library_root_existed,
            projection_roots_existed: self
                .projections
                .iter()
                .map(|projection| (projection.agent.clone(), projection.root_existed))
                .collect::<BTreeMap<_, _>>(),
        }
    }
}

pub fn resolve_targets(
    agents: &[String],
) -> Result<Vec<super::profile::AgentTarget>, MachineError> {
    let mut targets = Vec::with_capacity(agents.len());
    for agent in agents {
        let token = AgentToken::parse(agent)?;
        targets.push(super::profile::AgentTarget {
            agent: token.as_str().to_owned(),
            path: token.projection_root()?.display().to_string(),
        });
    }
    targets.sort_by(|left, right| left.agent.cmp(&right.agent));
    targets.dedup_by(|left, right| left.agent == right.agent);
    Ok(targets)
}

pub fn local_plan(
    profile: &PortableProfile,
    agents: &[String],
) -> Result<PortablePlan, MachineError> {
    let targets = resolve_targets(agents)?;
    plan_profile(profile, targets)
        .map_err(|error| MachineError::Core(AppError::InvalidInput(error.to_string())))
}

pub fn capture(db: &Database, plan: &PortablePlan) -> Result<MachinePrestate, MachineError> {
    let state = skills_core::portable_state(db)?;
    let core_empty = !state.is_open() && state.library.is_empty();
    let core_state = serde_json::to_value(state)?;
    let library_root = SkillService::resolve_ssot_dir();
    let library_root_existed = fs::symlink_metadata(&library_root).is_ok();
    let library_proof = optional_tree_proof(&library_root)?;
    let mut projections = Vec::with_capacity(plan.targets.len());
    for target in &plan.targets {
        let token = AgentToken::parse(&target.agent)?;
        let actual = token.projection_root()?;
        if actual.as_path() != Path::new(&target.path) {
            return Err(MachineError::Core(AppError::Conflict(format!(
                "Agent adapter path changed: {}",
                target.agent
            ))));
        }
        let root_existed = fs::symlink_metadata(&actual).is_ok();
        let mut entries = Vec::new();
        capture_projection_entries(&actual, &actual, &mut entries)?;
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        let digest = projection_digest(&entries)?;
        projections.push(ProjectionPrestate {
            agent: target.agent.clone(),
            root: actual,
            root_existed,
            entries,
            digest,
        });
    }
    let marker_proof = optional_tree_proof(&skills_core::marker_path())?;
    Ok(MachinePrestate {
        core_state,
        core_empty,
        library_root,
        library_root_existed,
        library_proof,
        projections,
        marker_proof,
    })
}

pub fn profile_matches(db: &Database, plan: &PortablePlan) -> Result<bool, MachineError> {
    if !skills_core::portable_profile_matches(db, plan)? {
        return Ok(false);
    }
    let path = skills_core::marker_path();
    let Ok(bytes) = fs::read(&path) else {
        return Ok(false);
    };
    let marker: serde_json::Value = serde_json::from_slice(&bytes)?;
    let agents = plan
        .targets
        .iter()
        .map(|target| target.agent.clone())
        .collect::<Vec<_>>();
    Ok(marker["schema"] == serde_json::json!(1)
        && marker["owner"] == serde_json::json!("cc-switch")
        && marker["catalog_ref"]["repo"] == serde_json::json!(plan.profile.catalog.repo)
        && marker["catalog_ref"]["revision"] == serde_json::json!(plan.profile.catalog.revision)
        && marker["in_use_agents"] == serde_json::json!(agents)
        && marker["follow_catalog"] == serde_json::json!(plan.profile.follow_catalog))
}

fn optional_tree_proof(path: &Path) -> Result<Option<TreeProof>, MachineError> {
    match fs::symlink_metadata(path) {
        Ok(_) => prove_path(path)
            .map(|proof| {
                Some(TreeProof {
                    digest: proof.digest,
                    size: proof.size,
                    file_count: proof.file_count,
                })
            })
            .map_err(|error| MachineError::Proof(error.to_string())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn capture_projection_entries(
    root: &Path,
    current: &Path,
    entries: &mut Vec<ProjectionEntry>,
) -> Result<(), MachineError> {
    let metadata = match fs::symlink_metadata(current) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound && current == root => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let relative = if current == root {
        String::new()
    } else {
        current
            .strip_prefix(root)
            .expect("recursive descendant")
            .to_str()
            .ok_or_else(|| MachineError::NonUtf8(current.to_path_buf()))?
            .replace('\\', "/")
    };
    if metadata.file_type().is_symlink() {
        let target = fs::read_link(current)?;
        let target = target
            .to_str()
            .ok_or_else(|| MachineError::NonUtf8(current.to_path_buf()))?;
        let mut bytes = b"platform-prestate-symlink-v1\0".to_vec();
        bytes.extend(target.as_bytes());
        entries.push(ProjectionEntry {
            path: relative,
            kind: ProjectionEntryKind::Symlink,
            digest: Some(sha256_hex(&bytes)),
        });
        return Ok(());
    }
    if metadata.is_file() {
        let proof = prove_path(current).map_err(|error| MachineError::Proof(error.to_string()))?;
        entries.push(ProjectionEntry {
            path: relative,
            kind: ProjectionEntryKind::File,
            digest: Some(proof.digest),
        });
        return Ok(());
    }
    if !metadata.is_dir() {
        return Err(MachineError::SpecialFile(current.to_path_buf()));
    }
    entries.push(ProjectionEntry {
        path: relative,
        kind: ProjectionEntryKind::Directory,
        digest: None,
    });
    for entry in fs::read_dir(current)? {
        capture_projection_entries(root, &entry?.path(), entries)?;
    }
    Ok(())
}

fn projection_digest(entries: &[ProjectionEntry]) -> Result<String, MachineError> {
    let mut bytes = b"cc-switch-platform-projection-v1\0".to_vec();
    bytes.extend(canonical_json(&entries)?);
    Ok(sha256_hex(&bytes))
}
