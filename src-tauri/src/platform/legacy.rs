//! Legacy writer adapters with mandatory discover → quiesce → verify-stopped flow.
//!
//! The production registry is finite and fail-closed. It can stop the known
//! dev-rules LaunchAgent and exactly identified sync processes, and proves that
//! WebDAV/S3 restores are excluded by the same cross-process lock as Platform.
//! Claude skill-reflect hooks and Twin have no reviewed native pause/check
//! contract, so their discovery is explicit but quiescence remains blocked.
//! Marker files and same-name process counts are never accepted as evidence.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

#[cfg(any(test, feature = "test-hooks"))]
use super::device::{create_private_dir_all, write_private_atomic};
use super::device::{random_token, sha256_hex, DeviceError};
use super::transaction::LockSet;

pub const DEV_RULES_HOME_WRITER: &str = "dev-rules-home-skills";
pub const DEV_RULES_LAUNCH_AGENT_WRITER: &str = "dev-rules-sync-launch-agent";
pub const CLAUDE_HOOKS_WRITER: &str = "claude-skill-reflect-hooks";
pub const TWIN_RUNTIME_WRITER: &str = "twin-runtime-skills";
pub const WEBDAV_SNAPSHOT_WRITER: &str = "cc-switch-webdav-snapshot";
pub const S3_SNAPSHOT_WRITER: &str = "cc-switch-s3-snapshot";
pub const FIXED_WRITER_IDS: [&str; 6] = [
    DEV_RULES_HOME_WRITER,
    DEV_RULES_LAUNCH_AGENT_WRITER,
    CLAUDE_HOOKS_WRITER,
    TWIN_RUNTIME_WRITER,
    WEBDAV_SNAPSHOT_WRITER,
    S3_SNAPSHOT_WRITER,
];

const LAUNCH_AGENT_LABEL: &str = "local.dev-rules.sync";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const VERIFY_STOPPED_TIMEOUT: Duration = Duration::from_secs(2);
const VERIFY_STOPPED_POLL_INTERVAL: Duration = Duration::from_millis(25);
const MAX_CHALLENGE_AGE: Duration = Duration::from_secs(300);
const MAX_COMMAND_OUTPUT: usize = 4 * 1024 * 1024;
const SKILL_REFLECT_HOOKS: [&str; 2] = ["skill-reflect.sh", "skill-reflect-worker.sh"];

/// Scopes legacy writer discovery and quiescence to the resources touched by an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyScope {
    /// All 6 legacy writers (doctor / full host check).
    All,
    /// Writers that touch HOME skills, agent projections, or the CC Switch DB.
    ProfileRestore,
    /// Writers that can write into a project directory.
    ProjectApply,
}

