use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cc_switch_lib::platform::approval::{ApprovalError, GrantBinding, GrantStore};
use cc_switch_lib::platform::device::DeviceIdentity;
use cc_switch_lib::platform::governance::{
    builtin_generator_contract, LegacyGitlink, ProjectLock, PROJECT_LOCK_PATH,
};
use cc_switch_lib::platform::legacy::{
    CommandOutput, LegacyCommand, LegacyCommandRunner, RunnerRequest,
};
use cc_switch_lib::platform::machine;
use cc_switch_lib::platform::profile::{
    CatalogRef, FrozenCatalog, FrozenCatalogSkill, FrozenSource, PortableProfile, SourceKind,
};
use cc_switch_lib::platform::release::ReleaseEnvelope;
use cc_switch_lib::platform::service::{
    ApplyOutcome, LegacyMode, PlanParams, PlanRequest, PlatformService, ServiceError, ServicePlan,
};
use cc_switch_lib::platform::transaction::{
    Artifact, ArtifactManifest, LockRole, LockSet, OperationSpec, OperationStore, ProcessLock,
    RecoveryDirection, TransactionError,
};
use cc_switch_lib::{skills_core, Database, SkillService};

use crate::support::{ensure_test_home, reset_test_fs, test_mutex};

fn release_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .join("platform")
}

fn release_self_revision() -> String {
    let provenance: serde_json::Value =
        serde_json::from_slice(&fs::read(release_root().join("catalog/provenance.json")).unwrap())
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

fn release_compatible_profile(mut profile: PortableProfile) -> PortableProfile {
    let revision = release_self_revision();
    for member in &mut profile.members {
        assert_eq!(member.source.kind, SourceKind::Self_);
        member.source.revision = revision.clone();
        member.catalog_revision = revision.clone();
    }
    profile.validate().unwrap();
    profile
}

fn use_home(path: &Path) {
    fs::create_dir_all(path).unwrap();
    std::env::set_var("CC_SWITCH_TEST_HOME", path);
    std::env::set_var("HOME", path);
    std::env::set_var(
        "CC_SWITCH_CATALOG",
        release_root().join("catalog/skills.yaml"),
    );
}

fn make_service(db: &Arc<Database>, home: &Path, _mode: LegacyMode) -> PlatformService {
    make_production_service(db, home, Arc::new(FixedCommandRunner::new(false, true)))
}

fn make_production_service(
    db: &Arc<Database>,
    home: &Path,
    runner: Arc<FixedCommandRunner>,
) -> PlatformService {
    let device_root = home.join("platform-device");
    let device = DeviceIdentity::load_or_create(&device_root).unwrap();
    PlatformService::new(Arc::clone(db), device_root, device).with_legacy_runner(runner)
}

struct FixedRunnerState {
    loaded: bool,
    bootout_stops: bool,
    calls: Vec<LegacyCommand>,
}

struct FixedCommandRunner {
    state: Mutex<FixedRunnerState>,
}

impl FixedCommandRunner {
    fn new(loaded: bool, bootout_stops: bool) -> Self {
        Self {
            state: Mutex::new(FixedRunnerState {
                loaded,
                bootout_stops,
                calls: Vec::new(),
            }),
        }
    }

    fn calls(&self) -> Vec<LegacyCommand> {
        self.state.lock().unwrap().calls.clone()
    }

    fn is_loaded(&self) -> bool {
        self.state.lock().unwrap().loaded
    }
}

impl LegacyCommandRunner for FixedCommandRunner {
    fn run(
        &self,
        request: &RunnerRequest,
    ) -> Result<CommandOutput, cc_switch_lib::platform::legacy::LegacyError> {
        assert_eq!(request.timeout(), Duration::from_secs(5));
        let mut state = self.state.lock().unwrap();
        state.calls.push(request.command.clone());
        match request.command {
            LegacyCommand::LaunchctlPrint if state.loaded => Ok(CommandOutput::success(
                b"local.dev-rules.sync = {\n state = running\n pid = 4242\n}".to_vec(),
            )),
            LegacyCommand::LaunchctlPrint => Ok(CommandOutput::failure(
                113,
                b"Could not find service".to_vec(),
            )),
            LegacyCommand::LaunchctlBootout => {
                if state.bootout_stops {
                    state.loaded = false;
                }
                Ok(CommandOutput::success(Vec::new()))
            }
            LegacyCommand::ProcessList => Ok(CommandOutput::success(Vec::new())),
            LegacyCommand::TerminateProcess { .. }
            | LegacyCommand::TerminateProcessGroup { .. } => Ok(CommandOutput::success(Vec::new())),
        }
    }
}

fn write_launch_agent(home: &Path) {
    let path = home.join("Library/LaunchAgents/local.dev-rules.sync.plist");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>local.dev-rules.sync</string>
<key>ProgramArguments</key><array><string>/bin/bash</string><string>-lc</string><string>{0}/Codes/dev-rules/sync.sh --pull</string></array>
<key>EnvironmentVariables</key><dict><key>HOME</key><string>{0}</string><key>DEV_RULES_HOME</key><string>{0}/Codes/dev-rules</string></dict>
</dict></plist>"#,
        home.display()
    );
    fs::write(path, body).unwrap();
}

fn production_profile(root: &Path) -> PortableProfile {
    let source = root.join("source");
    use_home(&source);
    let db = Arc::new(Database::memory().unwrap());
    skills_core::open(&db, &["codex".into()], &[]).unwrap();
    skills_core::install(&db, &["spec-pack".into()]).unwrap();
    release_compatible_profile(
        make_service(&db, &source, LegacyMode::Production)
            .export_profile(None)
            .unwrap(),
    )
}

fn request(profile: &PortableProfile) -> PlanRequest {
    PlanRequest::ProfileRestore {
        release_root: release_root(),
        profile: profile.clone(),
        agents: vec!["codex".into()],
    }
}

fn extract_local_plan(plan: &ServicePlan) -> cc_switch_lib::platform::profile::PortablePlan {
    match &plan.params {
        PlanParams::ProfileRestore { local_plan, .. } => local_plan.clone(),
        _ => panic!("profile plan expected"),
    }
}

