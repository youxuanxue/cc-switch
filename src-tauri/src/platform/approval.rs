//! Device-local, short-lived, single-use approval grants.
//!
//! Consuming a grant atomically persists a tombstone containing the operation
//! ID before the transaction layer is allowed to write an operation intent or
//! touch staged/target data. A crash at any later point therefore cannot make
//! the same grant usable again.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::device::{
    canonical_json, random_token, read_json_limited, sha256_hex, valid_digest,
    write_private_atomic, write_private_once, DeviceError, DeviceIdentity,
};

const GRANT_SCHEMA: u32 = 1;
const MAX_GRANT_BYTES: u64 = 64 * 1024;
const DEFAULT_TTL: Duration = Duration::from_secs(120);
const MAX_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantBinding {
    device_id: String,
    action: String,
    prestate_digest: String,
    params_digest: String,
    implementation_digest: String,
}

impl GrantBinding {
    /// Bind canonical plan parameters by digest. Object keys are recursively
    /// sorted before hashing, so map insertion order cannot change a grant.
    pub fn new(
        device: &DeviceIdentity,
        action: impl Into<String>,
        prestate_digest: impl Into<String>,
        params: &serde_json::Value,
        implementation_digest: impl Into<String>,
    ) -> Result<Self, ApprovalError> {
        let action = action.into();
        let prestate_digest = prestate_digest.into();
        let implementation_digest = implementation_digest.into();
        if action.is_empty()
            || action.len() > 256
            || !valid_digest(&prestate_digest)
            || !valid_digest(&implementation_digest)
        {
            return Err(ApprovalError::InvalidBinding);
        }
        let params = canonical_json(params).map_err(|_| ApprovalError::InvalidBinding)?;
        Ok(Self {
            device_id: device.as_str().to_owned(),
            action,
            prestate_digest,
            params_digest: sha256_hex(&params),
            implementation_digest,
        })
    }