impl LegacyScope {
    fn writer_ids(self) -> &'static [&'static str] {
        match self {
            Self::All | Self::ProfileRestore => &FIXED_WRITER_IDS,
            Self::ProjectApply => &[DEV_RULES_HOME_WRITER],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriterInstance {
    pub writer_id: String,
    pub instance_id: String,
}

#[derive(Debug, Clone)]
pub struct QuiesceChallenge {
    writer_id: String,
    instance_id: String,
    token: String,
    issued_at: SystemTime,
}

impl QuiesceChallenge {
    fn new(instance: &WriterInstance) -> Self {
        Self {
            writer_id: instance.writer_id.clone(),
            instance_id: instance.instance_id.clone(),
            token: random_token(),
            issued_at: SystemTime::now(),
        }
    }

    pub fn writer_id(&self) -> &str {
        &self.writer_id
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    fn validate(&self, instance: &WriterInstance) -> Result<(), LegacyError> {
        if self.writer_id != instance.writer_id || self.instance_id != instance.instance_id {
            return Err(LegacyError::UnknownWriter);
        }
        let elapsed = self
            .issued_at
            .elapsed()
            .map_err(|_| LegacyError::EvidenceExpired)?;
        if elapsed > MAX_CHALLENGE_AGE {
            return Err(LegacyError::EvidenceExpired);
        }
        Ok(())
    }
}

/// Evidence is tied to a fresh challenge and a specific discovered instance.
/// It cannot be manufactured from a marker or a process-name count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoppedEvidence {
    pub writer_id: String,
    pub instance_id: String,
    pub challenge_digest: String,
}

impl StoppedEvidence {
    pub fn new(challenge: &QuiesceChallenge) -> Self {
        Self {
            writer_id: challenge.writer_id.clone(),
            instance_id: challenge.instance_id.clone(),
            challenge_digest: sha256_hex(challenge.token.as_bytes()),
        }
    }
}

/// Fixed operations understood by the production runner. There is deliberately
/// no variant containing a program path, shell string, or caller-supplied argv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyCommand {
    LaunchctlPrint,
    LaunchctlBootout,
    ProcessList,
    TerminateProcess { pid: u32 },
    TerminateProcessGroup { pgid: u32 },
}

impl LegacyCommand {
    /// Exact argv used by [`SystemRunner`]. The only dynamic value is a numeric
    /// PID/PGID from an already validated process identity; no shell is involved.
    pub fn argv(&self) -> Result<Vec<String>, LegacyError> {
        match self {
            Self::LaunchctlPrint | Self::LaunchctlBootout => {
                #[cfg(target_os = "macos")]
                {
                    let action = if matches!(self, Self::LaunchctlPrint) {
                        "print"
                    } else {
                        "bootout"
                    };
                    let target = format!("gui/{}/{LAUNCH_AGENT_LABEL}", unsafe { libc::geteuid() });
                    Ok(vec!["/bin/launchctl".into(), action.into(), target])
                }
                #[cfg(not(target_os = "macos"))]
                {
                    Err(LegacyError::UnsupportedPlatform)
                }
            }
            Self::ProcessList => {
                #[cfg(unix)]
                {
                    Ok(vec![
                        "/bin/ps".into(),
                        "-e".into(),
                        "-o".into(),
                        "pid=,ppid=,pgid=,stat=,lstart=,args=".into(),
                    ])
                }
                #[cfg(not(unix))]
                {
                    Err(LegacyError::UnsupportedPlatform)
                }
            }
            Self::TerminateProcess { pid } => {
                #[cfg(unix)]
                {
                    if *pid <= 1 {
                        return Err(LegacyError::UnknownWriter);
                    }
                    Ok(vec!["/bin/kill".into(), "-TERM".into(), pid.to_string()])
                }
                #[cfg(not(unix))]
                {
                    Err(LegacyError::UnsupportedPlatform)
                }
            }
            Self::TerminateProcessGroup { pgid } => {
                #[cfg(unix)]
                {
                    if *pgid <= 1 {
                        return Err(LegacyError::UnknownWriter);
                    }
                    Ok(vec![
                        "/bin/kill".into(),
                        "-TERM".into(),
                        "--".into(),
                        format!("-{pgid}"),
                    ])
                }
                #[cfg(not(unix))]
                {
                    Err(LegacyError::UnsupportedPlatform)
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl CommandOutput {
    pub fn success(stdout: impl Into<Vec<u8>>) -> Self {
        Self {
            code: Some(0),
            stdout: stdout.into(),
            stderr: Vec::new(),
        }
    }

    pub fn failure(code: i32, stderr: impl Into<Vec<u8>>) -> Self {
        Self {
            code: Some(code),
            stdout: Vec::new(),
            stderr: stderr.into(),
        }
    }

    fn require_success(&self) -> Result<(), LegacyError> {
        if self.code == Some(0) {
            Ok(())
        } else {
            Err(LegacyError::CommandFailed)
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunnerRequest {
    pub command: LegacyCommand,
    timeout: Duration,
}

impl RunnerRequest {
    fn new(command: LegacyCommand) -> Self {
        Self {
            command,
            timeout: COMMAND_TIMEOUT,
        }
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn argv(&self) -> Result<Vec<String>, LegacyError> {
        self.command.argv()
    }
}

/// Minimal control-plane runner. Implementations receive only fixed operations,
/// never arbitrary commands. Tests use a mock; production uses [`SystemRunner`].
pub trait LegacyCommandRunner: Send + Sync {
    fn run(&self, request: &RunnerRequest) -> Result<CommandOutput, LegacyError>;
}

pub struct SystemRunner {
    home: PathBuf,
}

impl SystemRunner {
    fn new(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
        }
    }
}

impl LegacyCommandRunner for SystemRunner {
    fn run(&self, request: &RunnerRequest) -> Result<CommandOutput, LegacyError> {
        let argv = request.argv()?;
        let program = argv.first().ok_or(LegacyError::UnknownWriter)?;
        validate_system_executable(Path::new(program))?;
        let mut command = Command::new(program);
        command
            .args(&argv[1..])
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied {
                LegacyError::PermissionDenied
            } else {
                LegacyError::Io(error.kind())
            }
        })?;
        let mut stdout = child.stdout.take().ok_or(LegacyError::CommandFailed)?;
        let mut stderr = child.stderr.take().ok_or(LegacyError::CommandFailed)?;
        let stdout_reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            stdout
                .by_ref()
                .take((MAX_COMMAND_OUTPUT + 1) as u64)
                .read_to_end(&mut bytes)
                .map(|_| bytes)
        });
        let stderr_reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            stderr
                .by_ref()
                .take((MAX_COMMAND_OUTPUT + 1) as u64)
                .read_to_end(&mut bytes)
                .map(|_| bytes)
        });
        let deadline = Instant::now() + request.timeout();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(LegacyError::CommandTimeout);
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let stdout = stdout_reader
            .join()
            .map_err(|_| LegacyError::CommandFailed)?
            .map_err(|error| LegacyError::Io(error.kind()))?;
        let stderr = stderr_reader
            .join()
            .map_err(|_| LegacyError::CommandFailed)?
            .map_err(|error| LegacyError::Io(error.kind()))?;
        if stdout.len() > MAX_COMMAND_OUTPUT || stderr.len() > MAX_COMMAND_OUTPUT {
            return Err(LegacyError::CommandFailed);
        }
        Ok(CommandOutput {
            code: status.code(),
            stdout,
            stderr,
        })
    }
}

#[cfg(unix)]
fn validate_system_executable(path: &Path) -> Result<(), LegacyError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let metadata = fs::metadata(path)?;
    if !metadata.is_file() || metadata.uid() != 0 || metadata.permissions().mode() & 0o022 != 0 {
        return Err(LegacyError::PermissionDenied);
    }
    Ok(())
}

#[cfg(not(unix))]
fn validate_system_executable(_path: &Path) -> Result<(), LegacyError> {
    Err(LegacyError::UnsupportedPlatform)
}

/// Implementors must use writer-specific control-plane evidence in
/// `verify_stopped`; returning success for a marker or name match violates this
/// trait's contract. A verification error always fails closed.
pub trait LegacyWriterAdapter: Send + Sync {
    fn writer_id(&self) -> &'static str;

    fn discover(&self, device_root: &Path) -> Result<Vec<WriterInstance>, LegacyError>;

    /// Read-only check run before consuming a grant or opening an operation.
    /// Adapters with no reviewed quiesce contract return `AdapterBlocked` here.
    fn preflight_quiesce(&self, _instance: &WriterInstance) -> Result<(), LegacyError> {
        Ok(())
    }

    fn quiesce(
        &self,
        device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        locks: &LockSet,
    ) -> Result<(), LegacyError>;

    fn verify_stopped(
        &self,
        device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        locks: &LockSet,
    ) -> Result<StoppedEvidence, LegacyError>;
}

#[derive(Debug, thiserror::Error)]
pub enum LegacyError {
    #[error("legacy writer I/O failed: {0}")]
    Io(io::ErrorKind),
    #[error("legacy writer discovery is unavailable")]
    DiscoveryUnavailable,
    #[error("legacy writer discovery returned an unknown writer")]
    UnknownWriter,
    #[error("legacy writer registry is invalid")]
    InvalidRegistry,
    #[error("legacy writer fixture or configuration is invalid")]
    InvalidFixture,
    #[error("legacy writer did not acknowledge this quiesce challenge")]
    QuiesceNotAcknowledged,
    #[error("legacy writer is not proven stopped")]
    NotStopped,
    #[error("legacy writer adapter is blocked: {0}")]
    AdapterBlocked(&'static str),
    #[error("legacy writer control permission is insufficient")]
    PermissionDenied,
    #[error("legacy writer control command failed")]
    CommandFailed,
    #[error("legacy writer control command timed out")]
    CommandTimeout,
    #[error("legacy writer control is unsupported on this platform")]
    UnsupportedPlatform,
    #[error("legacy writer stopped evidence is stale or expired")]
    EvidenceExpired,
    #[error("a third-party or differently owned writer was found")]
    ThirdPartyWriter,
    #[error("the shared Platform write lock is not held")]
    LockNotHeld,
    #[error("a cloud snapshot operation is still active")]
    SyncActive,
}

impl From<io::Error> for LegacyError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::PermissionDenied {
            Self::PermissionDenied
        } else {
            Self::Io(error.kind())
        }
    }
}

impl From<DeviceError> for LegacyError {
    fn from(error: DeviceError) -> Self {
        match error {
            DeviceError::Io(kind) => Self::Io(kind),
            DeviceError::InvalidIdentity => Self::InvalidFixture,
        }
    }
}

pub struct LegacyWriterRegistry {
    device_root: PathBuf,
    adapters: BTreeMap<&'static str, Box<dyn LegacyWriterAdapter>>,
}

#[derive(Debug, Clone)]
pub struct QuiescedWriters {
    pub evidence: Vec<StoppedEvidence>,
}

impl LegacyWriterRegistry {
    /// Fixed production registry with read-only discovery and narrowly scoped
    /// process/LaunchAgent controls. No runtime registration or shell input is
    /// accepted. An empty machine is a valid empty discovery, not an error.
    pub fn production(device_root: &Path) -> Self {
        let home = crate::config::get_home_dir();
        let runner: Arc<dyn LegacyCommandRunner> = Arc::new(SystemRunner::new(&home));
        Self::production_at(
            device_root,
            &home,
            &crate::config::get_app_config_dir(),
            runner,
        )
    }

    /// Dependency injection for isolated service integration tests. The runner
    /// still receives only [`LegacyCommand`] values, never arbitrary argv.
    pub fn production_with_runner(
        device_root: &Path,
        runner: Arc<dyn LegacyCommandRunner>,
    ) -> Self {
        let home = crate::config::get_home_dir();
        Self::production_at(
            device_root,
            &home,
            &crate::config::get_app_config_dir(),
            runner,
        )
    }

    fn production_at(
        device_root: &Path,
        home: &Path,
        app_config: &Path,
        runner: Arc<dyn LegacyCommandRunner>,
    ) -> Self {
        let lock_path = device_root.join("locks/platform.lock");
        let mut adapters: BTreeMap<&'static str, Box<dyn LegacyWriterAdapter>> = BTreeMap::new();
        adapters.insert(
            DEV_RULES_HOME_WRITER,
            Box::new(DevRulesProcessAdapter {
                home: home.to_path_buf(),
                runner: Arc::clone(&runner),
                verify_timeout: VERIFY_STOPPED_TIMEOUT,
                quiesced: Mutex::new(BTreeMap::new()),
            }),
        );
        adapters.insert(
            DEV_RULES_LAUNCH_AGENT_WRITER,
            Box::new(DevRulesLaunchAgentAdapter {
                home: home.to_path_buf(),
                runner: Arc::clone(&runner),
            }),
        );
        adapters.insert(
            CLAUDE_HOOKS_WRITER,
            Box::new(ClaudeHooksAdapter {
                home: home.to_path_buf(),
                runner: Arc::clone(&runner),
            }),
        );
        adapters.insert(
            TWIN_RUNTIME_WRITER,
            Box::new(TwinAdapter {
                home: home.to_path_buf(),
            }),
        );
        adapters.insert(
            WEBDAV_SNAPSHOT_WRITER,
            Box::new(CloudSnapshotAdapter {
                writer_id: WEBDAV_SNAPSHOT_WRITER,
                settings_path: app_config.join("settings.json"),
                lock_path: lock_path.clone(),
            }),
        );
        adapters.insert(
            S3_SNAPSHOT_WRITER,
            Box::new(CloudSnapshotAdapter {
                writer_id: S3_SNAPSHOT_WRITER,
                settings_path: app_config.join("settings.json"),
                lock_path,
            }),
        );
        Self {
            device_root: device_root.to_path_buf(),
            adapters,
        }
    }

    /// Explicit isolated controller fixture. Only compiled for tests and the
    /// `test-hooks` feature so production binaries cannot use `auto-ack`.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn fixture(device_root: &Path) -> Self {
        let mut adapters: BTreeMap<&'static str, Box<dyn LegacyWriterAdapter>> = BTreeMap::new();
        for writer_id in FIXED_WRITER_IDS {
            adapters.insert(writer_id, Box::new(FixtureAdapter { writer_id }));
        }
        Self {
            device_root: device_root.to_path_buf(),
            adapters,
        }
    }

    pub fn discover(&self) -> Result<Vec<WriterInstance>, LegacyError> {
        self.discover_for(LegacyScope::All)
    }

    pub fn discover_for(&self, scope: LegacyScope) -> Result<Vec<WriterInstance>, LegacyError> {
        self.validate_registry()?;
        let mut discovered = Vec::new();
        let mut instances = BTreeSet::new();
        for writer_id in scope.writer_ids() {
            let adapter = self
                .adapters
                .get(writer_id)
                .ok_or(LegacyError::InvalidRegistry)?;
            for instance in adapter.discover(&self.device_root)? {
                if instance.writer_id != *writer_id
                    || instance.instance_id.is_empty()
                    || !instances.insert((instance.writer_id.clone(), instance.instance_id.clone()))
                {
                    return Err(LegacyError::UnknownWriter);
                }
                discovered.push(instance);
            }
        }
        Ok(discovered)
    }

    /// Read-only preflight scoped to the resources touched by an action.
    /// Fails closed before consuming a grant or opening an operation if any
    /// relevant discovered writer has no reviewed quiesce contract.
    pub fn preflight(&self, scope: LegacyScope) -> Result<Vec<WriterInstance>, LegacyError> {
        let discovered = self.discover_for(scope)?;
        for instance in &discovered {
            self.adapters
                .get(instance.writer_id.as_str())
                .ok_or(LegacyError::UnknownWriter)?
                .preflight_quiesce(instance)?;
        }
        Ok(discovered)
    }

    /// Discover every writer first, request quiescence for every instance, then
    /// require fresh stopped evidence for every challenge. Partial success is
    /// never returned as proof and this type has no automatic resume operation.
    pub fn discover_quiesce_verify(&self, locks: &LockSet) -> Result<QuiescedWriters, LegacyError> {
        self.discover_quiesce_verify_for(LegacyScope::All, locks)
    }

    pub fn discover_quiesce_verify_for(
        &self,
        scope: LegacyScope,
        locks: &LockSet,
    ) -> Result<QuiescedWriters, LegacyError> {
        let discovered = self.preflight(scope)?;
        let challenges: Vec<_> = discovered.iter().map(QuiesceChallenge::new).collect();
        for (instance, challenge) in discovered.iter().zip(&challenges) {
            self.adapters
                .get(instance.writer_id.as_str())
                .ok_or(LegacyError::UnknownWriter)?
                .quiesce(&self.device_root, instance, challenge, locks)?;
        }
        let mut evidence = Vec::with_capacity(discovered.len());
        for (instance, challenge) in discovered.iter().zip(&challenges) {
            let item = self
                .adapters
                .get(instance.writer_id.as_str())
                .ok_or(LegacyError::UnknownWriter)?
                .verify_stopped(&self.device_root, instance, challenge, locks)?;
            if item.writer_id != instance.writer_id
                || item.instance_id != instance.instance_id
                || item.challenge_digest != sha256_hex(challenge.token.as_bytes())
            {
                return Err(LegacyError::NotStopped);
            }
            evidence.push(item);
        }
        Ok(QuiescedWriters { evidence })
    }

    fn validate_registry(&self) -> Result<(), LegacyError> {
        if self.adapters.len() != FIXED_WRITER_IDS.len()
            || FIXED_WRITER_IDS
                .iter()
                .any(|id| self.adapters.get(id).map(|adapter| adapter.writer_id()) != Some(*id))
        {
            Err(LegacyError::InvalidRegistry)
        } else {
            Ok(())
        }
    }
}