#[test]
fn real_self_profile_a_to_b_and_operation_guards() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-service-real");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();

    // Machine A installs a real catalog-managed self package. No Git package is
    // materialized and the export contains no machine A Agent/path/device state.
    let home_a = root.join("a");
    use_home(&home_a);
    let db_a = Arc::new(Database::memory().unwrap());
    skills_core::open(&db_a, &["codex".into()], &[]).unwrap();
    skills_core::install(&db_a, &["spec-pack".into()]).unwrap();
    let service_a = make_service(&db_a, &home_a, LegacyMode::Production);
    let profile = release_compatible_profile(service_a.export_profile(None).unwrap());
    assert_eq!(profile.members.len(), 1);
    assert_eq!(profile.members[0].name, "spec-pack");
    assert_eq!(profile.members[0].source.kind, SourceKind::Self_);
    let portable = profile.canonical_json().unwrap();
    assert!(!portable.contains("codex"));
    assert!(!portable.contains(&home_a.display().to_string()));
    assert!(!portable.contains("device"));
    assert!(!portable.contains("in_use_agents"));

    // A Git member without a proven offline release package fails before any
    // resolver or network path is invoked.
    let mut git_profile = profile.clone();
    git_profile.members[0].source.kind = SourceKind::Git;
    let home_git = root.join("git-request");
    use_home(&home_git);
    let db_git = Arc::new(Database::memory().unwrap());
    let service_git = make_service(&db_git, &home_git, LegacyMode::Production);
    assert!(matches!(
        service_git.plan(request(&git_profile)),
        Err(ServiceError::PackageUnavailable(name)) if name == "spec-pack"
    ));

    // Matching digest/path is not enough: a self package must retain the exact
    // repository and revision recorded by the verified release provenance.
    let mut forged_revision = profile.clone();
    forged_revision.members[0].source.revision = "b".repeat(40);
    forged_revision.members[0].catalog_revision = "b".repeat(40);
    forged_revision.validate().unwrap();
    assert!(matches!(
        service_git.plan(request(&forged_revision)),
        Err(ServiceError::PackageUnavailable(name)) if name == "spec-pack"
    ));
    let mut forged_repo = profile.clone();
    forged_repo.catalog.repo = "https://github.com/example/forged-catalog.git".to_owned();
    forged_repo.members[0].source.repo = forged_repo.catalog.repo.clone();
    forged_repo.validate().unwrap();
    assert!(matches!(
        service_git.plan(request(&forged_repo)),
        Err(ServiceError::PackageUnavailable(name)) if name == "spec-pack"
    ));

    // Machine B has an unrelated foreign file. Planning must preserve it and
    // must not create grant, operation, lock or Skills SSOT directories.
    let home_b = root.join("b");
    use_home(&home_b);
    let foreign = home_b.join(".codex/skills/keep/SKILL.md");
    fs::create_dir_all(foreign.parent().unwrap()).unwrap();
    fs::write(&foreign, b"foreign survivor\n").unwrap();
    let db_b = Arc::new(Database::memory().unwrap());
    let service_b = make_service(&db_b, &home_b, LegacyMode::Production);
    let plan = service_b.plan(request(&profile)).unwrap();
    let device_b = home_b.join("platform-device");
    assert!(!device_b.join("grants").exists());
    assert!(!device_b.join("operations").exists());
    assert!(!device_b.join("locks").exists());
    assert!(!SkillService::resolve_ssot_dir().exists());
    let grant = service_b.approve(&plan).unwrap();

    let mut changed = plan.clone();
    let PlanParams::ProfileRestore { local_plan, .. } = &mut changed.params else {
        unreachable!()
    };
    local_plan.profile.follow_catalog = !local_plan.profile.follow_catalog;
    assert!(matches!(
        service_b.apply(&changed, &grant),
        Err(ServiceError::Approval(ApprovalError::ParamsMismatch))
    ));
    assert!(!SkillService::resolve_ssot_dir().exists());

    let expired = service_b
        .approve_with_ttl(&plan, Duration::from_millis(1))
        .unwrap();
    std::thread::sleep(Duration::from_millis(20));
    assert!(matches!(
        service_b.apply(&plan, &expired),
        Err(ServiceError::Approval(ApprovalError::Expired))
    ));

    let applied = service_b.apply(&plan, &grant).unwrap();
    assert_eq!(applied.outcome, ApplyOutcome::Applied);
    let library = SkillService::resolve_ssot_dir().join("spec-pack");
    let projection = home_b.join(".codex/skills/spec-pack");
    assert_eq!(fs::read_link(&projection).unwrap(), library);
    assert_eq!(
        fs::read(library.join("SKILL.md")).unwrap(),
        fs::read(release_root().join("catalog/spec-pack/SKILL.md")).unwrap()
    );
    assert_eq!(fs::read(&foreign).unwrap(), b"foreign survivor\n");
    let doctor = service_b.doctor().unwrap();
    assert_eq!(doctor.skills.in_use_agents, vec!["codex"]);
    assert_eq!(doctor.skills.library.len(), 1);
    assert!(doctor.pending_operations.is_empty());
    assert!(doctor.integrity_errors.is_empty());
    assert!(doctor
        .operations
        .iter()
        .any(|operation| operation.id == "host-clean.apply" && !operation.enabled));

    let replay_result = service_b.apply(&plan, &grant);
    assert!(
        matches!(
            replay_result,
            Err(ServiceError::Approval(ApprovalError::Replay))
        ),
        "unexpected grant replay result: {replay_result:?}"
    );
    let replay_grant = service_b.approve(&plan).unwrap();
    let replay = service_b.apply(&plan, &replay_grant).unwrap();
    assert_eq!(replay.outcome, ApplyOutcome::NoOp);
    assert_eq!(fs::read(&foreign).unwrap(), b"foreign survivor\n");

    // A same-name foreign projection is a conflict, never an adoption.
    let home_conflict = root.join("conflict");
    use_home(&home_conflict);
    let db_conflict = Arc::new(Database::memory().unwrap());
    let conflict_service = make_service(&db_conflict, &home_conflict, LegacyMode::Production);
    let occupied = home_conflict.join(".codex/skills/spec-pack/SKILL.md");
    fs::create_dir_all(occupied.parent().unwrap()).unwrap();
    fs::write(&occupied, b"do not overwrite\n").unwrap();
    assert!(matches!(
        conflict_service.plan(request(&profile)),
        Err(ServiceError::ForeignConflict(_))
    ));
    assert_eq!(fs::read(&occupied).unwrap(), b"do not overwrite\n");

    // Build a real durable intent/backup and abandon it. This exercises pending
    // recovery semantics, not service-executor SIGKILL coverage.
    let home_pending = root.join("pending");
    use_home(&home_pending);
    let db_pending = Arc::new(Database::memory().unwrap());
    let pending_service = make_service(&db_pending, &home_pending, LegacyMode::Production);
    let pending_plan = pending_service.plan(request(&profile)).unwrap();
    let blocked_grant = pending_service.approve(&pending_plan).unwrap();
    let pending_device_root = home_pending.join("platform-device");
    let pending_device = DeviceIdentity::load_or_create(&pending_device_root).unwrap();
    let params = serde_json::to_value(&pending_plan.params).unwrap();
    let binding = GrantBinding::new(
        &pending_device,
        pending_plan.action.clone(),
        pending_plan.prestate.digest.clone(),
        &params,
        pending_plan.implementation_digest.clone(),
    )
    .unwrap();
    let grants = GrantStore::new(&pending_device_root, &pending_device).unwrap();
    let abandoned_grant = grants.issue(&binding).unwrap();
    let operation_id = uuid::Uuid::new_v4().to_string();
    let consumed = grants
        .consume(&abandoned_grant, &binding, &operation_id)
        .unwrap();
    let locks = LockSet::acquire(vec![ProcessLock::new(
        pending_device_root.join("locks/platform.lock"),
        LockRole::Desktop,
    )])
    .unwrap();
    let operations = OperationStore::new(&pending_device_root).unwrap();
    let snapshot = machine::capture(&db_pending, &extract_local_plan(&pending_plan)).unwrap();
    let operation = operations
        .begin_with_backups(
            &locks,
            &consumed,
            OperationSpec {
                operation_id: operation_id.clone(),
                action: pending_plan.action.clone(),
                prestate: pending_plan.prestate.clone(),
                params_digest: binding.params_digest().to_owned(),
                implementation_digest: pending_plan.implementation_digest.clone(),
            },
            |root| {
                fs::write(
                    root.join("service-plan.json"),
                    serde_json::to_vec(&pending_plan).unwrap(),
                )
                .unwrap();
                let backup = root.join("backups/machine-prestate.json");
                fs::write(&backup, serde_json::to_vec(&snapshot).unwrap()).unwrap();
                Ok(ArtifactManifest {
                    artifacts: vec![Artifact::capture(&backup)?],
                })
            },
        )
        .unwrap();
    let operation_root = pending_device_root.join("operations").join(&operation_id);
    drop(operation);
    drop(locks);

    assert!(matches!(
        pending_service.apply(&pending_plan, &blocked_grant),
        Err(ServiceError::Transaction(
            TransactionError::PendingOperation
        ))
    ));
    let journal = operation_root.join("journal.json");
    let before = fs::read(&journal).unwrap();
    let preview = pending_service.recover_preview(&operation_id).unwrap();
    assert_eq!(fs::read(&journal).unwrap(), before);
    assert_eq!(preview.plan, pending_plan);
    assert_eq!(
        preview.recovery.allowed_directions,
        vec![RecoveryDirection::Rollback]
    );
    assert_eq!(
        pending_service.doctor().unwrap().pending_operations.len(),
        1
    );

    let digest = PlatformService::recovery_digest(
        &pending_service
            .recover_preview(&operation_id)
            .unwrap()
            .recovery,
        RecoveryDirection::Rollback,
    )
    .unwrap();
    let recovery_grant = pending_service
        .approve_recovery(&operation_id, RecoveryDirection::Rollback, &digest)
        .unwrap();
    assert!(matches!(
        pending_service.recover_apply(
            &operation_id,
            RecoveryDirection::RollForward,
            &digest,
            &recovery_grant
        ),
        Err(ServiceError::Transaction(TransactionError::InvalidPhase))
    ));
    let recovered = pending_service
        .recover_apply(
            &operation_id,
            RecoveryDirection::Rollback,
            &digest,
            &recovery_grant,
        )
        .unwrap();
    assert_eq!(recovered.allowed_directions, Vec::new());
    assert!(pending_service
        .doctor()
        .unwrap()
        .pending_operations
        .is_empty());

    // Production adapter behavior is exercised below with a fixed-command mock
    // runner and real isolated filesystem fixtures; no host command is run.
}

