//! Production CLI adapter for PlatformService.
//!
//! Release and governance verification are deliberately dispatched before a
//! database or device identity is opened. Every other command delegates policy,
//! approval and writes to PlatformService; this module only parses local paths,
//! persists explicitly requested plans, and maps failures to stable reason codes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::config::get_app_config_dir;
use crate::database::Database;

use super::approval::{ApprovalError, Grant, GrantStore};
use super::device::DeviceIdentity;
use super::governance::{GovernanceErrorKind, VerifiedGovernance};
use super::operations::{PROFILE_RESTORE, PROJECT_APPLY};
use super::profile::FrozenCatalog;
use super::release::ReleaseErrorKind;
use super::service::{
    ApplyOutcome, LegacyMode, OrchestratePlanError, OrchestratedPlanInput, PlatformService,
    ServiceError, ServicePlan,
};
use super::transaction::RecoveryDirection;

const MAX_INPUT_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
struct CliError {
    code: i32,
    reason: &'static str,
}

impl CliError {
    const fn arguments(reason: &'static str) -> Self {
        Self { code: 2, reason }
    }

    const fn blocked(reason: &'static str) -> Self {
        Self { code: 1, reason }
    }
}

type CliResult<T> = Result<T, CliError>;

#[derive(Default)]
struct Options {
    values: BTreeMap<String, Vec<String>>,
    flags: BTreeSet<String>,
}

impl Options {
    fn one(&self, name: &str) -> CliResult<Option<&str>> {
        match self.values.get(name).map(Vec::as_slice) {
            None => Ok(None),
            Some([value]) => Ok(Some(value.as_str())),
            _ => Err(CliError::arguments("duplicate_argument")),
        }
    }

    fn required(&self, name: &str) -> CliResult<&str> {
        self.one(name)?
            .filter(|value| !value.is_empty())
            .ok_or(CliError::arguments("missing_argument"))
    }

    fn many(&self, name: &str) -> &[String] {
        self.values.get(name).map_or(&[], Vec::as_slice)
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }
}

pub fn run_cli(args: &[String], stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    run_cli_with_mode(args, stdout, stderr, LegacyMode::Production)
}

fn run_cli_with_mode(
    args: &[String],
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    legacy_mode: LegacyMode,
) -> i32 {
    let args = if args.first().map(String::as_str) == Some("platform") {
        &args[1..]
    } else {
        args
    };
    if is_help_request(args) {
        if writeln!(
            stdout,
            "{}",
            platform_help_text(args.first().map(String::as_str))
        )
        .is_err()
        {
            return 2;
        }
        return 0;
    }
    match run(args, legacy_mode) {
        Ok(value) => match serde_json::to_string_pretty(&value) {
            Ok(encoded) => {
                if writeln!(stdout, "{encoded}").is_err() {
                    return 2;
                }
                if value["status"] == "blocked" {
                    1
                } else {
                    0
                }
            }
            Err(_) => write_error(stdout, CliError::arguments("json_serialization_failed")),
        },
        Err(error) => {
            // stderr is reserved for an output-channel failure, never raw parser
            // or Service diagnostics that can contain sensitive source values.
            if error.code == 2 && error.reason == "output_unavailable" {
                let _ = writeln!(
                    stderr,
                    "{{\"status\":\"blocked\",\"reason\":\"output_unavailable\"}}"
                );
            }
            write_error(stdout, error)
        }
    }
}

fn write_error(stdout: &mut impl Write, error: CliError) -> i32 {
    let value = json!({"status": "blocked", "reason": error.reason});
    if writeln!(stdout, "{value}").is_err() {
        return 2;
    }
    error.code
}

fn is_help_request(args: &[String]) -> bool {
    matches!(
        args.first().map(String::as_str),
        Some("--help" | "-h" | "help")
    ) || args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
}

fn platform_help_text(subcommand: Option<&str>) -> &'static str {
    match subcommand {
        Some("init-lock") => {
            "Usage: cc-switch platform init-lock --release <dir> --project <dir> [--legacy-gitlink <path>] [--force] [--json]\n\
             \n\
             Verify the offline release envelope and write .cc-switch/governance.lock.json.\n\
             Refuses to overwrite an existing lock unless --force is passed."
        }
        Some("plan") => {
            "Usage: cc-switch platform plan --action <profile.restore|project.apply> --release <dir> --plan <file> [options] [--json]\n\
             \n\
             Actions (underscore aliases profile_restore / project_apply are also accepted):\n\
               profile.restore  --profile <file> [--agent <name> ...] [--target <agent=path> ...]\n\
               project.apply    --governance <dir> --project <dir>"
        }
        Some("approve") => {
            "Usage: cc-switch platform approve --plan <file> [--json]\n\
             Usage: cc-switch platform approve --operation <id> --direction <rollback|roll_forward> --plan-digest <sha256> [--json]"
        }
        Some("apply") => {
            "Usage: cc-switch platform apply --plan <file> --grant <nonce|grant-file> [--json]"
        }
        Some("recover") => {
            "Usage: cc-switch platform recover --operation <id> --direction <rollback|roll_forward> [--json]\n\
             Usage: cc-switch platform recover --execute --operation <id> --direction <rollback|roll_forward> --plan <file> --grant <nonce|grant-file> --plan-digest <sha256> [--json]"
        }
        Some("governance") => {
            "Usage: cc-switch platform governance verify --project <dir> --governance <dir> [--json]"
        }
        Some("release") => {
            "Usage: cc-switch platform release verify --release <dir> [--json]"
        }
        Some("export") => {
            "Usage: cc-switch platform export --approve --output <file> [--catalog <file> ...] [--json]"
        }
        Some("doctor") => {
            "Usage: cc-switch platform doctor [--json]"
        }
        _ => {
            "Usage: cc-switch platform <command> [options]\n\
             \n\
             Commands:\n\
               release verify      Verify an offline platform release directory\n\
               governance verify   Verify a project lock against a governance package\n\
               init-lock           Initialize .cc-switch/governance.lock.json from a verified release\n\
               export              Export a portable profile from the Skills Core ledger\n\
               plan                Generate a read-only plan (profile.restore | project.apply)\n\
               approve             Issue a single-use device grant for an exact plan or recovery\n\
               apply               Execute an approved plan under the cross-process platform lock\n\
               recover             Preview or execute manual recovery for a pending operation\n\
               doctor              Inspect platform health, pending operations, and legacy writers\n\
             \n\
             Run `cc-switch platform <command> --help` for command-specific options."
        }
    }
}

