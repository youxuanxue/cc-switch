//! Thin Tauri DTO adapter over the production PlatformService.
//!
//! The frontend selects local artifacts and explicit Agents. Only the backend
//! persists plans, reconstructs grant bindings and calls Service. Presentation
//! fields in this module are not another approval or transaction state machine.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use tauri::{Manager, State};

use crate::config::get_app_config_dir;
use crate::database::Database;
use crate::platform::approval::{Grant, GrantBinding};
use crate::platform::device::DeviceIdentity;
use crate::platform::governance::{self, VerifiedGovernance};
use crate::platform::operations;
use crate::platform::profile::FrozenCatalog;
use crate::platform::service::{
    ApplyOutcome, OrchestratePlanError, OrchestratedPlanInput, PlanParams, PlatformDoctorReport,
    PlatformService, ServiceError, ServicePlan,
};
use crate::platform::transaction::{OperationStore, RecoveryDirection, RECOVERY_ACTION};
use crate::store::AppState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformReleaseRef {
    pub version: String,
    pub digest: String,
    /// Local release tree selected by the UI; never an author checkout.
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformGovernanceRef {
    pub version: String,
    pub digest: String,
    pub generator_contract: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_gitlink: Option<String>,
    /// Local `<release>/governance` directory.
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformProjectRef {
    pub id: String,
    /// Local project containing its reviewed governance lock.
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformProfileRef {
    pub id: String,
    pub digest: String,
    /// Local `portable-profile-v1` JSON file.
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformExportRequest {
    /// Explicitly approved destination for the Core-owned JSON profile.
    pub output: PathBuf,
    /// Optional immutable catalog JSON inputs, repeated for mixed revisions.
    #[serde(default)]
    pub frozen_catalogs: Vec<PathBuf>,
    /// The UI must obtain a separate confirmation for this file export.
    pub approved: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformExportResponse {
    pub profile: PlatformProfileRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformTargetRef {
    pub agent: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformPlanAction {
    #[default]
    ProfileRestore,
    ProjectApply,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformPlanRequest {
    pub release: PlatformReleaseRef,
    /// Required only for project_apply; profile_restore does not require governance.
    #[serde(default)]
    pub governance: Option<PlatformGovernanceRef>,
    /// Required only for project_apply; profile_restore does not require a project.
    #[serde(default)]
    pub project: Option<PlatformProjectRef>,
    /// Required and read only for profile_restore; project_apply never opens it.
    #[serde(default)]
    pub profile: Option<PlatformProfileRef>,
    /// Agent tokens remain compatible with the existing frontend. Optional
    /// target_paths lets path-picker UI assert the exact adapter destinations.
    pub targets: Vec<String>,
    #[serde(default)]
    pub target_paths: BTreeMap<String, PathBuf>,
    #[serde(default)]
    pub action: PlatformPlanAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformWriterEvidence {
    pub writer: String,
    pub stage: String,
    pub status: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformPlanStep {
    pub id: String,
    pub operation: String,
    pub target: String,
    pub description: String,
    pub risk: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlatformRecoveryDirection {
    #[serde(rename = "rollback")]
    Rollback,
    #[serde(rename = "rollforward", alias = "roll_forward")]
    RollForward,
}

impl From<PlatformRecoveryDirection> for RecoveryDirection {
    fn from(value: PlatformRecoveryDirection) -> Self {
        match value {
            PlatformRecoveryDirection::Rollback => Self::Rollback,
            PlatformRecoveryDirection::RollForward => Self::RollForward,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformRecoveryRef {
    pub operation_id: String,
    pub direction: PlatformRecoveryDirection,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformPlan {
    pub schema: u32,
    pub action: String,
    pub plan_digest: String,
    pub device: String,
    pub prestate_digest: String,
    pub implementation_digest: String,
    pub release: PlatformReleaseRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub governance: Option<PlatformGovernanceRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<PlatformProjectRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_lock_digest: Option<String>,
    pub profile: Option<PlatformProfileRef>,
    pub targets: Vec<String>,
    pub target_refs: Vec<PlatformTargetRef>,
    pub risk_level: String,
    pub risk_summary: String,
    pub steps: Vec<PlatformPlanStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<PlatformRecoveryRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformGrant {
    pub id: String,
    pub plan_digest: String,
    pub device: String,
    pub action: String,
    pub prestate_digest: String,
    pub implementation_digest: String,
    pub expires_at: String,
    pub nonce: String,
}

impl PlatformGrant {
    fn from_grant(grant: &Grant, plan_digest: String) -> Result<Self, String> {
        let expires_at = DateTime::<Utc>::from_timestamp_millis(
            i64::try_from(grant.expires_at_unix_ms()).map_err(|_| "invalid_grant")?,
        )
        .ok_or("invalid_grant")?
        .to_rfc3339_opts(SecondsFormat::Millis, true);
        let binding = grant.binding();
        Ok(Self {
            id: grant.nonce().to_owned(),
            plan_digest,
            device: binding.device_id().to_owned(),
            action: binding.action().to_owned(),
            prestate_digest: binding.prestate_digest().to_owned(),
            implementation_digest: binding.implementation_digest().to_owned(),
            expires_at,
            nonce: grant.nonce().to_owned(),
        })
    }

    fn into_grant(self, expected_digest: &str, binding: &GrantBinding) -> Result<Grant, String> {
        if self.plan_digest != expected_digest
            || self.id != self.nonce
            || self.device != binding.device_id()
            || self.action != binding.action()
            || self.prestate_digest != binding.prestate_digest()
            || self.implementation_digest != binding.implementation_digest()
        {
            return Err("grant_binding_mismatch".to_owned());
        }
        let expires = DateTime::parse_from_rfc3339(&self.expires_at)
            .map_err(|_| "invalid_grant_expiry")?
            .timestamp_millis();
        let value = serde_json::json!({
            "schema": 1,
            "binding": binding,
            "expires_at_unix_ms": expires,
            "nonce": self.nonce,
        });
        serde_json::from_value(value).map_err(|_| "invalid_grant".to_owned())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformApproveRequest {
    pub plan_digest: String,
}

#[derive(Debug, Serialize)]
pub struct PlatformApproval {
    pub grant: PlatformGrant,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformApplyRequest {
    pub plan_digest: String,
    pub grant: PlatformGrant,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformRecoverRequest {
    pub operation_id: String,
    pub direction: PlatformRecoveryDirection,
    #[serde(default)]
    pub plan_digest: Option<String>,
    #[serde(default)]
    pub grant: Option<PlatformGrant>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlatformCheck {
    pub id: String,
    pub status: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlatformPendingOperation {
    pub operation_id: String,
    pub plan_digest: String,
    pub action: String,
    pub stage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PlatformDoctor {
    pub schema: u32,
    pub pending_operation: Option<PlatformPendingOperation>,
    pub checks: Vec<PlatformCheck>,
    pub writer_evidence: Vec<PlatformWriterEvidence>,
    /// The Service-owned inventory, including all pending operations and the
    /// fixed operation registry. The presentation above is only a projection.
    pub service: PlatformDoctorReport,
}

#[derive(Debug, Serialize)]
pub struct PlatformOperationResult {
    pub status: String,
    pub plan_digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    pub verification: Vec<PlatformCheck>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum PlatformRecoverResponse {
    Preview(Box<PlatformPlan>),
    Executed(PlatformOperationResult),
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredPlan {
    service_plan: ServicePlan,
    presentation: PlatformPlan,
}

struct Runtime {
    service: PlatformService,
    device: DeviceIdentity,
}

fn runtime(db: &Arc<Database>) -> Result<Runtime, String> {
    let device_root = get_app_config_dir().join("platform/device");
    let device = DeviceIdentity::load_or_create(&device_root)
        .map_err(|_| "device_state_unavailable".to_owned())?;
    Ok(Runtime {
        service: PlatformService::new(Arc::clone(db), device_root, device.clone()),
        device,
    })
}

fn plan_path(digest: &str) -> Result<PathBuf, String> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("invalid_plan_digest".to_owned());
    }
    Ok(get_app_config_dir()
        .join("platform/plans")
        .join(format!("{digest}.json")))
}

fn store_plan(plan: &ServicePlan, presentation: &PlatformPlan) -> Result<(), String> {
    let path = plan_path(&presentation.plan_digest)?;
    let parent = path.parent().ok_or("invalid_plan_storage")?;
    fs::create_dir_all(parent).map_err(|_| "plan_storage_unavailable")?;
    let bytes = serde_json::to_vec(&StoredPlan {
        service_plan: plan.clone(),
        presentation: presentation.clone(),
    })
    .map_err(|_| "plan_serialization_failed")?;
    fs::write(path, bytes).map_err(|_| "plan_storage_unavailable".to_owned())
}

fn load_plan(digest: &str) -> Result<Option<StoredPlan>, String> {
    let path = plan_path(digest)?;
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("plan_unavailable".to_owned()),
    };
    let stored: StoredPlan =
        serde_json::from_slice(&bytes).map_err(|_| "invalid_stored_plan".to_owned())?;
    if stored.service_plan.digest().map_err(service_error)? != digest
        || stored.presentation.plan_digest != digest
    {
        return Err("stored_plan_digest_mismatch".to_owned());
    }
    Ok(Some(stored))
}

fn governance_ref(path: PathBuf, report: &VerifiedGovernance) -> PlatformGovernanceRef {
    PlatformGovernanceRef {
        version: report.version().to_owned(),
        digest: report.digest().to_owned(),
        generator_contract: governance::RELEASE_GENERATOR_CONTRACT.to_owned(),
        legacy_gitlink: report.legacy_gitlink().map(|g| g.revision.clone()),
        path,
    }
}

fn orchestrate_error(error: OrchestratePlanError) -> String {
    match error {
        OrchestratePlanError::ReleaseRefMismatch => "release_ref_mismatch".to_owned(),
        OrchestratePlanError::GovernanceRefMismatch => "governance_ref_mismatch".to_owned(),
        OrchestratePlanError::ProfileUnavailable => "profile_unavailable".to_owned(),
        OrchestratePlanError::InvalidProfile => "invalid_profile".to_owned(),
        OrchestratePlanError::ProfileRefMismatch => "profile_ref_mismatch".to_owned(),
        OrchestratePlanError::TargetPathNotAdapterOwned => {
            "target_path_not_adapter_owned".to_owned()
        }
        OrchestratePlanError::Service(error) => service_error(*error),
    }
}

fn service_presentation(
    plan: &ServicePlan,
    release: PlatformReleaseRef,
    governance: Option<PlatformGovernanceRef>,
    project: Option<PlatformProjectRef>,
    project_lock_digest: Option<String>,
    profile: Option<PlatformProfileRef>,
) -> Result<PlatformPlan, String> {
    let plan_digest = plan.digest().map_err(service_error)?;
    let descriptor =
        operations::require_enabled(&plan.action).map_err(|_| "operation_not_enabled")?;
    let risk_level = serde_json::to_value(descriptor.risk)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "r3".to_owned());
    let (targets, target_refs) = match &plan.params {
        PlanParams::ProfileRestore { local_plan, .. } => (
            local_plan
                .targets
                .iter()
                .map(|target| target.agent.clone())
                .collect(),
            local_plan
                .targets
                .iter()
                .map(|target| PlatformTargetRef {
                    agent: target.agent.clone(),
                    path: PathBuf::from(&target.path),
                })
                .collect::<Vec<_>>(),
        ),
        PlanParams::ProjectApply { .. } => (Vec::new(), Vec::new()),
    };
    let steps = if target_refs.is_empty() {
        let target_label = project
            .as_ref()
            .map(|p| p.path.display().to_string())
            .unwrap_or_else(|| match &plan.params {
                PlanParams::ProjectApply { project_root, .. } => project_root.display().to_string(),
                _ => String::new(),
            });
        vec![PlatformPlanStep {
            id: "project-apply".to_owned(),
            operation: plan.action.clone(),
            target: target_label,
            description: "Apply only this exact Service plan after explicit approval.".to_owned(),
            risk: risk_level.clone(),
        }]
    } else {
        target_refs
            .iter()
            .map(|target| PlatformPlanStep {
                id: format!("restore-{}", target.agent),
                operation: plan.action.clone(),
                target: target.path.display().to_string(),
                description: "Restore the approved portable profile to this Agent target."
                    .to_owned(),
                risk: risk_level.clone(),
            })
            .collect()
    };
    Ok(PlatformPlan {
        schema: 1,
        action: plan.action.clone(),
        plan_digest,
        device: plan.device_id.clone(),
        prestate_digest: plan.prestate.digest.clone(),
        implementation_digest: plan.implementation_digest.clone(),
        release,
        governance,
        project,
        project_lock_digest,
        profile,
        targets,
        target_refs,
        risk_level,
        risk_summary: "Only this exact device-local plan and a fresh grant may execute.".to_owned(),
        steps,
        recovery: None,
    })
}

#[tauri::command]
pub async fn platform_export(
    state: State<'_, AppState>,
    request: PlatformExportRequest,
) -> Result<PlatformExportResponse, String> {
    super::run_db_task::<_, String, _>(&state, move |state| {
        if !request.approved {
            return Err("export_approval_required".to_owned());
        }
        let mut catalogs = Vec::with_capacity(request.frozen_catalogs.len());
        for path in &request.frozen_catalogs {
            if paths_identical(path, &request.output) {
                return Err("invalid_profile_output".to_owned());
            }
            let metadata = fs::metadata(path).map_err(|_| "catalog_unavailable")?;
            if !metadata.is_file() || metadata.len() > 16 * 1024 * 1024 {
                return Err("invalid_catalog".to_owned());
            }
            let bytes = fs::read(path).map_err(|_| "catalog_unavailable")?;
            catalogs.push(
                serde_json::from_slice::<FrozenCatalog>(&bytes)
                    .map_err(|_| "invalid_catalog".to_owned())?,
            );
        }
        let runtime = runtime(&state.db)?;
        let profile = runtime
            .service
            .export_profile_to(&catalogs, &request.output)
            .map_err(service_error)?;
        let digest = profile.digest().map_err(|_| "invalid_profile")?;
        Ok(PlatformExportResponse {
            profile: PlatformProfileRef {
                id: "portable-profile-v1".to_owned(),
                digest,
                path: request.output,
            },
        })
    })
    .await
}

fn paths_identical(left: &Path, right: &Path) -> bool {
    left == right
        || match (fs::canonicalize(left), fs::canonicalize(right)) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
}

#[tauri::command]
pub async fn platform_plan(
    state: State<'_, AppState>,
    request: PlatformPlanRequest,
) -> Result<PlatformPlan, String> {
    super::run_db_task::<_, String, _>(&state, move |state| {
        let runtime = runtime(&state.db)?;
        let expected_release = Some((
            request.release.version.clone(),
            request.release.digest.clone(),
        ));
        let (input, project_ref, profile_ref) = match request.action {
            PlatformPlanAction::ProfileRestore => {
                let profile_ref = request.profile.clone().ok_or("profile_required")?;
                (
                    OrchestratedPlanInput::ProfileRestore {
                        release_root: request.release.path.clone(),
                        expected_release,
                        profile_path: profile_ref.path.clone(),
                        expected_profile_digest: Some(profile_ref.digest.clone()),
                        agents: request.targets.clone(),
                        expected_target_paths: request.target_paths.clone(),
                    },
                    None,
                    Some(profile_ref),
                )
            }
            PlatformPlanAction::ProjectApply => {
                let governance = request.governance.as_ref().ok_or("governance_required")?;
                let project = request.project.clone().ok_or("project_required")?;
                if project.id.is_empty() {
                    return Err("invalid_project_ref".to_owned());
                }
                (
                    OrchestratedPlanInput::ProjectApply {
                        release_root: request.release.path.clone(),
                        expected_release,
                        governance_root: governance.path.clone(),
                        expected_governance: Some((
                            governance.version.clone(),
                            governance.digest.clone(),
                            governance.generator_contract.clone(),
                            governance.legacy_gitlink.clone(),
                        )),
                        project_root: project.path.clone(),
                    },
                    Some(project),
                    None,
                )
            }
        };
        let orchestrated = runtime
            .service
            .orchestrate_plan(input)
            .map_err(orchestrate_error)?;
        let release_ref = PlatformReleaseRef {
            version: orchestrated.release.version,
            digest: orchestrated.release.digest,
            path: request.release.path.clone(),
        };
        let governance_out = match (&orchestrated.governance, &request.governance) {
            (Some(verified), Some(req_gov)) => Some(governance_ref(req_gov.path.clone(), verified)),
            _ => None,
        };
        let presentation = service_presentation(
            &orchestrated.plan,
            release_ref,
            governance_out,
            project_ref,
            orchestrated.project_lock_digest,
            profile_ref,
        )?;
        if request.action == PlatformPlanAction::ProfileRestore {
            let expected: std::collections::BTreeSet<_> = request.targets.iter().collect();
            let actual: std::collections::BTreeSet<_> = presentation.targets.iter().collect();
            if !expected.is_subset(&actual) {
                return Err("agent_selection_mismatch".to_owned());
            }
        }
        store_plan(&orchestrated.plan, &presentation)?;
        Ok(presentation)
    })
    .await
}

fn normal_binding(runtime: &Runtime, plan: &ServicePlan) -> Result<GrantBinding, String> {
    let params = serde_json::to_value(&plan.params).map_err(|_| "invalid_plan")?;
    GrantBinding::new(
        &runtime.device,
        plan.action.clone(),
        plan.prestate.digest.clone(),
        &params,
        plan.implementation_digest.clone(),
    )
    .map_err(|_| "invalid_grant_binding".to_owned())
}

#[tauri::command]
pub async fn platform_approve(
    state: State<'_, AppState>,
    request: PlatformApproveRequest,
) -> Result<PlatformApproval, String> {
    super::run_db_task::<_, String, _>(&state, move |state| {
        let runtime = runtime(&state.db)?;
        if let Some(stored) = load_plan(&request.plan_digest)? {
            let grant = runtime
                .service
                .approve(&stored.service_plan)
                .map_err(service_error)?;
            return Ok(PlatformApproval {
                grant: PlatformGrant::from_grant(&grant, request.plan_digest)?,
            });
        }
        let (operation_id, direction) = find_recovery_approval(&runtime, &request.plan_digest)?;
        let grant = runtime
            .service
            .approve_recovery(&operation_id, direction, &request.plan_digest)
            .map_err(service_error)?;
        Ok(PlatformApproval {
            grant: PlatformGrant::from_grant(&grant, request.plan_digest)?,
        })
    })
    .await
}

#[tauri::command]
pub async fn platform_apply(
    state: State<'_, AppState>,
    request: PlatformApplyRequest,
) -> Result<PlatformOperationResult, String> {
    super::run_db_task::<_, String, _>(&state, move |state| {
        let stored = load_plan(&request.plan_digest)?.ok_or("plan_not_found")?;
        let runtime = runtime(&state.db)?;
        let binding = normal_binding(&runtime, &stored.service_plan)?;
        let grant = request.grant.into_grant(&request.plan_digest, &binding)?;
        let report = runtime
            .service
            .apply(&stored.service_plan, &grant)
            .map_err(service_error)?;
        Ok(PlatformOperationResult {
            status: match report.outcome {
                ApplyOutcome::Applied => "applied",
                ApplyOutcome::NoOp => "noop",
            }
            .to_owned(),
            plan_digest: request.plan_digest,
            operation_id: Some(report.operation_id),
            verification: vec![passed(
                "target",
                "PlatformService verified the exact target state.",
            )],
        })
    })
    .await
}

fn recovery_identity(
    runtime: &Runtime,
    operation_id: &str,
    direction: RecoveryDirection,
) -> Result<(crate::platform::service::RecoveryPreview, String), String> {
    let preview = runtime
        .service
        .recover_preview(operation_id)
        .map_err(service_error)?;
    if !preview.recovery.allowed_directions.contains(&direction) {
        return Err("recovery_direction_blocked".to_owned());
    }
    let digest =
        PlatformService::recovery_digest(&preview.recovery, direction).map_err(service_error)?;
    Ok((preview, digest))
}

fn find_recovery_approval(
    runtime: &Runtime,
    expected_digest: &str,
) -> Result<(String, RecoveryDirection), String> {
    let pending = runtime
        .service
        .doctor()
        .map_err(service_error)?
        .pending_operations;
    for operation in pending {
        let preview = runtime
            .service
            .recover_preview(&operation.operation_id)
            .map_err(service_error)?;
        for direction in preview.recovery.allowed_directions.iter().copied() {
            let digest = PlatformService::recovery_digest(&preview.recovery, direction)
                .map_err(service_error)?;
            if digest == expected_digest {
                return Ok((operation.operation_id, direction));
            }
        }
    }
    Err("plan_not_found".to_owned())
}

fn unavailable_recovery_refs(
    preview: &crate::platform::service::RecoveryPreview,
) -> (
    PlatformReleaseRef,
    Option<PlatformGovernanceRef>,
    Option<PlatformProjectRef>,
    Option<PlatformProfileRef>,
) {
    let (release_root, profile, project) = match &preview.plan.params {
        PlanParams::ProfileRestore {
            release_root,
            local_plan,
            ..
        } => (release_root.clone(), Some(&local_plan.profile), None),
        PlanParams::ProjectApply { project_root, .. } => (
            PathBuf::new(),
            None,
            Some(PlatformProjectRef {
                id: "unavailable".to_owned(),
                path: project_root.clone(),
            }),
        ),
    };
    let release =
        PlatformService::verify_release(&release_root, &release_root.join("catalog/release.json"))
            .map(|report| PlatformReleaseRef {
                version: report.version,
                digest: report.digest,
                path: release_root.clone(),
            })
            .unwrap_or(PlatformReleaseRef {
                version: "unavailable".to_owned(),
                digest: "unavailable".to_owned(),
                path: release_root,
            });
    let profile = profile.map(|profile| PlatformProfileRef {
        id: "portable-profile".to_owned(),
        digest: profile
            .digest()
            .unwrap_or_else(|_| "unavailable".to_owned()),
        path: PathBuf::new(),
    });
    (release, None, project, profile)
}

#[tauri::command]
pub async fn platform_recover(
    state: State<'_, AppState>,
    request: PlatformRecoverRequest,
) -> Result<PlatformRecoverResponse, String> {
    super::run_db_task::<_, String, _>(&state, move |state| {
        let runtime = runtime(&state.db)?;
        let direction = RecoveryDirection::from(request.direction);
        let (preview, digest) = recovery_identity(&runtime, &request.operation_id, direction)?;
        match (request.plan_digest, request.grant) {
            (None, None) => {
                let original_digest = preview.plan.digest().map_err(service_error)?;
                let mut presentation = match load_plan(&original_digest)? {
                    Some(stored) => stored.presentation,
                    None => {
                        let (release, governance, project, profile) =
                            unavailable_recovery_refs(&preview);
                        service_presentation(
                            &preview.plan,
                            release,
                            governance,
                            project,
                            None,
                            profile,
                        )?
                    }
                };
                presentation.action = "recover".to_owned();
                presentation.plan_digest = digest;
                presentation.prestate_digest = preview.recovery.journal_digest.clone();
                presentation.implementation_digest =
                    crate::platform::service::implementation_digest().map_err(service_error)?;
                presentation.recovery = Some(PlatformRecoveryRef {
                    operation_id: request.operation_id,
                    direction: request.direction,
                });
                presentation.risk_summary =
                    "Recovery requires a fresh grant bound to this operation and direction."
                        .to_owned();
                presentation.steps = vec![PlatformPlanStep {
                    id: "recovery".to_owned(),
                    operation: RECOVERY_ACTION.to_owned(),
                    target: preview.recovery.operation.operation_id.clone(),
                    description: "Execute only the selected recovery direction after new approval."
                        .to_owned(),
                    risk: "r3".to_owned(),
                }];
                Ok(PlatformRecoverResponse::Preview(Box::new(presentation)))
            }
            (Some(plan_digest), Some(grant)) => {
                if plan_digest != digest {
                    return Err("recovery_plan_mismatch".to_owned());
                }
                let binding = OperationStore::recovery_binding(
                    &preview.recovery,
                    direction,
                    &crate::platform::service::implementation_digest().map_err(service_error)?,
                )
                .map_err(|_| "recovery_direction_blocked")?;
                let grant = grant.into_grant(&digest, &binding)?;
                runtime
                    .service
                    .recover_apply(&request.operation_id, direction, &digest, &grant)
                    .map_err(service_error)?;
                Ok(PlatformRecoverResponse::Executed(PlatformOperationResult {
                    status: "recovered".to_owned(),
                    plan_digest: digest,
                    operation_id: Some(request.operation_id),
                    verification: vec![passed(
                        "recovery",
                        "PlatformService verified the selected recovery direction.",
                    )],
                }))
            }
            _ => Err("recovery_requires_plan_and_grant".to_owned()),
        }
    })
    .await
}

#[tauri::command]
pub async fn platform_doctor(state: State<'_, AppState>) -> Result<PlatformDoctor, String> {
    super::run_db_task::<_, String, _>(&state, |state| {
        let runtime = runtime(&state.db)?;
        let report = runtime.service.doctor().map_err(service_error)?;
        let pending_operation = match report.pending_operations.first() {
            Some(operation) => {
                let plan_digest = runtime
                    .service
                    .recover_preview(&operation.operation_id)
                    .and_then(|preview| preview.plan.digest())
                    .unwrap_or_else(|_| "unavailable".to_owned());
                Some(PlatformPendingOperation {
                    operation_id: operation.operation_id.clone(),
                    plan_digest,
                    action: operation.binding.action().to_owned(),
                    stage: serde_json::to_value(operation.phase)
                        .ok()
                        .and_then(|value| value.as_str().map(str::to_owned))
                        .unwrap_or_else(|| "unknown".to_owned()),
                    summary: operation.blocked_reason.clone(),
                })
            }
            None => None,
        };
        let mut checks = Vec::new();
        if report.integrity_errors.is_empty() {
            checks.push(passed(
                "skills-integrity",
                "Skills ledger, packages, projections and marker are aligned.",
            ));
        } else {
            checks.push(PlatformCheck {
                id: "skills-integrity".to_owned(),
                status: "failed".to_owned(),
                summary: "PlatformService reported Skills integrity errors.".to_owned(),
                evidence: Some(report.integrity_errors.join(", ")),
            });
        }
        if report.pending_operations.is_empty() {
            checks.push(passed(
                "pending-operation",
                "No pending operation blocks writes.",
            ));
        } else {
            checks.push(PlatformCheck {
                id: "pending-operation".to_owned(),
                status: "warning".to_owned(),
                summary: "A pending operation requires explicit recovery.".to_owned(),
                evidence: None,
            });
        }
        let mut writer_evidence: Vec<_> = report
            .discovered_legacy_writers
            .iter()
            .map(|writer| PlatformWriterEvidence {
                writer: writer.writer_id.clone(),
                stage: "discover".to_owned(),
                status: "unknown".to_owned(),
                detail: "Discovered read-only; doctor does not claim quiescence.".to_owned(),
            })
            .collect();
        writer_evidence.extend(report.legacy_writer_errors.iter().map(|_| {
            PlatformWriterEvidence {
                writer: "legacy-writers".to_owned(),
                stage: "discover".to_owned(),
                status: "failed".to_owned(),
                detail: "Legacy writer discovery failed; see the Service inventory.".to_owned(),
            }
        }));
        Ok(PlatformDoctor {
            schema: 1,
            pending_operation,
            checks,
            writer_evidence,
            service: report,
        })
    })
    .await
}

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

pub(super) fn load_bundled_self_skills(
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
        let global_claude_md_synced = is_global_claude_md_synced(&platform_root);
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

fn detect_installed_skills_agents(active_set: &std::collections::HashSet<String>) -> Vec<String> {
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
    let Ok(meta) = target.symlink_metadata() else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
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
    let next = if let Ok(meta) = target.symlink_metadata() {
        if meta.file_type().is_symlink() {
            // Replace legacy dev-rules symlink cleanly without modifying its old target.
            fs::remove_file(&target)
                .map_err(|e| format!("remove legacy CLAUDE.md symlink: {e}"))?;
            format!("{block}\n")
        } else if let Ok(existing) = fs::read_to_string(&target) {
            if let (Some(s), Some(e)) = (existing.find(START), existing.find(END)) {
                let after = &existing[e + END.len()..];
                format!("{}{}{}", &existing[..s], block, after)
            } else if existing.contains("dev-rules/global/CLAUDE.md") {
                format!("{block}\n")
            } else {
                format!("{block}\n\n{existing}")
            }
        } else {
            format!("{block}\n")
        }
    } else {
        format!("{block}\n")
    };
    fs::write(&target, next).map_err(|e| format!("write ~/.claude/CLAUDE.md: {e}"))
}

#[tauri::command]
pub async fn platform_sync_global_claude_md(app: tauri::AppHandle) -> Result<bool, String> {
    let platform_root = resolve_bundled_platform_root(&app)?;
    sync_global_claude_md_from(&platform_root)?;
    Ok(true)
}

#[tauri::command]
pub async fn platform_install_bundled_skills(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    names: Vec<String>,
) -> Result<crate::skills_core::DoctorReport, String> {
    let platform_root = resolve_bundled_platform_root(&app)?;
    let entries = load_bundled_self_skills(&platform_root)?;
    let by_name: BTreeMap<String, PathBuf> = entries
        .into_iter()
        .map(|(name, _, dir)| (name, dir))
        .collect();
    let requested: Vec<String> = if names.is_empty() {
        by_name.keys().cloned().collect()
    } else {
        names
    };
    super::run_db_task::<_, String, _>(&state, move |state| {
        let current = crate::skills_core::doctor(&state.db).map_err(|e| e.to_string())?;
        let existing: std::collections::HashSet<String> = current
            .library
            .iter()
            .map(|item| item.name.to_lowercase())
            .collect();
        let mut to_import = Vec::new();
        let mut to_refresh = Vec::new();
        let mut names_to_adopt = Vec::new();
        for name in requested {
            let dir = by_name
                .get(&name)
                .ok_or_else(|| format!("unknown_bundled_skill:{name}"))?;
            if existing.contains(&name.to_lowercase()) {
                to_refresh.push((name, dir.clone()));
                continue;
            }
            names_to_adopt.push(name);
            to_import.push(dir.clone());
        }
        // Cleanly replace legacy symlinks (from old dev-rules/agent-skills) in active agent
        // skill directories so bundled platform skills can be projected without conflict.
        if !names_to_adopt.is_empty() {
            if let Ok(agents) = crate::skills_core::parse_agents(&current.in_use_agents) {
                for agent in agents {
                    if let Ok(root) = agent.projection_root() {
                        for name in &names_to_adopt {
                            let target = root.join(name);
                            if let Ok(meta) = target.symlink_metadata() {
                                if meta.file_type().is_symlink() {
                                    let _ = fs::remove_file(&target);
                                }
                            }
                        }
                    }
                }
            }
            crate::skills_core::import_paths(&state.db, &to_import).map_err(|e| e.to_string())?;
        }
        if !to_refresh.is_empty() {
            crate::skills_core::refresh_bundled_skills(&state.db, &to_refresh)
                .map_err(|e| e.to_string())?;
        }
        if current.in_use_agents.iter().any(|a| a == "claude") {
            let _ = sync_global_claude_md_from(&platform_root);
        }
        crate::skills_core::doctor(&state.db).map_err(|e| e.to_string())
    })
    .await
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

fn inspect_project_sync(
    platform_root: &Path,
    project_root: &Path,
) -> Result<ProjectGovernanceStatus, String> {
    let envelope_bytes = fs::read(platform_root.join("catalog/release.json"))
        .map_err(|_| "bundled_release_envelope_unavailable".to_owned())?;
    let envelope: crate::platform::release::ReleaseEnvelope =
        serde_json::from_slice(&envelope_bytes)
            .map_err(|_| "bundled_release_envelope_invalid".to_owned())?;
    let bundled_version = envelope.governance.version.clone();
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
    } else if governance::verify(project_root, &platform_root.join("governance")).is_ok()
        && project_root
            .join(".cc-switch/governance/governance.json")
            .is_file()
    {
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

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("create dir {}: {e}", dst.display()))?;
    for entry in fs::read_dir(src).map_err(|e| format!("read dir {}: {e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else if path.is_file() {
            fs::copy(&path, &target).map_err(|e| format!("copy {}: {e}", target.display()))?;
            #[cfg(unix)]
            if let Ok(meta) = fs::metadata(&path) {
                let _ = fs::set_permissions(&target, meta.permissions());
            }
        }
    }
    Ok(())
}

const LEGACY_DEV_RULES_START_PREFIX: &str = "<!-- dev-rules:codex BEGIN";
const LEGACY_DEV_RULES_END: &str = "<!-- dev-rules:codex END -->";
const RETIRED_LEGACY_RULES: &[&str] = &["dev-rules-convention.mdc"];

fn strip_legacy_dev_rules_block(content: &str) -> String {
    let mut text = content.to_owned();
    while let Some(start) = text.find(LEGACY_DEV_RULES_START_PREFIX) {
        let Some(end_rel) = text[start..].find(LEGACY_DEV_RULES_END) else {
            break;
        };
        let mut block_end = start + end_rel + LEGACY_DEV_RULES_END.len();
        if text[block_end..].starts_with("\r\n") {
            block_end += 2;
        } else if text[block_end..].starts_with('\n') {
            block_end += 1;
        }
        let before = &text[..start];
        let after = &text[block_end..];
        text = if before.trim().is_empty() {
            after.trim_start_matches(['\r', '\n']).to_owned()
        } else if after.trim().is_empty() {
            format!("{}\n", before.trim_end_matches(['\r', '\n']))
        } else {
            format!(
                "{}\n\n{}",
                before.trim_end_matches(['\r', '\n']),
                after.trim_start_matches(['\r', '\n'])
            )
        };
    }
    text
}

fn ensure_trailing_newline(mut text: String) -> String {
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

fn upsert_agents_managed_block(project_root: &Path, claude_md: &str) -> Result<(), String> {
    const START: &str = "<!-- cc-switch-platform:managed:start -->";
    const END: &str = "<!-- cc-switch-platform:managed:end -->";
    let block = format!("{START}\n{}\n{END}", claude_md.trim());
    let agents_path = project_root.join("AGENTS.md");
    let next = if let Ok(existing) = fs::read_to_string(&agents_path) {
        let cleaned = strip_legacy_dev_rules_block(&existing);
        if cleaned.trim().is_empty() {
            format!("{block}\n")
        } else if let (Some(s), Some(e)) = (cleaned.find(START), cleaned.find(END)) {
            if s < e {
                let after = &cleaned[e + END.len()..];
                ensure_trailing_newline(format!("{}{}{}", &cleaned[..s], block, after))
            } else {
                ensure_trailing_newline(format!(
                    "{block}\n\n{}",
                    cleaned.trim_start_matches(['\r', '\n'])
                ))
            }
        } else {
            ensure_trailing_newline(format!(
                "{block}\n\n{}",
                cleaned.trim_start_matches(['\r', '\n'])
            ))
        }
    } else {
        format!("{block}\n")
    };
    fs::write(&agents_path, next).map_err(|e| format!("write AGENTS.md: {e}"))
}

fn sync_cursor_rules(gov_src: &Path, project_root: &Path) -> Result<(), String> {
    let rules_dst = project_root.join(".cursor/rules");
    let rules_src = gov_src.join("rules");
    if rules_src.is_dir() {
        fs::create_dir_all(&rules_dst).map_err(|e| format!("create .cursor/rules: {e}"))?;
        for entry in fs::read_dir(&rules_src).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.path().is_file() {
                fs::copy(entry.path(), rules_dst.join(entry.file_name()))
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    for retired in RETIRED_LEGACY_RULES {
        let legacy_path = rules_dst.join(retired);
        match fs::symlink_metadata(&legacy_path) {
            Ok(_) => fs::remove_file(&legacy_path)
                .map_err(|e| format!("remove retired rule {}: {e}", legacy_path.display()))?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "inspect retired rule {}: {err}",
                    legacy_path.display()
                ));
            }
        }
    }
    Ok(())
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
    path: String,
) -> Result<ProjectGovernanceStatus, String> {
    let platform_root = resolve_bundled_platform_root(&app)?;
    let project_root = PathBuf::from(&path);
    if !project_root.join(".git").exists() {
        return Err("所选目录不是 Git 仓库".to_owned());
    }
    let envelope_path = platform_root.join("catalog/release.json");
    PlatformService::verify_release(&platform_root, &envelope_path)
        .map_err(|e| format!("release_verify_failed: {e}"))?;
    let envelope_bytes =
        fs::read(&envelope_path).map_err(|_| "bundled_release_envelope_unavailable".to_owned())?;
    let envelope: crate::platform::release::ReleaseEnvelope =
        serde_json::from_slice(&envelope_bytes)
            .map_err(|_| "bundled_release_envelope_invalid".to_owned())?;

    // 1. Write .cc-switch/governance.lock.json (clean, no legacy dev-rules gitlink)
    let lock = governance::ProjectLock {
        version: envelope.governance.version,
        digest: envelope.governance.proof.digest,
        generator_contract: governance::builtin_generator_contract(),
        legacy_gitlink: None,
    };
    let cc_switch_dir = project_root.join(".cc-switch");
    fs::create_dir_all(&cc_switch_dir).map_err(|e| format!("create .cc-switch: {e}"))?;
    let lock_json =
        serde_json::to_string_pretty(&lock).map_err(|e| format!("serialize lock: {e}"))?;
    fs::write(
        project_root.join(governance::PROJECT_LOCK_PATH),
        format!("{lock_json}\n"),
    )
    .map_err(|e| format!("write governance.lock.json: {e}"))?;

    // 2. Sync .cc-switch/governance/ cleanly (excluding rules/ which go to .cursor/rules/)
    let gov_src = platform_root.join("governance");
    let gov_dst = cc_switch_dir.join("governance");
    if gov_dst.exists() {
        fs::remove_dir_all(&gov_dst).map_err(|e| format!("clean old governance: {e}"))?;
    }
    fs::create_dir_all(&gov_dst).map_err(|e| format!("create governance dir: {e}"))?;
    for entry in fs::read_dir(&gov_src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if name == "rules" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = gov_dst.join(&name);
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if src_path.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|e| e.to_string())?;
        }
    }

    // 3. Sync .cursor/rules/*.mdc and remove retired legacy rules
    sync_cursor_rules(&gov_src, &project_root)?;

    // 4. Upsert AGENTS.md managed block
    if let Ok(claude_md) = fs::read_to_string(gov_src.join("global/CLAUDE.md")) {
        upsert_agents_managed_block(&project_root, &claude_md)?;
    }

    // 5. Verify lock against bundled governance package
    governance::verify(&project_root, &gov_src)
        .map_err(|e| format!("governance_verify_failed: {e}"))?;

    inspect_project_sync(&platform_root, &project_root)
}

fn passed(id: &str, summary: &str) -> PlatformCheck {
    PlatformCheck {
        id: id.to_owned(),
        status: "passed".to_owned(),
        summary: summary.to_owned(),
        evidence: None,
    }
}

fn service_error(error: ServiceError) -> String {
    use crate::platform::approval::ApprovalError;
    use crate::platform::transaction::TransactionError;
    match error {
        ServiceError::InvalidPlan | ServiceError::InvalidPlanDetail(_) => "invalid_plan",
        ServiceError::Profile(_) => "profile_export_rejected",
        ServiceError::InvalidProfileOutput => "invalid_profile_output",
        ServiceError::DeviceMismatch => "device_mismatch",
        ServiceError::ImplementationMismatch => "implementation_mismatch",
        ServiceError::PrestateConflict => "prestate_conflict",
        ServiceError::UnsupportedPrestate => "unsupported_prestate",
        ServiceError::ForeignConflict(_) => "foreign_conflict",
        ServiceError::PackageUnavailable(_) => "package_unavailable",
        ServiceError::ReleaseChanged => "release_changed",
        ServiceError::VerificationFailed => "verification_failed",
        ServiceError::InvalidMetadata => "invalid_operation_metadata",
        ServiceError::Approval(ApprovalError::NotFound) => "grant_not_found",
        ServiceError::Approval(ApprovalError::Expired) => "grant_expired",
        ServiceError::Approval(ApprovalError::Replay) => "grant_replayed",
        ServiceError::Approval(_) => "approval_blocked",
        ServiceError::Transaction(TransactionError::PendingOperation) => "pending_operation",
        ServiceError::Transaction(TransactionError::NotFound) => "operation_not_found",
        ServiceError::Transaction(TransactionError::InvalidPhase) => "recovery_direction_blocked",
        ServiceError::Transaction(TransactionError::LockBusy) => "operation_lock_busy",
        ServiceError::Transaction(TransactionError::GrantMismatch) => "grant_mismatch",
        ServiceError::Transaction(_) => "transaction_blocked",
        ServiceError::Legacy(_) => "legacy_writer_blocked",
        ServiceError::Release(_) => "release_verification_failed",
        ServiceError::Governance(_) => "governance_verification_failed",
        ServiceError::Registry(_) => "operation_not_enabled",
        ServiceError::Device(_) => "device_state_unavailable",
        _ => "operation_blocked",
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::governance::{
        builtin_generator_contract, LegacyGitlink, ProjectLock, PROJECT_LOCK_PATH,
    };
    use crate::platform::profile::{
        CatalogRef, FrozenCatalogSkill, FrozenSource, PortableProfile, SourceKind,
    };
    use crate::platform::release::ReleaseEnvelope;
    use crate::skills_core;
    use crate::test_support::EnvVars;
    use serde_json::{json, Value};
    use tauri::Manager;

    fn release_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("platform")
    }

    fn release_self_revision() -> String {
        let provenance: Value = serde_json::from_slice(
            &fs::read(release_root().join("catalog/provenance.json")).unwrap(),
        )
        .unwrap();
        provenance["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["destination"] == "catalog/spec-pack/SKILL.md")
            .unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn project_fixture(root: &Path) -> PlatformProjectRef {
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("AGENTS.md"), b"User project text.\n").unwrap();
        let envelope: ReleaseEnvelope =
            serde_json::from_slice(&fs::read(release_root().join("catalog/release.json")).unwrap())
                .unwrap();
        let lock = ProjectLock {
            version: envelope.governance.version,
            digest: envelope.governance.proof.digest,
            generator_contract: builtin_generator_contract(),
            legacy_gitlink: envelope
                .governance
                .legacy_gitlink
                .map(|revision| LegacyGitlink {
                    path: "vendor/dev-rules".to_owned(),
                    revision,
                }),
        };
        let path = project.join(PROJECT_LOCK_PATH);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec_pretty(&lock).unwrap()).unwrap();
        PlatformProjectRef {
            id: "project".to_owned(),
            path: project,
        }
    }

    fn verified_release_ref() -> Value {
        let release_path = release_root();
        let release = PlatformService::verify_release(
            &release_path,
            &release_path.join("catalog/release.json"),
        )
        .unwrap();
        json!({
            "version": release.version,
            "digest": release.digest,
            "path": release_path,
        })
    }

    fn verified_refs(project: PlatformProjectRef) -> Value {
        let release_path = release_root();
        let governance_path = release_path.join("governance");
        let governance =
            PlatformService::verify_governance(&project.path, &governance_path).unwrap();
        json!({
            "release": verified_release_ref(),
            "governance": {
                "version": governance.version(),
                "digest": governance.digest(),
                "generator_contract": governance::RELEASE_GENERATOR_CONTRACT,
                "legacy_gitlink": governance.legacy_gitlink().map(|g| g.revision.as_str()),
                "path": governance_path,
            },
            "project": project,
        })
    }

    fn export_fixture(root: &Path) -> (Arc<Database>, PathBuf, PathBuf, EnvVars) {
        let home = root.join("source-home");
        fs::create_dir_all(&home).unwrap();
        let package = root.join("spec-pack");
        copy_tree(&release_root().join("catalog/spec-pack"), &package);
        let revision = release_self_revision();
        let catalog = root.join("source-catalog.yaml");
        fs::write(
            &catalog,
            format!(
                "repo: https://github.com/youxuanxue/agent-skills.git\nrevision: {revision}\nschema: 1\nskills:\n  - name: spec-pack\n    recommended: true\n    source: {{kind: self, path: spec-pack}}\n"
            ),
        )
        .unwrap();
        let env = EnvVars::new()
            .set("HOME", &home)
            .set("CC_SWITCH_TEST_HOME", &home)
            .set("CC_SWITCH_CATALOG", &catalog);
        let db = Arc::new(Database::memory().unwrap());
        skills_core::open(&db, &["codex".into()], &[]).unwrap();
        skills_core::install(&db, &["spec-pack".into()]).unwrap();
        let raw = db.get_setting("skills_core_v1").unwrap().unwrap();
        let mut ledger: Value = serde_json::from_str(&raw).unwrap();
        ledger["library"][0]["source"] = Value::Null;
        db.set_setting("skills_core_v1", &ledger.to_string())
            .unwrap();
        let frozen_path = root.join("frozen-catalog.json");
        let frozen = FrozenCatalog {
            catalog: CatalogRef {
                repo: "https://github.com/youxuanxue/agent-skills.git".to_owned(),
                revision,
            },
            skills: vec![FrozenCatalogSkill {
                name: "spec-pack".to_owned(),
                source: FrozenSource {
                    kind: SourceKind::Self_,
                    repo: None,
                    revision: None,
                    path: "spec-pack".to_owned(),
                },
            }],
        };
        fs::write(&frozen_path, serde_json::to_vec_pretty(&frozen).unwrap()).unwrap();
        (db, frozen_path, home, env)
    }

    fn copy_tree(source: &Path, target: &Path) {
        let metadata = fs::symlink_metadata(source).unwrap();
        assert!(!metadata.file_type().is_symlink());
        if metadata.is_dir() {
            fs::create_dir(target).unwrap();
            for entry in fs::read_dir(source).unwrap() {
                let entry = entry.unwrap();
                copy_tree(&entry.path(), &target.join(entry.file_name()));
            }
        } else {
            fs::copy(source, target).unwrap();
        }
    }

    fn refs() -> PlatformPlanRequest {
        let digest = "a".repeat(64);
        PlatformPlanRequest {
            release: PlatformReleaseRef {
                version: "1".to_owned(),
                digest: digest.clone(),
                path: PathBuf::from("/offline/release"),
            },
            governance: Some(PlatformGovernanceRef {
                version: "1".to_owned(),
                digest: digest.clone(),
                generator_contract: "platform-generator-v1".to_owned(),
                legacy_gitlink: Some("b".repeat(40)),
                path: PathBuf::from("/offline/release/governance"),
            }),
            project: Some(PlatformProjectRef {
                id: "project".to_owned(),
                path: PathBuf::from("/work/project"),
            }),
            profile: Some(PlatformProfileRef {
                id: "profile".to_owned(),
                digest,
                path: PathBuf::from("/offline/profile.json"),
            }),
            targets: vec!["codex".to_owned()],
            target_paths: BTreeMap::from([(
                "codex".to_owned(),
                PathBuf::from("/machine-b/.codex/skills"),
            )]),
            action: PlatformPlanAction::ProfileRestore,
        }
    }

    #[test]
    fn local_path_request_round_trips_without_legacy_repo_fields() {
        let request = refs();
        let encoded = serde_json::to_value(&request).unwrap();
        assert_eq!(encoded["release"]["path"], "/offline/release");
        assert_eq!(encoded["target_paths"]["codex"], "/machine-b/.codex/skills");
        assert!(encoded.get("repo").is_none());
        let decoded: PlatformPlanRequest = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, request);
    }

    #[test]
    fn recovery_direction_and_execution_shape_match_frontend() {
        let preview: PlatformRecoverRequest = serde_json::from_value(serde_json::json!({
            "operation_id": "00000000-0000-4000-8000-000000000000",
            "direction": "rollforward"
        }))
        .unwrap();
        assert_eq!(preview.direction, PlatformRecoveryDirection::RollForward);
        assert!(preview.plan_digest.is_none() && preview.grant.is_none());
        assert!(serde_json::from_str::<PlatformRecoverRequest>(
            r#"{"operation_id":"id","direction":"rollback","yes":true}"#
        )
        .is_err());
    }

    #[test]
    #[serial_test::serial]
    fn project_apply_public_command_does_not_require_or_read_a_profile() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let project = project_fixture(temp.path());
        let mut value = verified_refs(project);
        value["action"] = json!("project_apply");
        value["targets"] = json!([]);
        value["target_paths"] = json!({});
        assert!(value.get("profile").is_none());
        let request: PlatformPlanRequest = serde_json::from_value(value).unwrap();
        let app = tauri::test::mock_builder()
            .manage(AppState::new(Arc::new(Database::memory().unwrap())))
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let plan = tauri::async_runtime::block_on(platform_plan(app.state(), request)).unwrap();
        assert_eq!(plan.action, operations::PROJECT_APPLY);
        assert!(plan.profile.is_none());
        assert!(plan
            .project_lock_digest
            .as_deref()
            .is_some_and(|d| d.len() == 64));
        assert!(plan.targets.is_empty());
        assert_eq!(plan.steps[0].id, "project-apply");
    }

    #[test]
    #[serial_test::serial]
    fn public_export_command_rebuilds_ledger_and_plan_expands_agent_subset() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let _env = EnvVars::new()
            .set("USERPROFILE", root)
            .set("PATH", root.join("empty-path"));
        let (source_db, frozen, _, _source_env) = export_fixture(root);
        let output = root.join("public-profile.json");
        let source_app = tauri::test::mock_builder()
            .manage(AppState::new(source_db))
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let denied = tauri::async_runtime::block_on(platform_export(
            source_app.state(),
            PlatformExportRequest {
                output: output.clone(),
                frozen_catalogs: vec![frozen.clone()],
                approved: false,
            },
        ))
        .unwrap_err();
        assert_eq!(denied, "export_approval_required");
        assert!(!output.exists());

        fs::write(&output, b"stale partial output").unwrap();
        let exported = tauri::async_runtime::block_on(platform_export(
            source_app.state(),
            PlatformExportRequest {
                output: output.clone(),
                frozen_catalogs: vec![frozen],
                approved: true,
            },
        ))
        .unwrap();
        let profile = PortableProfile::from_json(&fs::read_to_string(&output).unwrap()).unwrap();
        assert_eq!(profile.digest().unwrap(), exported.profile.digest);
        assert_eq!(profile.members[0].catalog_revision, release_self_revision());
        assert_eq!(profile.members[0].source.path, "spec-pack");
        assert!(!fs::read_dir(root).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".state.")
        }));
        drop(source_app);
        drop(_source_env);

        // The target already uses Claude. Selecting Codex twice is still a
        // deduplicated subset; profile_restore does NOT require governance/project.
        let target_home = root.join("target-home");
        fs::create_dir_all(&target_home).unwrap();
        let _target_env = EnvVars::new()
            .set("HOME", &target_home)
            .set("CC_SWITCH_TEST_HOME", &target_home);
        let target_db = Arc::new(Database::memory().unwrap());
        skills_core::open(&target_db, &["claude".into()], &[]).unwrap();
        let target_app = tauri::test::mock_builder()
            .manage(AppState::new(target_db))
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let value = json!({
            "action": "profile_restore",
            "release": verified_release_ref(),
            "profile": exported.profile,
            "targets": ["codex", "codex"],
            "target_paths": {
                "codex": target_home.join(".codex/skills"),
            },
        });
        let request: PlatformPlanRequest = serde_json::from_value(value).unwrap();
        let plan =
            tauri::async_runtime::block_on(platform_plan(target_app.state(), request)).unwrap();
        assert_eq!(plan.action, operations::PROFILE_RESTORE);
        assert!(plan.governance.is_none());
        assert!(plan.project.is_none());
        assert_eq!(plan.targets, ["claude", "codex"]);
        assert_eq!(plan.target_refs.len(), 2);
        assert_eq!(plan.profile.unwrap().digest, profile.digest().unwrap());
    }

    #[test]
    #[serial_test::serial]
    fn adapter_rejects_mismatched_refs_target_paths_and_recovery_requests() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let _env = EnvVars::new()
            .set("USERPROFILE", root)
            .set("PATH", root.join("empty-path"));
        let (source_db, frozen, _, source_env) = export_fixture(root);
        let profile_path = root.join("profile.json");
        let source_app = tauri::test::mock_builder()
            .manage(AppState::new(source_db))
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let exported = tauri::async_runtime::block_on(platform_export(
            source_app.state(),
            PlatformExportRequest {
                output: profile_path.clone(),
                frozen_catalogs: vec![frozen],
                approved: true,
            },
        ))
        .unwrap();
        drop(source_app);
        drop(source_env);

        let home = root.join("target-home");
        fs::create_dir_all(&home).unwrap();
        let _home_env = EnvVars::new()
            .set("HOME", &home)
            .set("CC_SWITCH_TEST_HOME", &home);
        let app = tauri::test::mock_builder()
            .manage(AppState::new(Arc::new(Database::memory().unwrap())))
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();

        // 1. release_ref_mismatch
        let mut bad_release = verified_release_ref();
        bad_release["version"] = json!("wrong-version");
        let req: PlatformPlanRequest = serde_json::from_value(json!({
            "action": "profile_restore",
            "release": bad_release,
            "profile": exported.profile,
            "targets": ["codex"],
        }))
        .unwrap();
        assert_eq!(
            tauri::async_runtime::block_on(platform_plan(app.state(), req)).unwrap_err(),
            "release_ref_mismatch"
        );

        // 2. governance_ref_mismatch
        let project = project_fixture(root);
        let mut bad_gov = verified_refs(project);
        bad_gov["action"] = json!("project_apply");
        bad_gov["targets"] = json!([]);
        bad_gov["governance"]["version"] = json!("wrong-gov-version");
        let req: PlatformPlanRequest = serde_json::from_value(bad_gov).unwrap();
        assert_eq!(
            tauri::async_runtime::block_on(platform_plan(app.state(), req)).unwrap_err(),
            "governance_ref_mismatch"
        );

        // 3. profile_ref_mismatch
        let mut bad_profile = serde_json::to_value(&exported.profile).unwrap();
        bad_profile["digest"] = json!("0".repeat(64));
        let req: PlatformPlanRequest = serde_json::from_value(json!({
            "action": "profile_restore",
            "release": verified_release_ref(),
            "profile": bad_profile,
            "targets": ["codex"],
        }))
        .unwrap();
        assert_eq!(
            tauri::async_runtime::block_on(platform_plan(app.state(), req)).unwrap_err(),
            "profile_ref_mismatch"
        );

        // 4. target_path_not_adapter_owned
        let req: PlatformPlanRequest = serde_json::from_value(json!({
            "action": "profile_restore",
            "release": verified_release_ref(),
            "profile": exported.profile,
            "targets": ["codex"],
            "target_paths": {
                "codex": root.join("not-adapter-owned"),
            },
        }))
        .unwrap();
        assert_eq!(
            tauri::async_runtime::block_on(platform_plan(app.state(), req)).unwrap_err(),
            "target_path_not_adapter_owned"
        );

        // 5 & 6. recovery_requires_plan_and_grant & recovery_plan_mismatch
        let device_root = crate::config::get_app_config_dir().join("platform/device");
        let device = DeviceIdentity::load_or_create(&device_root).unwrap();
        let req_valid: PlatformPlanRequest = serde_json::from_value(json!({
            "action": "profile_restore",
            "release": verified_release_ref(),
            "profile": exported.profile,
            "targets": ["codex"],
        }))
        .unwrap();
        let plan = tauri::async_runtime::block_on(platform_plan(app.state(), req_valid)).unwrap();
        let stored = load_plan(&plan.plan_digest).unwrap().unwrap();
        let binding = normal_binding(
            &Runtime {
                service: PlatformService::new(
                    Arc::new(Database::memory().unwrap()),
                    device_root.clone(),
                    device.clone(),
                ),
                device: device.clone(),
            },
            &stored.service_plan,
        )
        .unwrap();
        let grant_store =
            crate::platform::approval::GrantStore::new(&device_root, &device).unwrap();
        let issued = grant_store.issue(&binding).unwrap();
        let op_id = uuid::Uuid::new_v4().to_string();
        let consumed = grant_store.consume(&issued, &binding, &op_id).unwrap();
        let lock_path = device_root.join("locks/platform.lock");
        let locks = crate::platform::transaction::LockSet::acquire(vec![
            crate::platform::transaction::ProcessLock::new(
                lock_path,
                crate::platform::transaction::LockRole::Desktop,
            ),
        ])
        .unwrap();
        let ops = OperationStore::open(&device_root);
        let spec = crate::platform::transaction::OperationSpec {
            operation_id: op_id.clone(),
            action: stored.service_plan.action.clone(),
            prestate: stored.service_plan.prestate.clone(),
            params_digest: binding.params_digest().to_owned(),
            implementation_digest: stored.service_plan.implementation_digest.clone(),
        };
        let mut op = ops
            .begin_with_backups(&locks, &consumed, spec, |_| {
                Ok(crate::platform::transaction::ArtifactManifest::empty())
            })
            .unwrap();
        let op_dir = device_root.join("operations").join(&op_id);
        fs::write(
            op_dir.join("service-plan.json"),
            serde_json::to_vec(&stored.service_plan).unwrap(),
        )
        .unwrap();
        op.block("test_pending").unwrap();
        drop(locks);

        // recovery_requires_plan_and_grant (plan_digest without grant)
        let err = tauri::async_runtime::block_on(platform_recover(
            app.state(),
            PlatformRecoverRequest {
                operation_id: op_id.clone(),
                direction: PlatformRecoveryDirection::Rollback,
                plan_digest: Some("0".repeat(64)),
                grant: None,
            },
        ))
        .unwrap_err();
        assert_eq!(err, "recovery_requires_plan_and_grant");

        // recovery_plan_mismatch (wrong plan_digest with grant)
        let dummy_grant = PlatformGrant::from_grant(&issued, "0".repeat(64)).unwrap();
        let err = tauri::async_runtime::block_on(platform_recover(
            app.state(),
            PlatformRecoverRequest {
                operation_id: op_id,
                direction: PlatformRecoveryDirection::Rollback,
                plan_digest: Some("0".repeat(64)),
                grant: Some(dummy_grant),
            },
        ))
        .unwrap_err();
        assert_eq!(err, "recovery_plan_mismatch");
    }

    #[test]
    fn grant_serialization_exposes_identity_not_private_store_layout() {
        let grant = PlatformGrant {
            id: "00000000-0000-4000-8000-000000000001".to_owned(),
            plan_digest: "c".repeat(64),
            device: "device".to_owned(),
            action: operations::PROFILE_RESTORE.to_owned(),
            prestate_digest: "d".repeat(64),
            implementation_digest: "e".repeat(64),
            expires_at: "2026-12-17T00:00:00.000Z".to_owned(),
            nonce: "00000000-0000-4000-8000-000000000001".to_owned(),
        };
        let binding = GrantBinding::from_digests(
            grant.device.clone(),
            grant.action.clone(),
            grant.prestate_digest.clone(),
            "f".repeat(64),
            grant.implementation_digest.clone(),
        )
        .unwrap();
        let reconstructed = grant
            .clone()
            .into_grant(&grant.plan_digest, &binding)
            .unwrap();
        assert_eq!(reconstructed.nonce(), grant.nonce);
        let mut tampered = grant.clone();
        tampered.plan_digest = "0".repeat(64);
        assert_eq!(
            tampered
                .into_grant(&grant.plan_digest, &binding)
                .unwrap_err(),
            "grant_binding_mismatch"
        );
        let encoded = serde_json::to_value(grant).unwrap();
        assert_eq!(encoded["action"], operations::PROFILE_RESTORE);
        assert!(encoded.get("binding").is_none());
        assert!(encoded.get("expires_at_unix_ms").is_none());
    }

    #[test]
    fn upsert_agents_managed_block_strips_legacy_dev_rules_blocks() {
        let temp = tempfile::tempdir().unwrap();
        let claude_md = "# Managed Rules\n\nFollow platform governance.\n";
        let expected_managed = format!(
            "<!-- cc-switch-platform:managed:start -->\n{}\n<!-- cc-switch-platform:managed:end -->",
            claude_md.trim()
        );
        let legacy_block = "<!-- dev-rules:codex BEGIN — generated, do not edit by hand -->\n\nold dev-rules text\n\n<!-- dev-rules:codex END -->";

        // 1. Managed block followed by legacy block (china / yyy-grandma layout)
        let agents_path = temp.path().join("AGENTS.md");
        fs::write(
            &agents_path,
            format!("{expected_managed}\n\n{legacy_block}\n"),
        )
        .unwrap();
        upsert_agents_managed_block(temp.path(), claude_md).unwrap();
        assert_eq!(
            fs::read_to_string(&agents_path).unwrap(),
            format!("{expected_managed}\n")
        );

        // 2. Legacy block followed by managed block (zhifu layout)
        fs::write(
            &agents_path,
            format!("{legacy_block}\n\n{expected_managed}\n"),
        )
        .unwrap();
        upsert_agents_managed_block(temp.path(), claude_md).unwrap();
        assert_eq!(
            fs::read_to_string(&agents_path).unwrap(),
            format!("{expected_managed}\n")
        );

        // 3. Legacy block + project-specific prose + managed block (sub2api layout)
        let project_prose = "# Project Notes\n\nKeep this section.";
        fs::write(
            &agents_path,
            format!("{legacy_block}\n\n{project_prose}\n\n{expected_managed}\n"),
        )
        .unwrap();
        upsert_agents_managed_block(temp.path(), claude_md).unwrap();
        let updated = fs::read_to_string(&agents_path).unwrap();
        assert_eq!(updated, format!("{project_prose}\n\n{expected_managed}\n"));
        assert!(!updated.contains(LEGACY_DEV_RULES_START_PREFIX));
        assert!(!updated.contains(LEGACY_DEV_RULES_END));

        // 4. Fresh migration with only legacy dev-rules block
        fs::write(&agents_path, format!("{legacy_block}\n")).unwrap();
        upsert_agents_managed_block(temp.path(), claude_md).unwrap();
        assert_eq!(
            fs::read_to_string(&agents_path).unwrap(),
            format!("{expected_managed}\n")
        );
    }

    #[test]
    fn sync_cursor_rules_removes_retired_legacy_rule_and_preserves_custom_rules() {
        let temp = tempfile::tempdir().unwrap();
        let gov_src = temp.path().join("gov");
        let rules_src = gov_src.join("rules");
        fs::create_dir_all(&rules_src).unwrap();
        fs::write(rules_src.join("product-dev.mdc"), b"product dev rule\n").unwrap();

        let project_root = temp.path().join("project");
        let rules_dst = project_root.join(".cursor/rules");
        fs::create_dir_all(&rules_dst).unwrap();
        fs::write(
            rules_dst.join("dev-rules-convention.mdc"),
            b"legacy convention\n",
        )
        .unwrap();
        fs::write(rules_dst.join("custom-project.mdc"), b"custom rule\n").unwrap();

        sync_cursor_rules(&gov_src, &project_root).unwrap();

        assert!(!rules_dst.join("dev-rules-convention.mdc").exists());
        assert_eq!(
            fs::read_to_string(rules_dst.join("product-dev.mdc")).unwrap(),
            "product dev rule\n"
        );
        assert_eq!(
            fs::read_to_string(rules_dst.join("custom-project.mdc")).unwrap(),
            "custom rule\n"
        );
    }
}
