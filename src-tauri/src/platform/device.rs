//! Device-local identity and durability helpers shared by platform Core.
//!
//! Nothing in this module is synchronized between devices. The identity is
//! created with `create_new` so concurrent first-run processes cannot silently
//! replace one another's identity.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const IDENTITY_FILE: &str = "device-identity.json";
const IDENTITY_SCHEMA: u32 = 1;
const MAX_IDENTITY_BYTES: u64 = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIdentity {
    id: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct IdentityRecord {
    schema: u32,
    device_id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("device identity I/O failed: {0}")]
    Io(io::ErrorKind),
    #[error("device identity is invalid")]
    InvalidIdentity,
}

impl From<io::Error> for DeviceError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

impl DeviceIdentity {
    /// Load the identity from an explicit device state root, or create it once.
    /// The file is private (0600 on Unix), durable, and never cloud-synchronized.
    pub fn load_or_create(device_root: &Path) -> Result<Self, DeviceError> {
        create_private_dir_all(device_root)?;
        let path = device_root.join(IDENTITY_FILE);
        match read_json_limited(&path, MAX_IDENTITY_BYTES) {
            Ok(record) => return identity_from_record(record),
            Err(DeviceError::Io(io::ErrorKind::NotFound)) => {}
            Err(error) => return Err(error),
        }

        let id = random_token();
        let record = IdentityRecord {
            schema: IDENTITY_SCHEMA,
            device_id: id.clone(),
        };
        let bytes = serde_json::to_vec(&record).map_err(|_| DeviceError::InvalidIdentity)?;
        match write_private_once(&path, &bytes) {
            Ok(()) => Ok(Self { id }),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let record = read_json_limited(&path, MAX_IDENTITY_BYTES)?;
                identity_from_record(record)
            }
            Err(error) => Err(error.into()),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.id
    }
}

fn identity_from_record(record: IdentityRecord) -> Result<DeviceIdentity, DeviceError> {
    if record.schema != IDENTITY_SCHEMA || uuid::Uuid::parse_str(&record.device_id).is_err() {
        return Err(DeviceError::InvalidIdentity);
    }
    Ok(DeviceIdentity {
        id: record.device_id,
    })
}

/// Generate a random identifier suitable for operation IDs, lock owner tokens,
/// grant nonces, and quiesce challenges. UUID v4 uses the operating system CSPRNG.
pub fn random_token() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Serialize JSON with recursively sorted object keys, independent of input map
/// insertion order. Grant parameters and journal fingerprints use this encoding.
pub(crate) fn canonical_json<T: Serialize + ?Sized>(
    value: &T,
) -> Result<Vec<u8>, serde_json::Error> {
    let value = serde_json::to_value(value)?;
    serde_json::to_vec(&canonical_value(value))
}

fn canonical_value(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<_> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let mut sorted = serde_json::Map::with_capacity(entries.len());
            for (key, value) in entries {
                sorted.insert(key, canonical_value(value));
            }
            serde_json::Value::Object(sorted)
        }
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.into_iter().map(canonical_value).collect())
        }
        other => other,
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn read_json_limited<T: DeserializeOwned>(
    path: &Path,
    maximum: u64,
) -> Result<T, DeviceError> {
    let file = File::open(path)?;
    if file.metadata()?.len() > maximum {
        return Err(DeviceError::InvalidIdentity);
    }
    serde_json::from_reader(io::BufReader::new(file)).map_err(|_| DeviceError::InvalidIdentity)
}

pub(crate) fn create_private_dir_all(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Atomically replace a small state file and fsync both file and parent directory.
/// Temporary and final files are private. The temporary file has a random name,
/// so concurrent writers cannot accidentally share a partially written buffer.
pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = write_private_temporary(path, bytes)?;
    let result = replace_file(&temporary, path).and_then(|_| sync_parent(path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Atomically publish a file without replacing an existing one. Hard-linking a
/// fully fsynced temporary inode gives all competing processes a single winner.
pub(crate) fn write_private_once(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if path.exists() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    let temporary = write_private_temporary(path, bytes)?;
    let result = fs::hard_link(&temporary, path).and_then(|_| sync_parent(path));
    let _ = fs::remove_file(&temporary);
    result
}

fn write_private_temporary(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    create_private_dir_all(parent)?;
    let temporary = parent.join(format!(".state.{}.tmp", random_token()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(temporary)
}

#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

pub(crate) fn replace_file_for_transaction(source: &Path, target: &Path) -> io::Result<()> {
    replace_file(source, target)
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn sync_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        sync_directory(parent)?;
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(not(unix))]
pub(crate) fn sync_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn identity_is_random_persistent_and_private() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let a = DeviceIdentity::load_or_create(first.path()).unwrap();
        let b = DeviceIdentity::load_or_create(second.path()).unwrap();
        assert_ne!(a, b);
        assert_eq!(a, DeviceIdentity::load_or_create(first.path()).unwrap());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(first.path().join(IDENTITY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn concurrent_identity_creation_converges() {
        let root = tempfile::tempdir().unwrap();
        let mut threads = Vec::new();
        for _ in 0..8 {
            let path = root.path().to_path_buf();
            threads.push(std::thread::spawn(move || {
                DeviceIdentity::load_or_create(&path).unwrap()
            }));
        }
        let identities: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert!(identities.iter().all(|id| id == &identities[0]));
    }

    #[test]
    fn canonical_json_sorts_nested_objects() {
        let left = serde_json::json!({"z": 1, "a": {"y": 2, "b": 3}});
        let right = serde_json::json!({"a": {"b": 3, "y": 2}, "z": 1});
        assert_eq!(
            canonical_json(&left).unwrap(),
            canonical_json(&right).unwrap()
        );
    }

    #[test]
    fn atomic_write_is_complete_and_private() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state/value");
        write_private_atomic(&path, b"first").unwrap();
        write_private_atomic(&path, b"second").unwrap();
        let mut value = String::new();
        File::open(&path)
            .unwrap()
            .read_to_string(&mut value)
            .unwrap();
        assert_eq!(value, "second");
        assert!(!root.path().join("state").read_dir().unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
    }
}
