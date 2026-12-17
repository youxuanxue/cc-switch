//! Real PlatformService orchestration for offline profile restoration.
//!
//! Release/governance verification remains in their owning modules. This layer
//! binds an exact local plan to a device grant, serializes writers, persists an
//! operation journal, and delegates every Skills write to the existing Core.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::database::Database;
use crate::error::AppError;
use crate::skills_core;
use crate::skills_core::DoctorReport as SkillsDoctorReport;

use super::approval::{ApprovalError, ConsumedGrant, Grant, GrantBinding, GrantStore};
use super::device::{
    canonical_json, random_token, sha256_hex, valid_digest, write_private_atomic, DeviceError,
    DeviceIdentity,
};
use super::governance::{GovernanceError, VerifiedGovernance};
use super::legacy::{
    LegacyCommandRunner, LegacyError, LegacyScope, LegacyWriterRegistry, StoppedEvidence,
    WriterInstance,
};
use super::machine::{self, MachineError, MachinePrestate};
use super::operations::{self, OperationDescriptor, RegistryError, PROFILE_RESTORE, PROJECT_APPLY};
use super::profile::{
    FrozenCatalog, PortablePlan, PortableProfile, ProfileError, SkillsStateMember,
    SkillsStateSnapshot, SourceKind,
};
use super::project::{ProjectError, ProjectReport};
use super::release::{ReleaseError, ReleaseReport};
use super::transaction::{
    Artifact, ArtifactManifest, CanonicalPrestate, LockRole, LockSet, OperationManifest,
    OperationSpec, OperationStore, PrestateEntry, PrestateKind, ProcessLock, RecoveryDirection,
    RecoveryPlan, TransactionError,
};
use super::{governance, project, release};

#[derive(Debug, Deserialize)]
struct SelfSourceProvenance {
    files: Vec<SelfSourceFile>,
}

#[derive(Debug, Deserialize)]
struct SelfSourceFile {
    repository: String,
    revision: String,
    destination: String,
}