fn write_draft(home: &Path, name: &str, body: &str) {
    let source = home.join(name);
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {body}\n---\n{body}\n"),
    )
    .unwrap();
    // The caller imports this exact source through the real Core.
}

fn import_draft(db: &Arc<Database>, home: &Path, name: &str, body: &str) {
    write_draft(home, name, body);
    skills_core::import_paths(db, &[home.join(name)]).unwrap();
}

fn assert_link(path: &Path, target: &Path) {
    assert_eq!(fs::read_link(path).unwrap(), target);
}

#[test]
fn profile_restore_merges_mixed_workset_and_rolls_back_as_one_batch() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-service-merge");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();

    let source_home = root.join("source");
    use_home(&source_home);
    let source_db = Arc::new(Database::memory().unwrap());
    skills_core::open(&source_db, &["codex".into()], &[]).unwrap();
    skills_core::install(&source_db, &["spec-pack".into(), "upstream-merge".into()]).unwrap();
    let source_service = make_service(&source_db, &source_home, LegacyMode::Production);
    let profile = release_compatible_profile(source_service.export_profile(None).unwrap());

    let home = root.join("target");
    use_home(&home);
    let db = Arc::new(Database::memory().unwrap());
    skills_core::open(&db, &["codex".into()], &[]).unwrap();
    skills_core::install(&db, &["xj-review".into(), "spec-pack".into()]).unwrap();
    let raw = db.get_setting("skills_core_v1").unwrap().unwrap();
    let mut ledger: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let installed = profile
        .members
        .iter()
        .find(|member| member.name == "spec-pack")
        .unwrap();
    for entry in ledger["library"].as_array_mut().unwrap() {
        if entry["name"] == "spec-pack" {
            entry["catalog_revision"] = serde_json::json!(installed.catalog_revision);
            entry["source"] = serde_json::to_value(&installed.source).unwrap();
        }
    }
    db.set_setting("skills_core_v1", &ledger.to_string())
        .unwrap();
    import_draft(&db, &home, "local-note", "private draft");
    skills_core::agents_add(&db, "claude").unwrap();
    let unmanaged = home.join(".gemini/skills/unmanaged/SKILL.md");
    fs::create_dir_all(unmanaged.parent().unwrap()).unwrap();
    fs::write(&unmanaged, b"other agent survivor").unwrap();
    let original_draft = fs::read(
        SkillService::resolve_ssot_dir()
            .join("local-note")
            .join("SKILL.md"),
    )
    .unwrap();
    let original_managed = fs::read(
        SkillService::resolve_ssot_dir()
            .join("xj-review")
            .join("SKILL.md"),
    )
    .unwrap();

    let service = make_service(&db, &home, LegacyMode::Production);
    let plan = service.plan(request(&profile)).unwrap();
    let grant = service.approve(&plan).unwrap();
    assert_eq!(
        service.apply(&plan, &grant).unwrap().outcome,
        ApplyOutcome::Applied
    );
    let state = skills_core::doctor(&db).unwrap();
    assert_eq!(state.in_use_agents, vec!["claude", "codex"]);
    for name in ["local-note", "xj-review", "spec-pack", "upstream-merge"] {
        assert!(state.library.iter().any(|entry| entry.name == name));
        for agent in [".codex", ".claude"] {
            assert_link(
                &home.join(agent).join("skills").join(name),
                &SkillService::resolve_ssot_dir().join(name),
            );
        }
    }
    assert_eq!(
        fs::read(
            SkillService::resolve_ssot_dir()
                .join("local-note")
                .join("SKILL.md")
        )
        .unwrap(),
        original_draft
    );
    assert_eq!(
        fs::read(
            SkillService::resolve_ssot_dir()
                .join("xj-review")
                .join("SKILL.md")
        )
        .unwrap(),
        original_managed
    );
    assert_eq!(fs::read(&unmanaged).unwrap(), b"other agent survivor");
    assert!(service.doctor().unwrap().integrity_errors.is_empty());

    let replay = service.approve(&plan).unwrap();
    assert_eq!(
        service.apply(&plan, &replay).unwrap().outcome,
        ApplyOutcome::NoOp
    );

    // A separate equivalent non-empty machine fails after the first real
    // library publish and returns to the complete original machine state.
    let rollback_home = root.join("rollback");
    use_home(&rollback_home);
    let rollback_db = Arc::new(Database::memory().unwrap());
    skills_core::open(&rollback_db, &["codex".into()], &[]).unwrap();
    skills_core::install(&rollback_db, &["xj-review".into()]).unwrap();
    import_draft(&rollback_db, &rollback_home, "local-note", "keep draft");
    let rollback_service = make_service(&rollback_db, &rollback_home, LegacyMode::Production);
    let rollback_plan = rollback_service.plan(request(&profile)).unwrap();
    let rollback_grant = rollback_service.approve(&rollback_plan).unwrap();
    let before = machine::capture(&rollback_db, &extract_local_plan(&rollback_plan)).unwrap();
    std::env::set_var(
        "CC_SWITCH_PLATFORM_TEST_ERROR",
        "profile_after_first_publish",
    );
    let result = rollback_service.apply(&rollback_plan, &rollback_grant);
    std::env::remove_var("CC_SWITCH_PLATFORM_TEST_ERROR");
    assert!(matches!(result, Err(ServiceError::Core(_))), "{result:?}");
    let after = machine::capture(&rollback_db, &extract_local_plan(&rollback_plan)).unwrap();
    assert_eq!(before, after);
    assert!(!SkillService::resolve_ssot_dir().join("spec-pack").exists());
    assert!(rollback_service
        .doctor()
        .unwrap()
        .pending_operations
        .is_empty());
}

