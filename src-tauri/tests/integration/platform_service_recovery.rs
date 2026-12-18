#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cc_switch_lib::platform::approval::Grant;
use cc_switch_lib::platform::device::DeviceIdentity;
use cc_switch_lib::platform::governance::{
    builtin_generator_contract, LegacyGitlink, ProjectLock, PROJECT_LOCK_PATH,
};
use cc_switch_lib::platform::profile::{PortableProfile, SourceKind};
use cc_switch_lib::platform::release::ReleaseEnvelope;
use cc_switch_lib::platform::service::{PlanRequest, PlatformService, ServiceError, ServicePlan};
use cc_switch_lib::platform::transaction::{Artifact, RecoveryDirection, TransactionError};
use cc_switch_lib::{skills_core, Database, SkillService};
use serde::{Deserialize, Serialize};

use crate::support::{ensure_test_home, test_mutex};

struct RestoreSharedHome;

impl Drop for RestoreSharedHome {
    fn drop(&mut self) {
        use_home(ensure_test_home());
    }
}

const CHILD_ENV: &str = "CC_SWITCH_PLATFORM_EXECUTOR_CONFIG";
const FAILPOINT_ENV: &str = "CC_SWITCH_PLATFORM_TEST_FAILPOINT";
const READY_ENV: &str = "CC_SWITCH_PLATFORM_TEST_READY";

#[derive(Debug, Serialize, Deserialize)]
enum ExecutorCommand {
    Apply {
        plan: Box<ServicePlan>,
        grant: Grant,
    },
    Recover {
        digest: String,
        operation_id: String,
        direction: RecoveryDirection,
        grant: Grant,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct ExecutorConfig {
    home: PathBuf,
    command: ExecutorCommand,
}

/// This is the real service executor entry point used by the parent tests. It
/// deliberately does not take the parent's test mutex: the parent holds it while
/// waiting for the deterministic failpoint and then SIGKILLs this process.
#[test]
fn executor_child() {
    let Ok(path) = std::env::var(CHILD_ENV) else {
        return;
    };
    let config: ExecutorConfig =
        serde_json::from_slice(&fs::read(path).expect("read executor config")).unwrap();
    std::env::set_var("HOME", &config.home);
    std::env::set_var("CC_SWITCH_TEST_HOME", &config.home);
    std::env::set_var(
        "CC_SWITCH_CATALOG",
        release_root().join("catalog/skills.yaml"),
    );
    let db = Arc::new(Database::init().unwrap());
    let service = service(&db, &config.home);
    match config.command {
        ExecutorCommand::Apply { plan, grant } => {
            service.apply(&plan, &grant).unwrap();
        }
        ExecutorCommand::Recover {
            digest,
            operation_id,
            direction,
            grant,
        } => {
            service
                .recover_apply(&operation_id, direction, &digest, &grant)
                .unwrap();
        }
    }
}

fn release_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("platform")
}

use cc_switch_lib::platform::legacy::{
    CommandOutput, LegacyCommand, LegacyCommandRunner, LegacyError, RunnerRequest,
};

struct NoopCommandRunner;

impl LegacyCommandRunner for NoopCommandRunner {
    fn run(&self, request: &RunnerRequest) -> Result<CommandOutput, LegacyError> {
        match request.command {
            LegacyCommand::LaunchctlPrint | LegacyCommand::LaunchctlBootout => Ok(
                CommandOutput::failure(113, b"Could not find service".to_vec()),
            ),
            LegacyCommand::ProcessList
            | LegacyCommand::TerminateProcess { .. }
            | LegacyCommand::TerminateProcessGroup { .. } => Ok(CommandOutput::success(Vec::new())),
        }
    }
}

fn service(db: &Arc<Database>, home: &Path) -> PlatformService {
    let device_root = home.join("platform-device");
    let device = DeviceIdentity::load_or_create(&device_root).unwrap();
    PlatformService::new(Arc::clone(db), device_root, device)
        .with_legacy_runner(Arc::new(NoopCommandRunner))
}

fn use_home(home: &Path) {
    fs::create_dir_all(home).unwrap();
    std::env::set_var("HOME", home);
    std::env::set_var("CC_SWITCH_TEST_HOME", home);
    std::env::set_var(
        "CC_SWITCH_CATALOG",
        release_root().join("catalog/skills.yaml"),
    );
}

fn release_compatible_profile(mut profile: PortableProfile) -> PortableProfile {
    let provenance: serde_json::Value =
        serde_json::from_slice(&fs::read(release_root().join("catalog/provenance.json")).unwrap())
            .unwrap();
    let revision = provenance["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["destination"] == "catalog/spec-pack/SKILL.md")
        .unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    for member in &mut profile.members {
        assert_eq!(member.source.kind, SourceKind::Self_);
        member.source.revision = revision.clone();
        member.catalog_revision = revision.clone();
    }
    profile.validate().unwrap();
    profile
}

fn real_profile(root: &Path) -> PortableProfile {
    let source_home = root.join("source-home");
    use_home(&source_home);
    let source_db = Arc::new(Database::memory().unwrap());
    skills_core::open(&source_db, &["codex".into()], &[]).unwrap();
    skills_core::install(&source_db, &["spec-pack".into()]).unwrap();
    release_compatible_profile(
        service(&source_db, &source_home)
            .export_profile(None)
            .unwrap(),
    )
}

fn profile_request(profile: &PortableProfile) -> PlanRequest {
    PlanRequest::ProfileRestore {
        release_root: release_root(),
        profile: profile.clone(),
        agents: vec!["codex".into()],
    }
}

fn project_request(root: &Path) -> PlanRequest {
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("AGENTS.md"), b"User project text.\n").unwrap();
    fs::write(project.join("README.md"), b"isolated\n").unwrap();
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
                path: "vendor/dev-rules".into(),
                revision,
            }),
    };
    let lock_path = project.join(PROJECT_LOCK_PATH);
    fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    fs::write(lock_path, serde_json::to_vec_pretty(&lock).unwrap()).unwrap();
    PlanRequest::ProjectApply {
        project_root: project,
        package_root: release_root().join("governance"),
    }
}