fn run(args: &[String], legacy_mode: LegacyMode) -> CliResult<Value> {
    let Some(command) = args.first().map(String::as_str) else {
        return Err(CliError::arguments("missing_command"));
    };
    match command {
        "release" => run_release(&args[1..]),
        "governance" => run_governance(&args[1..]),
        "init-lock" => run_init_lock(&args[1..]),
        "export" => run_export(&args[1..], legacy_mode),
        "plan" => run_plan(&args[1..], legacy_mode),
        "approve" => run_approve(&args[1..], legacy_mode),
        "apply" => run_apply(&args[1..], legacy_mode),
        "recover" => run_recover(&args[1..], legacy_mode),
        "doctor" => run_doctor(&args[1..], legacy_mode),
        _ => Err(CliError::arguments("unknown_command")),
    }
}

fn parse_options(args: &[String], options: &[&str], flags: &[&str]) -> CliResult<Options> {
    let mut parsed = Options::default();
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        let Some(raw) = argument.strip_prefix("--") else {
            return Err(CliError::arguments("unexpected_positional_argument"));
        };
        let (name, inline) = raw
            .split_once('=')
            .map_or((raw, None), |(name, value)| (name, Some(value)));
        if flags.contains(&name) {
            if inline.is_some() {
                return Err(CliError::arguments("invalid_flag"));
            }
            parsed.flags.insert(name.to_owned());
            index += 1;
            continue;
        }
        if !options.contains(&name) {
            return Err(CliError::arguments("unknown_argument"));
        }
        let value = match inline {
            Some(value) => value.to_owned(),
            None => {
                index += 1;
                args.get(index)
                    .cloned()
                    .ok_or(CliError::arguments("missing_argument_value"))?
            }
        };
        parsed
            .values
            .entry(name.to_owned())
            .or_default()
            .push(value);
        index += 1;
    }
    Ok(parsed)
}

fn run_release(args: &[String]) -> CliResult<Value> {
    if args.first().map(String::as_str) != Some("verify") {
        return Err(CliError::arguments("missing_verify_command"));
    }
    let options = parse_options(&args[1..], &["release"], &["json"])?;
    let root = PathBuf::from(options.required("release")?);
    let envelope = root.join("catalog/release.json");
    let report = PlatformService::verify_release(&root, &envelope).map_err(release_error)?;
    Ok(json!({"status": "ok", "scope": "release", "report": report}))
}

fn governance_json(report: &VerifiedGovernance) -> Value {
    json!({
        "version": report.version(),
        "digest": report.digest(),
        "generator_contract": report.generator_contract(),
        "legacy_gitlink": report.legacy_gitlink(),
    })
}

fn run_governance(args: &[String]) -> CliResult<Value> {
    if args.first().map(String::as_str) != Some("verify") {
        return Err(CliError::arguments("missing_verify_command"));
    }
    let options = parse_options(&args[1..], &["project", "governance"], &["json"])?;
    let project = PathBuf::from(options.required("project")?);
    let package = PathBuf::from(options.required("governance")?);
    let report =
        PlatformService::verify_governance(&project, &package).map_err(governance_error)?;
    Ok(json!({
        "status": "ok",
        "scope": "governance",
        "report": governance_json(&report),
    }))
}

fn run_init_lock(args: &[String]) -> CliResult<Value> {
    let options = parse_options(
        args,
        &["release", "project", "legacy-gitlink"],
        &["force", "json"],
    )?;
    let release_root = PathBuf::from(options.required("release")?);
    let project_root = PathBuf::from(options.required("project")?);
    let legacy_path = options.one("legacy-gitlink")?.unwrap_or("dev-rules");
    let force = options.flag("force");

    let envelope_path = release_root.join("catalog/release.json");
    let release_report =
        PlatformService::verify_release(&release_root, &envelope_path).map_err(release_error)?;
    let envelope_bytes =
        fs::read(&envelope_path).map_err(|_| CliError::blocked("release_envelope_unavailable"))?;
    let envelope: super::release::ReleaseEnvelope = serde_json::from_slice(&envelope_bytes)
        .map_err(|_| CliError::blocked("invalid_release_envelope"))?;
    let lock = super::governance::ProjectLock {
        version: envelope.governance.version,
        digest: envelope.governance.proof.digest,
        generator_contract: super::governance::builtin_generator_contract(),
        legacy_gitlink: envelope.governance.legacy_gitlink.map(|revision| {
            super::governance::LegacyGitlink {
                path: legacy_path.to_owned(),
                revision,
            }
        }),
    };
    let lock_path = project_root.join(super::governance::PROJECT_LOCK_PATH);
    if lock_path.exists() && !force {
        return Err(CliError::blocked("project_lock_already_exists"));
    }
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent).map_err(|_| CliError::blocked("project_lock_write_failed"))?;
    }
    let mut encoded = serde_json::to_vec_pretty(&lock)
        .map_err(|_| CliError::arguments("json_serialization_failed"))?;
    encoded.push(b'\n');
    super::device::write_private_atomic(&lock_path, &encoded)
        .map_err(|_| CliError::blocked("project_lock_write_failed"))?;

    let governance_root = release_root.join(&envelope.governance.path);
    let verified = PlatformService::verify_governance(&project_root, &governance_root)
        .map_err(governance_error)?;
    Ok(json!({
        "status": "ok",
        "scope": "init_lock",
        "lock_path": lock_path.display().to_string(),
        "release_version": release_report.version,
        "release_digest": release_report.digest,
        "governance": governance_json(&verified),
    }))
}

struct Runtime {
    service: PlatformService,
    device_root: PathBuf,
    device: DeviceIdentity,
}

fn runtime(mode: LegacyMode) -> CliResult<Runtime> {
    let db = Database::init()
        .map(Arc::new)
        .map_err(|_| CliError::blocked("database_unavailable"))?;
    let device_root = get_app_config_dir().join("platform/device");
    let device =
        DeviceIdentity::load_or_create(&device_root).map_err(|error| device_error(&error))?;
    Ok(Runtime {
        service: PlatformService::new(db, device_root.clone(), device.clone())
            .with_legacy_mode(mode),
        device_root,
        device,
    })
}