#[test]
fn profile_restore_rejects_same_name_identity_dirty_and_foreign_conflicts() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-service-conflicts");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let source_home = root.join("source");
    use_home(&source_home);
    let source_db = Arc::new(Database::memory().unwrap());
    skills_core::open(&source_db, &["codex".into()], &[]).unwrap();
    skills_core::install(&source_db, &["spec-pack".into()]).unwrap();
    let profile = release_compatible_profile(
        make_service(&source_db, &source_home, LegacyMode::Production)
            .export_profile(None)
            .unwrap(),
    );

    for mutation in ["provenance", "source", "proof", "dirty"] {
        let home = root.join(mutation);
        use_home(&home);
        let db = Arc::new(Database::memory().unwrap());
        skills_core::open(&db, &["codex".into()], &[]).unwrap();
        skills_core::install(&db, &["spec-pack".into()]).unwrap();
        let library = SkillService::resolve_ssot_dir().join("spec-pack");
        let original = fs::read(library.join("SKILL.md")).unwrap();
        if mutation == "dirty" {
            fs::write(library.join("SKILL.md"), b"user edit").unwrap();
        } else {
            let raw = db.get_setting("skills_core_v1").unwrap().unwrap();
            let mut state: serde_json::Value = serde_json::from_str(&raw).unwrap();
            let entry = &mut state["library"][0];
            match mutation {
                "provenance" => entry["provenance"] = serde_json::json!("local-draft"),
                "source" => entry["source"]["path"] = serde_json::json!("other"),
                "proof" => entry["proof"] = serde_json::json!("0".repeat(64)),
                _ => unreachable!(),
            }
            db.set_setting("skills_core_v1", &state.to_string())
                .unwrap();
        }
        let service = make_service(&db, &home, LegacyMode::Production);
        assert!(matches!(
            service.plan(request(&profile)),
            Err(ServiceError::Core(_))
        ));
        let expected = if mutation == "dirty" {
            b"user edit".to_vec()
        } else {
            original
        };
        assert_eq!(fs::read(library.join("SKILL.md")).unwrap(), expected);
        assert!(!home.join("platform-device/operations").exists());
    }

    let home = root.join("foreign-other-agent");
    use_home(&home);
    let db = Arc::new(Database::memory().unwrap());
    skills_core::open(&db, &["codex".into()], &[]).unwrap();
    skills_core::agents_add(&db, "claude").unwrap();
    let foreign = home.join(".claude/skills/spec-pack/SKILL.md");
    fs::create_dir_all(foreign.parent().unwrap()).unwrap();
    fs::write(&foreign, b"do not adopt").unwrap();
    let service = make_service(&db, &home, LegacyMode::Production);
    assert!(matches!(
        service.plan(request(&profile)),
        Err(ServiceError::Core(_))
    ));
    assert_eq!(fs::read(foreign).unwrap(), b"do not adopt");
}

#[test]
fn mixed_revision_legacy_ledger_exports_through_frozen_catalog_inputs() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-mixed-revision-export");
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home");
    use_home(&home);
    let db = Arc::new(Database::memory().unwrap());
    skills_core::open(&db, &["codex".into()], &[]).unwrap();
    skills_core::install(&db, &["spec-pack".into(), "upstream-merge".into()]).unwrap();
    let first_revision = release_self_revision();
    let second_revision = "b".repeat(40);
    let raw = db.get_setting("skills_core_v1").unwrap().unwrap();
    let mut ledger: serde_json::Value = serde_json::from_str(&raw).unwrap();
    for entry in ledger["library"].as_array_mut().unwrap() {
        entry["source"] = serde_json::Value::Null;
        entry["catalog_revision"] = if entry["name"] == "spec-pack" {
            serde_json::json!(first_revision)
        } else {
            serde_json::json!(second_revision)
        };
    }
    db.set_setting("skills_core_v1", &ledger.to_string())
        .unwrap();
    let catalog = |name: &str, revision: &str| FrozenCatalog {
        catalog: CatalogRef {
            repo: skills_core::DEFAULT_CATALOG_REPO.to_owned(),
            revision: revision.to_owned(),
        },
        skills: vec![FrozenCatalogSkill {
            name: name.to_owned(),
            source: FrozenSource {
                kind: SourceKind::Self_,
                repo: None,
                revision: None,
                path: name.to_owned(),
            },
        }],
    };
    let catalogs = vec![
        catalog("upstream-merge", &second_revision),
        catalog("spec-pack", &first_revision),
    ];
    let service = make_service(&db, &home, LegacyMode::Production);
    let output = root.join("mixed-profile.json");
    let profile = service.export_profile_to(&catalogs, &output).unwrap();
    let written = PortableProfile::from_json(&fs::read_to_string(output).unwrap()).unwrap();
    assert_eq!(written, profile);
    assert_eq!(profile.members[0].name, "spec-pack");
    assert_eq!(profile.members[0].catalog_revision, first_revision);
    assert_eq!(profile.members[0].source.revision, first_revision);
    assert_eq!(profile.members[1].name, "upstream-merge");
    assert_eq!(profile.members[1].catalog_revision, second_revision);
    assert_eq!(profile.members[1].source.revision, second_revision);
}