fn spawn_executor(
    root: &Path,
    home: &Path,
    command: ExecutorCommand,
    failpoint: &str,
    label: &str,
) -> Child {
    let config = root.join(format!("{label}-config.json"));
    let ready = root.join(format!("{label}-ready"));
    fs::write(
        &config,
        serde_json::to_vec(&ExecutorConfig {
            home: home.to_path_buf(),
            command,
        })
        .unwrap(),
    )
    .unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "platform_service_recovery::executor_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ENV, config)
        .env(FAILPOINT_ENV, failpoint)
        .env(READY_ENV, &ready)
        .env("HOME", home)
        .env("CC_SWITCH_TEST_HOME", home)
        .env(
            "CC_SWITCH_CATALOG",
            release_root().join("catalog/skills.yaml"),
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ready.exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("executor exited before failpoint {failpoint}: {status}");
        }
        assert!(Instant::now() < deadline, "failpoint timeout: {failpoint}");
        std::thread::sleep(Duration::from_millis(10));
    }
    child
}

fn kill(child: &mut Child) {
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success());
}

struct PendingApply {
    _temp: tempfile::TempDir,
    home: PathBuf,
    db: Arc<Database>,
    service: PlatformService,
    request: PlanRequest,
    operation_id: String,
}

fn pending_apply(kind: &str, failpoint: &str) -> PendingApply {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let home = root.join("home");
    let request = if kind == "project" {
        project_request(root)
    } else {
        profile_request(&real_profile(root))
    };
    use_home(&home);
    let db = Arc::new(Database::init().unwrap());
    let service = service(&db, &home);
    let plan = service.plan(request.clone()).unwrap();
    let grant = service.approve(&plan).unwrap();
    let mut child = spawn_executor(
        root,
        &home,
        ExecutorCommand::Apply {
            plan: Box::new(plan.clone()),
            grant: grant.clone(),
        },
        failpoint,
        "apply",
    );
    kill(&mut child);

    assert!(matches!(
        service.plan(request.clone()),
        Err(ServiceError::Transaction(
            TransactionError::PendingOperation
        ))
    ));
    assert!(matches!(
        service.apply(&plan, &grant),
        Err(ServiceError::Transaction(
            TransactionError::PendingOperation
        ))
    ));
    let pending = service.doctor().unwrap().pending_operations;
    assert_eq!(pending.len(), 1);
    let operation_id = pending[0].operation_id.clone();
    let journal = home
        .join("platform-device/operations")
        .join(&operation_id)
        .join("journal.json");
    let before = fs::read(&journal).unwrap();
    let preview = service.recover_preview(&operation_id).unwrap();
    assert_eq!(preview.plan, plan);
    assert!(!preview.recovery.allowed_directions.is_empty());
    assert_eq!(fs::read(&journal).unwrap(), before);

    PendingApply {
        _temp: temp,
        home,
        db,
        service,
        request,
        operation_id,
    }
}