fn validate_instance(
    writer_id: &'static str,
    instance: &WriterInstance,
    challenge: &QuiesceChallenge,
) -> Result<(), LegacyError> {
    if instance.writer_id != writer_id {
        return Err(LegacyError::UnknownWriter);
    }
    challenge.validate(instance)
}

fn validate_dev_rules_candidate(path: &Path) -> Result<PathBuf, LegacyError> {
    if !path.is_absolute()
        || path.components().any(|c| matches!(c, Component::ParentDir))
        || path.parent().is_none()
    {
        return Err(LegacyError::UnknownWriter);
    }
    Ok(path.to_path_buf())
}

fn launch_agent_plist_path(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents")
        .join(format!("{LAUNCH_AGENT_LABEL}.plist"))
}

/// Parse and validate `local.dev-rules.sync.plist`, returning the verified
/// `DEV_RULES_HOME` checkout path recorded by the LaunchAgent itself.
fn dev_rules_from_launch_agent(home: &Path) -> Result<Option<PathBuf>, LegacyError> {
    let path = launch_agent_plist_path(home);
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    validate_owned_file(&path)?;
    let value = plist::Value::from_reader_xml(io::Cursor::new(fs::read(path)?))
        .map_err(|_| LegacyError::InvalidFixture)?;
    let dictionary = value.as_dictionary().ok_or(LegacyError::InvalidFixture)?;
    if dictionary.get("Label").and_then(plist::Value::as_string) != Some(LAUNCH_AGENT_LABEL) {
        return Err(LegacyError::UnknownWriter);
    }
    let arguments = dictionary
        .get("ProgramArguments")
        .and_then(plist::Value::as_array)
        .ok_or(LegacyError::InvalidFixture)?
        .iter()
        .map(|value| {
            value
                .as_string()
                .map(str::to_owned)
                .ok_or(LegacyError::InvalidFixture)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let environment = dictionary
        .get("EnvironmentVariables")
        .and_then(plist::Value::as_dictionary)
        .ok_or(LegacyError::InvalidFixture)?;
    let home_str = home.to_str().ok_or(LegacyError::InvalidFixture)?;
    if environment.get("HOME").and_then(plist::Value::as_string) != Some(home_str) {
        return Err(LegacyError::UnknownWriter);
    }
    let dev_rules_str = environment
        .get("DEV_RULES_HOME")
        .and_then(plist::Value::as_string)
        .ok_or(LegacyError::UnknownWriter)?;
    let dev_rules = validate_dev_rules_candidate(Path::new(dev_rules_str))?;
    let expected_script = dev_rules
        .join("sync.sh")
        .to_str()
        .ok_or(LegacyError::InvalidFixture)?
        .to_owned();
    if arguments
        != vec![
            "/bin/bash".to_owned(),
            "-lc".to_owned(),
            format!("{expected_script} --pull"),
        ]
    {
        return Err(LegacyError::UnknownWriter);
    }
    Ok(Some(dev_rules))
}

/// Extract the dev-rules checkout path from `~/.claude/hooks/skill-reflect*.sh`
/// symlink targets (`<dev_rules>/global/hooks/<name>`).
fn dev_rules_from_hook_links(home: &Path) -> Result<Option<PathBuf>, LegacyError> {
    let mut discovered: Option<PathBuf> = None;
    for name in SKILL_REFLECT_HOOKS {
        let path = home.join(".claude/hooks").join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target = fs::read_link(&path)?;
                let suffix = Path::new("global/hooks").join(name);
                if !target.is_absolute()
                    || target
                        .components()
                        .any(|c| matches!(c, Component::ParentDir))
                    || !target.ends_with(&suffix)
                {
                    return Err(LegacyError::ThirdPartyWriter);
                }
                let root = target
                    .parent()
                    .and_then(Path::parent)
                    .and_then(Path::parent)
                    .ok_or(LegacyError::ThirdPartyWriter)?;
                let candidate = validate_dev_rules_candidate(root)?;
                if let Some(existing) = &discovered {
                    if existing != &candidate {
                        return Err(LegacyError::ThirdPartyWriter);
                    }
                } else {
                    discovered = Some(candidate);
                }
            }
            Ok(_) => return Err(LegacyError::ThirdPartyWriter),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(discovered)
}

/// Discover the dev-rules checkout path from the evidence recorded by the legacy
/// writers themselves (LaunchAgent plist and Claude hook symlinks), with no
/// hard-coded `$HOME/Codes/dev-rules` assumption.
fn discover_dev_rules_root(home: &Path) -> Result<Option<PathBuf>, LegacyError> {
    let from_plist = dev_rules_from_launch_agent(home)?;
    let from_hooks = dev_rules_from_hook_links(home)?;
    match (from_plist, from_hooks) {
        (Some(a), Some(b)) if a != b => Err(LegacyError::ThirdPartyWriter),
        (Some(a), _) => Ok(Some(a)),
        (None, Some(b)) => Ok(Some(b)),
        (None, None) => Ok(None),
    }
}

#[derive(Debug, Clone)]
struct ProcessEntry {
    pid: u32,
    ppid: u32,
    pgid: u32,
    start: String,
    command: String,
}

#[derive(Debug, Clone)]
struct ProcessRecord {
    pid: u32,
    pgid: u32,
    start: String,
    instance_id: String,
}

#[derive(Debug, Clone)]
enum QuiescedProcessTarget {
    ProcessGroup(u32),
    Pids(Vec<(u32, String)>),
}

fn run_process_list(runner: &dyn LegacyCommandRunner) -> Result<Vec<ProcessEntry>, LegacyError> {
    let output = runner.run(&RunnerRequest::new(LegacyCommand::ProcessList))?;
    output.require_success()?;
    let listing = String::from_utf8(output.stdout).map_err(|_| LegacyError::InvalidFixture)?;
    let mut entries = Vec::new();
    for line in listing.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() < 10 {
            return Err(LegacyError::InvalidFixture);
        }
        let pid: u32 = fields[0].parse().map_err(|_| LegacyError::InvalidFixture)?;
        let ppid: u32 = fields[1].parse().map_err(|_| LegacyError::InvalidFixture)?;
        let pgid: u32 = fields[2].parse().map_err(|_| LegacyError::InvalidFixture)?;
        let stat = fields[3];
        if pid == 0 {
            return Err(LegacyError::InvalidFixture);
        }
        // Zombie processes have already exited and cannot execute or write.
        if stat.starts_with('Z') {
            continue;
        }
        let start = fields[4..9].join(" ");
        let command = fields[9..].join(" ");
        entries.push(ProcessEntry {
            pid,
            ppid,
            pgid,
            start,
            command,
        });
    }
    Ok(entries)
}

fn filter_dev_rules_sync_processes(
    entries: &[ProcessEntry],
    dev_rules: Option<&Path>,
) -> Result<Vec<ProcessRecord>, LegacyError> {
    let script = match dev_rules {
        Some(path) => Some(
            path.join("sync.sh")
                .to_str()
                .ok_or(LegacyError::InvalidFixture)?
                .to_owned(),
        ),
        None => None,
    };
    let mut records = Vec::new();
    for entry in entries {
        if entry.pid <= 1 {
            continue;
        }
        if !entry.command.contains("sync.sh") {
            continue;
        }
        let args: Vec<&str> = entry.command.split_whitespace().collect();
        if args.iter().any(|arg| {
            matches!(
                *arg,
                "--check" | "--check-preflight-drift" | "--status" | "--list"
            )
        }) {
            continue;
        }
        let Some(script) = script.as_deref() else {
            return Err(LegacyError::ThirdPartyWriter);
        };
        let known_script = args.contains(&script);
        if !known_script {
            return Err(LegacyError::ThirdPartyWriter);
        }
        let direct = args.first() == Some(&script);
        let bash = matches!(args.first(), Some(&"/bin/bash") | Some(&"/usr/bin/bash"));
        let writer_args = if direct {
            &args[1..]
        } else if bash && args.get(1) == Some(&script) {
            &args[2..]
        } else if bash && args.get(1) == Some(&"-lc") && args.get(2) == Some(&script) {
            &args[3..]
        } else {
            return Err(LegacyError::UnknownWriter);
        };
        let valid_writer_args = match writer_args {
            [] | ["--all"] | ["--local"] | ["--push"] | ["--pull"] => true,
            [flag, _path] if matches!(*flag, "--project" | "--skills-project" | "--register") => {
                true
            }
            _ => false,
        };
        if !valid_writer_args
            || entry
                .command
                .split_whitespace()
                .any(|part| matches!(part, ";" | "&&" | "||" | "|" | "`"))
        {
            return Err(LegacyError::UnknownWriter);
        }
        let identity = format!("{}\0{}", entry.start, entry.command);
        records.push(ProcessRecord {
            pid: entry.pid,
            pgid: entry.pgid,
            start: entry.start.clone(),
            instance_id: format!(
                "pid-{}-{}",
                entry.pid,
                &sha256_hex(identity.as_bytes())[..16]
            ),
        });
    }
    Ok(records)
}

fn dev_rules_sync_processes(
    runner: &dyn LegacyCommandRunner,
    dev_rules: Option<&Path>,
) -> Result<Vec<ProcessRecord>, LegacyError> {
    let entries = run_process_list(runner)?;
    filter_dev_rules_sync_processes(&entries, dev_rules)
}

fn collect_descendants(entries: &[ProcessEntry], root_pid: u32) -> BTreeSet<u32> {
    let mut subtree = BTreeSet::from([root_pid]);
    loop {
        let mut added = false;
        for entry in entries {
            if subtree.contains(&entry.ppid) && subtree.insert(entry.pid) {
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    subtree
}

struct DevRulesProcessAdapter {
    home: PathBuf,
    runner: Arc<dyn LegacyCommandRunner>,
    verify_timeout: Duration,
    quiesced: Mutex<BTreeMap<String, QuiescedProcessTarget>>,
}

impl DevRulesProcessAdapter {
    fn instance(record: &ProcessRecord) -> WriterInstance {
        WriterInstance {
            writer_id: DEV_RULES_HOME_WRITER.to_owned(),
            instance_id: record.instance_id.clone(),
        }
    }
}

impl LegacyWriterAdapter for DevRulesProcessAdapter {
    fn writer_id(&self) -> &'static str {
        DEV_RULES_HOME_WRITER
    }

    fn discover(&self, _device_root: &Path) -> Result<Vec<WriterInstance>, LegacyError> {
        let dev_rules = discover_dev_rules_root(&self.home)?;
        #[cfg(unix)]
        {
            Ok(
                dev_rules_sync_processes(self.runner.as_ref(), dev_rules.as_deref())?
                    .iter()
                    .map(Self::instance)
                    .collect(),
            )
        }
        #[cfg(not(unix))]
        {
            if dev_rules
                .as_ref()
                .is_some_and(|dir| dir.join("sync.sh").exists())
            {
                Err(LegacyError::UnsupportedPlatform)
            } else {
                Ok(Vec::new())
            }
        }
    }

    fn quiesce(
        &self,
        _device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        _locks: &LockSet,
    ) -> Result<(), LegacyError> {
        validate_instance(self.writer_id(), instance, challenge)?;
        let dev_rules = discover_dev_rules_root(&self.home)?;
        let entries = run_process_list(self.runner.as_ref())?;
        let current = filter_dev_rules_sync_processes(&entries, dev_rules.as_deref())?;
        if let Some(record) = current
            .iter()
            .find(|record| record.instance_id == instance.instance_id)
        {
            let subtree = collect_descendants(&entries, record.pid);
            let self_pid = std::process::id();
            let group_owned_by_instance = record.pgid == record.pid
                && record.pgid > 1
                && record.pgid != self_pid
                && entries
                    .iter()
                    .filter(|entry| entry.pgid == record.pgid)
                    .all(|entry| subtree.contains(&entry.pid) && entry.pid != self_pid);
            if group_owned_by_instance {
                self.quiesced
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(
                        instance.instance_id.clone(),
                        QuiescedProcessTarget::ProcessGroup(record.pgid),
                    );
                self.runner
                    .run(&RunnerRequest::new(LegacyCommand::TerminateProcessGroup {
                        pgid: record.pgid,
                    }))?
                    .require_success()?;
            } else {
                let mut targets = Vec::new();
                for entry in &entries {
                    if subtree.contains(&entry.pid) && entry.pid > 1 && entry.pid != self_pid {
                        targets.push((entry.pid, entry.start.clone()));
                    }
                }
                if targets.is_empty() {
                    targets.push((record.pid, record.start.clone()));
                }
                self.quiesced
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(
                        instance.instance_id.clone(),
                        QuiescedProcessTarget::Pids(targets.clone()),
                    );
                for (pid, _) in targets {
                    self.runner
                        .run(&RunnerRequest::new(LegacyCommand::TerminateProcess { pid }))?
                        .require_success()?;
                }
            }
        } else if current.iter().any(|record| {
            record
                .instance_id
                .split('-')
                .nth(1)
                .is_some_and(|pid| instance.instance_id.starts_with(&format!("pid-{pid}-")))
        }) {
            return Err(LegacyError::NotStopped);
        }
        Ok(())
    }

    fn verify_stopped(
        &self,
        _device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        _locks: &LockSet,
    ) -> Result<StoppedEvidence, LegacyError> {
        validate_instance(self.writer_id(), instance, challenge)?;
        let dev_rules = discover_dev_rules_root(&self.home)?;
        let target = self
            .quiesced
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&instance.instance_id)
            .cloned();
        let deadline = Instant::now() + self.verify_timeout;
        loop {
            let entries = run_process_list(self.runner.as_ref())?;
            let sync_alive =
                !filter_dev_rules_sync_processes(&entries, dev_rules.as_deref())?.is_empty();
            let target_alive = match &target {
                Some(QuiescedProcessTarget::ProcessGroup(pgid)) => {
                    entries.iter().any(|entry| entry.pgid == *pgid)
                }
                Some(QuiescedProcessTarget::Pids(pids)) => entries.iter().any(|entry| {
                    pids.iter()
                        .any(|(pid, start)| entry.pid == *pid && entry.start == *start)
                }),
                None => false,
            };
            if !sync_alive && !target_alive {
                return Ok(StoppedEvidence::new(challenge));
            }
            if Instant::now() >= deadline {
                return Err(LegacyError::NotStopped);
            }
            std::thread::sleep(VERIFY_STOPPED_POLL_INTERVAL);
        }
    }
}

struct DevRulesLaunchAgentAdapter {
    home: PathBuf,
    runner: Arc<dyn LegacyCommandRunner>,
}

impl DevRulesLaunchAgentAdapter {
    fn plist_path(&self) -> PathBuf {
        launch_agent_plist_path(&self.home)
    }

    fn instance(&self) -> WriterInstance {
        WriterInstance {
            writer_id: DEV_RULES_LAUNCH_AGENT_WRITER.to_owned(),
            instance_id: LAUNCH_AGENT_LABEL.to_owned(),
        }
    }

    fn validate_plist(&self) -> Result<PathBuf, LegacyError> {
        dev_rules_from_launch_agent(&self.home)?.ok_or(LegacyError::InvalidFixture)
    }

    fn print(&self) -> Result<bool, LegacyError> {
        let output = self
            .runner
            .run(&RunnerRequest::new(LegacyCommand::LaunchctlPrint))?;
        if output.code == Some(0) {
            let stdout =
                String::from_utf8(output.stdout).map_err(|_| LegacyError::InvalidFixture)?;
            if stdout.contains(LAUNCH_AGENT_LABEL) && stdout.contains("state =") {
                return Ok(true);
            }
            return Err(LegacyError::InvalidFixture);
        }
        if launchctl_service_absent(&output) {
            Ok(false)
        } else {
            Err(LegacyError::CommandFailed)
        }
    }
}

impl LegacyWriterAdapter for DevRulesLaunchAgentAdapter {
    fn writer_id(&self) -> &'static str {
        DEV_RULES_LAUNCH_AGENT_WRITER
    }

    fn discover(&self, _device_root: &Path) -> Result<Vec<WriterInstance>, LegacyError> {
        match fs::symlink_metadata(self.plist_path()) {
            Ok(_) => {
                self.validate_plist()?;
                let _loaded = self.print()?;
                Ok(vec![self.instance()])
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }

    fn quiesce(
        &self,
        _device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        _locks: &LockSet,
    ) -> Result<(), LegacyError> {
        validate_instance(self.writer_id(), instance, challenge)?;
        self.validate_plist()?;
        let output = self
            .runner
            .run(&RunnerRequest::new(LegacyCommand::LaunchctlBootout))?;
        if output.code == Some(0) || launchctl_service_absent(&output) {
            Ok(())
        } else {
            Err(LegacyError::CommandFailed)
        }
    }

    fn verify_stopped(
        &self,
        _device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        _locks: &LockSet,
    ) -> Result<StoppedEvidence, LegacyError> {
        validate_instance(self.writer_id(), instance, challenge)?;
        let dev_rules = self.validate_plist()?;
        // Fresh launchctl state is independent of the marker and bootout result.
        if self.print()? {
            return Err(LegacyError::NotStopped);
        }
        // launchd can report removal before a child has exited; require a fresh
        // exact process observation too, not a same-name count.
        if !dev_rules_sync_processes(self.runner.as_ref(), Some(&dev_rules))?.is_empty() {
            return Err(LegacyError::NotStopped);
        }
        Ok(StoppedEvidence::new(challenge))
    }
}

fn launchctl_service_absent(output: &CommandOutput) -> bool {
    output.code == Some(113)
        || String::from_utf8_lossy(&output.stderr)
            .to_ascii_lowercase()
            .contains("could not find service")
}

struct ClaudeHooksAdapter {
    home: PathBuf,
    runner: Arc<dyn LegacyCommandRunner>,
}

impl ClaudeHooksAdapter {
    fn instance(&self) -> WriterInstance {
        WriterInstance {
            writer_id: CLAUDE_HOOKS_WRITER.to_owned(),
            instance_id: "skill-reflect".to_owned(),
        }
    }

    fn hook_is_known(&self, dev_rules: Option<&Path>, command: &str) -> Result<bool, LegacyError> {
        if !command.contains("skill-reflect") {
            return Ok(false);
        }
        for name in SKILL_REFLECT_HOOKS {
            let local = self.home.join(".claude/hooks").join(name);
            if command.contains(local.to_str().ok_or(LegacyError::InvalidFixture)?) {
                return Ok(true);
            }
            if let Some(dev_rules) = dev_rules {
                let canonical = dev_rules.join("global/hooks").join(name);
                if command.contains(canonical.to_str().ok_or(LegacyError::InvalidFixture)?) {
                    return Ok(true);
                }
            }
        }
        Err(LegacyError::ThirdPartyWriter)
    }
}

impl LegacyWriterAdapter for ClaudeHooksAdapter {
    fn writer_id(&self) -> &'static str {
        CLAUDE_HOOKS_WRITER
    }

    fn discover(&self, _device_root: &Path) -> Result<Vec<WriterInstance>, LegacyError> {
        let dev_rules = discover_dev_rules_root(&self.home)?;
        let mut found = dev_rules_from_hook_links(&self.home)?.is_some();
        let settings = self.home.join(".claude/settings.json");
        match fs::read(&settings) {
            Ok(bytes) => {
                validate_owned_file(&settings)?;
                let text = String::from_utf8(bytes).map_err(|_| LegacyError::InvalidFixture)?;
                if self.hook_is_known(dev_rules.as_deref(), &text)? {
                    found = true;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        #[cfg(unix)]
        {
            for entry in run_process_list(self.runner.as_ref())? {
                if self.hook_is_known(dev_rules.as_deref(), &entry.command)? {
                    found = true;
                }
            }
        }
        Ok(if found {
            vec![self.instance()]
        } else {
            Vec::new()
        })
    }

    fn preflight_quiesce(&self, _instance: &WriterInstance) -> Result<(), LegacyError> {
        Err(LegacyError::AdapterBlocked(
            "Claude skill-reflect hooks have no native pause and independent stopped-check contract",
        ))
    }

    fn quiesce(
        &self,
        _device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        _locks: &LockSet,
    ) -> Result<(), LegacyError> {
        validate_instance(self.writer_id(), instance, challenge)?;
        Err(LegacyError::AdapterBlocked(
            "Claude skill-reflect hooks have no native pause and independent stopped-check contract",
        ))
    }

    fn verify_stopped(
        &self,
        _device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        _locks: &LockSet,
    ) -> Result<StoppedEvidence, LegacyError> {
        validate_instance(self.writer_id(), instance, challenge)?;
        Err(LegacyError::NotStopped)
    }
}

struct TwinAdapter {
    home: PathBuf,
}

impl TwinAdapter {
    fn instance(&self) -> WriterInstance {
        WriterInstance {
            writer_id: TWIN_RUNTIME_WRITER.to_owned(),
            instance_id: "twin-setup".to_owned(),
        }
    }
}

impl LegacyWriterAdapter for TwinAdapter {
    fn writer_id(&self) -> &'static str {
        TWIN_RUNTIME_WRITER
    }

    fn discover(&self, _device_root: &Path) -> Result<Vec<WriterInstance>, LegacyError> {
        let twin_skill = self.home.join(".twin/skills/twin");
        let mut found = twin_skill.symlink_metadata().is_ok();
        for relative in [
            ".cursor/skills/twin",
            ".claude/skills/twin",
            ".codex/skills/twin",
            ".gemini/antigravity-cli/skills/twin",
        ] {
            let path = self.home.join(relative);
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    let target = fs::read_link(&path)?;
                    let exact = target == twin_skill;
                    let canonical_match = match (
                        fs::canonicalize(&path).ok(),
                        fs::canonicalize(&twin_skill).ok(),
                    ) {
                        (Some(actual), Some(expected)) => actual == expected,
                        _ => false,
                    };
                    if !exact && !canonical_match {
                        return Err(LegacyError::ThirdPartyWriter);
                    }
                    found = true;
                }
                Ok(_) => return Err(LegacyError::ThirdPartyWriter),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let active = self.home.join(".twin/active-workspaces");
        if active.is_dir() && fs::read_dir(active)?.next().is_some() {
            found = true;
        }
        Ok(if found {
            vec![self.instance()]
        } else {
            Vec::new()
        })
    }

    fn preflight_quiesce(&self, _instance: &WriterInstance) -> Result<(), LegacyError> {
        Err(LegacyError::AdapterBlocked(
            "Twin setup/runtime has no reviewed native quiesce and stopped-check operation",
        ))
    }

    fn quiesce(
        &self,
        _device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        _locks: &LockSet,
    ) -> Result<(), LegacyError> {
        validate_instance(self.writer_id(), instance, challenge)?;
        Err(LegacyError::AdapterBlocked(
            "Twin setup/runtime has no reviewed native quiesce and stopped-check operation",
        ))
    }

    fn verify_stopped(
        &self,
        _device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        _locks: &LockSet,
    ) -> Result<StoppedEvidence, LegacyError> {
        validate_instance(self.writer_id(), instance, challenge)?;
        Err(LegacyError::NotStopped)
    }
}

struct CloudSnapshotAdapter {
    writer_id: &'static str,
    settings_path: PathBuf,
    lock_path: PathBuf,
}

impl CloudSnapshotAdapter {
    fn instance(&self) -> WriterInstance {
        WriterInstance {
            writer_id: self.writer_id.to_owned(),
            instance_id: "snapshot-restore".to_owned(),
        }
    }

    fn verify_excluded(&self, locks: &LockSet) -> Result<(), LegacyError> {
        if !locks.holds_path(&self.lock_path) {
            return Err(LegacyError::LockNotHeld);
        }
        let _sync = crate::services::sync_protocol::sync_mutex()
            .try_lock()
            .map_err(|_| LegacyError::SyncActive)?;
        Ok(())
    }
}

impl LegacyWriterAdapter for CloudSnapshotAdapter {
    fn writer_id(&self) -> &'static str {
        self.writer_id
    }

    fn discover(&self, _device_root: &Path) -> Result<Vec<WriterInstance>, LegacyError> {
        let bytes = match fs::read(&self.settings_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        validate_owned_file(&self.settings_path)?;
        let settings: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| LegacyError::InvalidFixture)?;
        if !settings.is_object() {
            return Err(LegacyError::InvalidFixture);
        }
        let configured = match self.writer_id {
            WEBDAV_SNAPSHOT_WRITER => {
                sync_transport_enabled(&settings, "webdav_sync")?
                    || settings
                        .get("webdav_backup")
                        .is_some_and(|value| !value.is_null())
            }
            S3_SNAPSHOT_WRITER => sync_transport_enabled(&settings, "s3_sync")?,
            _ => return Err(LegacyError::UnknownWriter),
        };
        Ok(if configured {
            vec![self.instance()]
        } else {
            Vec::new()
        })
    }

    fn quiesce(
        &self,
        _device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        locks: &LockSet,
    ) -> Result<(), LegacyError> {
        validate_instance(self.writer_id(), instance, challenge)?;
        // No settings/default is changed. Holding the real OS lock quiesces all
        // reviewed restore entry points; a pending journal keeps them blocked if
        // this process dies before a verified recovery.
        self.verify_excluded(locks)
    }

    fn verify_stopped(
        &self,
        _device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        locks: &LockSet,
    ) -> Result<StoppedEvidence, LegacyError> {
        validate_instance(self.writer_id(), instance, challenge)?;
        self.verify_excluded(locks)?;
        Ok(StoppedEvidence::new(challenge))
    }
}

fn sync_transport_enabled(
    settings: &serde_json::Value,
    key: &'static str,
) -> Result<bool, LegacyError> {
    let Some(transport) = settings.get(key) else {
        return Ok(false);
    };
    if transport.is_null() {
        return Ok(false);
    }
    let object = transport.as_object().ok_or(LegacyError::InvalidFixture)?;
    match object.get("enabled") {
        None => Ok(false),
        Some(serde_json::Value::Bool(enabled)) => Ok(*enabled),
        Some(_) => Err(LegacyError::InvalidFixture),
    }
}

fn validate_owned_file(path: &Path) -> Result<(), LegacyError> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(LegacyError::InvalidFixture);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.uid() != unsafe { libc::geteuid() }
            || metadata.permissions().mode() & 0o022 != 0
        {
            return Err(LegacyError::PermissionDenied);
        }
    }
    Ok(())
}

#[cfg(any(test, feature = "test-hooks"))]
#[derive(Debug, Serialize, Deserialize)]
struct FixtureWriter {
    writer_id: String,
    instance_id: String,
    discovered: bool,
    running: bool,
    controller_observed_stopped: bool,
    acknowledged_challenge: Option<String>,
}

#[cfg(any(test, feature = "test-hooks"))]
#[derive(Debug, Serialize, Deserialize)]
struct QuiesceRequest {
    writer_id: String,
    instance_id: String,
    challenge: String,
}

#[cfg(any(test, feature = "test-hooks"))]
struct FixtureAdapter {
    writer_id: &'static str,
}

#[cfg(any(test, feature = "test-hooks"))]
impl FixtureAdapter {
    fn state_path(root: &Path, writer_id: &str) -> PathBuf {
        root.join(format!("{writer_id}.json"))
    }

    fn request_path(root: &Path, writer_id: &str) -> PathBuf {
        root.join(format!("{writer_id}.quiesce"))
    }

    fn read(&self, root: &Path) -> Result<Option<FixtureWriter>, LegacyError> {
        let path = Self::state_path(root, self.writer_id);
        match fs::read(path) {
            Ok(bytes) => {
                let state: FixtureWriter =
                    serde_json::from_slice(&bytes).map_err(|_| LegacyError::InvalidFixture)?;
                if state.writer_id != self.writer_id || state.instance_id.is_empty() {
                    return Err(LegacyError::InvalidFixture);
                }
                Ok(Some(state))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl LegacyWriterAdapter for FixtureAdapter {
    fn writer_id(&self) -> &'static str {
        self.writer_id
    }

    fn discover(&self, device_root: &Path) -> Result<Vec<WriterInstance>, LegacyError> {
        Ok(self
            .read(device_root)?
            .filter(|state| state.discovered)
            .map(|state| WriterInstance {
                writer_id: state.writer_id,
                instance_id: state.instance_id,
            })
            .into_iter()
            .collect())
    }

    fn quiesce(
        &self,
        device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        _locks: &LockSet,
    ) -> Result<(), LegacyError> {
        validate_instance(self.writer_id, instance, challenge)?;
        create_private_dir_all(device_root)?;
        let request = QuiesceRequest {
            writer_id: instance.writer_id.clone(),
            instance_id: instance.instance_id.clone(),
            challenge: challenge.token.clone(),
        };
        let bytes = serde_json::to_vec(&request).map_err(|_| LegacyError::InvalidFixture)?;
        write_private_atomic(&Self::request_path(device_root, self.writer_id), &bytes)?;
        if device_root.join("auto-ack").exists() {
            let mut state = self.read(device_root)?.ok_or(LegacyError::NotStopped)?;
            state.running = false;
            state.controller_observed_stopped = true;
            state.acknowledged_challenge = Some(challenge.token.clone());
            let bytes = serde_json::to_vec(&state).map_err(|_| LegacyError::InvalidFixture)?;
            write_private_atomic(&Self::state_path(device_root, self.writer_id), &bytes)?;
        }
        Ok(())
    }

    fn verify_stopped(
        &self,
        device_root: &Path,
        instance: &WriterInstance,
        challenge: &QuiesceChallenge,
        _locks: &LockSet,
    ) -> Result<StoppedEvidence, LegacyError> {
        validate_instance(self.writer_id, instance, challenge)?;
        let state = self.read(device_root)?.ok_or(LegacyError::NotStopped)?;
        if state.acknowledged_challenge.as_deref() != Some(challenge.token()) {
            return Err(LegacyError::QuiesceNotAcknowledged);
        }
        // The fixture models two independent controller observations: a fresh
        // challenge acknowledgement and an explicit stopped observation from
        // the writer controller. A marker or same-name process count is not read.
        if state.running || !state.controller_observed_stopped {
            return Err(LegacyError::NotStopped);
        }
        Ok(StoppedEvidence::new(challenge))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::transaction::{LockRole, ProcessLock};
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockState {
        calls: Vec<LegacyCommand>,
        loaded: bool,
        bootout_stops: bool,
        terminate_stops: bool,
        processes: Vec<String>,
        permission_denied: bool,
    }

    #[derive(Default)]
    struct MockRunner {
        state: Mutex<MockState>,
    }

    impl MockRunner {
        fn with_agent() -> Self {
            Self {
                state: Mutex::new(MockState {
                    loaded: true,
                    bootout_stops: true,
                    terminate_stops: true,
                    ..MockState::default()
                }),
            }
        }

        fn calls(&self) -> Vec<LegacyCommand> {
            self.state.lock().unwrap().calls.clone()
        }
    }

    impl LegacyCommandRunner for MockRunner {
        fn run(&self, request: &RunnerRequest) -> Result<CommandOutput, LegacyError> {
            assert_eq!(request.timeout(), Duration::from_secs(5));
            let mut state = self.state.lock().unwrap();
            state.calls.push(request.command.clone());
            if state.permission_denied {
                return Err(LegacyError::PermissionDenied);
            }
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
                LegacyCommand::ProcessList => {
                    let stdout = state.processes.join("\n");
                    Ok(CommandOutput::success(stdout.into_bytes()))
                }
                LegacyCommand::TerminateProcess { pid } => {
                    if state.terminate_stops {
                        state.processes.retain(|line| {
                            line.split_whitespace()
                                .next()
                                .and_then(|value| value.parse::<u32>().ok())
                                != Some(pid)
                        });
                    }
                    Ok(CommandOutput::success(Vec::new()))
                }
                LegacyCommand::TerminateProcessGroup { pgid } => {
                    if state.terminate_stops {
                        state.processes.retain(|line| {
                            line.split_whitespace()
                                .nth(2)
                                .and_then(|value| value.parse::<u32>().ok())
                                != Some(pgid)
                        });
                    }
                    Ok(CommandOutput::success(Vec::new()))
                }
            }
        }
    }

    fn locks(root: &Path) -> LockSet {
        LockSet::acquire(vec![ProcessLock::new(
            root.join("locks/platform.lock"),
            LockRole::Desktop,
        )])
        .unwrap()
    }

    fn registry(root: &Path, home: &Path, runner: Arc<MockRunner>) -> LegacyWriterRegistry {
        LegacyWriterRegistry::production_at(root, home, &home.join(".cc-switch"), runner)
    }

    fn challenge(instance: &WriterInstance) -> QuiesceChallenge {
        QuiesceChallenge::new(instance)
    }

    fn write_plist_at(home: &Path, dev_rules: &Path) {
        let path = home.join("Library/LaunchAgents/local.dev-rules.sync.plist");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let script = dev_rules.join("sync.sh");
        let body = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>local.dev-rules.sync</string>
<key>ProgramArguments</key><array><string>/bin/bash</string><string>-lc</string><string>{} --pull</string></array>
<key>EnvironmentVariables</key><dict><key>HOME</key><string>{}</string><key>DEV_RULES_HOME</key><string>{}</string></dict>
</dict></plist>"#,
            script.display(),
            home.display(),
            dev_rules.display()
        );
        fs::write(path, body).unwrap();
    }

    fn write_plist(home: &Path) {
        write_plist_at(home, &home.join("Codes/dev-rules"));
    }

    fn process_line_at(dev_rules: &Path, pid: u32) -> String {
        format!(
            "{pid} 1 {pid} S Tue Dec 16 10:00:00 2026 /bin/bash -lc {}/sync.sh --pull",
            dev_rules.display()
        )
    }

    fn process_line(home: &Path, pid: u32) -> String {
        process_line_at(&home.join("Codes/dev-rules"), pid)
    }

    fn write_fixture(
        root: &Path,
        writer_id: &str,
        running: bool,
        controller_observed_stopped: bool,
        acknowledged_challenge: Option<String>,
    ) {
        create_private_dir_all(root).unwrap();
        let state = FixtureWriter {
            writer_id: writer_id.to_owned(),
            instance_id: format!("{writer_id}-instance"),
            discovered: true,
            running,
            controller_observed_stopped,
            acknowledged_challenge,
        };
        write_private_atomic(
            &FixtureAdapter::state_path(root, writer_id),
            &serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();
    }

    fn acknowledge_request(
        root: &Path,
        writer_id: &str,
        running: bool,
        controller_observed_stopped: bool,
    ) {
        let request: QuiesceRequest = serde_json::from_slice(
            &fs::read(FixtureAdapter::request_path(root, writer_id)).unwrap(),
        )
        .unwrap();
        write_fixture(
            root,
            writer_id,
            running,
            controller_observed_stopped,
            Some(request.challenge),
        );
    }

    #[test]
    fn production_empty_machine_is_a_real_empty_discovery() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let runner = Arc::new(MockRunner::default());
        let registry = registry(root.path(), &home, runner);
        assert_eq!(registry.discover().unwrap(), Vec::new());
        assert!(registry
            .discover_quiesce_verify(&locks(root.path()))
            .unwrap()
            .evidence
            .is_empty());
    }

    #[test]
    fn launch_agent_bootout_requires_fresh_launchctl_and_process_evidence() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        write_plist(&home);
        let runner = Arc::new(MockRunner::with_agent());
        let registry = registry(root.path(), &home, Arc::clone(&runner));
        let evidence = registry
            .discover_quiesce_verify(&locks(root.path()))
            .unwrap()
            .evidence;
        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0].writer_id, DEV_RULES_LAUNCH_AGENT_WRITER);
        let calls = runner.calls();
        assert!(calls.contains(&LegacyCommand::LaunchctlBootout));
        assert_eq!(
            calls
                .iter()
                .filter(|command| matches!(command, LegacyCommand::LaunchctlPrint))
                .count(),
            2
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            LegacyCommand::LaunchctlBootout.argv().unwrap(),
            vec![
                "/bin/launchctl".to_owned(),
                "bootout".to_owned(),
                format!("gui/{}/local.dev-rules.sync", unsafe { libc::geteuid() })
            ]
        );
        #[cfg(not(target_os = "macos"))]
        assert!(matches!(
            LegacyCommand::LaunchctlBootout.argv(),
            Err(LegacyError::UnsupportedPlatform)
        ));
    }

    #[test]
    fn marker_cannot_mask_a_launch_agent_or_process_that_is_still_alive() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        write_plist(&home);
        fs::write(root.path().join("marker"), b"cc-switch").unwrap();
        let runner = Arc::new(MockRunner::with_agent());
        runner.state.lock().unwrap().bootout_stops = false;
        let blocked_registry = registry(root.path(), &home, Arc::clone(&runner));
        assert!(matches!(
            blocked_registry.discover_quiesce_verify(&locks(root.path())),
            Err(LegacyError::NotStopped)
        ));

        let runner = Arc::new(MockRunner::with_agent());
        {
            let mut state = runner.state.lock().unwrap();
            state.processes = vec![process_line(&home, 4242)];
            state.terminate_stops = false;
        }
        let registry = registry(root.path(), &home, runner);
        assert!(matches!(
            registry.discover_quiesce_verify(&locks(root.path())),
            Err(LegacyError::NotStopped)
        ));
    }

    #[test]
    fn exact_sync_process_is_term_terminated_and_rechecked() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let custom_dev_rules = home.join("workspace/custom-dev-rules");
        write_plist_at(&home, &custom_dev_rules);
        let runner = Arc::new(MockRunner::default());
        {
            let mut state = runner.state.lock().unwrap();
            state.processes = vec![process_line_at(&custom_dev_rules, 4242)];
            state.terminate_stops = true;
        }
        let registry = registry(root.path(), &home, Arc::clone(&runner));
        let evidence = registry
            .discover_quiesce_verify_for(LegacyScope::ProjectApply, &locks(root.path()))
            .unwrap()
            .evidence;
        assert_eq!(evidence.len(), 1);
        assert!(runner
            .calls()
            .contains(&LegacyCommand::TerminateProcessGroup { pgid: 4242 }));
        assert_eq!(
            LegacyCommand::ProcessList.argv().unwrap(),
            vec![
                "/bin/ps".to_owned(),
                "-e".into(),
                "-o".into(),
                "pid=,ppid=,pgid=,stat=,lstart=,args=".into()
            ]
        );
        assert_eq!(
            LegacyCommand::TerminateProcessGroup { pgid: 4242 }
                .argv()
                .unwrap(),
            vec![
                "/bin/kill".to_owned(),
                "-TERM".into(),
                "--".into(),
                "-4242".into()
            ]
        );
        assert_eq!(
            LegacyCommand::TerminateProcess { pid: 4242 }
                .argv()
                .unwrap(),
            vec!["/bin/kill".to_owned(), "-TERM".into(), "4242".into()]
        );
    }

    #[test]
    fn permission_failure_third_party_process_and_stale_challenge_fail_closed() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let runner = Arc::new(MockRunner::default());
        runner.state.lock().unwrap().permission_denied = true;
        assert!(matches!(
            registry(root.path(), &home, runner).discover(),
            Err(LegacyError::PermissionDenied)
        ));

        let runner = Arc::new(MockRunner::default());
        runner.state.lock().unwrap().processes = vec![
            "4242 1 4242 S Tue Dec 16 10:00:00 2026 /bin/bash /tmp/other/sync.sh --pull".to_owned(),
        ];
        assert!(matches!(
            registry(root.path(), &home, runner).discover(),
            Err(LegacyError::ThirdPartyWriter)
        ));

        write_plist(&home);
        let runner = Arc::new(MockRunner::default());
        runner.state.lock().unwrap().processes = vec![process_line(&home, 4242)];
        let registry = registry(root.path(), &home, runner);
        let instance = registry
            .discover_for(LegacyScope::ProjectApply)
            .unwrap()
            .remove(0);
        let adapter = DevRulesProcessAdapter {
            home: home.clone(),
            runner: Arc::new(MockRunner::default()),
            verify_timeout: Duration::from_millis(50),
            quiesced: Mutex::new(BTreeMap::new()),
        };
        let mut stale = challenge(&instance);
        stale.issued_at = SystemTime::now() - MAX_CHALLENGE_AGE - Duration::from_secs(1);
        assert!(matches!(
            adapter.verify_stopped(root.path(), &instance, &stale, &locks(root.path())),
            Err(LegacyError::EvidenceExpired)
        ));
    }

    #[test]
    fn hooks_twin_and_foreign_entries_are_discovered_but_blocked() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let hook = home.join(".claude/hooks/skill-reflect.sh");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        let target = home.join("Codes/dev-rules/global/hooks/skill-reflect.sh");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"fixture").unwrap();
        std::os::unix::fs::symlink(&target, &hook).unwrap();
        let runner = Arc::new(MockRunner::default());
        let registry = registry(root.path(), &home, runner);
        let found = registry.discover().unwrap();
        assert!(found
            .iter()
            .any(|item| item.writer_id == CLAUDE_HOOKS_WRITER));
        assert!(matches!(
            registry.discover_quiesce_verify(&locks(root.path())),
            Err(LegacyError::AdapterBlocked(_))
        ));
        fs::remove_file(&hook).unwrap();
        fs::write(&hook, b"third party").unwrap();
        assert!(matches!(
            registry.discover(),
            Err(LegacyError::ThirdPartyWriter)
        ));
        fs::remove_file(&hook).unwrap();

        fs::create_dir_all(home.join(".twin/skills/twin")).unwrap();
        assert!(matches!(
            registry.discover_quiesce_verify(&locks(root.path())),
            Err(LegacyError::AdapterBlocked(_))
        ));
        fs::remove_dir_all(home.join(".twin")).unwrap();
        let foreign = home.join(".cursor/skills/twin");
        fs::create_dir_all(foreign.parent().unwrap()).unwrap();
        fs::create_dir_all(&foreign).unwrap();
        assert!(matches!(
            registry.discover(),
            Err(LegacyError::ThirdPartyWriter)
        ));
    }

    #[test]
    fn cloud_snapshot_requires_the_actual_shared_lock_and_fresh_settings() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let settings = home.join(".cc-switch/settings.json");
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        fs::write(
            &settings,
            serde_json::to_vec(&serde_json::json!({
                "webdav_sync": {"enabled": true},
                "s3_sync": {"enabled": true}
            }))
            .unwrap(),
        )
        .unwrap();
        let runner = Arc::new(MockRunner::default());
        let registry = registry(root.path(), &home, runner);
        let guards = locks(root.path());
        let evidence = registry.discover_quiesce_verify(&guards).unwrap().evidence;
        assert_eq!(evidence.len(), 2);

        let other = LockSet::acquire(vec![ProcessLock::new(
            root.path().join("locks/other.lock"),
            LockRole::Cli,
        )])
        .unwrap();
        let discovered = registry.discover().unwrap();
        let challenge = challenge(&discovered[0]);
        let adapter = CloudSnapshotAdapter {
            writer_id: WEBDAV_SNAPSHOT_WRITER,
            settings_path: settings.clone(),
            lock_path: root.path().join("locks/platform.lock"),
        };
        assert!(matches!(
            adapter.verify_stopped(root.path(), &discovered[0], &challenge, &other),
            Err(LegacyError::LockNotHeld)
        ));
        fs::write(
            settings,
            serde_json::to_vec(&serde_json::json!({
                "webdav_sync": {"enabled": "yes"}
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(matches!(
            adapter.discover(root.path()),
            Err(LegacyError::InvalidFixture)
        ));
    }

    #[test]
    fn fixture_supports_full_discover_quiesce_verify_flow() {
        let root = tempfile::tempdir().unwrap();
        for id in FIXED_WRITER_IDS {
            write_fixture(root.path(), id, true, false, None);
        }
        fs::write(root.path().join("auto-ack"), b"fixture-controller").unwrap();
        let registry = LegacyWriterRegistry::fixture(root.path());
        let quiesced = registry
            .discover_quiesce_verify(&locks(root.path()))
            .unwrap();
        assert_eq!(quiesced.evidence.len(), FIXED_WRITER_IDS.len());
        assert!(quiesced
            .evidence
            .iter()
            .all(|evidence| evidence.challenge_digest.len() == 64));
    }

    #[test]
    fn marker_and_same_name_count_are_not_stopped_evidence() {
        let root = tempfile::tempdir().unwrap();
        write_fixture(root.path(), DEV_RULES_HOME_WRITER, true, false, None);
        fs::write(root.path().join("marker"), DEV_RULES_HOME_WRITER).unwrap();
        let instance = WriterInstance {
            writer_id: DEV_RULES_HOME_WRITER.to_owned(),
            instance_id: format!("{DEV_RULES_HOME_WRITER}-instance"),
        };
        let challenge = challenge(&instance);
        let adapter = FixtureAdapter {
            writer_id: DEV_RULES_HOME_WRITER,
        };
        assert!(matches!(
            adapter.verify_stopped(root.path(), &instance, &challenge, &locks(root.path())),
            Err(LegacyError::QuiesceNotAcknowledged)
        ));

        adapter
            .quiesce(root.path(), &instance, &challenge, &locks(root.path()))
            .unwrap();
        acknowledge_request(root.path(), DEV_RULES_HOME_WRITER, true, false);
        assert!(matches!(
            adapter.verify_stopped(root.path(), &instance, &challenge, &locks(root.path())),
            Err(LegacyError::NotStopped)
        ));
    }

    #[test]
    fn stale_challenge_and_unknown_writer_fail_closed() {
        let root = tempfile::tempdir().unwrap();
        write_fixture(
            root.path(),
            DEV_RULES_HOME_WRITER,
            false,
            true,
            Some("stale".to_owned()),
        );
        let instance = WriterInstance {
            writer_id: DEV_RULES_HOME_WRITER.to_owned(),
            instance_id: format!("{DEV_RULES_HOME_WRITER}-instance"),
        };
        let challenge = challenge(&instance);
        let adapter = FixtureAdapter {
            writer_id: DEV_RULES_HOME_WRITER,
        };
        assert!(matches!(
            adapter.verify_stopped(root.path(), &instance, &challenge, &locks(root.path())),
            Err(LegacyError::QuiesceNotAcknowledged)
        ));

        // Production discovery must not read or fail on a stray writers.json file.
        fs::write(
            root.path().join("writers.json"),
            serde_json::to_vec(&vec!["unknown-writer"]).unwrap(),
        )
        .unwrap();
        let home = root.path().join("home");
        let prod = registry(root.path(), &home, Arc::new(MockRunner::default()));
        assert_eq!(prod.discover().unwrap(), Vec::new());
    }

    #[test]
    fn scoped_preflight_blocks_hooks_for_profile_but_allows_project_apply() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let custom_dev_rules = home.join("alt-location/dev-rules");
        write_plist_at(&home, &custom_dev_rules);
        let hook = home.join(".claude/hooks/skill-reflect.sh");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        let target = custom_dev_rules.join("global/hooks/skill-reflect.sh");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"fixture").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &hook).unwrap();

        let runner = Arc::new(MockRunner::with_agent());
        let reg = registry(root.path(), &home, Arc::clone(&runner));
        // ProfileRestore preflight must fail closed on Claude hooks without issuing bootout.
        assert!(matches!(
            reg.preflight(LegacyScope::ProfileRestore),
            Err(LegacyError::AdapterBlocked(_))
        ));
        assert!(!runner.calls().contains(&LegacyCommand::LaunchctlBootout));
        // ProjectApply ignores HOME LaunchAgent, Claude hooks, Twin, and cloud snapshots.
        assert!(reg.preflight(LegacyScope::ProjectApply).unwrap().is_empty());
        assert!(reg
            .discover_quiesce_verify_for(LegacyScope::ProjectApply, &locks(root.path()))
            .unwrap()
            .evidence
            .is_empty());
        assert!(!runner.calls().contains(&LegacyCommand::LaunchctlBootout));

        // Conflicting dev-rules checkout between plist and hook symlink fails closed.
        #[cfg(unix)]
        {
            fs::remove_file(&hook).unwrap();
            let other_target = home.join("other-checkout/dev-rules/global/hooks/skill-reflect.sh");
            fs::create_dir_all(other_target.parent().unwrap()).unwrap();
            fs::write(&other_target, b"other").unwrap();
            std::os::unix::fs::symlink(&other_target, &hook).unwrap();
            assert!(matches!(reg.discover(), Err(LegacyError::ThirdPartyWriter)));
        }
    }

    #[cfg(unix)]
    #[test]
    fn real_sync_process_group_and_writing_child_are_stopped_together() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::process::CommandExt;

        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let dev_rules = home.join("my-checkouts/dev-rules");
        fs::create_dir_all(&dev_rules).unwrap();
        write_plist_at(&home, &dev_rules);

        let marker = root.path().join("child-writes.log");
        let ready = root.path().join("child-ready");
        let sync_script = dev_rules.join("sync.sh");
        fs::write(
            &sync_script,
            format!(
                "#!/bin/bash\n\
                 /bin/sh -c ': > \"{ready}\"; while true; do echo tick >> \"{marker}\"; sleep 0.05; done' &\n\
                 wait\n",
                ready = ready.display(),
                marker = marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&sync_script, fs::Permissions::from_mode(0o755)).unwrap();

        let mut child = Command::new("/bin/bash");
        child
            .arg(&sync_script)
            .arg("--pull")
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            child.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = child.spawn().unwrap();
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while !ready.exists() && Instant::now() < wait_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(ready.exists(), "sync.sh child writer failed to start");

        let runner: Arc<dyn LegacyCommandRunner> = Arc::new(SystemRunner::new(&home));
        let reg = LegacyWriterRegistry::production_at(
            root.path(),
            &home,
            &home.join(".cc-switch"),
            runner,
        );
        let result =
            reg.discover_quiesce_verify_for(LegacyScope::ProjectApply, &locks(root.path()));
        if result.is_err() {
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
            }
        }
        let _ = child.wait();
        let quiesced = result.unwrap();
        assert_eq!(quiesced.evidence.len(), 1);
        assert_eq!(quiesced.evidence[0].writer_id, DEV_RULES_HOME_WRITER);

        // Verify the child writer is truly dead and no longer appending to marker.
        let size_after_stop = fs::metadata(&marker).map(|m| m.len()).unwrap_or(0);
        std::thread::sleep(Duration::from_millis(200));
        let size_later = fs::metadata(&marker).map(|m| m.len()).unwrap_or(0);
        assert_eq!(
            size_after_stop, size_later,
            "child writer must not continue writing after process-group stop"
        );
    }
}