fn project_fixture(root: &Path) -> (PathBuf, PathBuf) {
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("AGENTS.md"), b"User project text.\n").unwrap();
    fs::write(project.join("README.md"), b"isolated\n").unwrap();
    let platform = release_root();
    let envelope: ReleaseEnvelope =
        serde_json::from_slice(&fs::read(platform.join("catalog/release.json")).unwrap()).unwrap();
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
    (project, platform.join("governance"))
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
        fs::set_permissions(target, metadata.permissions()).unwrap();
    }
}

fn refresh_release_after_content_swap(platform: &Path) {
    use cc_switch_lib::platform::proof::prove_path;
    use cc_switch_lib::platform::release::PackageProof;

    let release_path = platform.join("catalog/release.json");
    let mut envelope: ReleaseEnvelope =
        serde_json::from_slice(&fs::read(&release_path).unwrap()).unwrap();
    let governance = prove_path(&platform.join("governance")).unwrap();
    envelope.governance.proof = PackageProof {
        algorithm: governance.algorithm.to_string(),
        digest: governance.digest,
        size: governance.size,
        file_count: governance.file_count,
    };
    fs::write(&release_path, serde_json::to_vec_pretty(&envelope).unwrap()).unwrap();

    // The committed release proof excludes only catalog/release.json. Move that
    // one file outside the tree while using the production tree prover.
    let scratch = platform.parent().unwrap().join("release-outside-tree.json");
    fs::rename(&release_path, &scratch).unwrap();
    let release = prove_path(platform).unwrap();
    fs::rename(&scratch, &release_path).unwrap();
    envelope.digest = release.digest;
    envelope.proof_file_count = release.file_count;
    envelope.proof_size = release.size;
    fs::write(&release_path, serde_json::to_vec_pretty(&envelope).unwrap()).unwrap();
}

#[test]
fn project_apply_rejects_valid_release_swap_with_identical_inventory() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-project-release-swap");
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home");
    use_home(&home);
    let (project, _) = project_fixture(&root);
    let platform = root.join("platform");
    copy_tree(&release_root(), &platform);
    let package = platform.join("governance");
    let db = Arc::new(Database::memory().unwrap());
    let service = make_service(&db, &home, LegacyMode::Production);
    let plan = service
        .plan(PlanRequest::ProjectApply {
            project_root: project.clone(),
            package_root: package.clone(),
        })
        .unwrap();
    let grant = service.approve(&plan).unwrap();

    let replacement = root.join("replacement");
    copy_tree(&platform, &replacement);
    let replacement_rule = b"same path inventory, different released bytes\n";
    fs::write(
        replacement.join("governance/rules/product-dev.mdc"),
        replacement_rule,
    )
    .unwrap();
    let provenance_path = replacement.join("catalog/provenance.json");
    let mut provenance: serde_json::Value =
        serde_json::from_slice(&fs::read(&provenance_path).unwrap()).unwrap();
    let record = provenance["files"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|record| record["destination"] == "governance/rules/product-dev.mdc")
        .unwrap();
    record["size"] = serde_json::Value::from(replacement_rule.len());
    use sha2::Digest as _;
    record["sha256"] =
        serde_json::Value::String(format!("{:x}", sha2::Sha256::digest(replacement_rule)));
    let mut blob = format!("blob {}\0", replacement_rule.len()).into_bytes();
    blob.extend(replacement_rule);
    record["git_blob"] = serde_json::Value::String(
        ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &blob)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    );
    fs::write(
        &provenance_path,
        serde_json::to_vec_pretty(&provenance).unwrap(),
    )
    .unwrap();
    refresh_release_after_content_swap(&replacement);
    let envelope: ReleaseEnvelope =
        serde_json::from_slice(&fs::read(replacement.join("catalog/release.json")).unwrap())
            .unwrap();
    let mut lock: ProjectLock =
        serde_json::from_slice(&fs::read(project.join(PROJECT_LOCK_PATH)).unwrap()).unwrap();
    lock.digest = envelope.governance.proof.digest;
    fs::write(
        project.join(PROJECT_LOCK_PATH),
        serde_json::to_vec_pretty(&lock).unwrap(),
    )
    .unwrap();
    let original = root.join("original");
    fs::rename(&platform, &original).unwrap();
    fs::rename(&replacement, &platform).unwrap();

    let result = service.apply(&plan, &grant);
    assert!(
        matches!(result, Err(ServiceError::PrestateConflict)),
        "unexpected release-swap result: {result:?}"
    );
    assert!(!project.join(".cc-switch/project-state.json").exists());
    assert!(!project.join(".cursor/rules/product-dev.mdc").exists());
}

#[test]
fn project_apply_rejects_package_content_changed_after_plan() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-project-package-change");
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home");
    use_home(&home);
    let (project, _) = project_fixture(&root);
    let platform = root.join("platform");
    copy_tree(&release_root(), &platform);
    let package = platform.join("governance");
    let db = Arc::new(Database::memory().unwrap());
    let service = make_service(&db, &home, LegacyMode::Production);
    let plan = service
        .plan(PlanRequest::ProjectApply {
            project_root: project.clone(),
            package_root: package.clone(),
        })
        .unwrap();
    let grant = service.approve(&plan).unwrap();

    fs::write(
        package.join("rules/product-dev.mdc"),
        b"changed after approval\n",
    )
    .unwrap();
    let result = service.apply(&plan, &grant);
    assert!(
        matches!(
            result,
            Err(ServiceError::Project(ref error)) if error.code == "provenance_content_mismatch"
        ),
        "unexpected package-change result: {result:?}"
    );
    assert!(!project.join(".cc-switch/project-state.json").exists());
    assert!(!project.join(".cursor/rules/product-dev.mdc").exists());
}