fn recover(pending: &PendingApply, direction: RecoveryDirection) {
    let preview = pending
        .service
        .recover_preview(&pending.operation_id)
        .unwrap();
    let digest = PlatformService::recovery_digest(&preview.recovery, direction).unwrap();
    let grant = pending
        .service
        .approve_recovery(&pending.operation_id, direction, &digest)
        .unwrap_or_else(|error| panic!("approve {direction:?}: {error:?}; {preview:?}"));
    pending
        .service
        .recover_apply(&pending.operation_id, direction, &digest, &grant)
        .unwrap();
    let doctor = pending.service.doctor().unwrap();
    assert!(doctor.pending_operations.is_empty());
    assert!(doctor.integrity_errors.is_empty());
    assert!(doctor.legacy_writer_errors.is_empty());
    assert!(doctor.skills.broken.is_empty());
    pending.service.plan(pending.request.clone()).unwrap();
}

#[test]
fn real_executor_sigkill_before_publication_never_creates_unconsumable_pending() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;
    for kind in ["profile", "project"] {
        let backup_point = if kind == "profile" {
            "begin_machine_backup_durable"
        } else {
            "begin_project_backup_durable"
        };
        for failpoint in [
            "begin_private_directory_durable",
            "begin_service_plan_durable",
            backup_point,
            "begin_journal_durable",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let home = root.join("home");
            let request = if kind == "project" {
                project_request(root)
            } else {
                profile_request(&real_profile(root))
            };
            use_home(&home);
            let db = Arc::new(Database::init().unwrap());
            let service = service(&db, &home);
            let plan = service.plan(request.clone()).unwrap();
            let grant = service.approve(&plan).unwrap();
            let mut child = spawn_executor(
                root,
                &home,
                ExecutorCommand::Apply {
                    plan: Box::new(plan),
                    grant,
                },
                failpoint,
                "early-apply",
            );
            kill(&mut child);

            assert!(service.doctor().unwrap().pending_operations.is_empty());
            service.plan(request.clone()).unwrap();
            let replay_plan = service.plan(request.clone()).unwrap();
            let replay_grant = service.approve(&replay_plan).unwrap();
            service.apply(&replay_plan, &replay_grant).unwrap();
            assert!(service.doctor().unwrap().pending_operations.is_empty());
            let operations = home.join("platform-device/operations");
            assert!(fs::read_dir(operations).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".begin-")));
        }
    }
}

#[test]
fn ordinary_begin_setup_failure_cleans_private_directory_and_allows_retry() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let home = root.join("home");
    let request = profile_request(&real_profile(root));
    use_home(&home);
    let db = Arc::new(Database::init().unwrap());
    let service = service(&db, &home);
    let plan = service.plan(request).unwrap();
    let grant = service.approve(&plan).unwrap();
    std::env::set_var("CC_SWITCH_PLATFORM_TEST_ERROR", "begin_backup_write");
    assert!(service.apply(&plan, &grant).is_err());
    std::env::remove_var("CC_SWITCH_PLATFORM_TEST_ERROR");
    assert!(service.doctor().unwrap().pending_operations.is_empty());
    assert_eq!(
        fs::read_dir(home.join("platform-device/operations"))
            .unwrap()
            .count(),
        0
    );
    let grant = service.approve(&plan).unwrap();
    service.apply(&plan, &grant).unwrap();
}