fn run_export(args: &[String], mode: LegacyMode) -> CliResult<Value> {
    let options = parse_options(args, &["output", "catalog"], &["approve", "json"])?;
    if !options.flag("approve") {
        return Err(CliError::arguments("export_approval_required"));
    }
    let output = PathBuf::from(options.required("output")?);
    let mut catalogs: Vec<FrozenCatalog> = Vec::new();
    for path in options.many("catalog") {
        let path = PathBuf::from(path);
        if paths_identical(&path, &output) {
            return Err(CliError::arguments("invalid_profile_output"));
        }
        catalogs.push(read_json(&path)?);
    }
    let runtime = runtime(mode)?;
    let profile = runtime
        .service
        .export_profile_to(&catalogs, &output)
        .map_err(export_error)?;
    let profile_digest = profile
        .digest()
        .map_err(|error| service_error(ServiceError::Profile(error)))?;
    Ok(json!({
        "status": "exported",
        "profile_path": output,
        "profile_digest": profile_digest,
        "profile": profile,
    }))
}

fn paths_identical(left: &Path, right: &Path) -> bool {
    left == right
        || match (fs::canonicalize(left), fs::canonicalize(right)) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
}

fn orchestrate_error(error: OrchestratePlanError) -> CliError {
    match error {
        OrchestratePlanError::ReleaseRefMismatch => CliError::blocked("release_ref_mismatch"),
        OrchestratePlanError::GovernanceRefMismatch => CliError::blocked("governance_ref_mismatch"),
        OrchestratePlanError::ProfileUnavailable => CliError::arguments("input_unavailable"),
        OrchestratePlanError::InvalidProfile => CliError::arguments("invalid_json"),
        OrchestratePlanError::ProfileRefMismatch => CliError::blocked("profile_ref_mismatch"),
        OrchestratePlanError::TargetPathNotAdapterOwned => {
            CliError::blocked("target_path_not_adapter_owned")
        }
        OrchestratePlanError::Service(error) => service_error(*error),
    }
}

fn run_plan(args: &[String], mode: LegacyMode) -> CliResult<Value> {
    let options = parse_options(
        args,
        &[
            "action",
            "release",
            "governance",
            "project",
            "profile",
            "agent",
            "target",
            "plan",
        ],
        &["json"],
    )?;
    let release_root = PathBuf::from(options.required("release")?);
    let plan_path = PathBuf::from(options.required("plan")?);
    let action = match options.one("action")?.unwrap_or(PROFILE_RESTORE) {
        "profile_restore" => PROFILE_RESTORE,
        "project_apply" => PROJECT_APPLY,
        other => other,
    };

    let input = match action {
        PROFILE_RESTORE => {
            if options.one("governance")?.is_some() || options.one("project")?.is_some() {
                return Err(CliError::arguments(
                    "unexpected_governance_or_project_argument",
                ));
            }
            let profile_path = PathBuf::from(options.required("profile")?);
            let expected_target_paths = parse_targets(&options)?;
            let agents = expected_target_paths
                .keys()
                .cloned()
                .chain(options.many("agent").iter().cloned())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            OrchestratedPlanInput::ProfileRestore {
                release_root,
                expected_release: None,
                profile_path,
                expected_profile_digest: None,
                agents,
                expected_target_paths,
            }
        }
        PROJECT_APPLY => {
            if options.one("profile")?.is_some()
                || !options.many("agent").is_empty()
                || !options.many("target").is_empty()
            {
                return Err(CliError::arguments("unexpected_project_profile_argument"));
            }
            let governance_root = PathBuf::from(options.required("governance")?);
            let project_root = PathBuf::from(options.required("project")?);
            OrchestratedPlanInput::ProjectApply {
                release_root,
                expected_release: None,
                governance_root,
                expected_governance: None,
                project_root,
            }
        }
        _ => return Err(CliError::arguments("unknown_action")),
    };
    let prepared = PlatformService::prepare_orchestrated_plan(input).map_err(orchestrate_error)?;
    let runtime = runtime(mode)?;
    let orchestrated = runtime
        .service
        .execute_prepared_plan(prepared)
        .map_err(orchestrate_error)?;
    write_plan(&plan_path, &orchestrated.plan)?;
    let mut output = json!({
        "status": "planned",
        "plan_digest": orchestrated.plan_digest,
        "plan_path": plan_path,
        "plan": orchestrated.plan,
        "release": orchestrated.release,
    });
    if let Some(governance) = &orchestrated.governance {
        output["governance"] = governance_json(governance);
    }
    if let Some(lock_digest) = &orchestrated.project_lock_digest {
        output["project_lock_digest"] = json!(lock_digest);
    }
    Ok(output)
}

fn parse_targets(options: &Options) -> CliResult<BTreeMap<String, PathBuf>> {
    let mut targets = BTreeMap::new();
    for raw in options.many("target") {
        let (agent, path) = raw
            .split_once('=')
            .ok_or(CliError::arguments("invalid_target"))?;
        let path = PathBuf::from(path);
        if agent.is_empty() || !path.is_absolute() {
            return Err(CliError::arguments("invalid_target"));
        }
        if targets.insert(agent.to_owned(), path).is_some() {
            return Err(CliError::arguments("duplicate_target"));
        }
    }
    if targets.is_empty() {
        return Err(CliError::arguments("missing_target"));
    }
    Ok(targets)
}

fn run_approve(args: &[String], mode: LegacyMode) -> CliResult<Value> {
    let options = parse_options(
        args,
        &["plan", "operation", "direction", "plan-digest"],
        &["json"],
    )?;
    let runtime = runtime(mode)?;
    match (options.one("plan")?, options.one("operation")?) {
        (Some(plan_path), None)
            if options.one("direction")?.is_none() && options.one("plan-digest")?.is_none() =>
        {
            let plan: ServicePlan = read_json(Path::new(plan_path))?;
            let plan_digest = plan.digest().map_err(service_error)?;
            let grant = runtime.service.approve(&plan).map_err(service_error)?;
            Ok(approval_json(plan_digest, &grant))
        }
        (None, Some(operation_id)) => {
            let direction = parse_direction(options.required("direction")?)?;
            let digest = options.required("plan-digest")?;
            let grant = runtime
                .service
                .approve_recovery(operation_id, direction, digest)
                .map_err(service_error)?;
            Ok(approval_json(digest.to_owned(), &grant))
        }
        _ => Err(CliError::arguments("ambiguous_approval_target")),
    }
}

fn approval_json(plan_digest: String, grant: &Grant) -> Value {
    let mut encoded = serde_json::to_value(grant).unwrap_or_else(|_| json!({}));
    encoded["id"] = json!(grant.nonce());
    json!({
        "status": "approved",
        "plan_digest": plan_digest,
        "grant": encoded,
    })
}