#[test]
fn project_apply_binds_relative_approved_root_across_changed_cwd() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let original_cwd = std::env::current_dir().unwrap();
    let root = ensure_test_home().join("platform-project-cwd-a");
    let other = ensure_test_home().join("platform-project-cwd-b");
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&other);
    let home = root.join("home");
    use_home(&home);
    let (project, _) = project_fixture(&root);
    let (other_project, _) = project_fixture(&other);
    copy_tree(&release_root(), &root.join("platform"));
    copy_tree(&release_root(), &other.join("platform"));
    let db = Arc::new(Database::memory().unwrap());
    let service = make_service(&db, &home, LegacyMode::Production);
    std::env::set_current_dir(&root).unwrap();
    let plan = service
        .plan(PlanRequest::ProjectApply {
            project_root: PathBuf::from("project"),
            package_root: PathBuf::from("platform/governance"),
        })
        .unwrap();
    let grant = service.approve(&plan).unwrap();
    let PlanParams::ProjectApply {
        project_root: approved_root,
        package_root: approved_package,
    } = &plan.params
    else {
        unreachable!()
    };
    assert_eq!(approved_root, &fs::canonicalize(&project).unwrap());
    assert_eq!(
        approved_package,
        &fs::canonicalize(root.join("platform/governance")).unwrap()
    );
    std::env::set_current_dir(&other).unwrap();
    let result = service.apply(&plan, &grant);
    std::env::set_current_dir(original_cwd).unwrap();

    assert_eq!(result.unwrap().outcome, ApplyOutcome::Applied);
    assert!(project.join(".cursor/rules/product-dev.mdc").is_file());
    assert!(!other_project.join(".cursor/rules/product-dev.mdc").exists());
}

#[cfg(unix)]
#[test]
fn project_noop_apply_rejects_managed_parent_symlink() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-project-noop-symlink");
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home");
    use_home(&home);
    let (project, package) = project_fixture(&root);
    let db = Arc::new(Database::memory().unwrap());
    let service = make_service(&db, &home, LegacyMode::Production);
    let initial = service
        .plan(PlanRequest::ProjectApply {
            project_root: project.clone(),
            package_root: package.clone(),
        })
        .unwrap();
    let initial_grant = service.approve(&initial).unwrap();
    service.apply(&initial, &initial_grant).unwrap();
    let noop = service
        .plan(PlanRequest::ProjectApply {
            project_root: project.clone(),
            package_root: package.clone(),
        })
        .unwrap();
    let grant = service.approve(&noop).unwrap();

    let rules = project.join(".cursor/rules");
    let outside = root.join("outside");
    fs::rename(&rules, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &rules).unwrap();
    assert!(matches!(
        service.apply(&noop, &grant),
        Err(ServiceError::Project(_))
    ));
    assert!(outside.join("product-dev.mdc").is_file());
}

#[test]
fn project_apply_uses_real_generator_noop_doctor_and_verified_rollback() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-service-project");
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home");
    use_home(&home);
    let (project, package) = project_fixture(&root);
    let db = Arc::new(Database::memory().unwrap());
    let service = make_service(&db, &home, LegacyMode::Production);
    let plan = service
        .plan(PlanRequest::ProjectApply {
            project_root: project.clone(),
            package_root: package.clone(),
        })
        .unwrap();
    assert_eq!(plan.action, "project.apply");
    assert!(!project.join(".cc-switch/project-state.json").exists());
    let grant = service.approve(&plan).unwrap();
    assert_eq!(
        service.apply(&plan, &grant).unwrap().outcome,
        ApplyOutcome::Applied
    );
    assert!(project.join(".cursor/rules/product-dev.mdc").is_file());
    assert!(project.join(".cursor/skills/spec-pack").is_symlink());
    assert!(fs::read_to_string(project.join("AGENTS.md"))
        .unwrap()
        .starts_with("User project text.\n"));
    PlatformService::check_project(&project, &package).unwrap();
    assert!(service.doctor().unwrap().pending_operations.is_empty());
    let replay = service.approve(&plan).unwrap();
    assert_eq!(
        service.apply(&plan, &replay).unwrap().outcome,
        ApplyOutcome::NoOp
    );

    let rollback_root = root.join("ordinary-failure");
    let (rollback_project, rollback_package) = project_fixture(&rollback_root);
    let rollback_plan = service
        .plan(PlanRequest::ProjectApply {
            project_root: rollback_project.clone(),
            package_root: rollback_package.clone(),
        })
        .unwrap();
    let rollback_grant = service.approve(&rollback_plan).unwrap();
    std::env::set_var("CC_SWITCH_PLATFORM_TEST_ERROR", "project_after_first_write");
    let result = service.apply(&rollback_plan, &rollback_grant);
    std::env::remove_var("CC_SWITCH_PLATFORM_TEST_ERROR");
    assert!(matches!(result, Err(ServiceError::Project(_))));
    assert!(!rollback_project
        .join(".cc-switch/project-state.json")
        .exists());
    assert!(!rollback_project
        .join(".cursor/rules/product-dev.mdc")
        .exists());
    assert_eq!(
        fs::read_to_string(rollback_project.join("AGENTS.md")).unwrap(),
        "User project text.\n"
    );
    assert!(service.doctor().unwrap().pending_operations.is_empty());
}

#[test]
fn production_launch_agent_quiesces_and_verifies_before_real_service_write() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-production-launch-agent");
    let profile = production_profile(&root);
    let home = root.join("target");
    use_home(&home);
    write_launch_agent(&home);
    let settings = home.join(".cc-switch/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        settings,
        serde_json::to_vec(&serde_json::json!({
            "webdav_sync": {"enabled": true},
            "s3_sync": {"enabled": true}
        }))
        .unwrap(),
    )
    .unwrap();
    let runner = Arc::new(FixedCommandRunner::new(true, true));
    let db = Arc::new(Database::memory().unwrap());
    let service = make_production_service(&db, &home, Arc::clone(&runner));
    let plan = service.plan(request(&profile)).unwrap();
    let grant = service.approve(&plan).unwrap();

    let applied = service.apply(&plan, &grant).unwrap();
    assert_eq!(applied.outcome, ApplyOutcome::Applied);
    assert!(!runner.is_loaded());
    let calls = runner.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|command| matches!(command, LegacyCommand::LaunchctlPrint))
            .count(),
        3,
        "pre-consume discovery, journal discovery and post-bootout verification must all use fresh launchctl evidence"
    );
    let bootout = calls
        .iter()
        .position(|command| matches!(command, LegacyCommand::LaunchctlBootout))
        .unwrap();
    let final_print = calls
        .iter()
        .rposition(|command| matches!(command, LegacyCommand::LaunchctlPrint))
        .unwrap();
    assert!(final_print > bootout);
    assert!(matches!(calls.last(), Some(LegacyCommand::ProcessList)));
    assert_eq!(
        calls
            .iter()
            .filter(|command| matches!(command, LegacyCommand::LaunchctlBootout))
            .count(),
        1
    );
    assert!(home.join(".cc-switch/skills-control.json").exists());
    assert!(home.join(".cc-switch/skills/spec-pack/SKILL.md").exists());
    let doctor = service.doctor().unwrap();
    assert!(doctor.legacy_writer_errors.is_empty());
    assert_eq!(doctor.discovered_legacy_writers.len(), 3);
}