#[test]
fn terminal_cleanup_failure_is_retried_by_service_without_a_new_recovery_grant() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;
    let pending = pending_apply("profile", "journal_staging");
    let digest = PlatformService::recovery_digest(
        &pending
            .service
            .recover_preview(&pending.operation_id)
            .unwrap()
            .recovery,
        RecoveryDirection::Rollback,
    )
    .unwrap();
    let grant = pending
        .service
        .approve_recovery(&pending.operation_id, RecoveryDirection::Rollback, &digest)
        .unwrap();
    std::env::set_var(
        "CC_SWITCH_PLATFORM_TEST_ERROR",
        "cleanup_before_journal_remove",
    );
    assert!(matches!(
        pending.service.recover_apply(
            &pending.operation_id,
            RecoveryDirection::Rollback,
            &digest,
            &grant,
        ),
        Err(ServiceError::Transaction(TransactionError::Handler(
            "cleanup_test_error"
        )))
    ));
    std::env::remove_var("CC_SWITCH_PLATFORM_TEST_ERROR");
    assert_eq!(
        pending.service.doctor().unwrap().pending_operations[0].phase,
        cc_switch_lib::platform::transaction::Phase::RolledBack
    );
    // Plan and approve are read-only: they permit planning past a terminal
    // RolledBack operation without mutating operations/ outside platform.lock.
    let plan = pending.service.plan(pending.request.clone()).unwrap();
    assert_eq!(
        pending.service.doctor().unwrap().pending_operations.len(),
        1
    );
    let apply_grant = pending.service.approve(&plan).unwrap();
    assert_eq!(
        pending.service.doctor().unwrap().pending_operations.len(),
        1
    );
    // Lock-held apply cleans up the terminal operation without needing a new
    // recovery grant and then completes normally.
    pending.service.apply(&plan, &apply_grant).unwrap();
    assert!(pending
        .service
        .doctor()
        .unwrap()
        .pending_operations
        .is_empty());
}

#[test]
fn real_executor_sigkill_blocks_recovers_and_doctors_at_each_commit_boundary() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;
    for (failpoint, direction) in [
        ("begin_operation_published", RecoveryDirection::Rollback),
        ("journal_staging", RecoveryDirection::Rollback),
        ("profile_first_publish", RecoveryDirection::Rollback),
        ("profile_db_committed", RecoveryDirection::RollForward),
    ] {
        let pending = pending_apply("profile", failpoint);
        recover(&pending, direction);
        let state = skills_core::doctor(&pending.db).unwrap();
        match direction {
            RecoveryDirection::Rollback => {
                assert!(state.library.is_empty());
                assert!(!SkillService::resolve_ssot_dir().join("spec-pack").exists());
            }
            RecoveryDirection::RollForward => {
                assert_eq!(state.library.len(), 1);
                assert_eq!(state.library[0].name, "spec-pack");
                assert_eq!(
                    fs::read_link(pending.home.join(".codex/skills/spec-pack")).unwrap(),
                    SkillService::resolve_ssot_dir().join("spec-pack")
                );
            }
        }
    }
}

#[test]
fn real_executor_sigkill_during_rollback_requires_a_new_direction_grant() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;
    let pending = pending_apply("profile", "profile_db_committed");
    let root = pending.home.parent().unwrap();
    let digest = PlatformService::recovery_digest(
        &pending
            .service
            .recover_preview(&pending.operation_id)
            .unwrap()
            .recovery,
        RecoveryDirection::Rollback,
    )
    .unwrap();
    let first = pending
        .service
        .approve_recovery(&pending.operation_id, RecoveryDirection::Rollback, &digest)
        .unwrap();
    let mut child = spawn_executor(
        root,
        &pending.home,
        ExecutorCommand::Recover {
            digest,
            operation_id: pending.operation_id.clone(),
            direction: RecoveryDirection::Rollback,
            grant: first,
        },
        "rollback_first_remove",
        "rollback",
    );
    kill(&mut child);
    let preview = pending
        .service
        .recover_preview(&pending.operation_id)
        .unwrap();
    assert_eq!(
        preview.recovery.allowed_directions,
        vec![RecoveryDirection::Rollback]
    );
    recover(&pending, RecoveryDirection::Rollback);
    assert!(skills_core::doctor(&pending.db).unwrap().library.is_empty());
}