fn load_grant(runtime: &Runtime, arg: &str) -> CliResult<Grant> {
    if uuid::Uuid::parse_str(arg).is_ok() {
        let store = GrantStore::new(&runtime.device_root, &runtime.device)
            .map_err(|error| service_error(ServiceError::Approval(error)))?;
        return store.load(arg).map_err(|error| match error {
            ApprovalError::NotFound => CliError::blocked("grant_not_found"),
            ApprovalError::InvalidGrant | ApprovalError::InvalidRecord => {
                CliError::arguments("invalid_grant_record")
            }
            other => service_error(ServiceError::Approval(other)),
        });
    }
    // Also accept a path to a presented Grant JSON file so `presented != stored`
    // verification in GrantStore::consume is genuinely exercised on the CLI path.
    let path = Path::new(arg);
    if path.is_file() {
        return read_json(path);
    }
    Err(CliError::arguments("invalid_grant_id"))
}

fn run_apply(args: &[String], mode: LegacyMode) -> CliResult<Value> {
    let options = parse_options(args, &["plan", "grant"], &["json"])?;
    let plan_path = options.required("plan")?;
    let grant_id = options.required("grant")?;
    let plan: ServicePlan = read_json(Path::new(plan_path))?;
    let runtime = runtime(mode)?;
    let grant = load_grant(&runtime, grant_id)?;
    let report = runtime
        .service
        .apply(&plan, &grant)
        .map_err(service_error)?;
    let status = match report.outcome {
        ApplyOutcome::Applied => "applied",
        ApplyOutcome::NoOp => "noop",
    };
    Ok(json!({"status": status, "report": report}))
}

fn run_recover(args: &[String], mode: LegacyMode) -> CliResult<Value> {
    let options = parse_options(
        args,
        &["operation", "direction", "plan", "grant", "plan-digest"],
        &["execute", "json"],
    )?;
    let operation_id = options.required("operation")?;
    let direction = parse_direction(options.required("direction")?)?;
    let execute = options.flag("execute");
    let runtime = runtime(mode)?;
    let preview = runtime
        .service
        .recover_preview(operation_id)
        .map_err(service_error)?;
    if !preview.recovery.allowed_directions.contains(&direction) {
        return Err(CliError::blocked("recovery_direction_blocked"));
    }
    let plan_digest =
        PlatformService::recovery_digest(&preview.recovery, direction).map_err(service_error)?;
    if !execute {
        if options.one("plan-digest")?.is_some()
            || options.one("plan")?.is_some()
            || options.one("grant")?.is_some()
        {
            return Err(CliError::arguments("preview_reject_execution_arguments"));
        }
        return Ok(json!({
            "status": "preview",
            "operation_id": operation_id,
            "direction": direction,
            "plan_digest": plan_digest,
            "plan": preview.plan,
            "recovery": preview.recovery,
            "new_grant_required": true,
        }));
    }
    let plan_path = options.required("plan")?;
    let grant_id = options.required("grant")?;
    let presented_plan: ServicePlan = read_json(Path::new(plan_path))?;
    let expected = options.required("plan-digest")?;
    if expected != plan_digest || presented_plan != preview.plan {
        return Err(CliError::blocked("recovery_plan_mismatch"));
    }
    let grant = load_grant(&runtime, grant_id)?;
    let recovered = runtime
        .service
        .recover_apply(operation_id, direction, expected, &grant)
        .map_err(service_error)?;
    Ok(json!({
        "status": "recovered",
        "operation_id": operation_id,
        "direction": direction,
        "plan_digest": plan_digest,
        "recovery": recovered,
    }))
}

fn run_doctor(args: &[String], mode: LegacyMode) -> CliResult<Value> {
    let options = parse_options(args, &[], &["json"])?;
    let _ = options;
    let runtime = runtime(mode)?;
    let report = runtime.service.doctor().map_err(service_error)?;
    let blocked = !report.integrity_errors.is_empty()
        || !report.legacy_writer_errors.is_empty()
        || !report.pending_operations.is_empty();
    Ok(json!({
        "status": if blocked { "blocked" } else { "ok" },
        "reason": if blocked { Some("doctor_blocked") } else { None },
        "report": report,
    }))
}

fn parse_direction(value: &str) -> CliResult<RecoveryDirection> {
    match value {
        "rollback" => Ok(RecoveryDirection::Rollback),
        "rollforward" | "roll_forward" => Ok(RecoveryDirection::RollForward),
        _ => Err(CliError::arguments("invalid_recovery_direction")),
    }
}

fn read_json<T: DeserializeOwned>(path: &Path) -> CliResult<T> {
    let metadata = fs::metadata(path).map_err(|_| CliError::arguments("input_unavailable"))?;
    if !metadata.is_file() || metadata.len() > MAX_INPUT_BYTES {
        return Err(CliError::arguments("invalid_input_file"));
    }
    let bytes = fs::read(path).map_err(|_| CliError::arguments("input_unavailable"))?;
    serde_json::from_slice(&bytes).map_err(|_| CliError::arguments("invalid_json"))
}

fn write_plan(path: &Path, plan: &ServicePlan) -> CliResult<()> {
    let bytes = serde_json::to_vec_pretty(plan)
        .map_err(|_| CliError::arguments("json_serialization_failed"))?;
    if let Ok(existing) = fs::read(path) {
        return if existing == bytes {
            Ok(())
        } else {
            Err(CliError::blocked("plan_output_exists"))
        };
    }
    let parent = path
        .parent()
        .ok_or(CliError::arguments("invalid_plan_output"))?;
    fs::create_dir_all(parent).map_err(|_| CliError::arguments("plan_output_unavailable"))?;
    fs::write(path, bytes).map_err(|_| CliError::arguments("plan_output_unavailable"))
}

fn device_error(error: &super::device::DeviceError) -> CliError {
    match error {
        super::device::DeviceError::InvalidIdentity => {
            CliError::arguments("invalid_device_identity")
        }
        super::device::DeviceError::Io(_) => CliError::blocked("device_state_unavailable"),
    }
}

fn release_error(error: ServiceError) -> CliError {
    match error {
        ServiceError::Release(error) => match error.kind {
            ReleaseErrorKind::Format => CliError::arguments("invalid_release_format"),
            ReleaseErrorKind::Unavailable => CliError::arguments("release_unavailable"),
            ReleaseErrorKind::Identity => CliError::blocked("release_identity_mismatch"),
            ReleaseErrorKind::Unsafe => CliError::blocked("unsafe_release"),
            ReleaseErrorKind::Drift => CliError::blocked("release_drift"),
        },
        _ => CliError::blocked("release_verification_failed"),
    }
}

