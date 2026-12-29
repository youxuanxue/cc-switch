//! Legacy writer adapters with mandatory discover → quiesce → verify-stopped flow.
//!
//! The production registry is finite and fail-closed. It proves that WebDAV/S3
//! restores are excluded by the same cross-process lock as Platform. Twin has
//! no reviewed native pause/check contract, so its discovery is explicit but
//! quiescence remains blocked. Marker files and same-name process counts are
//! never accepted as evidence.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

#[cfg(any(test, feature = "test-hooks"))]
use super::device::{create_private_dir_all, write_private_atomic};
use super::device::{random_token, sha256_hex, DeviceError};
use super::transaction::LockSet;

pub const TWIN_RUNTIME_WRITER: &str = "twin-runtime-skills";
pub const WEBDAV_SNAPSHOT_WRITER: &str = "cc-switch-webdav-snapshot";
pub const S3_SNAPSHOT_WRITER: &str = "cc-switch-s3-snapshot";
pub const FIXED_WRITER_IDS: [&str; 3] = [
    TWIN_RUNTIME_WRITER,
    WEBDAV_SNAPSHOT_WRITER,
    S3_SNAPSHOT_WRITER,
];

const MAX_CHALLENGE_AGE: Duration = Duration::from_secs(300);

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
    /// Fixed production registry with read-only discovery. No runtime
    /// registration or shell input is accepted. An empty machine is a valid
    /// empty discovery, not an error.
    pub fn production(device_root: &Path) -> Self {
        Self::production_at(
            device_root,
            &crate::config::get_home_dir(),
            &crate::config::get_app_config_dir(),
        )
    }

    fn production_at(device_root: &Path, home: &Path, app_config: &Path) -> Self {
        let lock_path = device_root.join("locks/platform.lock");
        let mut adapters: BTreeMap<&'static str, Box<dyn LegacyWriterAdapter>> = BTreeMap::new();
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
        self.validate_registry()?;
        let mut discovered = Vec::new();
        let mut instances = BTreeSet::new();
        for writer_id in FIXED_WRITER_IDS {
            let adapter = self
                .adapters
                .get(writer_id)
                .ok_or(LegacyError::InvalidRegistry)?;
            for instance in adapter.discover(&self.device_root)? {
                if instance.writer_id != writer_id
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

    /// Read-only preflight. Fails closed before consuming a grant or opening an
    /// operation if any discovered writer has no reviewed quiesce contract.
    pub fn preflight(&self) -> Result<Vec<WriterInstance>, LegacyError> {
        let discovered = self.discover()?;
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
        let discovered = self.preflight()?;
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

    fn locks(root: &Path) -> LockSet {
        LockSet::acquire(vec![ProcessLock::new(
            root.join("locks/platform.lock"),
            LockRole::Desktop,
        )])
        .unwrap()
    }

    fn registry(root: &Path, home: &Path) -> LegacyWriterRegistry {
        LegacyWriterRegistry::production_at(root, home, &home.join(".cc-switch"))
    }

    fn challenge(instance: &WriterInstance) -> QuiesceChallenge {
        QuiesceChallenge::new(instance)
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
        let registry = registry(root.path(), &home);
        assert_eq!(registry.discover().unwrap(), Vec::new());
        assert!(registry
            .discover_quiesce_verify(&locks(root.path()))
            .unwrap()
            .evidence
            .is_empty());
    }

    #[test]
    fn twin_and_foreign_entries_are_discovered_but_blocked() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let registry = registry(root.path(), &home);

        fs::create_dir_all(home.join(".twin/skills/twin")).unwrap();
        assert!(registry
            .discover()
            .unwrap()
            .iter()
            .any(|item| item.writer_id == TWIN_RUNTIME_WRITER));
        assert!(matches!(
            registry.preflight(),
            Err(LegacyError::AdapterBlocked(_))
        ));
        assert!(matches!(
            registry.discover_quiesce_verify(&locks(root.path())),
            Err(LegacyError::AdapterBlocked(_))
        ));
        fs::remove_dir_all(home.join(".twin")).unwrap();
        let foreign = home.join(".cursor/skills/twin");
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
        let registry = registry(root.path(), &home);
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
        let mut stale = challenge.clone();
        stale.issued_at = SystemTime::now() - MAX_CHALLENGE_AGE - Duration::from_secs(1);
        assert!(matches!(
            adapter.verify_stopped(root.path(), &discovered[0], &stale, &guards),
            Err(LegacyError::EvidenceExpired)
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
        write_fixture(root.path(), TWIN_RUNTIME_WRITER, true, false, None);
        fs::write(root.path().join("marker"), TWIN_RUNTIME_WRITER).unwrap();
        let instance = WriterInstance {
            writer_id: TWIN_RUNTIME_WRITER.to_owned(),
            instance_id: format!("{TWIN_RUNTIME_WRITER}-instance"),
        };
        let challenge = challenge(&instance);
        let adapter = FixtureAdapter {
            writer_id: TWIN_RUNTIME_WRITER,
        };
        assert!(matches!(
            adapter.verify_stopped(root.path(), &instance, &challenge, &locks(root.path())),
            Err(LegacyError::QuiesceNotAcknowledged)
        ));

        adapter
            .quiesce(root.path(), &instance, &challenge, &locks(root.path()))
            .unwrap();
        acknowledge_request(root.path(), TWIN_RUNTIME_WRITER, true, false);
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
            TWIN_RUNTIME_WRITER,
            false,
            true,
            Some("stale".to_owned()),
        );
        let instance = WriterInstance {
            writer_id: TWIN_RUNTIME_WRITER.to_owned(),
            instance_id: format!("{TWIN_RUNTIME_WRITER}-instance"),
        };
        let challenge = challenge(&instance);
        let adapter = FixtureAdapter {
            writer_id: TWIN_RUNTIME_WRITER,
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
        let prod = registry(root.path(), &home);
        assert_eq!(prod.discover().unwrap(), Vec::new());
    }
}