#[test]
fn real_project_executor_sigkill_restores_original_content() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;
    for failpoint in ["project_first_publish", "project_writes_complete"] {
        let pending = pending_apply("project", failpoint);
        let project = pending.home.parent().unwrap().join("project");
        if failpoint == "project_writes_complete" {
            // Every generator output is durable, but final project::check and
            // journal verification/cleanup have not run after the real SIGKILL.
            assert!(project.join(".cursor/rules/product-dev.mdc").is_file());
            assert!(!project.join(".cc-switch/project-state.json").exists());
            assert_ne!(
                fs::read_to_string(project.join("AGENTS.md")).unwrap(),
                "User project text.\n"
            );
        }
        recover(&pending, RecoveryDirection::Rollback);
        assert_eq!(
            fs::read_to_string(project.join("AGENTS.md")).unwrap(),
            "User project text.\n"
        );
        assert!(!project.join(".cc-switch/project-state.json").exists());
        assert!(!project.join(".cursor/rules/product-dev.mdc").exists());
    }
}

#[test]
fn real_project_executor_sigkill_rolls_forward_approved_snapshot() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;
    let pending = pending_apply("project", "project_writes_committed");
    let project = pending.home.parent().unwrap().join("project");
    recover(&pending, RecoveryDirection::RollForward);
    assert!(!project.join(".cc-switch/project-state.json").exists());
    assert!(project.join(".cursor/rules/product-dev.mdc").is_file());
    PlatformService::check_project(&project, &release_root().join("governance")).unwrap();
}

#[test]
fn project_roll_forward_rejects_changed_snapshot_content() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;
    let pending = pending_apply("project", "project_writes_committed");
    let backup = pending
        .home
        .join("platform-device/operations")
        .join(&pending.operation_id)
        .join("backups/project-prestate.json");
    let mut snapshot: serde_json::Value =
        serde_json::from_slice(&fs::read(&backup).unwrap()).unwrap();
    snapshot["version"] = serde_json::Value::String("changed-snapshot".to_owned());
    fs::write(&backup, serde_json::to_vec(&snapshot).unwrap()).unwrap();

    let digest = PlatformService::recovery_digest(
        &pending
            .service
            .recover_preview(&pending.operation_id)
            .unwrap()
            .recovery,
        RecoveryDirection::RollForward,
    )
    .unwrap();
    let grant = pending
        .service
        .approve_recovery(
            &pending.operation_id,
            RecoveryDirection::RollForward,
            &digest,
        )
        .unwrap();
    let result = pending.service.recover_apply(
        &pending.operation_id,
        RecoveryDirection::RollForward,
        &digest,
        &grant,
    );
    assert!(matches!(
        result,
        Err(ServiceError::Transaction(TransactionError::ArtifactChanged))
    ));
    assert_eq!(
        pending.service.doctor().unwrap().pending_operations.len(),
        1
    );
}