#[test]
fn production_marker_does_not_bypass_a_live_writer_and_failure_does_not_resume_it() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-production-negative");
    let profile = production_profile(&root);

    let blocked_home = root.join("blocked");
    use_home(&blocked_home);
    write_launch_agent(&blocked_home);
    let blocked_db = Arc::new(Database::memory().unwrap());
    skills_core::open(&blocked_db, &["codex".into()], &[]).unwrap();
    skills_core::install(&blocked_db, &["xj-review".into()]).unwrap();
    let blocked_runner = Arc::new(FixedCommandRunner::new(true, false));
    let blocked = make_production_service(&blocked_db, &blocked_home, blocked_runner);
    let plan = blocked.plan(request(&profile)).unwrap();
    let grant = blocked.approve(&plan).unwrap();
    let before = machine::capture(&blocked_db, &extract_local_plan(&plan)).unwrap();
    assert!(matches!(
        blocked.apply(&plan, &grant),
        Err(ServiceError::Legacy(
            cc_switch_lib::platform::legacy::LegacyError::NotStopped
        ))
    ));
    assert_eq!(
        machine::capture(&blocked_db, &extract_local_plan(&plan)).unwrap(),
        before
    );
    assert_eq!(blocked.doctor().unwrap().pending_operations.len(), 1);

    let rollback_home = root.join("rollback");
    use_home(&rollback_home);
    write_launch_agent(&rollback_home);
    let rollback_db = Arc::new(Database::memory().unwrap());
    skills_core::open(&rollback_db, &["codex".into()], &[]).unwrap();
    skills_core::install(&rollback_db, &["xj-review".into()]).unwrap();
    let rollback_runner = Arc::new(FixedCommandRunner::new(true, true));
    let rollback =
        make_production_service(&rollback_db, &rollback_home, Arc::clone(&rollback_runner));
    let plan = rollback.plan(request(&profile)).unwrap();
    let grant = rollback.approve(&plan).unwrap();
    let before = machine::capture(&rollback_db, &extract_local_plan(&plan)).unwrap();
    std::env::set_var(
        "CC_SWITCH_PLATFORM_TEST_ERROR",
        "profile_after_first_publish",
    );
    let result = rollback.apply(&plan, &grant);
    std::env::remove_var("CC_SWITCH_PLATFORM_TEST_ERROR");
    assert!(matches!(result, Err(ServiceError::Core(_))));
    assert_eq!(
        machine::capture(&rollback_db, &extract_local_plan(&plan)).unwrap(),
        before
    );
    assert!(rollback.doctor().unwrap().pending_operations.is_empty());
    assert!(!rollback_runner.is_loaded());
    assert_eq!(
        rollback_runner
            .calls()
            .iter()
            .filter(|command| matches!(command, LegacyCommand::LaunchctlBootout))
            .count(),
        1,
        "ordinary recovery must not issue an implicit second stop or any resume"
    );
}

#[test]
fn skills_ordinary_rollback_preserves_a_new_directory_third_state() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-skills-rollback-third-state");
    let profile = production_profile(&root);
    let home = root.join("target");
    use_home(&home);
    let db = Arc::new(Database::memory().unwrap());
    let service = make_service(&db, &home, LegacyMode::Production);
    let plan = service.plan(request(&profile)).unwrap();
    let grant = service.approve(&plan).unwrap();
    let ready = root.join("ready");
    let release = root.join("release");
    std::env::set_var("CC_SWITCH_PLATFORM_TEST_FAILPOINT", "profile_first_publish");
    std::env::set_var(
        "CC_SWITCH_PLATFORM_TEST_ERROR",
        "profile_after_first_publish",
    );
    std::env::set_var("CC_SWITCH_PLATFORM_TEST_READY", &ready);
    std::env::set_var("CC_SWITCH_PLATFORM_TEST_RELEASE", &release);

    let worker_db = Arc::clone(&db);
    let worker_home = home.clone();
    let worker = std::thread::spawn(move || {
        make_service(&worker_db, &worker_home, LegacyMode::Production)
            .apply(&plan, &grant)
            .map_err(Box::new)
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !ready.exists() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let changed = home.join(".cc-switch/skills/spec-pack/SKILL.md");
    fs::write(&changed, b"external third state").unwrap();
    fs::write(&release, b"continue").unwrap();
    assert!(worker.join().unwrap().is_err());
    for name in [
        "CC_SWITCH_PLATFORM_TEST_FAILPOINT",
        "CC_SWITCH_PLATFORM_TEST_ERROR",
        "CC_SWITCH_PLATFORM_TEST_READY",
        "CC_SWITCH_PLATFORM_TEST_RELEASE",
    ] {
        std::env::remove_var(name);
    }
    assert_eq!(fs::read(changed).unwrap(), b"external third state");
    assert_eq!(service.doctor().unwrap().pending_operations.len(), 1);
}

#[test]
fn production_failed_manual_recovery_stays_pending_without_resuming_writer() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-production-recovery-failure");
    let profile = production_profile(&root);
    let home = root.join("target");
    use_home(&home);
    write_launch_agent(&home);
    let runner = Arc::new(FixedCommandRunner::new(true, true));
    let db = Arc::new(Database::memory().unwrap());
    let service = make_production_service(&db, &home, Arc::clone(&runner));
    let plan = service.plan(request(&profile)).unwrap();
    let initial_grant = service.approve(&plan).unwrap();

    let device_root = home.join("platform-device");
    let device = DeviceIdentity::load_or_create(&device_root).unwrap();
    let binding = GrantBinding::new(
        &device,
        plan.action.clone(),
        plan.prestate.digest.clone(),
        &serde_json::to_value(&plan.params).unwrap(),
        plan.implementation_digest.clone(),
    )
    .unwrap();
    let operation_id = uuid::Uuid::new_v4().to_string();
    let consumed = GrantStore::new(&device_root, &device)
        .unwrap()
        .consume(&initial_grant, &binding, &operation_id)
        .unwrap();
    let locks = LockSet::acquire(vec![ProcessLock::new(
        device_root.join("locks/platform.lock"),
        LockRole::Recovery,
    )])
    .unwrap();
    let operations = OperationStore::new(&device_root).unwrap();
    let original = machine::capture(&db, &extract_local_plan(&plan)).unwrap();
    let operation = operations
        .begin_with_backups(
            &locks,
            &consumed,
            OperationSpec {
                operation_id: operation_id.clone(),
                action: plan.action.clone(),
                prestate: plan.prestate.clone(),
                params_digest: binding.params_digest().to_owned(),
                implementation_digest: plan.implementation_digest.clone(),
            },
            |root| {
                fs::write(
                    root.join("service-plan.json"),
                    serde_json::to_vec(&plan).unwrap(),
                )
                .unwrap();
                let backup = root.join("backups/machine-prestate.json");
                fs::write(&backup, serde_json::to_vec(&original).unwrap()).unwrap();
                Ok(ArtifactManifest {
                    artifacts: vec![Artifact::capture(&backup)?],
                })
            },
        )
        .unwrap();
    drop(operation);
    drop(locks);

    // Model a partial post-write machine whose new library no longer matches
    // the approved proof. The rollback handler must fail instead of deleting it.
    skills_core::open(&db, &["codex".into()], &[]).unwrap();
    skills_core::install(&db, &["spec-pack".into()]).unwrap();
    fs::write(
        home.join(".cc-switch/skills/spec-pack/SKILL.md"),
        b"foreign change during pending operation",
    )
    .unwrap();
    let digest = PlatformService::recovery_digest(
        &service.recover_preview(&operation_id).unwrap().recovery,
        RecoveryDirection::Rollback,
    )
    .unwrap();
    let recovery_grant = service
        .approve_recovery(&operation_id, RecoveryDirection::Rollback, &digest)
        .unwrap();
    let result = service.recover_apply(
        &operation_id,
        RecoveryDirection::Rollback,
        &digest,
        &recovery_grant,
    );
    assert!(matches!(
        result,
        Err(ServiceError::Transaction(TransactionError::Handler(_)))
    ));
    let pending = service.doctor().unwrap().pending_operations;
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].blocked_reason.as_deref(),
        Some("recovery_handler_failed")
    );
    assert!(!runner.is_loaded());
    assert_eq!(
        runner
            .calls()
            .iter()
            .filter(|command| matches!(command, LegacyCommand::LaunchctlBootout))
            .count(),
        1,
        "recovery performs one fresh quiesce and has no implicit resume operation"
    );
}