pub const SERVICE_PLAN_SCHEMA: &str = "platform-service-plan-v1";
pub const IMPLEMENTATION_CONTRACT: &str = concat!(
    "platform-service-v1\n",
    "core=skills_core_v1\n",
    "proof=sha256-tree-v1\n",
    "legacy=fixed-registry-v1\n",
    "locks=platform-cloud-shared-v1\n",
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyMode {
    Production,
    /// Explicit isolated controller evidence for tests and `test-hooks` only.
    #[cfg(any(test, feature = "test-hooks"))]
    IsolatedFixture,
}

/// Shared plan-orchestration input used by both CLI and Tauri adapters so
/// release/governance/project/profile verification and target-path checks live
/// in one place.
#[derive(Debug, Clone)]
pub enum OrchestratedPlanInput {
    ProfileRestore {
        release_root: PathBuf,
        expected_release: Option<(String, String)>,
        profile_path: PathBuf,
        expected_profile_digest: Option<String>,
        agents: Vec<String>,
        expected_target_paths: BTreeMap<String, PathBuf>,
    },
    ProjectApply {
        release_root: PathBuf,
        expected_release: Option<(String, String)>,
        governance_root: PathBuf,
        expected_governance: Option<(String, String, String, String)>,
        project_root: PathBuf,
    },
}

#[derive(Debug, Clone)]
pub struct OrchestratedPlan {
    pub plan: ServicePlan,
    pub plan_digest: String,
    pub release: ReleaseReport,
    pub governance: Option<VerifiedGovernance>,
    pub project_lock_digest: Option<String>,
    pub profile_digest: Option<String>,
}

pub struct PreparedOrchestratedPlan {
    request: PlanRequest,
    release: ReleaseReport,
    governance: Option<VerifiedGovernance>,
    project_lock_digest: Option<String>,
    profile_digest: Option<String>,
    expected_target_paths: BTreeMap<String, PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub enum OrchestratePlanError {
    #[error("release reference does not match verified release")]
    ReleaseRefMismatch,
    #[error("governance reference does not match verified governance")]
    GovernanceRefMismatch,
    #[error("portable profile is unavailable")]
    ProfileUnavailable,
    #[error("portable profile is invalid")]
    InvalidProfile,
    #[error("portable profile digest does not match reference")]
    ProfileRefMismatch,
    #[error("requested target path is not adapter owned")]
    TargetPathNotAdapterOwned,
    #[error(transparent)]
    Service(#[from] Box<ServiceError>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlanRequest {
    ProfileRestore {
        release_root: PathBuf,
        profile: PortableProfile,
        agents: Vec<String>,
    },
    ProjectApply {
        project_root: PathBuf,
        package_root: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlanParams {
    ProfileRestore {
        release_root: PathBuf,
        release_digest: String,
        local_plan: PortablePlan,
    },
    ProjectApply {
        project_root: PathBuf,
        package_root: PathBuf,
    },
}

struct ProjectRecoveryPaths<'a> {
    project_root: &'a Path,
    package_root: &'a Path,
}

struct ProjectRecoveryRequest<'a> {
    operation_id: &'a str,
    direction: RecoveryDirection,
    service_plan: &'a ServicePlan,
    paths: ProjectRecoveryPaths<'a>,
}

impl PlanParams {
    fn action(&self) -> &'static str {
        match self {
            Self::ProfileRestore { .. } => PROFILE_RESTORE,
            Self::ProjectApply { .. } => PROJECT_APPLY,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServicePlan {
    pub schema: String,
    pub device_id: String,
    pub action: String,
    pub prestate: CanonicalPrestate,
    pub params: PlanParams,
    pub implementation_digest: String,
}

impl ServicePlan {
    pub fn digest(&self) -> Result<String, ServiceError> {
        self.validate_shape()?;
        let mut bytes = b"cc-switch-platform-service-plan-v1\0".to_vec();
        bytes.extend(canonical_json(self).map_err(|_| ServiceError::InvalidPlan)?);
        Ok(sha256_hex(&bytes))
    }

    fn validate_shape(&self) -> Result<(), ServiceError> {
        if self.schema != SERVICE_PLAN_SCHEMA
            || self.device_id.is_empty()
            || self.action != self.params.action()
            || !valid_digest(&self.implementation_digest)
        {
            return Err(ServiceError::InvalidPlan);
        }
        self.prestate.validate()?;
        operations::require_enabled(&self.action)?;
        if let PlanParams::ProfileRestore { local_plan, .. } = &self.params {
            local_plan
                .validate()
                .map_err(|error| ServiceError::InvalidPlanDetail(error.to_string()))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyOutcome {
    Applied,
    NoOp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyReport {
    pub operation_id: String,
    pub plan_digest: String,
    pub outcome: ApplyOutcome,
}

#[derive(Debug, Serialize)]
pub struct PlatformDoctorReport {
    pub skills: SkillsDoctorReport,
    pub pending_operations: Vec<super::transaction::OperationManifest>,
    pub discovered_legacy_writers: Vec<WriterInstance>,
    pub legacy_writer_errors: Vec<String>,
    pub integrity_errors: Vec<String>,
    pub operations: Vec<OperationDescriptor>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecoveryPreview {
    pub recovery: RecoveryPlan,
    pub plan: ServicePlan,
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("platform I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("invalid service plan")]
    InvalidPlan,
    #[error("invalid service plan: {0}")]
    InvalidPlanDetail(String),
    #[error("portable profile failed: {0}")]
    Profile(#[from] ProfileError),
    #[error("portable profile output must be a JSON file")]
    InvalidProfileOutput,
    #[error("plan belongs to another device")]
    DeviceMismatch,
    #[error("implementation has changed since planning")]
    ImplementationMismatch,
    #[error("machine prestate has changed")]
    PrestateConflict,
    #[error("unsupported Skills Core prestate")]
    UnsupportedPrestate,
    #[error("foreign file conflicts with the requested restore: {0}")]
    ForeignConflict(String),
    #[error("offline package is unavailable: {0}")]
    PackageUnavailable(String),
    #[error("release changed after planning")]
    ReleaseChanged,
    #[error("final target verification failed")]
    VerificationFailed,
    #[error("operation metadata is missing or invalid")]
    InvalidMetadata,
    /// Retained for wire/API compatibility with early prototype clients.
    #[error("real project adapter is not integrated yet")]
    ProjectAdapterUnavailable,
    #[error("project projection failed: {0}")]
    Project(#[from] ProjectError),
    #[error("Skills Core failed: {0}")]
    Core(#[from] AppError),
    #[error("machine adapter failed: {0}")]
    Machine(#[from] MachineError),
    #[error("approval failed: {0}")]
    Approval(#[from] ApprovalError),
    #[error("transaction failed: {0}")]
    Transaction(#[from] TransactionError),
    #[error("legacy writer failed: {0}")]
    Legacy(#[from] LegacyError),
    #[error("release verification failed: {0}")]
    Release(#[from] ReleaseError),
    #[error("governance verification failed: {0}")]
    Governance(#[from] GovernanceError),
    #[error("operation registry rejected the request: {0}")]
    Registry(#[from] RegistryError),
    #[error("device state failed: {0}")]
    Device(#[from] DeviceError),
}

pub struct PlatformService {
    db: Arc<Database>,
    device_root: PathBuf,
    device: DeviceIdentity,
    legacy_mode: LegacyMode,
    legacy_runner: Option<Arc<dyn LegacyCommandRunner>>,
}

impl PlatformService {
    /// Constructing a service performs no filesystem writes. The caller supplies
    /// an already provisioned device identity; approve/apply lazily create their
    /// device-local grant/journal namespaces.
    pub fn new(db: Arc<Database>, device_root: PathBuf, device: DeviceIdentity) -> Self {
        Self {
            db,
            device_root,
            device,
            legacy_mode: LegacyMode::Production,
            legacy_runner: None,
        }
    }

    pub fn with_legacy_mode(mut self, mode: LegacyMode) -> Self {
        self.legacy_mode = mode;
        self
    }

    /// Inject a fixed-command runner for isolated production-adapter tests.
    /// Production callers keep the built-in system runner; no arbitrary command
    /// or shell text can be supplied through this interface.
    pub fn with_legacy_runner(mut self, runner: Arc<dyn LegacyCommandRunner>) -> Self {
        self.legacy_runner = Some(runner);
        self
    }

    pub fn export_profile(
        &self,
        frozen_catalog: Option<&FrozenCatalog>,
    ) -> Result<PortableProfile, ServiceError> {
        skills_core::export_portable_profile(&self.db, frozen_catalog).map_err(Into::into)
    }

    /// Export from the existing Skills ledger, selecting an explicitly supplied
    /// frozen catalog independently for each member that lacks its source.
    pub fn export_profile_with_catalogs(
        &self,
        frozen_catalogs: &[FrozenCatalog],
    ) -> Result<PortableProfile, ServiceError> {
        if frozen_catalogs.len() <= 1 {
            return self.export_profile(frozen_catalogs.first());
        }

        // skills_core's compatibility entry point accepts one optional catalog.
        // Use its public ledger projection and the same proof implementation for
        // the multi-catalog extension instead of adding a second state owner.
        let _guard = crate::services::skill::skill_state_read_guard();
        let state = skills_core::portable_state(&self.db)?;
        let library = crate::services::skill::SkillService::resolve_ssot_dir();
        let mut members = Vec::with_capacity(state.library.len());
        for entry in &state.library {
            let actual_proof = super::prove_path(&library.join(&entry.name))
                .map_err(|error| AppError::InvalidInput(format!("技能树证明失败: {error}")))?
                .digest;
            if entry
                .proof
                .as_deref()
                .is_some_and(|proof| proof != actual_proof.as_str())
            {
                return Err(
                    AppError::Conflict(format!("库副本已偏离安装时证明: {}", entry.name)).into(),
                );
            }
            members.push(SkillsStateMember {
                name: entry.name.clone(),
                provenance: entry.provenance.clone(),
                catalog_revision: entry.catalog_revision.clone(),
                digest: actual_proof,
                source: entry.source.clone(),
            });
        }
        let snapshot = SkillsStateSnapshot {
            catalog: super::profile::CatalogRef {
                repo: state.catalog_ref.repo,
                revision: state.catalog_ref.revision,
            },
            follow_catalog: state.follow_catalog,
            members,
        };
        super::profile::build_profile_with_catalogs(&snapshot, frozen_catalogs).map_err(Into::into)
    }

    /// Atomically publish the exact Core-built profile selected by the caller.
    /// The output path is the user's explicit export approval; device writes
    /// continue to require the separate plan/approve/apply flow.
    pub fn export_profile_to(
        &self,
        frozen_catalogs: &[FrozenCatalog],
        output: &Path,
    ) -> Result<PortableProfile, ServiceError> {
        if output.extension().and_then(|value| value.to_str()) != Some("json") {
            return Err(ServiceError::InvalidProfileOutput);
        }
        let profile = self.export_profile_with_catalogs(frozen_catalogs)?;
        let mut bytes = serde_json::to_vec_pretty(&profile).map_err(ProfileError::from)?;
        bytes.push(b'\n');
        write_private_atomic(output, &bytes)?;
        Ok(profile)
    }

    pub fn verify_release(
        root: &Path,
        envelope_path: &Path,
    ) -> Result<ReleaseReport, ServiceError> {
        release::verify(root, envelope_path).map_err(Into::into)
    }

    pub fn verify_governance(
        project_root: &Path,
        package_root: &Path,
    ) -> Result<VerifiedGovernance, ServiceError> {
        governance::verify(project_root, package_root).map_err(Into::into)
    }

    /// Read-only project doctor through the exact same real generator used by
    /// plan, apply and recovery verification.
    pub fn check_project(
        project_root: &Path,
        package_root: &Path,
    ) -> Result<ProjectReport, ServiceError> {
        project::check(project_root, package_root).map_err(Into::into)
    }

    /// Build a canonical local plan without creating any directory or state.
    pub fn plan(&self, request: PlanRequest) -> Result<ServicePlan, ServiceError> {
        OperationStore::open(&self.device_root).ensure_no_pending()?;
        let implementation_digest = implementation_digest()?;
        match request {
            PlanRequest::ProfileRestore {
                release_root,
                profile,
                agents,
            } => {
                let (packages, release_digest) = offline_packages(&release_root, &profile)?;
                drop(packages);
                let existing = skills_core::portable_state(&self.db)?;
                let mut selected: BTreeSet<String> = agents.into_iter().collect();
                selected.extend(existing.in_use_agents);
                let agents: Vec<String> = selected.into_iter().collect();
                let local_plan = machine::local_plan(&profile, &agents)?;
                let machine = machine::capture(&self.db, &local_plan)?;
                validate_profile_prestate(&self.db, &local_plan, &machine)?;
                let prestate = canonical_machine_prestate(&machine)?;
                let plan = ServicePlan {
                    schema: SERVICE_PLAN_SCHEMA.to_owned(),
                    device_id: self.device.as_str().to_owned(),
                    action: PROFILE_RESTORE.to_owned(),
                    prestate,
                    params: PlanParams::ProfileRestore {
                        release_root,
                        release_digest,
                        local_plan,
                    },
                    implementation_digest,
                };
                plan.validate_shape()?;
                Ok(plan)
            }
            PlanRequest::ProjectApply {
                project_root,
                package_root,
            } => {
                let (project_root, package_root) =
                    project::canonical_roots(&project_root, &package_root)?;
                let snapshot = project::capture_prestate_with_device(
                    &project_root,
                    &package_root,
                    Some(&self.device_root),
                )?;
                let prestate = CanonicalPrestate::new(vec![PrestateEntry::present(
                    "project-projection",
                    PrestateKind::Directory,
                    snapshot.digest()?,
                )])?;
                let plan = ServicePlan {
                    schema: SERVICE_PLAN_SCHEMA.to_owned(),
                    device_id: self.device.as_str().to_owned(),
                    action: PROJECT_APPLY.to_owned(),
                    prestate,
                    params: PlanParams::ProjectApply {
                        project_root,
                        package_root,
                    },
                    implementation_digest,
                };
                plan.validate_shape()?;
                Ok(plan)
            }
        }
    }

    /// Offline validation stage of `orchestrate_plan`: verifies release,
    /// governance/project lock, and profile JSON without opening a database or
    /// creating device state.
    pub fn prepare_orchestrated_plan(
        input: OrchestratedPlanInput,
    ) -> Result<PreparedOrchestratedPlan, OrchestratePlanError> {
        match input {
            OrchestratedPlanInput::ProfileRestore {
                release_root,
                expected_release,
                profile_path,
                expected_profile_digest,
                agents,
                expected_target_paths,
            } => {
                let release =
                    Self::verify_release(&release_root, &release_root.join("catalog/release.json"))
                        .map_err(|e| OrchestratePlanError::Service(Box::new(e)))?;
                if let Some((version, digest)) = expected_release {
                    if release.version != version || release.digest != digest {
                        return Err(OrchestratePlanError::ReleaseRefMismatch);
                    }
                }
                let bytes = fs::read(&profile_path)
                    .map_err(|_| OrchestratePlanError::ProfileUnavailable)?;
                let profile: PortableProfile = serde_json::from_slice(&bytes)
                    .map_err(|_| OrchestratePlanError::InvalidProfile)?;
                let profile_digest = profile
                    .digest()
                    .map_err(|_| OrchestratePlanError::InvalidProfile)?;
                if let Some(expected) = expected_profile_digest {
                    if profile_digest != expected {
                        return Err(OrchestratePlanError::ProfileRefMismatch);
                    }
                }
                Ok(PreparedOrchestratedPlan {
                    request: PlanRequest::ProfileRestore {
                        release_root,
                        profile,
                        agents,
                    },
                    release,
                    governance: None,
                    project_lock_digest: None,
                    profile_digest: Some(profile_digest),
                    expected_target_paths,
                })
            }
            OrchestratedPlanInput::ProjectApply {
                release_root,
                expected_release,
                governance_root,
                expected_governance,
                project_root,
            } => {
                let release =
                    Self::verify_release(&release_root, &release_root.join("catalog/release.json"))
                        .map_err(|e| OrchestratePlanError::Service(Box::new(e)))?;
                if let Some((version, digest)) = expected_release {
                    if release.version != version || release.digest != digest {
                        return Err(OrchestratePlanError::ReleaseRefMismatch);
                    }
                }
                let governance = Self::verify_governance(&project_root, &governance_root)
                    .map_err(|e| OrchestratePlanError::Service(Box::new(e)))?;
                if let Some((version, digest, contract, gitlink)) = expected_governance {
                    if governance.version() != version
                        || governance.digest() != digest
                        || governance::RELEASE_GENERATOR_CONTRACT != contract
                        || governance.legacy_gitlink().revision != gitlink
                    {
                        return Err(OrchestratePlanError::GovernanceRefMismatch);
                    }
                }
                let lock_path = {
                    let primary = project_root.join(governance::PROJECT_LOCK_PATH);
                    if primary.is_file() {
                        primary
                    } else {
                        project_root.join(governance::ALTERNATE_PROJECT_LOCK_PATH)
                    }
                };
                let lock_bytes = fs::read(&lock_path).map_err(|_| {
                    OrchestratePlanError::Service(Box::new(ServiceError::InvalidMetadata))
                })?;
                let project_lock_digest = sha256_hex(&lock_bytes);
                Ok(PreparedOrchestratedPlan {
                    request: PlanRequest::ProjectApply {
                        project_root,
                        package_root: governance_root,
                    },
                    release,
                    governance: Some(governance),
                    project_lock_digest: Some(project_lock_digest),
                    profile_digest: None,
                    expected_target_paths: BTreeMap::new(),
                })
            }
        }
    }

    /// Execute a prepared orchestrated plan against this device's database and state.
    pub fn execute_prepared_plan(
        &self,
        prepared: PreparedOrchestratedPlan,
    ) -> Result<OrchestratedPlan, OrchestratePlanError> {
        let plan = self
            .plan(prepared.request)
            .map_err(|e| OrchestratePlanError::Service(Box::new(e)))?;
        if !prepared.expected_target_paths.is_empty() {
            if let PlanParams::ProfileRestore { local_plan, .. } = &plan.params {
                let actual: BTreeMap<_, _> = local_plan
                    .targets
                    .iter()
                    .map(|target| (target.agent.clone(), PathBuf::from(&target.path)))
                    .collect();
                if !prepared
                    .expected_target_paths
                    .iter()
                    .all(|(agent, path)| actual.get(agent) == Some(path))
                {
                    return Err(OrchestratePlanError::TargetPathNotAdapterOwned);
                }
            }
        }
        let plan_digest = plan
            .digest()
            .map_err(|e| OrchestratePlanError::Service(Box::new(e)))?;
        Ok(OrchestratedPlan {
            plan,
            plan_digest,
            release: prepared.release,
            governance: prepared.governance,
            project_lock_digest: prepared.project_lock_digest,
            profile_digest: prepared.profile_digest,
        })
    }

    /// Single shared plan-orchestration entrypoint for CLI and Tauri.
    /// `ProfileRestore` binds only release + profile (never governance/project);
    /// `ProjectApply` verifies governance + computes the real project lock digest.
    pub fn orchestrate_plan(
        &self,
        input: OrchestratedPlanInput,
    ) -> Result<OrchestratedPlan, OrchestratePlanError> {
        let prepared = Self::prepare_orchestrated_plan(input)?;
        self.execute_prepared_plan(prepared)
    }

    /// Issue a device-local grant only for this machine's exact plan.
    pub fn approve(&self, plan: &ServicePlan) -> Result<Grant, ServiceError> {
        self.validate_local_plan(plan)?;
        OperationStore::open(&self.device_root).ensure_no_pending()?;
        GrantStore::new(&self.device_root, &self.device)?
            .issue(&self.binding(plan)?)
            .map_err(Into::into)
    }

    /// Issue a grant with an explicitly bounded lifetime for short-lived UI or
    /// automation flows. The GrantStore rejects zero and over-long lifetimes.
    pub fn approve_with_ttl(
        &self,
        plan: &ServicePlan,
        ttl: Duration,
    ) -> Result<Grant, ServiceError> {
        self.validate_local_plan(plan)?;
        OperationStore::open(&self.device_root).ensure_no_pending()?;
        GrantStore::new(&self.device_root, &self.device)?
            .issue_for(&self.binding(plan)?, ttl)
            .map_err(Into::into)
    }

    /// The only normal service write entry point.
    pub fn apply(&self, plan: &ServicePlan, grant: &Grant) -> Result<ApplyReport, ServiceError> {
        let locks = LockSet::acquire(vec![ProcessLock::new(
            self.device_root.join("locks/platform.lock"),
            LockRole::Desktop,
        )])?;
        let operations = OperationStore::new(&self.device_root)?;
        operations.ensure_no_pending()?;
        self.validate_local_plan(plan)?;
        let operation_id = random_token();
        let binding = self.binding(plan)?;
        match &plan.params {
            PlanParams::ProfileRestore {
                release_root,
                release_digest,
                local_plan,
            } => self.apply_profile(
                plan,
                local_plan,
                release_root,
                release_digest,
                grant,
                &binding,
                operation_id,
                &locks,
                &operations,
            ),
            PlanParams::ProjectApply {
                project_root,
                package_root,
            } => self.apply_project(
                plan,
                project_root,
                package_root,
                grant,
                &binding,
                operation_id,
                &locks,
                &operations,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_profile(
        &self,
        plan: &ServicePlan,
        local_plan: &PortablePlan,
        release_root: &Path,
        release_digest: &str,
        grant: &Grant,
        binding: &GrantBinding,
        operation_id: String,
        locks: &LockSet,
        operations: &OperationStore,
    ) -> Result<ApplyReport, ServiceError> {
        let (packages, current_release_digest) =
            offline_packages(release_root, &local_plan.profile)?;
        if current_release_digest != release_digest {
            return Err(ServiceError::ReleaseChanged);
        }
        let current = machine::capture(&self.db, local_plan)?;
        let grants = GrantStore::new(&self.device_root, &self.device)?;
        if machine::profile_matches(&self.db, local_plan)? {
            // Consuming before returning makes an old grant replay fail closed,
            // while a fresh approval of an already committed profile is a no-op.
            grants.consume(grant, binding, &operation_id)?;
            return Ok(ApplyReport {
                operation_id,
                plan_digest: plan.digest()?,
                outcome: ApplyOutcome::NoOp,
            });
        }
        let current_canonical = canonical_machine_prestate(&current)?;
        if current_canonical.digest != plan.prestate.digest {
            return Err(ServiceError::PrestateConflict);
        }
        validate_profile_prestate(&self.db, local_plan, &current)?;
        // Read-only scoped preflight lets unknown or un-quiesceable writers
        // fail before consuming a grant or opening a pending operation.
        self.legacy_registry()
            .preflight(LegacyScope::ProfileRestore)?;

        let backup_bytes =
            serde_json::to_vec(&current).map_err(|_| ServiceError::InvalidMetadata)?;
        // The nonce tombstone is durable before the privately staged metadata,
        // backup, journal, legacy quiescence, or any real machine write. The
        // operation name is atomically published only with a complete envelope.
        let consumed = grants.consume(grant, binding, &operation_id)?;
        let mut operation = self.begin_recovery_operation(
            operations,
            locks,
            &consumed,
            plan,
            binding,
            &operation_id,
            "machine-prestate.json",
            &backup_bytes,
        )?;
        super::transaction::test_failpoint("journal_staging");
        let evidence = match self
            .legacy_registry()
            .discover_quiesce_verify_for(LegacyScope::ProfileRestore, locks)
        {
            Ok(writers) => writers.evidence,
            Err(error) => {
                operation.block("legacy_writer_not_stopped")?;
                return Err(ServiceError::Legacy(error));
            }
        };
        self.persist_evidence(&operation, &evidence)?;

        if let Err(error) = skills_core::restore_portable_profile(&self.db, local_plan, &packages) {
            self.rollback_ordinary(&mut operation, local_plan, &current)?;
            return Err(ServiceError::Core(error));
        }
        let artifacts = profile_artifacts(local_plan)?;
        operation.external_writes_complete(artifacts)?;
        super::transaction::test_failpoint("profile_db_committed");
        if !machine::profile_matches(&self.db, local_plan)? {
            self.rollback_ordinary(&mut operation, local_plan, &current)?;
            return Err(ServiceError::VerificationFailed);
        }
        operation.mark_verified()?;
        operation.cleanup()?;
        Ok(ApplyReport {
            operation_id,
            plan_digest: plan.digest()?,
            outcome: ApplyOutcome::Applied,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_project(
        &self,
        plan: &ServicePlan,
        project_root: &Path,
        package_root: &Path,
        grant: &Grant,
        binding: &GrantBinding,
        operation_id: String,
        locks: &LockSet,
        operations: &OperationStore,
    ) -> Result<ApplyReport, ServiceError> {
        let grants = GrantStore::new(&self.device_root, &self.device)?;
        if project::check_with_device(project_root, package_root, Some(&self.device_root)).is_ok() {
            grants.consume(grant, binding, &operation_id)?;
            return Ok(ApplyReport {
                operation_id,
                plan_digest: plan.digest()?,
                outcome: ApplyOutcome::NoOp,
            });
        }
        let current = project::capture_prestate_with_device(
            project_root,
            package_root,
            Some(&self.device_root),
        )?;
        let current_canonical = canonical_project_prestate(&current)?;
        if current_canonical.digest != plan.prestate.digest {
            return Err(ServiceError::PrestateConflict);
        }
        self.legacy_registry()
            .preflight(LegacyScope::ProjectApply)?;
        let backup_bytes =
            serde_json::to_vec(&current).map_err(|_| ServiceError::InvalidMetadata)?;
        let consumed = grants.consume(grant, binding, &operation_id)?;
        let mut operation = self.begin_recovery_operation(
            operations,
            locks,
            &consumed,
            plan,
            binding,
            &operation_id,
            "project-prestate.json",
            &backup_bytes,
        )?;
        let evidence = match self
            .legacy_registry()
            .discover_quiesce_verify_for(LegacyScope::ProjectApply, locks)
        {
            Ok(writers) => writers.evidence,
            Err(error) => {
                operation.block("legacy_writer_not_stopped")?;
                return Err(ServiceError::Legacy(error));
            }
        };
        self.persist_evidence(&operation, &evidence)?;
        if let Err(error) = project::apply_approved_with_device(
            project_root,
            package_root,
            &current,
            Some(&self.device_root),
        ) {
            self.rollback_project_ordinary(&mut operation, project_root, &current)?;
            return Err(ServiceError::Project(error));
        }
        let artifacts = project::committed_output_paths(project_root, package_root)?
            .into_iter()
            .map(Artifact::capture)
            .collect::<Result<Vec<_>, _>>()?;
        operation.external_writes_complete(artifacts)?;
        super::transaction::test_failpoint("project_writes_committed");
        match current.matches_after_with_device(project_root, package_root, Some(&self.device_root))
        {
            Ok(true) => {}
            Ok(false) => {
                self.rollback_project_ordinary(&mut operation, project_root, &current)?;
                return Err(ServiceError::VerificationFailed);
            }
            Err(error) => {
                self.rollback_project_ordinary(&mut operation, project_root, &current)?;
                return Err(ServiceError::Project(error));
            }
        }
        operation.mark_verified()?;
        operation.cleanup()?;
        Ok(ApplyReport {
            operation_id,
            plan_digest: plan.digest()?,
            outcome: ApplyOutcome::Applied,
        })
    }

    fn rollback_project_ordinary(
        &self,
        operation: &mut super::transaction::Operation,
        project_root: &Path,
        original: &project::ProjectPrestate,
    ) -> Result<(), ServiceError> {
        operation.rollback(
            |_| {
                if original
                    .matches_before(project_root)
                    .map_err(|_| TransactionError::Handler("project_prestate"))?
                {
                    return Ok(());
                }
                project::restore_prestate_with_device(
                    project_root,
                    original,
                    Some(&self.device_root),
                )
                .map(|_| ())
                .map_err(|_| TransactionError::Handler("project_rollback"))
            },
            |_| {
                if original
                    .matches_before(project_root)
                    .map_err(|_| TransactionError::Handler("project_prestate"))?
                {
                    Ok(())
                } else {
                    Err(TransactionError::ArtifactChanged)
                }
            },
        )?;
        operation.cleanup()?;
        Ok(())
    }

    fn rollback_ordinary(
        &self,
        operation: &mut super::transaction::Operation,
        local_plan: &PortablePlan,
        original: &MachinePrestate,
    ) -> Result<(), ServiceError> {
        operation.rollback(
            |_| {
                let now = machine::capture(&self.db, local_plan)
                    .map_err(|_| TransactionError::Handler("machine_capture"))?;
                if now
                    .digest()
                    .map_err(|_| TransactionError::Handler("machine_prestate"))?
                    == original
                        .digest()
                        .map_err(|_| TransactionError::Handler("machine_prestate"))?
                {
                    return Ok(());
                }
                skills_core::rollback_portable_profile(
                    &self.db,
                    local_plan,
                    &original.rollback_layout(),
                    &original.core_state,
                )
                .map_err(|_| TransactionError::Handler("core_profile_rollback"))
            },
            |_| {
                let now = machine::capture(&self.db, local_plan)
                    .map_err(|_| TransactionError::Handler("machine_capture"))?;
                if now
                    .digest()
                    .map_err(|_| TransactionError::Handler("machine_prestate"))?
                    == original
                        .digest()
                        .map_err(|_| TransactionError::Handler("machine_prestate"))?
                {
                    Ok(())
                } else {
                    Err(TransactionError::ArtifactChanged)
                }
            },
        )?;
        operation.cleanup()?;
        Ok(())
    }

    /// Read-only pending-operation preview. No grant, journal or directory is
    /// created and no roll-forward/rollback handler is run.
    pub fn recover_preview(&self, operation_id: &str) -> Result<RecoveryPreview, ServiceError> {
        let recovery = OperationStore::open(&self.device_root).recover_plan(operation_id)?;
        let plan = self.read_metadata_plan(operation_id)?;
        if self.binding(&plan)? != recovery.operation.binding {
            return Err(ServiceError::InvalidMetadata);
        }
        Ok(RecoveryPreview { recovery, plan })
    }

    pub fn recovery_digest(
        plan: &RecoveryPlan,
        direction: RecoveryDirection,
    ) -> Result<String, ServiceError> {
        Ok(OperationStore::recovery_digest(
            plan,
            direction,
            &implementation_digest()?,
        )?)
    }
    fn checked_recovery_binding(
        plan: &RecoveryPlan,
        direction: RecoveryDirection,
        expected: &str,
    ) -> Result<GrantBinding, ServiceError> {
        let implementation = implementation_digest()?;
        if OperationStore::recovery_digest(plan, direction, &implementation)? != expected {
            return Err(TransactionError::GrantMismatch.into());
        }
        Ok(OperationStore::recovery_binding(
            plan,
            direction,
            &implementation,
        )?)
    }

    pub fn approve_recovery(
        &self,
        operation_id: &str,
        direction: RecoveryDirection,
        expected_digest: &str,
    ) -> Result<Grant, ServiceError> {
        let _locks = LockSet::acquire(vec![ProcessLock::new(
            self.device_root.join("locks/platform.lock"),
            LockRole::Recovery,
        )])?;
        let recovery = self.recover_preview(operation_id)?.recovery;
        let binding = Self::checked_recovery_binding(&recovery, direction, expected_digest)?;
        if binding.device_id() != self.device.as_str() {
            return Err(ServiceError::DeviceMismatch);
        }
        GrantStore::new(&self.device_root, &self.device)?
            .issue(&binding)
            .map_err(Into::into)
    }

    pub fn recover_apply(
        &self,
        operation_id: &str,
        direction: RecoveryDirection,
        expected_digest: &str,
        grant: &Grant,
    ) -> Result<RecoveryPlan, ServiceError> {
        let locks = LockSet::acquire(vec![ProcessLock::new(
            self.device_root.join("locks/platform.lock"),
            LockRole::Recovery,
        )])?;
        let operations = OperationStore::new(&self.device_root)?;
        let recovery = operations.recover_plan(operation_id)?;
        let binding = Self::checked_recovery_binding(&recovery, direction, expected_digest)?;
        let service_plan = self.read_metadata_plan(operation_id)?;
        self.validate_local_plan(&service_plan)?;
        if self.binding(&service_plan)? != recovery.operation.binding {
            return Err(ServiceError::InvalidMetadata);
        }
        let legacy_scope = match &service_plan.params {
            PlanParams::ProfileRestore { .. } => LegacyScope::ProfileRestore,
            PlanParams::ProjectApply { .. } => LegacyScope::ProjectApply,
        };
        // Read-only scoped preflight before consuming the recovery grant.
        self.legacy_registry().preflight(legacy_scope)?;
        let consumed = GrantStore::new(&self.device_root, &self.device)?.consume(
            grant,
            &binding,
            operation_id,
        )?;
        // Recovery is also a write path. Revalidate every scoped writer after
        // consuming the direction-bound grant; failure leaves the original
        // pending journal intact and never resumes an old writer.
        let evidence = self
            .legacy_registry()
            .discover_quiesce_verify_for(legacy_scope, &locks)?
            .evidence;
        write_private_atomic(
            &self
                .device_root
                .join("operations")
                .join(operation_id)
                .join("legacy-evidence.json"),
            &serde_json::to_vec(&evidence).map_err(|_| ServiceError::InvalidMetadata)?,
        )?;
        let result = match &service_plan.params {
            PlanParams::ProfileRestore {
                release_root,
                release_digest,
                local_plan,
            } => self.recover_profile(
                operation_id,
                direction,
                &locks,
                &operations,
                &consumed,
                &recovery.operation,
                &service_plan,
                release_root,
                release_digest,
                local_plan,
            )?,
            PlanParams::ProjectApply {
                project_root,
                package_root,
            } => self.recover_project(
                ProjectRecoveryRequest {
                    operation_id,
                    direction,
                    service_plan: &service_plan,
                    paths: ProjectRecoveryPaths {
                        project_root,
                        package_root,
                    },
                },
                &locks,
                &operations,
                &consumed,
                &recovery.operation,
            )?,
        };
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn recover_profile(
        &self,
        operation_id: &str,
        direction: RecoveryDirection,
        locks: &LockSet,
        operations: &OperationStore,
        consumed: &ConsumedGrant,
        manifest: &OperationManifest,
        service_plan: &ServicePlan,
        release_root: &Path,
        release_digest: &str,
        local_plan: &PortablePlan,
    ) -> Result<RecoveryPlan, ServiceError> {
        let original_machine = self.read_machine_backup(manifest, service_plan)?;
        let (packages, actual_release) = offline_packages(release_root, &local_plan.profile)?;
        if actual_release != release_digest {
            return Err(ServiceError::ReleaseChanged);
        }
        let original = service_plan.prestate.clone();
        let db = Arc::clone(&self.db);
        let execute_plan = local_plan.clone();
        let execute_original = original.clone();
        let execute_layout = original_machine.rollback_layout();
        let execute_previous = original_machine.core_state.clone();
        let verify_db = Arc::clone(&self.db);
        let verify_plan = local_plan.clone();
        let verify_original = original.clone();
        let result = operations.recover(
            locks,
            consumed,
            direction,
            move |_| {
                let current = machine::capture(&db, &execute_plan)
                    .map_err(|_| TransactionError::Handler("machine_capture"))?;
                let at_prestate = canonical_machine_prestate(&current)
                    .map_err(|_| TransactionError::Handler("machine_prestate"))?
                    .digest
                    == execute_original.digest;
                match direction {
                    RecoveryDirection::Rollback if at_prestate => Ok(()),
                    RecoveryDirection::Rollback => skills_core::rollback_portable_profile(
                        &db,
                        &execute_plan,
                        &execute_layout,
                        &execute_previous,
                    )
                    .map_err(|_| TransactionError::Handler("core_profile_rollback")),
                    RecoveryDirection::RollForward
                        if machine::profile_matches(&db, &execute_plan)
                            .map_err(|_| TransactionError::Handler("machine_verify"))? =>
                    {
                        Ok(())
                    }
                    RecoveryDirection::RollForward if at_prestate => {
                        skills_core::restore_portable_profile(&db, &execute_plan, &packages)
                            .map_err(|_| TransactionError::Handler("core_profile_restore"))
                    }
                    RecoveryDirection::RollForward => Err(TransactionError::Handler(
                        "partial_profile_requires_rollback",
                    )),
                }
            },
            move |_| match direction {
                RecoveryDirection::Rollback => {
                    let current = machine::capture(&verify_db, &verify_plan)
                        .map_err(|_| TransactionError::Handler("machine_capture"))?;
                    if canonical_machine_prestate(&current)
                        .map_err(|_| TransactionError::Handler("machine_prestate"))?
                        .digest
                        == verify_original.digest
                    {
                        Ok(())
                    } else {
                        Err(TransactionError::ArtifactChanged)
                    }
                }
                RecoveryDirection::RollForward => {
                    if machine::profile_matches(&verify_db, &verify_plan)
                        .map_err(|_| TransactionError::Handler("machine_verify"))?
                    {
                        Ok(())
                    } else {
                        Err(TransactionError::ArtifactChanged)
                    }
                }
            },
        )?;
        operations.cleanup_verified(operation_id)?;
        Ok(result)
    }

    fn recover_project(
        &self,
        request: ProjectRecoveryRequest<'_>,
        locks: &LockSet,
        operations: &OperationStore,
        consumed: &ConsumedGrant,
        manifest: &OperationManifest,
    ) -> Result<RecoveryPlan, ServiceError> {
        let ProjectRecoveryRequest {
            operation_id,
            direction,
            service_plan,
            paths,
        } = request;
        let ProjectRecoveryPaths {
            project_root,
            package_root,
        } = paths;
        let snapshot = self.read_project_backup(manifest, service_plan)?;
        let execute_root = project_root.to_path_buf();
        let execute_package = package_root.to_path_buf();
        let execute_snapshot = snapshot.clone();
        let verify_root = project_root.to_path_buf();
        let verify_package = package_root.to_path_buf();
        let verify_snapshot = snapshot.clone();
        let execute_device = self.device_root.clone();
        let verify_device = self.device_root.clone();
        let result = operations.recover(
            locks,
            consumed,
            direction,
            move |_| {
                let at_prestate = execute_snapshot
                    .matches_before(&execute_root)
                    .map_err(|_| TransactionError::Handler("project_prestate"))?;
                let complete = match direction {
                    RecoveryDirection::Rollback => false,
                    RecoveryDirection::RollForward => execute_snapshot
                        .matches_after_with_device(
                            &execute_root,
                            &execute_package,
                            Some(&execute_device),
                        )
                        .map_err(|_| TransactionError::Handler("project_verify"))?,
                };
                match direction {
                    RecoveryDirection::Rollback if at_prestate => Ok(()),
                    RecoveryDirection::Rollback => project::restore_prestate_with_device(
                        &execute_root,
                        &execute_snapshot,
                        Some(&execute_device),
                    )
                    .map(|_| ())
                    .map_err(|_| TransactionError::Handler("project_rollback")),
                    RecoveryDirection::RollForward if complete => Ok(()),
                    RecoveryDirection::RollForward if at_prestate => {
                        project::apply_approved_with_device(
                            &execute_root,
                            &execute_package,
                            &execute_snapshot,
                            Some(&execute_device),
                        )
                        .map(|_| ())
                        .map_err(|_| TransactionError::Handler("project_apply"))
                    }
                    RecoveryDirection::RollForward => Err(TransactionError::Handler(
                        "partial_project_requires_rollback",
                    )),
                }
            },
            move |_| match direction {
                RecoveryDirection::Rollback => {
                    if verify_snapshot
                        .matches_before(&verify_root)
                        .map_err(|_| TransactionError::Handler("project_prestate"))?
                    {
                        Ok(())
                    } else {
                        Err(TransactionError::ArtifactChanged)
                    }
                }
                RecoveryDirection::RollForward => {
                    if verify_snapshot
                        .matches_after_with_device(
                            &verify_root,
                            &verify_package,
                            Some(&verify_device),
                        )
                        .map_err(|_| TransactionError::Handler("project_verify"))?
                    {
                        Ok(())
                    } else {
                        Err(TransactionError::ArtifactChanged)
                    }
                }
            },
        )?;
        operations.cleanup_verified(operation_id)?;
        Ok(result)
    }

    pub fn doctor(&self) -> Result<PlatformDoctorReport, ServiceError> {
        // Pending recovery is an independent result. A broken Skills projection
        // or ledger must not hide the operation the frontend needs to recover.
        let pending_operations = OperationStore::open(&self.device_root).pending_operations()?;
        let mut legacy_writer_errors = Vec::new();
        let discovered_legacy_writers = match self.legacy_registry().discover() {
            Ok(writers) => writers,
            Err(error) => {
                legacy_writer_errors.push(error.to_string());
                Vec::new()
            }
        };
        let mut integrity_errors = Vec::new();
        let skills = match skills_core::doctor(&self.db) {
            Ok(report) => report,
            Err(error) => {
                integrity_errors.push(format!("skills_doctor:{error}"));
                unavailable_skills_doctor()
            }
        };
        integrity_errors.extend(self.integrity_errors());
        Ok(PlatformDoctorReport {
            skills,
            pending_operations,
            discovered_legacy_writers,
            legacy_writer_errors,
            integrity_errors,
            operations: operations::REGISTRY.to_vec(),
        })
    }

    fn integrity_errors(&self) -> Vec<String> {
        let state = match skills_core::portable_state(&self.db) {
            Ok(state) => state,
            Err(error) => return vec![format!("skills_state:{error}")],
        };
        let library = crate::services::skill::SkillService::resolve_ssot_dir();
        let mut errors = Vec::new();
        for entry in &state.library {
            let dir = library.join(&entry.name);
            match super::prove_path(&dir) {
                Ok(proof) => {
                    let Some(expected) = &entry.proof else {
                        errors.push(format!("proof_missing:{}", entry.name));
                        continue;
                    };
                    if &proof.digest != expected {
                        errors.push(format!("proof_mismatch:{}", entry.name));
                    }
                }
                Err(error) => errors.push(format!("proof_unavailable:{}:{error}", entry.name)),
            }
            for agent in &state.in_use_agents {
                let link = match skills_core::AgentToken::parse(agent)
                    .and_then(|token| token.projection_root())
                {
                    Ok(root) => root.join(&entry.name),
                    Err(error) => {
                        errors.push(format!("projection_unavailable:{agent}:{error}"));
                        continue;
                    }
                };
                if fs::read_link(&link).ok().as_ref() != Some(&dir) {
                    errors.push(format!("projection_mismatch:{agent}/{}", entry.name));
                }
            }
        }
        if state.is_open() {
            let marker = skills_core::marker_path();
            match fs::read(&marker) {
                Ok(bytes) => {
                    let marker: serde_json::Value = match serde_json::from_slice(&bytes) {
                        Ok(marker) => marker,
                        Err(_) => {
                            errors.push("marker_invalid".to_owned());
                            return errors;
                        }
                    };
                    if marker["owner"] != serde_json::json!("cc-switch")
                        || marker["catalog_ref"]["repo"]
                            != serde_json::json!(state.catalog_ref.repo)
                        || marker["catalog_ref"]["revision"]
                            != serde_json::json!(state.catalog_ref.revision)
                        || marker["in_use_agents"] != serde_json::json!(state.in_use_agents)
                        || marker["follow_catalog"] != serde_json::json!(state.follow_catalog)
                    {
                        errors.push("marker_mismatch".to_owned());
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    errors.push("marker_missing".to_owned());
                }
                Err(error) => errors.push(format!("marker_unavailable:{error}")),
            }
        }
        errors
    }

    fn validate_local_plan(&self, plan: &ServicePlan) -> Result<(), ServiceError> {
        plan.validate_shape()?;
        if plan.device_id != self.device.as_str() {
            return Err(ServiceError::DeviceMismatch);
        }
        if plan.implementation_digest != implementation_digest()? {
            return Err(ServiceError::ImplementationMismatch);
        }
        Ok(())
    }

    fn binding(&self, plan: &ServicePlan) -> Result<GrantBinding, ServiceError> {
        let params = serde_json::to_value(&plan.params).map_err(|_| ServiceError::InvalidPlan)?;
        GrantBinding::new(
            &self.device,
            plan.action.clone(),
            plan.prestate.digest.clone(),
            &params,
            plan.implementation_digest.clone(),
        )
        .map_err(Into::into)
    }

    fn legacy_registry(&self) -> LegacyWriterRegistry {
        match self.legacy_mode {
            LegacyMode::Production => match &self.legacy_runner {
                Some(runner) => LegacyWriterRegistry::production_with_runner(
                    &self.device_root,
                    Arc::clone(runner),
                ),
                None => LegacyWriterRegistry::production(&self.device_root),
            },
            #[cfg(any(test, feature = "test-hooks"))]
            LegacyMode::IsolatedFixture => LegacyWriterRegistry::fixture(&self.device_root),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn begin_recovery_operation(
        &self,
        operations: &OperationStore,
        locks: &LockSet,
        consumed: &ConsumedGrant,
        plan: &ServicePlan,
        binding: &GrantBinding,
        operation_id: &str,
        backup_name: &'static str,
        backup_bytes: &[u8],
    ) -> Result<super::transaction::Operation, ServiceError> {
        let plan_bytes = serde_json::to_vec(plan).map_err(|_| ServiceError::InvalidMetadata)?;
        let evidence_bytes = serde_json::to_vec(&Vec::<StoppedEvidence>::new())
            .map_err(|_| ServiceError::InvalidMetadata)?;
        let operation = operations.begin_with_backups(
            locks,
            consumed,
            OperationSpec {
                operation_id: operation_id.to_owned(),
                action: plan.action.clone(),
                prestate: plan.prestate.clone(),
                params_digest: binding.params_digest().to_owned(),
                implementation_digest: plan.implementation_digest.clone(),
            },
            |root| {
                write_private_atomic(&root.join("service-plan.json"), &plan_bytes)?;
                write_private_atomic(&root.join("legacy-evidence.json"), &evidence_bytes)?;
                super::transaction::test_failpoint("begin_service_plan_durable");
                if super::transaction::test_error("begin_backup_write") {
                    return Err(TransactionError::Handler("begin_backup_write"));
                }
                let backup_path = root.join("backups").join(backup_name);
                write_private_atomic(&backup_path, backup_bytes)?;
                super::transaction::test_failpoint(match backup_name {
                    "machine-prestate.json" => "begin_machine_backup_durable",
                    "project-prestate.json" => "begin_project_backup_durable",
                    _ => "begin_backup_durable",
                });
                Ok(ArtifactManifest {
                    artifacts: vec![Artifact::capture(backup_path)?],
                })
            },
        )?;
        Ok(operation)
    }

    fn persist_evidence(
        &self,
        operation: &super::transaction::Operation,
        evidence: &[StoppedEvidence],
    ) -> Result<(), ServiceError> {
        let root = operation
            .staging_dir()
            .parent()
            .ok_or(ServiceError::InvalidMetadata)?
            .to_path_buf();
        write_private_atomic(
            &root.join("legacy-evidence.json"),
            &serde_json::to_vec(evidence).map_err(|_| ServiceError::InvalidMetadata)?,
        )?;
        Ok(())
    }

    fn read_metadata_plan(&self, operation_id: &str) -> Result<ServicePlan, ServiceError> {
        if uuid::Uuid::parse_str(operation_id).is_err() {
            return Err(ServiceError::InvalidMetadata);
        }
        let bytes = fs::read(
            self.device_root
                .join("operations")
                .join(operation_id)
                .join("service-plan.json"),
        )?;
        serde_json::from_slice(&bytes).map_err(|_| ServiceError::InvalidMetadata)
    }

    fn read_machine_backup(
        &self,
        manifest: &OperationManifest,
        service_plan: &ServicePlan,
    ) -> Result<MachinePrestate, ServiceError> {
        let bytes = OperationStore::open(&self.device_root)
            .read_authenticated_backup(manifest, "machine-prestate.json")?;
        // Deserialize only the exact byte buffer whose open-handle proof matched
        // the grant-bound journal. Never authenticate A and then reopen B.
        let snapshot: MachinePrestate =
            serde_json::from_slice(&bytes).map_err(|_| ServiceError::InvalidMetadata)?;
        if canonical_machine_prestate(&snapshot)?.digest != service_plan.prestate.digest {
            return Err(ServiceError::PrestateConflict);
        }
        Ok(snapshot)
    }

    fn read_project_backup(
        &self,
        manifest: &OperationManifest,
        service_plan: &ServicePlan,
    ) -> Result<project::ProjectPrestate, ServiceError> {
        let bytes = OperationStore::open(&self.device_root)
            .read_authenticated_backup(manifest, "project-prestate.json")?;
        let snapshot: project::ProjectPrestate =
            serde_json::from_slice(&bytes).map_err(|_| ServiceError::InvalidMetadata)?;
        if canonical_project_prestate(&snapshot)?.digest != service_plan.prestate.digest {
            return Err(ServiceError::PrestateConflict);
        }
        Ok(snapshot)
    }
}

fn unavailable_skills_doctor() -> SkillsDoctorReport {
    SkillsDoctorReport {
        schema: 1,
        open: false,
        follow_catalog: true,
        catalog_ref: skills_core::CatalogRef {
            repo: skills_core::DEFAULT_CATALOG_REPO.to_owned(),
            revision: "unavailable".to_owned(),
        },
        in_use_agents: Vec::new(),
        library: Vec::new(),
        projections: Vec::new(),
        foreign: Vec::new(),
        broken: Vec::new(),
        duplicate: Vec::new(),
        legacy_writers_stopped: Vec::new(),
        reload: Vec::new(),
    }
}

pub fn implementation_digest() -> Result<String, ServiceError> {
    let executable = std::env::current_exe()?;
    let mut file = fs::File::open(executable)?;
    let mut hasher = Sha256::new();
    hasher.update(b"cc-switch-platform-implementation-v1\0");
    hasher.update((IMPLEMENTATION_CONTRACT.len() as u64).to_le_bytes());
    hasher.update(IMPLEMENTATION_CONTRACT.as_bytes());
    let registry = canonical_json(&operations::REGISTRY).map_err(|_| ServiceError::InvalidPlan)?;
    hasher.update((registry.len() as u64).to_le_bytes());
    hasher.update(registry);
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn canonical_machine_prestate(
    machine: &MachinePrestate,
) -> Result<CanonicalPrestate, ServiceError> {
    CanonicalPrestate::new(vec![PrestateEntry::present(
        "skills-core-machine",
        PrestateKind::DatabaseSnapshot,
        machine.digest()?,
    )])
    .map_err(Into::into)
}

fn canonical_project_prestate(
    project: &project::ProjectPrestate,
) -> Result<CanonicalPrestate, ServiceError> {
    CanonicalPrestate::new(vec![PrestateEntry::present(
        "project-projection",
        PrestateKind::Directory,
        project.digest()?,
    )])
    .map_err(Into::into)
}

fn validate_profile_prestate(
    db: &Database,
    plan: &PortablePlan,
    machine: &MachinePrestate,
) -> Result<(), ServiceError> {
    if machine.core_empty {
        for member in &plan.profile.members {
            if machine
                .library_root
                .join(&member.name)
                .symlink_metadata()
                .is_ok()
            {
                return Err(ServiceError::ForeignConflict(format!(
                    "library/{}",
                    member.name
                )));
            }
            for projection in &machine.projections {
                if projection.root.is_symlink()
                    || projection
                        .root
                        .join(&member.name)
                        .symlink_metadata()
                        .is_ok()
                {
                    return Err(ServiceError::ForeignConflict(format!(
                        "{}/{}",
                        projection.agent, member.name
                    )));
                }
            }
        }
    }
    // The Core owns the non-empty merge matrix: retained entries/projections
    // must be clean, same-name profile members must have exact identity/proof,
    // and every new target must be unoccupied.
    skills_core::validate_portable_profile_restore(db, plan).map_err(ServiceError::Core)
}

fn offline_packages(
    release_root: &Path,
    profile: &PortableProfile,
) -> Result<(BTreeMap<String, PathBuf>, String), ServiceError> {
    profile
        .validate()
        .map_err(|error| ServiceError::InvalidPlanDetail(error.to_string()))?;
    let envelope =
        release::verify_envelope(release_root, &release_root.join("catalog/release.json"))?;
    let provenance: SelfSourceProvenance =
        serde_json::from_slice(&fs::read(release_root.join("catalog/provenance.json"))?)
            .map_err(|_| ServiceError::ReleaseChanged)?;
    let mut packages = BTreeMap::new();
    for member in &profile.members {
        if member.source.kind != SourceKind::Self_ {
            return Err(ServiceError::PackageUnavailable(member.name.clone()));
        }
        let package = envelope
            .catalog
            .self_packages
            .iter()
            .find(|package| package.name == member.name)
            .ok_or_else(|| ServiceError::PackageUnavailable(member.name.clone()))?;
        let package_prefix = format!("{}/", package.path);
        let mut records = provenance.files.iter().filter(|record| {
            record.destination == package.path || record.destination.starts_with(&package_prefix)
        });
        let first = records
            .next()
            .ok_or_else(|| ServiceError::PackageUnavailable(member.name.clone()))?;
        let source_revision = first.revision.clone();
        if first.repository != "agent-skills"
            || records.any(|record| {
                record.repository != first.repository || record.revision != source_revision
            })
            || member.source.repo != skills_core::DEFAULT_CATALOG_REPO
            || member.source.revision != source_revision
            || member.catalog_revision != source_revision
            || package.proof.digest != member.digest
            || package.path.strip_prefix("catalog/") != Some(member.source.path.as_str())
        {
            return Err(ServiceError::PackageUnavailable(member.name.clone()));
        }
        packages.insert(member.name.clone(), release_root.join(&package.path));
    }
    Ok((packages, envelope.digest))
}

fn profile_artifacts(plan: &PortablePlan) -> Result<Vec<Artifact>, ServiceError> {
    let library = crate::services::skill::SkillService::resolve_ssot_dir();
    let mut artifacts = Vec::new();
    for member in &plan.profile.members {
        artifacts.push(Artifact::capture(library.join(&member.name))?);
        for target in &plan.targets {
            artifacts.push(Artifact::capture(
                PathBuf::from(&target.path).join(&member.name),
            )?);
        }
    }
    artifacts.push(Artifact::capture(skills_core::marker_path())?);
    Ok(artifacts)
}