#[test]
fn profile_recovery_rejects_authenticated_snapshot_from_another_prestate() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;
    let pending = pending_apply("profile", "journal_staging");
    let operation_root = pending
        .home
        .join("platform-device/operations")
        .join(&pending.operation_id);
    let backup = operation_root.join("backups/machine-prestate.json");
    let mut snapshot: serde_json::Value =
        serde_json::from_slice(&fs::read(&backup).unwrap()).unwrap();
    snapshot["core_empty"] = serde_json::Value::Bool(
        !snapshot["core_empty"]
            .as_bool()
            .expect("machine core_empty"),
    );
    fs::write(&backup, serde_json::to_vec(&snapshot).unwrap()).unwrap();
    let replacement = Artifact::capture(&backup).unwrap();
    let journal = operation_root.join("journal.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    manifest["backups"]["artifacts"][0]["digest"] = serde_json::Value::String(replacement.digest);
    fs::write(&journal, serde_json::to_vec(&manifest).unwrap()).unwrap();

    let digest = PlatformService::recovery_digest(
        &pending
            .service
            .recover_preview(&pending.operation_id)
            .unwrap()
            .recovery,
        RecoveryDirection::Rollback,
    )
    .unwrap();
    let grant = pending
        .service
        .approve_recovery(&pending.operation_id, RecoveryDirection::Rollback, &digest)
        .unwrap();
    assert!(matches!(
        pending.service.recover_apply(
            &pending.operation_id,
            RecoveryDirection::Rollback,
            &digest,
            &grant,
        ),
        Err(ServiceError::PrestateConflict)
    ));
    assert_eq!(
        pending.service.doctor().unwrap().pending_operations.len(),
        1
    );
}

#[test]
fn project_recovery_rejects_authenticated_snapshot_from_another_prestate() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;
    let pending = pending_apply("project", "project_writes_committed");
    let operation_root = pending
        .home
        .join("platform-device/operations")
        .join(&pending.operation_id);
    let backup = operation_root.join("backups/project-prestate.json");
    let mut snapshot: serde_json::Value =
        serde_json::from_slice(&fs::read(&backup).unwrap()).unwrap();
    snapshot["version"] = serde_json::Value::String("another-authenticated-state".to_owned());
    fs::write(&backup, serde_json::to_vec(&snapshot).unwrap()).unwrap();
    let replacement = Artifact::capture(&backup).unwrap();
    let journal = operation_root.join("journal.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    manifest["backups"]["artifacts"][0]["digest"] = serde_json::Value::String(replacement.digest);
    fs::write(&journal, serde_json::to_vec(&manifest).unwrap()).unwrap();

    let digest = PlatformService::recovery_digest(
        &pending
            .service
            .recover_preview(&pending.operation_id)
            .unwrap()
            .recovery,
        RecoveryDirection::Rollback,
    )
    .unwrap();
    let grant = pending
        .service
        .approve_recovery(&pending.operation_id, RecoveryDirection::Rollback, &digest)
        .unwrap();
    assert!(matches!(
        pending.service.recover_apply(
            &pending.operation_id,
            RecoveryDirection::Rollback,
            &digest,
            &grant,
        ),
        Err(ServiceError::PrestateConflict)
    ));
}

#[test]
fn doctor_preserves_pending_recovery_when_skills_doctor_and_integrity_fail() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;
    let pending = pending_apply("profile", "journal_staging");
    pending
        .db
        .set_setting("skills_core_v1", "not-valid-json")
        .unwrap();
    let report = pending.service.doctor().unwrap();
    assert_eq!(report.pending_operations.len(), 1);
    assert_eq!(
        report.pending_operations[0].operation_id,
        pending.operation_id
    );
    assert!(report
        .integrity_errors
        .iter()
        .any(|error| error.starts_with("skills_doctor:")));
    assert!(report
        .integrity_errors
        .iter()
        .any(|error| error.starts_with("skills_state:")));
    assert_eq!(report.skills.schema, 1);
    pending
        .service
        .recover_preview(&pending.operation_id)
        .unwrap();
    pending
        .service
        .approve_recovery(
            &pending.operation_id,
            RecoveryDirection::Rollback,
            &PlatformService::recovery_digest(
                &pending
                    .service
                    .recover_preview(&pending.operation_id)
                    .unwrap()
                    .recovery,
                RecoveryDirection::Rollback,
            )
            .unwrap(),
        )
        .unwrap();
}