    pub(crate) fn from_digests(
        device_id: String,
        action: String,
        prestate_digest: String,
        params_digest: String,
        implementation_digest: String,
    ) -> Result<Self, ApprovalError> {
        if device_id.is_empty()
            || action.is_empty()
            || !valid_digest(&prestate_digest)
            || !valid_digest(&params_digest)
            || !valid_digest(&implementation_digest)
        {
            return Err(ApprovalError::InvalidBinding);
        }
        Ok(Self {
            device_id,
            action,
            prestate_digest,
            params_digest,
            implementation_digest,
        })
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn action(&self) -> &str {
        &self.action
    }

    pub fn prestate_digest(&self) -> &str {
        &self.prestate_digest
    }

    pub fn params_digest(&self) -> &str {
        &self.params_digest
    }

    pub fn implementation_digest(&self) -> &str {
        &self.implementation_digest
    }

    fn require_match(&self, expected: &Self) -> Result<(), ApprovalError> {
        if self.device_id != expected.device_id {
            Err(ApprovalError::DeviceMismatch)
        } else if self.action != expected.action {
            Err(ApprovalError::ActionMismatch)
        } else if self.prestate_digest != expected.prestate_digest {
            Err(ApprovalError::PrestateMismatch)
        } else if self.params_digest != expected.params_digest {
            Err(ApprovalError::ParamsMismatch)
        } else if self.implementation_digest != expected.implementation_digest {
            Err(ApprovalError::ImplementationMismatch)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    schema: u32,
    binding: GrantBinding,
    expires_at_unix_ms: u64,
    nonce: String,
}

impl Grant {
    pub fn binding(&self) -> &GrantBinding {
        &self.binding
    }

    pub fn expires_at_unix_ms(&self) -> u64 {
        self.expires_at_unix_ms
    }

    /// The nonce identifies a grant record; it is not an authorization secret.
    /// Authorization still requires the device-local store and an exact binding.
    pub fn nonce(&self) -> &str {
        &self.nonce
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumedGrant {
    binding: GrantBinding,
    operation_id: String,
    nonce: String,
    consumed_at_unix_ms: u64,
}

impl ConsumedGrant {
    pub fn binding(&self) -> &GrantBinding {
        &self.binding
    }

    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    pub fn consumed_at_unix_ms(&self) -> u64 {
        self.consumed_at_unix_ms
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredGrant {
    grant: Grant,
}

#[derive(Debug, Serialize, Deserialize)]
struct Consumption {
    operation_id: String,
    consumed_at_unix_ms: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum ApprovalError {
    #[error("grant store I/O failed: {0}")]
    Io(io::ErrorKind),
    #[error("grant record is invalid")]
    InvalidRecord,
    #[error("grant binding is invalid")]
    InvalidBinding,
    #[error("grant lifetime is invalid")]
    InvalidLifetime,
    #[error("grant was not found")]
    NotFound,
    #[error("grant does not match the presented value")]
    InvalidGrant,
    #[error("grant has expired")]
    Expired,
    #[error("grant has already been consumed")]
    Replay,
    #[error("grant belongs to another device")]
    DeviceMismatch,
    #[error("grant action differs from the requested action")]
    ActionMismatch,
    #[error("canonical prestate has changed")]
    PrestateMismatch,
    #[error("approved parameters have changed")]
    ParamsMismatch,
    #[error("implementation digest has changed")]
    ImplementationMismatch,
    #[error("operation ID is invalid")]
    InvalidOperation,
}

impl From<io::Error> for ApprovalError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

impl From<DeviceError> for ApprovalError {
    fn from(error: DeviceError) -> Self {
        match error {
            DeviceError::Io(kind) => Self::Io(kind),
            DeviceError::InvalidIdentity => Self::InvalidRecord,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GrantStore {
    root: PathBuf,
    device_id: String,
}

impl GrantStore {
    pub fn new(device_root: &Path, device: &DeviceIdentity) -> Result<Self, ApprovalError> {
        let root = device_root.join("grants");
        super::device::create_private_dir_all(&root)?;
        Ok(Self {
            root,
            device_id: device.as_str().to_owned(),
        })
    }

    pub fn issue(&self, binding: &GrantBinding) -> Result<Grant, ApprovalError> {
        self.issue_for(binding, DEFAULT_TTL)
    }

    /// Issue a grant with an explicitly bounded short lifetime. Longer-lived
    /// grants are rejected instead of silently becoming standing authority.
    pub fn issue_for(&self, binding: &GrantBinding, ttl: Duration) -> Result<Grant, ApprovalError> {
        self.issue_at(binding, ttl, SystemTime::now())
    }

    /// Load a stored grant by nonce without exposing `GrantStore`'s private on-disk layout.
    pub fn load(&self, nonce: &str) -> Result<Grant, ApprovalError> {
        if uuid::Uuid::parse_str(nonce).is_err() {
            return Err(ApprovalError::InvalidGrant);
        }
        let stored = self.read_record(&self.path_for(nonce))?;
        if stored.grant.schema != GRANT_SCHEMA || stored.grant.nonce != nonce {
            return Err(ApprovalError::InvalidRecord);
        }
        Ok(stored.grant)
    }

    /// Atomically consume the grant and bind its tombstone to `operation_id`.
    /// This must happen before any staging, backup, or target write.
    pub fn consume(
        &self,
        presented: &Grant,
        expected: &GrantBinding,
        operation_id: &str,
    ) -> Result<ConsumedGrant, ApprovalError> {
        self.consume_at(presented, expected, operation_id, SystemTime::now())
    }

    fn issue_at(
        &self,
        binding: &GrantBinding,
        ttl: Duration,
        now: SystemTime,
    ) -> Result<Grant, ApprovalError> {
        if binding.device_id != self.device_id {
            return Err(ApprovalError::DeviceMismatch);
        }
        if ttl.is_zero() || ttl > MAX_TTL {
            return Err(ApprovalError::InvalidLifetime);
        }
        let now_ms = unix_ms(now)?;
        let ttl_ms = u64::try_from(ttl.as_millis()).map_err(|_| ApprovalError::InvalidLifetime)?;
        let expires_at_unix_ms = now_ms
            .checked_add(ttl_ms)
            .ok_or(ApprovalError::InvalidLifetime)?;
        let grant = Grant {
            schema: GRANT_SCHEMA,
            binding: binding.clone(),
            expires_at_unix_ms,
            nonce: random_token(),
        };
        self.write_record(&StoredGrant {
            grant: grant.clone(),
        })?;
        Ok(grant)
    }

    fn consume_at(
        &self,
        presented: &Grant,
        expected: &GrantBinding,
        operation_id: &str,
        now: SystemTime,
    ) -> Result<ConsumedGrant, ApprovalError> {
        if uuid::Uuid::parse_str(operation_id).is_err()
            || uuid::Uuid::parse_str(&presented.nonce).is_err()
        {
            return Err(ApprovalError::InvalidOperation);
        }
        if expected.device_id != self.device_id {
            return Err(ApprovalError::DeviceMismatch);
        }
        let path = self.path_for(&presented.nonce);
        let stored = self.read_record(&path)?;
        if self.consumption_path(&presented.nonce).exists() {
            return Err(ApprovalError::Replay);
        }
        if presented != &stored.grant || stored.grant.schema != GRANT_SCHEMA {
            return Err(ApprovalError::InvalidGrant);
        }
        stored.grant.binding.require_match(expected)?;
        let now_ms = unix_ms(now)?;
        if now_ms >= stored.grant.expires_at_unix_ms {
            return Err(ApprovalError::Expired);
        }
        let consumption = Consumption {
            operation_id: operation_id.to_owned(),
            consumed_at_unix_ms: now_ms,
        };
        let bytes = serde_json::to_vec(&consumption).map_err(|_| ApprovalError::InvalidRecord)?;
        match write_private_once(&self.consumption_path(&presented.nonce), &bytes) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Err(ApprovalError::Replay);
            }
            Err(error) => return Err(error.into()),
        }
        Ok(ConsumedGrant {
            binding: stored.grant.binding,
            operation_id: operation_id.to_owned(),
            nonce: stored.grant.nonce,
            consumed_at_unix_ms: now_ms,
        })
    }

    fn path_for(&self, nonce: &str) -> PathBuf {
        self.root.join(format!("{nonce}.json"))
    }

    fn consumption_path(&self, nonce: &str) -> PathBuf {
        self.root.join(format!("{nonce}.consumed"))
    }

    fn read_record(&self, path: &Path) -> Result<StoredGrant, ApprovalError> {
        match read_json_limited(path, MAX_GRANT_BYTES) {
            Ok(record) => Ok(record),
            Err(DeviceError::Io(io::ErrorKind::NotFound)) => Err(ApprovalError::NotFound),
            Err(DeviceError::Io(kind)) => Err(ApprovalError::Io(kind)),
            Err(DeviceError::InvalidIdentity) => Err(ApprovalError::InvalidRecord),
        }
    }

    fn write_record(&self, record: &StoredGrant) -> Result<(), ApprovalError> {
        if uuid::Uuid::parse_str(&record.grant.nonce).is_err() {
            return Err(ApprovalError::InvalidRecord);
        }
        let bytes = serde_json::to_vec(record).map_err(|_| ApprovalError::InvalidRecord)?;
        write_private_atomic(&self.path_for(&record.grant.nonce), &bytes)?;
        Ok(())
    }

    /// Delete expired records only after their rejection behavior is no longer
    /// needed for diagnostics. A missing record remains unauthorized; deletion
    /// never makes an old in-memory grant valid.
    pub fn prune_expired(&self, retention: Duration) -> Result<usize, ApprovalError> {
        let now = unix_ms(SystemTime::now())?;
        let retention_ms = u64::try_from(retention.as_millis()).unwrap_or(u64::MAX);
        let mut removed = 0;
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let record = self.read_record(&path)?;
            let nonce = record.grant.nonce.clone();
            let consumed = self.consumption_path(&nonce).exists();
            let expiry = if consumed {
                let consumption: Consumption =
                    read_json_limited(&self.consumption_path(&nonce), MAX_GRANT_BYTES)?;
                consumption.consumed_at_unix_ms.saturating_add(retention_ms)
            } else {
                record.grant.expires_at_unix_ms
            };
            if now >= expiry {
                fs::remove_file(path)?;
                let _ = fs::remove_file(self.consumption_path(&nonce));
                removed += 1;
            }
        }
        Ok(removed)
    }
}

fn unix_ms(time: SystemTime) -> Result<u64, ApprovalError> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ApprovalError::InvalidLifetime)?;
    u64::try_from(duration.as_millis()).map_err(|_| ApprovalError::InvalidLifetime)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    const PRESTATE: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const OTHER_PRESTATE: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const IMPLEMENTATION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER_IMPLEMENTATION: &str =
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn fixture() -> (tempfile::TempDir, DeviceIdentity, GrantStore, GrantBinding) {
        let root = tempfile::tempdir().unwrap();
        let device = DeviceIdentity::load_or_create(root.path()).unwrap();
        let store = GrantStore::new(root.path(), &device).unwrap();
        let binding = GrantBinding::new(
            &device,
            "platform.apply",
            PRESTATE,
            &serde_json::json!({"profile": "one", "agents": ["claude"]}),
            IMPLEMENTATION,
        )
        .unwrap();
        (root, device, store, binding)
    }

    #[test]
    fn expiry_replay_and_private_storage_are_enforced() {
        let (root, _device, store, binding) = fixture();
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        let grant = store
            .issue_at(&binding, Duration::from_secs(5), now)
            .unwrap();
        let operation = random_token();
        assert!(matches!(
            store.consume_at(&grant, &binding, &operation, now + Duration::from_secs(5)),
            Err(ApprovalError::Expired)
        ));

        let grant = store
            .issue_at(&binding, Duration::from_secs(5), now)
            .unwrap();
        store
            .consume_at(&grant, &binding, &operation, now + Duration::from_secs(1))
            .unwrap();
        assert!(matches!(
            store.consume_at(
                &grant,
                &binding,
                &random_token(),
                now + Duration::from_secs(2)
            ),
            Err(ApprovalError::Replay)
        ));
        let reopened = GrantStore::new(root.path(), &_device).unwrap();
        assert!(matches!(
            reopened.consume_at(
                &grant,
                &binding,
                &random_token(),
                now + Duration::from_secs(2)
            ),
            Err(ApprovalError::Replay)
        ));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.path_for(grant.nonce()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn every_binding_dimension_is_checked() {
        let (_root, device, store, binding) = fixture();
        let other_root = tempfile::tempdir().unwrap();
        let other_device = DeviceIdentity::load_or_create(other_root.path()).unwrap();
        let cases = [
            (
                GrantBinding::new(
                    &other_device,
                    binding.action(),
                    PRESTATE,
                    &serde_json::json!({"profile": "one", "agents": ["claude"]}),
                    IMPLEMENTATION,
                )
                .unwrap(),
                ApprovalError::DeviceMismatch,
            ),
            (
                GrantBinding::from_digests(
                    device.as_str().to_owned(),
                    "platform.other".to_owned(),
                    binding.prestate_digest().to_owned(),
                    binding.params_digest().to_owned(),
                    IMPLEMENTATION.to_owned(),
                )
                .unwrap(),
                ApprovalError::ActionMismatch,
            ),
            (
                GrantBinding::new(
                    &device,
                    binding.action(),
                    OTHER_PRESTATE,
                    &serde_json::json!({"profile": "one", "agents": ["claude"]}),
                    IMPLEMENTATION,
                )
                .unwrap(),
                ApprovalError::PrestateMismatch,
            ),
            (
                GrantBinding::new(
                    &device,
                    binding.action(),
                    PRESTATE,
                    &serde_json::json!({"profile": "one", "agents": ["codex"]}),
                    IMPLEMENTATION,
                )
                .unwrap(),
                ApprovalError::ParamsMismatch,
            ),
            (
                GrantBinding::new(
                    &device,
                    binding.action(),
                    PRESTATE,
                    &serde_json::json!({"profile": "one", "agents": ["claude"]}),
                    OTHER_IMPLEMENTATION,
                )
                .unwrap(),
                ApprovalError::ImplementationMismatch,
            ),
        ];
        for (expected, wanted) in cases {
            let grant = store.issue(&binding).unwrap();
            let error = store
                .consume(&grant, &expected, &random_token())
                .unwrap_err();
            assert_eq!(
                std::mem::discriminant(&error),
                std::mem::discriminant(&wanted)
            );
        }
    }

    #[test]
    fn concurrent_consumption_has_exactly_one_winner() {
        let (_root, _device, store, binding) = fixture();
        let grant = store.issue(&binding).unwrap();
        let store = Arc::new(store);
        let barrier = Arc::new(Barrier::new(8));
        let mut threads = Vec::new();
        for _ in 0..8 {
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            let grant = grant.clone();
            let binding = binding.clone();
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                store.consume(&grant, &binding, &random_token())
            }));
        }
        let results: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert!(results
            .iter()
            .all(|result| result.is_ok() || matches!(result, Err(ApprovalError::Replay))));
    }

    #[test]
    fn consumed_tombstone_survives_before_intent_creation() {
        let (_root, _device, store, binding) = fixture();
        let grant = store.issue(&binding).unwrap();
        let operation = random_token();
        let consumed = store.consume(&grant, &binding, &operation).unwrap();
        assert_eq!(consumed.operation_id(), operation);
        // Simulate a crash here: no operation intent exists. The durable grant
        // tombstone still prevents a second apply attempt with this grant.
        drop(consumed);
        assert!(matches!(
            store.consume(&grant, &binding, &operation),
            Err(ApprovalError::Replay)
        ));
    }
}