#[test]
fn production_apply_lock_competition_has_only_one_applied_winner() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-production-lock-race");
    let profile = production_profile(&root);
    let home = root.join("target");
    use_home(&home);
    let db = Arc::new(Database::memory().unwrap());
    let setup = make_production_service(&db, &home, Arc::new(FixedCommandRunner::new(false, true)));
    let plan = setup.plan(request(&profile)).unwrap();
    let first_grant = setup.approve(&plan).unwrap();
    let second_grant = setup.approve(&plan).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let mut threads = Vec::new();
    for grant in [first_grant, second_grant] {
        let db = Arc::clone(&db);
        let home = home.clone();
        let plan = plan.clone();
        let barrier = Arc::clone(&barrier);
        threads.push(std::thread::spawn(move || {
            let service =
                make_production_service(&db, &home, Arc::new(FixedCommandRunner::new(false, true)));
            barrier.wait();
            service.apply(&plan, &grant).unwrap().outcome
        }));
    }
    barrier.wait();
    let outcomes: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == ApplyOutcome::Applied)
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == ApplyOutcome::NoOp)
            .count(),
        1
    );
    assert!(setup.doctor().unwrap().pending_operations.is_empty());
}

#[test]
fn fresh_clone_worktree_applies_skill_links_and_device_state_through_service() {
    let _guard = test_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reset_test_fs();
    let root = ensure_test_home().join("platform-service-fresh-clone");
    let _ = fs::remove_dir_all(&root);
    let home_a = root.join("home-a");
    use_home(&home_a);
    let (project_a, package) = project_fixture(&root);
    let db = Arc::new(Database::memory().unwrap());
    let service_a = make_service(&db, &home_a, LegacyMode::Production);
    let plan_a = service_a
        .plan(PlanRequest::ProjectApply {
            project_root: project_a.clone(),
            package_root: package.clone(),
        })
        .unwrap();
    let grant_a = service_a.approve(&plan_a).unwrap();
    assert_eq!(
        service_a.apply(&plan_a, &grant_a).unwrap().outcome,
        ApplyOutcome::Applied
    );

    // Simulate a fresh clone / worktree on device B: only committable repo
    // artifacts exist (no .cursor/skills/* symlinks and no device-local state).
    let worktree_b = root.join("worktree-b");
    fs::create_dir_all(worktree_b.join(".cursor")).unwrap();
    copy_tree(
        &project_a.join(".cc-switch"),
        &worktree_b.join(".cc-switch"),
    );
    copy_tree(
        &project_a.join(".cursor/rules"),
        &worktree_b.join(".cursor/rules"),
    );
    fs::copy(project_a.join("AGENTS.md"), worktree_b.join("AGENTS.md")).unwrap();
    assert!(!worktree_b.join(".cursor/skills").exists());
    assert!(!worktree_b.join(".cc-switch/project-state.json").exists());

    // Read-only CI check passes on the fresh clone without local state.
    PlatformService::check_project(&worktree_b, &package).unwrap();

    // Production apply through PlatformService must NOT short-circuit to NoOp:
    // it must create the local skill symlinks and persist device-local state.
    let home_b = root.join("home-b");
    use_home(&home_b);
    let service_b = make_service(&db, &home_b, LegacyMode::Production);
    let plan_b = service_b
        .plan(PlanRequest::ProjectApply {
            project_root: worktree_b.clone(),
            package_root: package.clone(),
        })
        .unwrap();
    let grant_b = service_b.approve(&plan_b).unwrap();
    assert_eq!(
        service_b.apply(&plan_b, &grant_b).unwrap().outcome,
        ApplyOutcome::Applied
    );
    assert!(worktree_b.join(".cursor/skills/spec-pack").is_symlink());
    assert!(!worktree_b.join(".cc-switch/project-state.json").exists());
    let states_dir = home_b.join("platform-device/project-states");
    let state_entries: Vec<_> = fs::read_dir(&states_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(state_entries.len(), 1);

    // A second apply now converges cleanly to NoOp.
    let plan_b2 = service_b
        .plan(PlanRequest::ProjectApply {
            project_root: worktree_b.clone(),
            package_root: package.clone(),
        })
        .unwrap();
    let grant_b2 = service_b.approve(&plan_b2).unwrap();
    assert_eq!(
        service_b.apply(&plan_b2, &grant_b2).unwrap().outcome,
        ApplyOutcome::NoOp
    );
}