fn governance_error(error: ServiceError) -> CliError {
    match error {
        ServiceError::Governance(error) => match error.kind {
            GovernanceErrorKind::Format => CliError::arguments("invalid_governance_format"),
            GovernanceErrorKind::Unavailable => CliError::arguments("governance_unavailable"),
            GovernanceErrorKind::Conflict => CliError::blocked("governance_conflict"),
            GovernanceErrorKind::Identity => CliError::blocked("governance_identity_mismatch"),
            GovernanceErrorKind::Unsafe => CliError::blocked("unsafe_governance"),
            GovernanceErrorKind::Drift => CliError::blocked("governance_drift"),
        },
        _ => CliError::blocked("governance_verification_failed"),
    }
}

fn export_error(error: ServiceError) -> CliError {
    match error {
        ServiceError::InvalidProfileOutput => CliError::arguments("invalid_profile_output"),
        ServiceError::Profile(_) | ServiceError::Core(_) => {
            CliError::blocked("profile_export_rejected")
        }
        ServiceError::Device(error) => device_error(&error),
        ServiceError::Io(_) => CliError::blocked("profile_output_unavailable"),
        _ => CliError::blocked("profile_export_rejected"),
    }
}

fn service_error(error: ServiceError) -> CliError {
    let reason = match &error {
        ServiceError::InvalidPlan | ServiceError::InvalidPlanDetail(_) => {
            return CliError::arguments("invalid_plan")
        }
        ServiceError::DeviceMismatch => "device_mismatch",
        ServiceError::ImplementationMismatch => "implementation_mismatch",
        ServiceError::PrestateConflict => "prestate_conflict",
        ServiceError::UnsupportedPrestate => "unsupported_prestate",
        ServiceError::ForeignConflict(_) => "foreign_conflict",
        ServiceError::PackageUnavailable(_) => "package_unavailable",
        ServiceError::ReleaseChanged => "release_changed",
        ServiceError::VerificationFailed => "verification_failed",
        ServiceError::InvalidMetadata => "invalid_operation_metadata",
        ServiceError::Approval(error) => {
            use super::approval::ApprovalError;
            match error {
                ApprovalError::NotFound => "grant_not_found",
                ApprovalError::InvalidGrant | ApprovalError::InvalidRecord => "invalid_grant",
                ApprovalError::Expired => "grant_expired",
                ApprovalError::Replay => "grant_replayed",
                ApprovalError::DeviceMismatch => "device_mismatch",
                ApprovalError::ActionMismatch => "grant_action_mismatch",
                ApprovalError::PrestateMismatch => "prestate_conflict",
                ApprovalError::ParamsMismatch => "grant_params_mismatch",
                ApprovalError::ImplementationMismatch => "implementation_mismatch",
                _ => "approval_blocked",
            }
        }
        ServiceError::Transaction(error) => {
            use super::transaction::TransactionError;
            match error {
                TransactionError::PendingOperation => "pending_operation",
                TransactionError::NotFound => "operation_not_found",
                TransactionError::InvalidPhase => "recovery_direction_blocked",
                TransactionError::LockBusy => "operation_lock_busy",
                TransactionError::GrantMismatch => "grant_mismatch",
                TransactionError::UnknownState => "recovery_blocked",
                _ => "transaction_blocked",
            }
        }
        ServiceError::Legacy(_) => "legacy_writer_blocked",
        ServiceError::Release(_) => return release_error(error),
        ServiceError::Governance(_) => return governance_error(error),
        ServiceError::Registry(_) => "operation_not_enabled",
        ServiceError::Device(error) => return device_error(error),
        _ => "operation_blocked",
    };
    CliError::blocked(reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::approval::GrantBinding;
    use crate::platform::governance::{
        builtin_generator_contract, LegacyGitlink, ProjectLock, PROJECT_LOCK_PATH,
    };
    use crate::platform::machine;
    use crate::platform::profile::{
        CatalogRef, FrozenCatalogSkill, FrozenSource, PortableProfile, SourceKind,
    };
    use crate::platform::release::ReleaseEnvelope;
    use crate::platform::service::PlanParams;
    use crate::platform::transaction::{
        Artifact, ArtifactManifest, LockRole, LockSet, OperationSpec, OperationStore, ProcessLock,
    };
    use crate::skills_core;
    use crate::test_support::EnvVars;

    fn release_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("platform")
    }

    fn project_lock(project: &Path) {
        let release = release_root();
        let envelope: ReleaseEnvelope =
            serde_json::from_slice(&fs::read(release.join("catalog/release.json")).unwrap())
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
    }

    fn invoke(args: Vec<String>, mode: LegacyMode) -> (i32, Value, Vec<u8>) {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_cli_with_mode(&args, &mut stdout, &mut stderr, mode);
        let value = serde_json::from_slice(&stdout).unwrap_or_else(|_| {
            panic!("non-JSON CLI output: {}", String::from_utf8_lossy(&stdout))
        });
        (code, value, stderr)
    }

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    #[serial_test::serial]
    fn release_and_governance_verify_real_content_without_db_or_path() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("empty-home");
        let project = temp.path().join("project");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&project).unwrap();
        project_lock(&project);
        let _env = EnvVars::new()
            .set("HOME", &home)
            .set("USERPROFILE", &home)
            .set("CC_SWITCH_TEST_HOME", &home)
            .set("PATH", &home)
            .set(
                "CC_SWITCH_CATALOG",
                home.join("private-sentinel-wrong-catalog"),
            );
        let release = release_root();
        let governance = release.join("governance");
        let (code, value, stderr) = invoke(
            args(&[
                "platform",
                "release",
                "verify",
                "--release",
                release.to_str().unwrap(),
            ]),
            LegacyMode::Production,
        );
        assert_eq!(code, 0, "{value}");
        assert_eq!(value["status"], "ok");
        let envelope: ReleaseEnvelope =
            serde_json::from_slice(&fs::read(release.join("catalog/release.json")).unwrap())
                .unwrap();
        assert_eq!(
            value["report"]["self_packages"],
            envelope.catalog.self_packages.len()
        );
        assert!(stderr.is_empty());
        assert_eq!(fs::read_dir(&home).unwrap().count(), 0);

        let (code, value, stderr) = invoke(
            args(&[
                "platform",
                "governance",
                "verify",
                "--project",
                project.to_str().unwrap(),
                "--governance",
                governance.to_str().unwrap(),
            ]),
            LegacyMode::Production,
        );
        assert_eq!(code, 0, "{value}");
        assert_eq!(value["report"]["version"], envelope_version());
        assert!(stderr.is_empty());
        assert_eq!(fs::read_dir(&home).unwrap().count(), 0);

        let sensitive = home.join("private-sentinel-missing-release");
        let (code, value, _) = invoke(
            args(&[
                "platform",
                "release",
                "verify",
                "--release",
                sensitive.to_str().unwrap(),
            ]),
            LegacyMode::Production,
        );
        assert_eq!(code, 2);
        assert_eq!(value["reason"], "release_unavailable");
        assert!(!value.to_string().contains("private-sentinel"));
        assert_eq!(fs::read_dir(&home).unwrap().count(), 0);

        let malformed = temp.path().join("malformed-profile.json");
        fs::write(&malformed, b"{\"schema\":\"private-sentinel\"}").unwrap();
        let (code, value, _) = invoke(
            plan_args(
                &home,
                &project,
                &malformed,
                &temp.path().join("unused-plan.json"),
            ),
            LegacyMode::Production,
        );
        assert_eq!(code, 2);
        assert_eq!(value["reason"], "invalid_json");
        assert!(!value.to_string().contains("private-sentinel"));
        assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
    }

    fn envelope_version() -> String {
        let envelope: ReleaseEnvelope =
            serde_json::from_slice(&fs::read(release_root().join("catalog/release.json")).unwrap())
                .unwrap();
        envelope.governance.version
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

    fn export_machine_a_profile(root: &Path) -> PathBuf {
        let home = root.join("machine-a");
        fs::create_dir_all(&home).unwrap();
        let catalog = root.join("machine-a-catalog.yaml");
        copy_tree(
            &release_root().join("catalog/spec-pack"),
            &root.join("spec-pack"),
        );
        let revision = release_self_revision();
        fs::write(
            &catalog,
            format!(
                "repo: https://github.com/youxuanxue/agent-skills.git\nrevision: {revision}\nschema: 1\nskills:\n  - name: spec-pack\n    recommended: true\n    source: {{kind: self, path: spec-pack}}\n"
            ),
        )
        .unwrap();
        std::env::set_var("HOME", &home);
        std::env::set_var("CC_SWITCH_TEST_HOME", &home);
        std::env::set_var("CC_SWITCH_CATALOG", &catalog);
        let db = Arc::new(Database::init().unwrap());
        skills_core::open(&db, &["codex".into()], &[]).unwrap();
        skills_core::install(&db, &["spec-pack".into()]).unwrap();

        // Exercise historical-ledger reconstruction through the public CLI,
        // rather than calling a private export API or forging the output JSON.
        let raw = db.get_setting("skills_core_v1").unwrap().unwrap();
        let mut ledger: Value = serde_json::from_str(&raw).unwrap();
        ledger["library"][0]["source"] = Value::Null;
        db.set_setting("skills_core_v1", &ledger.to_string())
            .unwrap();
        drop(db);
        let frozen_path = root.join("frozen-catalog.json");
        let frozen = FrozenCatalog {
            catalog: CatalogRef {
                repo: "https://github.com/youxuanxue/agent-skills.git".to_owned(),
                revision: revision.clone(),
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
        let output = root.join("profile.json");
        let (code, denied, _) = invoke(
            args(&[
                "platform",
                "export",
                "--catalog",
                frozen_path.to_str().unwrap(),
                "--output",
                output.to_str().unwrap(),
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 2);
        assert_eq!(denied["reason"], "export_approval_required");
        assert!(!output.exists());

        let (code, exported, stderr) = invoke(
            args(&[
                "platform",
                "export",
                "--approve",
                "--catalog",
                frozen_path.to_str().unwrap(),
                "--output",
                output.to_str().unwrap(),
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{exported}");
        assert_eq!(exported["status"], "exported");
        assert!(stderr.is_empty());
        let profile = PortableProfile::from_json(&fs::read_to_string(&output).unwrap()).unwrap();
        assert_eq!(profile.members[0].source.revision, revision);
        assert_eq!(profile.members[0].catalog_revision, revision);
        assert_eq!(exported["profile_digest"], profile.digest().unwrap());
        output
    }

    fn plan_args(home: &Path, _project: &Path, profile: &Path, plan: &Path) -> Vec<String> {
        let release = release_root();
        let target = home.join(".codex/skills");
        args(&[
            "platform",
            "plan",
            "--release",
            release.to_str().unwrap(),
            "--profile",
            profile.to_str().unwrap(),
            "--agent",
            "codex",
            "--target",
            &format!("codex={}", target.display()),
            "--plan",
            plan.to_str().unwrap(),
        ])
    }

    fn set_machine_home(home: &Path) {
        fs::create_dir_all(home).unwrap();
        std::env::set_var("HOME", home);
        std::env::set_var("CC_SWITCH_TEST_HOME", home);
    }

    #[test]
    #[serial_test::serial]
    fn cli_plan_returns_existing_agents_with_a_deduplicated_explicit_subset() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        project_lock(&project);
        let _env = EnvVars::new()
            .set("PATH", root.join("empty-path"))
            .set("USERPROFILE", root);
        let profile = export_machine_a_profile(root);
        let home = root.join("machine-with-existing-agent");
        set_machine_home(&home);
        let db = Arc::new(Database::init().unwrap());
        skills_core::open(&db, &["claude".into()], &[]).unwrap();
        drop(db);
        let plan_path = root.join("subset-plan.json");
        let mut request = plan_args(&home, &project, &profile, &plan_path);
        request.extend(args(&["--agent", "codex"]));
        let (code, planned, _) = invoke(request, LegacyMode::IsolatedFixture);
        assert_eq!(code, 0, "{planned}");
        let plan: ServicePlan = serde_json::from_slice(&fs::read(&plan_path).unwrap()).unwrap();
        let PlanParams::ProfileRestore { local_plan, .. } = plan.params else {
            unreachable!()
        };
        let agents: Vec<_> = local_plan
            .targets
            .iter()
            .map(|target| target.agent.as_str())
            .collect();
        assert_eq!(agents, ["claude", "codex"]);
        assert_eq!(
            planned["plan"]["params"]["local_plan"]["targets"],
            serde_json::to_value(local_plan.targets).unwrap()
        );
    }

    #[test]
    #[serial_test::serial]
    fn isolated_machine_b_apply_error_codes_and_recovery_require_fresh_grant() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        project_lock(&project);
        let _env = EnvVars::new()
            .set("PATH", root.join("empty-path"))
            .set("USERPROFILE", root);
        let profile = export_machine_a_profile(root);
        let home_b = root.join("machine-b");
        set_machine_home(&home_b);
        let plan_path = root.join("machine-b-plan.json");
        let (code, planned, stderr) = invoke(
            plan_args(&home_b, &project, &profile, &plan_path),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{planned}");
        assert_eq!(planned["status"], "planned");
        assert!(stderr.is_empty());
        let plan: ServicePlan = serde_json::from_slice(&fs::read(&plan_path).unwrap()).unwrap();
        assert_eq!(planned["plan_digest"], plan.digest().unwrap());
        let device_root = home_b.join(".cc-switch/platform/device");
        assert!(!device_root.join("grants").exists());
        assert!(!device_root.join("operations").exists());
        assert!(!device_root.join("locks").exists());

        let (code, approval, _) = invoke(
            args(&["platform", "approve", "--plan", plan_path.to_str().unwrap()]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{approval}");
        let grant_id = approval["grant"]["id"].as_str().unwrap().to_owned();
        let (code, applied, _) = invoke(
            args(&[
                "platform",
                "apply",
                "--plan",
                plan_path.to_str().unwrap(),
                "--grant",
                &grant_id,
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{applied}");
        assert_eq!(applied["report"]["outcome"], "applied");
        assert_eq!(
            fs::read(home_b.join(".cc-switch/skills/spec-pack/SKILL.md")).unwrap(),
            fs::read(release_root().join("catalog/spec-pack/SKILL.md")).unwrap()
        );
        assert_eq!(
            fs::read_link(home_b.join(".codex/skills/spec-pack")).unwrap(),
            home_b.join(".cc-switch/skills/spec-pack")
        );

        let (code, replay, _) = invoke(
            args(&[
                "platform",
                "apply",
                "--plan",
                plan_path.to_str().unwrap(),
                "--grant",
                &grant_id,
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 1);
        assert_eq!(replay["reason"], "grant_replayed");
        let (code, missing, _) = invoke(
            args(&["platform", "apply", "--plan", plan_path.to_str().unwrap()]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 2);
        assert_eq!(missing["reason"], "missing_argument");
        let (code, bypass, _) = invoke(
            args(&["platform", "approve", "--yes", "--plan", "unused"]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 2);
        assert_eq!(bypass["reason"], "unknown_argument");

        // Create a real abandoned intent in a separate empty machine. Preview is
        // byte-for-byte read-only; a normal plan grant cannot authorize recovery.
        let pending_home = root.join("machine-pending");
        set_machine_home(&pending_home);
        let pending_plan_path = root.join("pending-plan.json");
        let (code, _, _) = invoke(
            plan_args(&pending_home, &project, &profile, &pending_plan_path),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0);
        let (code, normal_approval, _) = invoke(
            args(&[
                "platform",
                "approve",
                "--plan",
                pending_plan_path.to_str().unwrap(),
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{normal_approval}");
        let normal_grant = normal_approval["grant"]["id"].as_str().unwrap().to_owned();
        let pending_plan: ServicePlan =
            serde_json::from_slice(&fs::read(&pending_plan_path).unwrap()).unwrap();
        let pending_root = pending_home.join(".cc-switch/platform/device");
        let pending_device = DeviceIdentity::load_or_create(&pending_root).unwrap();
        let db = Arc::new(Database::init().unwrap());
        let pending_service = PlatformService::new(
            Arc::clone(&db),
            pending_root.clone(),
            pending_device.clone(),
        )
        .with_legacy_mode(LegacyMode::IsolatedFixture);
        let params = serde_json::to_value(&pending_plan.params).unwrap();
        let binding = GrantBinding::new(
            &pending_device,
            pending_plan.action.clone(),
            pending_plan.prestate.digest.clone(),
            &params,
            pending_plan.implementation_digest.clone(),
        )
        .unwrap();
        let grants =
            super::super::approval::GrantStore::new(&pending_root, &pending_device).unwrap();
        let abandoned = grants.issue(&binding).unwrap();
        let operation_id = uuid::Uuid::new_v4().to_string();
        let consumed = grants.consume(&abandoned, &binding, &operation_id).unwrap();
        let locks = LockSet::acquire(vec![ProcessLock::new(
            pending_root.join("locks/platform.lock"),
            LockRole::Cli,
        )])
        .unwrap();
        let operations = OperationStore::new(&pending_root).unwrap();
        let PlanParams::ProfileRestore { local_plan, .. } = &pending_plan.params else {
            unreachable!()
        };
        let snapshot = machine::capture(&db, local_plan).unwrap();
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
        let operation_root = pending_root.join("operations").join(&operation_id);
        drop(operation);
        drop(locks);

        let journal_path = operation_root.join("journal.json");
        let before = fs::read(&journal_path).unwrap();
        let (code, preview, _) = invoke(
            args(&[
                "platform",
                "recover",
                "--operation",
                &operation_id,
                "--direction",
                "rollback",
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{preview}");
        assert_eq!(preview["status"], "preview");
        assert_eq!(preview["new_grant_required"], true);
        assert_eq!(fs::read(&journal_path).unwrap(), before);

        let digest = preview["plan_digest"].as_str().unwrap();
        assert_ne!(digest, pending_plan.digest().unwrap());
        let approve = |direction: &str| {
            invoke(
                args(&[
                    "platform",
                    "approve",
                    "--operation",
                    &operation_id,
                    "--direction",
                    direction,
                    "--plan-digest",
                    digest,
                ]),
                LegacyMode::IsolatedFixture,
            )
        };
        assert_ne!(approve("rollforward").0, 0);
        let mut changed: Value = serde_json::from_slice(&before).unwrap();
        changed["grant_nonce"] = json!(uuid::Uuid::new_v4().to_string());
        fs::write(&journal_path, serde_json::to_vec(&changed).unwrap()).unwrap();
        let (code, stale, _) = approve("rollback");
        assert_eq!(code, 1);
        assert_eq!(stale["reason"], "grant_mismatch");
        fs::write(&journal_path, &before).unwrap();
        let (code, rejected, _) = invoke(
            args(&[
                "platform",
                "recover",
                "--execute",
                "--operation",
                &operation_id,
                "--direction",
                "rollback",
                "--plan-digest",
                digest,
                "--plan",
                pending_plan_path.to_str().unwrap(),
                "--grant",
                &normal_grant,
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 1);
        assert_eq!(rejected["reason"], "grant_action_mismatch");
        assert_eq!(fs::read(&journal_path).unwrap(), before);

        let (code, recovery_approval, _) = invoke(
            args(&[
                "platform",
                "approve",
                "--operation",
                &operation_id,
                "--direction",
                "rollback",
                "--plan-digest",
                digest,
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{recovery_approval}");
        assert_ne!(
            recovery_approval["grant"]["id"].as_str().unwrap(),
            normal_grant
        );
        let recovery_grant = recovery_approval["grant"]["id"].as_str().unwrap();
        let (code, recovered, _) = invoke(
            args(&[
                "platform",
                "recover",
                "--execute",
                "--operation",
                &operation_id,
                "--direction",
                "rollback",
                "--plan-digest",
                digest,
                "--plan",
                pending_plan_path.to_str().unwrap(),
                "--grant",
                recovery_grant,
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{recovered}");
        assert_eq!(recovered["status"], "recovered");
        assert!(pending_service
            .doctor()
            .unwrap()
            .pending_operations
            .is_empty());
    }

    #[test]
    #[serial_test::serial]
    fn cli_rejects_envelope_flag_tampered_grant_file_and_reports_noop_status() {
        let release = release_root();
        let (code, rejected, _) = invoke(
            args(&[
                "platform",
                "release",
                "verify",
                "--release",
                release.to_str().unwrap(),
                "--envelope",
                release.join("catalog/release.json").to_str().unwrap(),
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 2, "{rejected}");
        assert_eq!(rejected["reason"], "unknown_argument");

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let _env = EnvVars::new()
            .set("PATH", root.join("empty-path"))
            .set("USERPROFILE", root);
        let profile = export_machine_a_profile(root);
        let home = root.join("machine-c");
        set_machine_home(&home);
        let plan_path = root.join("plan-c.json");
        let (code, planned, _) = invoke(
            plan_args(&home, &root.join("unused"), &profile, &plan_path),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{planned}");
        let (code, approval, _) = invoke(
            args(&["platform", "approve", "--plan", plan_path.to_str().unwrap()]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{approval}");

        // F17: tampering with a presented grant file is caught by GrantStore's presented != stored check.
        let mut presented = approval["grant"].clone();
        presented.as_object_mut().unwrap().remove("id");
        presented["expires_at_unix_ms"] =
            json!(presented["expires_at_unix_ms"].as_u64().unwrap() + 1);
        let tampered_path = root.join("tampered-grant.json");
        fs::write(&tampered_path, serde_json::to_vec(&presented).unwrap()).unwrap();
        let (code, tampered_out, _) = invoke(
            args(&[
                "platform",
                "apply",
                "--plan",
                plan_path.to_str().unwrap(),
                "--grant",
                tampered_path.to_str().unwrap(),
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 1, "{tampered_out}");
        assert_eq!(tampered_out["reason"], "invalid_grant");

        // Apply once -> status == "applied"
        let grant_id = approval["grant"]["id"].as_str().unwrap();
        let (code, applied, _) = invoke(
            args(&[
                "platform",
                "apply",
                "--plan",
                plan_path.to_str().unwrap(),
                "--grant",
                grant_id,
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{applied}");
        assert_eq!(applied["status"], "applied");

        // Re-plan + re-approve + apply -> status == "noop" (F18)
        let plan2_path = root.join("plan-c2.json");
        let (code, _, _) = invoke(
            plan_args(&home, &root.join("unused"), &profile, &plan2_path),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0);
        let (code, approval2, _) = invoke(
            args(&[
                "platform",
                "approve",
                "--plan",
                plan2_path.to_str().unwrap(),
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{approval2}");
        let grant2_id = approval2["grant"]["id"].as_str().unwrap();
        let (code, noop, _) = invoke(
            args(&[
                "platform",
                "apply",
                "--plan",
                plan2_path.to_str().unwrap(),
                "--grant",
                grant2_id,
            ]),
            LegacyMode::IsolatedFixture,
        );
        assert_eq!(code, 0, "{noop}");
        assert_eq!(noop["status"], "noop");
        assert_eq!(noop["report"]["outcome"], "no_op");
    }

    #[test]
    fn cli_help_init_lock_and_underscore_action_alias() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_cli_with_mode(
            &args(&["platform", "--help"]),
            &mut stdout,
            &mut stderr,
            LegacyMode::Production,
        );
        assert_eq!(code, 0);
        let help = String::from_utf8(stdout).unwrap();
        assert!(help.contains("init-lock"));
        assert!(help.contains("project.apply"));

        let mut sub_out = Vec::new();
        let mut sub_err = Vec::new();
        let sub_code = run_cli_with_mode(
            &args(&["platform", "plan", "--help"]),
            &mut sub_out,
            &mut sub_err,
            LegacyMode::Production,
        );
        assert_eq!(sub_code, 0);
        assert!(String::from_utf8(sub_out)
            .unwrap()
            .contains("project_apply"));

        // init-lock writes a verified lock, refuses overwrite without --force,
        // and succeeds with --force.
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("pilot");
        fs::create_dir_all(&project).unwrap();
        let release = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("platform");
        let (code, init_out, _) = invoke(
            args(&[
                "platform",
                "init-lock",
                "--release",
                release.to_str().unwrap(),
                "--project",
                project.to_str().unwrap(),
                "--json",
            ]),
            LegacyMode::Production,
        );
        assert_eq!(code, 0, "{init_out}");
        assert_eq!(init_out["status"], "ok");
        assert!(project
            .join(super::super::governance::PROJECT_LOCK_PATH)
            .is_file());

        let (code, dup_out, _) = invoke(
            args(&[
                "platform",
                "init-lock",
                "--release",
                release.to_str().unwrap(),
                "--project",
                project.to_str().unwrap(),
            ]),
            LegacyMode::Production,
        );
        assert_eq!(code, 1);
        assert_eq!(dup_out["reason"], "project_lock_already_exists");

        let (code, force_out, _) = invoke(
            args(&[
                "platform",
                "init-lock",
                "--release",
                release.to_str().unwrap(),
                "--project",
                project.to_str().unwrap(),
                "--force",
            ]),
            LegacyMode::Production,
        );
        assert_eq!(code, 0, "{force_out}");
    }
}