#[test]
fn project_recovery_preserves_third_state_and_parent_symlink() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;

    let pending = pending_apply("project", "project_first_publish");
    let project = pending.home.parent().unwrap().join("project");
    let changed = fs::read_dir(project.join(".cursor/rules"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(&changed, b"external third state").unwrap();
    let digest = PlatformService::recovery_digest(
        &pending
            .service
            .recover_preview(&pending.operation_id)
            .unwrap()
            .recovery,
        RecoveryDirection::Rollback,
    )
    .unwrap();
    let grant = pending
        .service
        .approve_recovery(&pending.operation_id, RecoveryDirection::Rollback, &digest)
        .unwrap();
    assert!(pending
        .service
        .recover_apply(
            &pending.operation_id,
            RecoveryDirection::Rollback,
            &digest,
            &grant
        )
        .is_err());
    assert_eq!(fs::read(&changed).unwrap(), b"external third state");
    assert_eq!(
        pending.service.doctor().unwrap().pending_operations.len(),
        1
    );

    let pending = pending_apply("project", "project_writes_complete");
    let project = pending.home.parent().unwrap().join("project");
    let rules = project.join(".cursor/rules");
    let outside = pending.home.parent().unwrap().join("outside-rules");
    fs::rename(&rules, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &rules).unwrap();
    let digest = PlatformService::recovery_digest(
        &pending
            .service
            .recover_preview(&pending.operation_id)
            .unwrap()
            .recovery,
        RecoveryDirection::Rollback,
    )
    .unwrap();
    let grant = pending
        .service
        .approve_recovery(&pending.operation_id, RecoveryDirection::Rollback, &digest)
        .unwrap();
    assert!(pending
        .service
        .recover_apply(
            &pending.operation_id,
            RecoveryDirection::Rollback,
            &digest,
            &grant
        )
        .is_err());
    assert!(outside.join("product-dev.mdc").is_file());
    assert_eq!(
        pending.service.doctor().unwrap().pending_operations.len(),
        1
    );
}

#[test]
fn recovery_succeeds_after_app_upgrade_changes_implementation_digest() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _restore_home = RestoreSharedHome;
    let pending = pending_apply("profile", "profile_first_publish");
    let operation_root = pending
        .home
        .join("platform-device")
        .join("operations")
        .join(&pending.operation_id);
    let previous_implementation = "1".repeat(64);

    let plan_path = operation_root.join("service-plan.json");
    let mut old_plan: cc_switch_lib::platform::service::ServicePlan =
        serde_json::from_slice(&fs::read(&plan_path).unwrap()).unwrap();
    assert_ne!(old_plan.implementation_digest, previous_implementation);
    old_plan.implementation_digest = previous_implementation.clone();
    fs::write(&plan_path, serde_json::to_vec(&old_plan).unwrap()).unwrap();

    let journal_path = operation_root.join("journal.json");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    journal["binding"]["implementation_digest"] =
        serde_json::Value::String(previous_implementation.clone());
    fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();

    // Normal approve still rejects plans built by an older binary.
    assert!(matches!(
        pending.service.approve(&old_plan),
        Err(ServiceError::ImplementationMismatch)
    ));

    // Recovery preview exposes both original and current implementation digests.
    let preview = pending
        .service
        .recover_preview(&pending.operation_id)
        .unwrap();
    assert_eq!(
        preview.original_implementation_digest,
        previous_implementation
    );
    assert_ne!(
        preview.current_implementation_digest,
        previous_implementation
    );
    assert_eq!(
        preview.recovery.allowed_directions,
        vec![RecoveryDirection::Rollback]
    );

    // Approving and executing recovery binds the current binary and succeeds.
    let digest =
        PlatformService::recovery_digest(&preview.recovery, RecoveryDirection::Rollback).unwrap();
    let grant = pending
        .service
        .approve_recovery(&pending.operation_id, RecoveryDirection::Rollback, &digest)
        .unwrap();
    pending
        .service
        .recover_apply(
            &pending.operation_id,
            RecoveryDirection::Rollback,
            &digest,
            &grant,
        )
        .unwrap();
    assert!(pending
        .service
        .doctor()
        .unwrap()
        .pending_operations
        .is_empty());
    let state = skills_core::doctor(&pending.db).unwrap();
    assert!(!state.open);
    assert!(state.library.is_empty());
}
