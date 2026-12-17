//! Cross-process serialization and durable, operation-pinned transactions.
//!
//! The journal is deliberately a state machine, not an automatic recovery
//! daemon. Abandoning an operation at any point leaves a pending record and
//! blocks later writes. Recovery is planned read-only and every roll-forward or
//! rollback consumes a fresh grant bound to the exact journal and direction.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::approval::{ApprovalError, ConsumedGrant, GrantBinding};
use super::device::{
    canonical_json, create_private_dir_all, random_token, sha256_hex, sync_directory, valid_digest,
    write_private_atomic, DeviceError,
};
use super::proof::{prove_entries, prove_path, Entry};

const JOURNAL_SCHEMA: u32 = 1;
const MAX_JOURNAL_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BACKUP_BYTES: u64 = 256 * 1024 * 1024;
const BEGIN_PREFIX: &str = ".begin-";
const CLEANUP_PREFIX: &str = ".cleanup-";
const STATE_TEMP_PREFIX: &str = ".state.";
pub const RECOVERY_ACTION: &str = "platform.recover";

/// Deterministic crash points used only by debug integration-test executors.
/// An explicit isolated test home is required so an exported production
/// environment variable can never arm a writer against the user's real HOME.
pub(crate) fn test_failpoint(point: &str) {
    #[cfg(debug_assertions)]
    {
        if std::env::var_os("CC_SWITCH_TEST_HOME").is_some()
            && std::env::var("CC_SWITCH_PLATFORM_TEST_FAILPOINT")
                .ok()
                .as_deref()
                == Some(point)
        {
            if let Some(ready) = std::env::var_os("CC_SWITCH_PLATFORM_TEST_READY") {
                fs::write(ready, point.as_bytes()).expect("write platform failpoint readiness");
            }
            if let Some(release) = std::env::var_os("CC_SWITCH_PLATFORM_TEST_RELEASE") {
                // Deterministic race tests may resume this exact checkpoint
                // after a second writer has replaced a path. Crash tests leave
                // the release variable unset and retain the original park.
                while !Path::new(&release).exists() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                return;
            }
            loop {
                std::thread::park();
            }
        }
    }
    #[cfg(not(debug_assertions))]
    let _ = point;
}

/// Ordinary-error counterpart to `test_failpoint`; unlike a crash this returns
/// through the real rollback path.
pub(crate) fn test_error(point: &str) -> bool {
    #[cfg(debug_assertions)]
    {
        std::env::var_os("CC_SWITCH_TEST_HOME").is_some()
            && std::env::var("CC_SWITCH_PLATFORM_TEST_ERROR")
                .ok()
                .as_deref()
                == Some(point)
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = point;
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockRole {
    Desktop,
    Cli,
    Recovery,
    CloudSync,
}

/// An OS-backed cross-process lock. The lock file is never unlinked: an empty
/// file left by a dead process is not a stale lock. The kernel releases the
/// actual lock when the last owning descriptor dies.
#[derive(Debug, Clone)]
pub struct ProcessLock {
    path: PathBuf,
    role: LockRole,
}

#[derive(Debug, Serialize, Deserialize)]
struct LockOwner {
    role: LockRole,
    pid: u32,
    owner_token: String,
}

#[derive(Debug)]
pub struct LockGuard {
    file: File,
    path: PathBuf,
    owner_token: String,
    /// Production platform locks also pin their stable device-root directory.
    /// Replacing `locks/` therefore cannot give a contender a different lock.
    #[cfg(unix)]
    _directory_anchor: Option<File>,
}

impl LockGuard {
    pub fn owner_token(&self) -> &str {
        &self.owner_token
    }
}

#[cfg(unix)]
impl Drop for LockGuard {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[cfg(not(unix))]
impl Drop for LockGuard {
    fn drop(&mut self) {}
}

impl ProcessLock {
    /// `path` is an explicit device-local lock file, never a real LaunchAgent or
    /// user data path. `LockSet` imposes a global order across multiple locks.
    pub fn new(path: impl Into<PathBuf>, role: LockRole) -> Self {
        Self {
            path: path.into(),
            role,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn acquire(&self) -> Result<LockGuard, TransactionError> {
        self.acquire_inner(true)
    }

    pub fn try_acquire(&self) -> Result<LockGuard, TransactionError> {
        self.acquire_inner(false)
    }

    #[cfg(unix)]
    fn acquire_inner(&self, wait: bool) -> Result<LockGuard, TransactionError> {
        let parent = self.path.parent().ok_or(TransactionError::InvalidLock)?;
        let name = self.path.file_name().ok_or(TransactionError::InvalidLock)?;
        let anchored = parent.file_name().and_then(|value| value.to_str()) == Some("locks")
            && name.to_str() == Some("platform.lock");
        let anchor_path = if anchored {
            Some(parent.parent().ok_or(TransactionError::InvalidLock)?)
        } else {
            None
        };
        if let Some(anchor) = anchor_path {
            create_private_dir_all(anchor)?;
        } else {
            create_private_dir_all(parent)?;
        }

        loop {
            // For the production `<device>/locks/platform.lock` shape, serialize
            // on the stable device directory before resolving `locks/`. A rename
            // of the immediate parent cannot split writers across two inodes.
            let directory_anchor = match anchor_path {
                Some(anchor) => {
                    let directory = open_directory(anchor)?;
                    match lock_file(&directory, wait) {
                        Ok(()) => Some(directory),
                        Err(error) => return Err(error.into()),
                    }
                }
                None => None,
            };
            let directory = if directory_anchor.is_some() {
                let anchor = directory_anchor
                    .as_ref()
                    .ok_or(TransactionError::InvalidLock)?;
                match make_directory_at(anchor, parent.file_name().unwrap()) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.into()),
                }
                open_directory_at(anchor, parent.file_name().unwrap())?
            } else {
                open_directory(parent)?
            };
            let file = match open_regular_at(&directory, name) {
                Ok(file) => file,
                Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                    return Err(TransactionError::InvalidLock)
                }
                Err(error) if wait && error.kind() == io::ErrorKind::NotFound => {
                    // Some Unix filesystems report a transient ENOENT when
                    // competing O_CREAT openat calls race on the same name.
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let metadata = file.metadata()?;
            if !regular_lock_metadata(&metadata) {
                return Err(TransactionError::InvalidLock);
            }
            match lock_file(&file, wait) {
                Ok(()) => {}
                Err(error) => return Err(error.into()),
            }

            // The descriptor, not a later path lookup, is the object that was
            // locked and truncated. Reject an unlinked/replaced lock inode; a
            // blocking acquisition retries from the trusted directory anchor.
            if !same_directory(&directory, parent, directory_anchor.is_some())?
                || !same_file_at(&directory, name, &metadata)?
            {
                if !wait {
                    return Err(TransactionError::LockBusy);
                }
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }

            let owner_token = random_token();
            let owner = LockOwner {
                role: self.role,
                pid: std::process::id(),
                owner_token: owner_token.clone(),
            };
            let bytes = serde_json::to_vec(&owner).map_err(|_| TransactionError::InvalidLock)?;
            let mut file = file;
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            return Ok(LockGuard {
                file,
                path: self.path.clone(),
                owner_token,
                _directory_anchor: directory_anchor,
            });
        }
    }

    #[cfg(not(unix))]
    fn acquire_inner(&self, _wait: bool) -> Result<LockGuard, TransactionError> {
        // Path-based create/open cannot provide the required no-follow and
        // parent-replacement guarantees portably. Fail closed until a native
        // handle-equivalent implementation is supplied.
        Err(TransactionError::InvalidLock)
    }
}

#[cfg(unix)]
fn open_directory(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

#[cfg(unix)]
fn make_directory_at(parent: &File, name: &std::ffi::OsStr) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(name.as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let result = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn open_directory_at(parent: &File, name: &std::ffi::OsStr) -> io::Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(name.as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

#[cfg(unix)]
fn open_regular_at(parent: &File, name: &std::ffi::OsStr) -> io::Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(name.as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

#[cfg(unix)]
fn regular_lock_metadata(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.is_file() && metadata.nlink() == 1 && metadata.mode() & 0o7000 == 0
}

#[cfg(unix)]
fn same_directory(directory: &File, path: &Path, anchored: bool) -> io::Result<bool> {
    if anchored {
        // The stable parent anchor, rather than this replaceable directory, is
        // the serialization primitive and remains held for the guard lifetime.
        return Ok(true);
    }
    use std::os::unix::fs::MetadataExt;
    let expected = directory.metadata()?;
    let actual = open_directory(path)?.metadata()?;
    Ok(expected.dev() == actual.dev() && expected.ino() == actual.ino())
}

#[cfg(unix)]
fn same_file_at(
    directory: &File,
    name: &std::ffi::OsStr,
    expected: &fs::Metadata,
) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let name = std::ffi::CString::new(name.as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    let result = unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    let stat = unsafe { stat.assume_init() };
    Ok(stat.st_mode & libc::S_IFMT == libc::S_IFREG
        && stat.st_dev as u64 == expected.dev()
        && stat.st_ino == expected.ino())
}

#[cfg(unix)]
fn lock_file(file: &File, wait: bool) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let flags = libc::LOCK_EX | if wait { 0 } else { libc::LOCK_NB };
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), flags) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if !wait && error.raw_os_error() == Some(libc::EWOULDBLOCK) {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        return Err(error);
    }
}

#[cfg(windows)]
fn lock_file(_file: &File, _wait: bool) -> io::Result<()> {
    // Opening with share_mode(0) is the Windows locking primitive.
    Ok(())
}

/// Guards acquired in deterministic path order. Duplicates are rejected to
/// avoid self-deadlock and aliases must be resolved by the caller's device root.
#[derive(Debug)]
pub struct LockSet {
    guards: Vec<LockGuard>,
}

impl LockSet {
    pub fn acquire(mut locks: Vec<ProcessLock>) -> Result<Self, TransactionError> {
        if locks.is_empty() {
            return Err(TransactionError::InvalidLockOrder);
        }
        locks.sort_by(|left, right| left.path.cmp(&right.path));
        for pair in locks.windows(2) {
            if pair[0].path == pair[1].path {
                return Err(TransactionError::InvalidLockOrder);
            }
        }
        let mut guards = Vec::with_capacity(locks.len());
        for lock in locks {
            guards.push(lock.acquire()?);
        }
        Ok(Self { guards })
    }

    pub fn owner_tokens(&self) -> impl Iterator<Item = &str> {
        self.guards.iter().map(|guard| guard.owner_token())
    }

    /// Prove that this lock set owns the exact OS lock path used by another
    /// writer family. Unlike a marker or lock-file contents, a live guard cannot
    /// be left behind by a dead process or synthesized by an adapter.
    pub fn holds_path(&self, path: &Path) -> bool {
        self.guards.iter().any(|guard| guard.path == path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrestateKind {
    Missing,
    File,
    Directory,
    Symlink,
    DatabaseSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrestateEntry {
    /// Logical device-root-relative name (for example `db`, `library`, or
    /// `agents/claude`), not an absolute host path.
    pub path: String,
    pub kind: PrestateKind,
    /// Content/tree/link/safe-snapshot digest. Missing entries use `None`.
    pub digest: Option<String>,
}

impl PrestateEntry {
    pub fn missing(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind: PrestateKind::Missing,
            digest: None,
        }
    }

    pub fn present(path: impl Into<String>, kind: PrestateKind, digest: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind,
            digest: Some(digest.into()),
        }
    }
}

/// Canonically sorted and domain-separated proof of the complete prestate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalPrestate {
    pub algorithm: String,
    pub digest: String,
    pub entries: Vec<PrestateEntry>,
}

impl CanonicalPrestate {
    pub fn new(mut entries: Vec<PrestateEntry>) -> Result<Self, TransactionError> {
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        for entry in &entries {
            validate_logical_path(&entry.path)?;
            match (entry.kind, entry.digest.as_deref()) {
                (PrestateKind::Missing, None) => {}
                (PrestateKind::Missing, Some(_)) => return Err(TransactionError::InvalidPrestate),
                (_, Some(digest)) if valid_digest(digest) => {}
                _ => return Err(TransactionError::InvalidPrestate),
            }
        }
        if entries.windows(2).any(|pair| pair[0].path == pair[1].path) {
            return Err(TransactionError::InvalidPrestate);
        }
        let mut bytes = b"cc-switch-platform-prestate-v1\0".to_vec();
        bytes.extend(canonical_json(&entries).map_err(|_| TransactionError::InvalidPrestate)?);
        Ok(Self {
            algorithm: "platform-prestate-v1".to_owned(),
            digest: sha256_hex(&bytes),
            entries,
        })
    }

    pub fn validate(&self) -> Result<(), TransactionError> {
        let canonical = Self::new(self.entries.clone())?;
        if self.algorithm == canonical.algorithm && self.digest == canonical.digest {
            Ok(())
        } else {
            Err(TransactionError::InvalidPrestate)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    File,
    Directory,
    Symlink,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub path: PathBuf,
    pub kind: ArtifactKind,
    pub digest: String,
}

impl Artifact {
    pub fn capture(path: impl Into<PathBuf>) -> Result<Self, TransactionError> {
        let path = path.into();
        if path.to_str().is_none() {
            return Err(TransactionError::InvalidArtifact);
        }
        let metadata = fs::symlink_metadata(&path)?;
        let (kind, digest) = if metadata.file_type().is_symlink() {
            let target = fs::read_link(&path)?;
            let target = target.to_str().ok_or(TransactionError::InvalidArtifact)?;
            let mut bytes = b"platform-symlink-v1\0".to_vec();
            bytes.extend(target.as_bytes());
            (ArtifactKind::Symlink, sha256_hex(&bytes))
        } else if metadata.is_file() {
            (
                ArtifactKind::File,
                prove_path(&path)
                    .map_err(|_| TransactionError::InvalidArtifact)?
                    .digest,
            )
        } else if metadata.is_dir() {
            (
                ArtifactKind::Directory,
                prove_path(&path)
                    .map_err(|_| TransactionError::InvalidArtifact)?
                    .digest,
            )
        } else {
            return Err(TransactionError::InvalidArtifact);
        };
        Ok(Self { path, kind, digest })
    }

    pub fn verify(&self) -> Result<(), TransactionError> {
        let current = Self::capture(self.path.clone())?;
        if current.kind == self.kind && current.digest == self.digest {
            Ok(())
        } else {
            Err(TransactionError::ArtifactChanged)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactManifest {
    pub artifacts: Vec<Artifact>,
}

impl ArtifactManifest {
    pub fn empty() -> Self {
        Self { artifacts: vec![] }
    }

    fn verify(&self, owned_root: &Path) -> Result<(), TransactionError> {
        for artifact in &self.artifacts {
            if !is_descendant(&artifact.path, owned_root) {
                return Err(TransactionError::ArtifactOutsideOperation);
            }
            artifact.verify()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitPoint {
    pub target: PathBuf,
    pub expected: Artifact,
}

impl CommitPoint {
    pub fn new(target: impl Into<PathBuf>, expected_staged_artifact: Artifact) -> Self {
        Self {
            target: target.into(),
            expected: expected_staged_artifact,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    IntentPersisted,
    Staging,
    Staged,
    BackingUp,
    BackedUp,
    Committing,
    Committed,
    WritesComplete,
    Verified,
    RollingBack,
    RolledBack,
    RecoveringRollForward,
    RecoveringRollback,
    Blocked,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationSpec {
    pub operation_id: String,
    pub action: String,
    pub prestate: CanonicalPrestate,
    pub params_digest: String,
    pub implementation_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationManifest {
    schema: u32,
    pub operation_id: String,
    pub binding: GrantBinding,
    pub grant_nonce: String,
    pub prestate: CanonicalPrestate,
    pub phase: Phase,
    pub staging: Option<ArtifactManifest>,
    pub backups: Option<ArtifactManifest>,
    pub commit_point: Option<CommitPoint>,
    pub committed_state: Option<Vec<Artifact>>,
    pub blocked_reason: Option<String>,
    pub blocked_from: Option<Phase>,
}

impl OperationManifest {
    pub fn digest(&self) -> Result<String, TransactionError> {
        let bytes = canonical_json(self).map_err(|_| TransactionError::InvalidJournal)?;
        Ok(sha256_hex(&bytes))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CleanupMarker {
    schema: u32,
    operation_id: String,
    terminal: OperationManifest,
}

#[derive(Debug, Clone)]
pub struct OperationStore {
    root: PathBuf,
}

#[derive(Debug)]
pub struct Operation {
    store: OperationStore,
    manifest: OperationManifest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryDirection {
    RollForward,
    Rollback,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecoveryPlan {
    pub operation: OperationManifest,
    pub journal_digest: String,
    pub allowed_directions: Vec<RecoveryDirection>,
    pub blocked: bool,
}

pub struct RecoveryContext<'a> {
    pub operation: &'a OperationManifest,
    pub direction: RecoveryDirection,
}

#[derive(Debug, thiserror::Error)]
pub enum TransactionError {
    #[error("transaction I/O failed: {0}")]
    Io(io::ErrorKind),
    #[error("operation journal is invalid")]
    InvalidJournal,
    #[error("canonical prestate is invalid")]
    InvalidPrestate,
    #[error("artifact is invalid")]
    InvalidArtifact,
    #[error("artifact content changed")]
    ArtifactChanged,
    #[error("artifact is outside operation-owned storage")]
    ArtifactOutsideOperation,
    #[error("operation phase does not permit this transition")]
    InvalidPhase,
    #[error("another operation is pending")]
    PendingOperation,
    #[error("operation was not found")]
    NotFound,
    #[error("operation state is unknown; writes remain blocked")]
    UnknownState,
    #[error("grant does not match this operation")]
    GrantMismatch,
    #[error("cross-process lock is busy")]
    LockBusy,
    #[error("lock definition is invalid")]
    InvalidLock,
    #[error("lock order contains duplicates")]
    InvalidLockOrder,
    #[error("operation cleanup is not verified")]
    CleanupBeforeVerification,
    #[error("operation handler failed: {0}")]
    Handler(&'static str),
    #[error("approval failed: {0}")]
    Approval(#[from] ApprovalError),
}

impl From<io::Error> for TransactionError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::WouldBlock {
            Self::LockBusy
        } else {
            Self::Io(error.kind())
        }
    }
}

impl From<DeviceError> for TransactionError {
    fn from(error: DeviceError) -> Self {
        match error {
            DeviceError::Io(kind) => Self::Io(kind),
            DeviceError::InvalidIdentity => Self::InvalidJournal,
        }
    }
}

impl OperationStore {
    /// Open the journal namespace without creating it. Plan, doctor and recovery
    /// preview use this read-only constructor.
    pub fn open(device_root: &Path) -> Self {
        Self {
            root: device_root.join("operations"),
        }
    }

    pub fn new(device_root: &Path) -> Result<Self, TransactionError> {
        let store = Self::open(device_root);
        create_private_dir_all(&store.root)?;
        Ok(store)
    }

    /// Persist intent after nonce consumption and before exposing operation-owned
    /// staging/backup directories to the service's writer.
    pub fn begin(
        &self,
        locks: &LockSet,
        grant: &ConsumedGrant,
        spec: OperationSpec,
    ) -> Result<Operation, TransactionError> {
        self.begin_inner(
            locks,
            grant,
            spec,
            None::<fn(&Path) -> Result<ArtifactManifest, TransactionError>>,
        )
    }

    /// Build the complete service recovery envelope in a private directory. The
    /// public operation name appears only after metadata, backup artifacts and
    /// the terminal begin journal have all been fsynced.
    pub(crate) fn begin_with_backups<F>(
        &self,
        locks: &LockSet,
        grant: &ConsumedGrant,
        spec: OperationSpec,
        prepare: F,
    ) -> Result<Operation, TransactionError>
    where
        F: FnOnce(&Path) -> Result<ArtifactManifest, TransactionError>,
    {
        self.begin_inner(locks, grant, spec, Some(prepare))
    }

    fn begin_inner<F>(
        &self,
        _locks: &LockSet,
        grant: &ConsumedGrant,
        spec: OperationSpec,
        prepare: Option<F>,
    ) -> Result<Operation, TransactionError>
    where
        F: FnOnce(&Path) -> Result<ArtifactManifest, TransactionError>,
    {
        self.ensure_no_pending()?;
        spec.prestate.validate()?;
        let binding = grant.binding();
        if grant.operation_id() != spec.operation_id
            || uuid::Uuid::parse_str(&spec.operation_id).is_err()
            || binding.action() != spec.action
            || binding.prestate_digest() != spec.prestate.digest
            || binding.params_digest() != spec.params_digest
            || binding.implementation_digest() != spec.implementation_digest
        {
            return Err(TransactionError::GrantMismatch);
        }
        let operation_root = self.operation_root(&spec.operation_id);
        if operation_root.exists() {
            return Err(TransactionError::PendingOperation);
        }
        self.cleanup_abandoned_begins()?;
        let setup_root = self
            .root
            .join(format!("{BEGIN_PREFIX}{}", spec.operation_id));
        let result = (|| {
            create_private_dir_all(&setup_root)?;
            create_private_dir_all(&setup_root.join("staging"))?;
            create_private_dir_all(&setup_root.join("backups"))?;
            sync_directory(&setup_root.join("staging"))?;
            sync_directory(&setup_root.join("backups"))?;
            sync_directory(&setup_root)?;
            sync_directory(&self.root)?;
            test_failpoint("begin_private_directory_durable");

            let backups = match prepare {
                Some(prepare) => {
                    let backups = prepare(&setup_root)?;
                    backups.verify(&setup_root.join("backups"))?;
                    Some(remap_artifacts(backups, &setup_root, &operation_root)?)
                }
                None => None,
            };
            let manifest = OperationManifest {
                schema: JOURNAL_SCHEMA,
                operation_id: spec.operation_id.clone(),
                binding: binding.clone(),
                grant_nonce: grant.nonce().to_owned(),
                prestate: spec.prestate.clone(),
                phase: if backups.is_some() {
                    Phase::BackedUp
                } else {
                    Phase::IntentPersisted
                },
                staging: None,
                backups,
                commit_point: None,
                committed_state: None,
                blocked_reason: None,
                blocked_from: None,
            };
            self.write_manifest_at(&setup_root, &manifest)?;
            sync_directory(&setup_root.join("staging"))?;
            sync_directory(&setup_root.join("backups"))?;
            sync_directory(&setup_root)?;
            test_failpoint("begin_journal_durable");
            publish_operation_directory(&setup_root, &operation_root)?;
            sync_directory(&self.root)?;
            test_failpoint("begin_operation_published");
            Ok(Operation {
                store: self.clone(),
                manifest,
            })
        })();
        if result.is_err() && setup_root.exists() {
            // Ordinary setup failures never turn an incomplete private envelope
            // into a pending operation. SIGKILL leftovers remain private and are
            // reclaimed by the next serialized begin.
            let _ = remove_if_exists(&setup_root);
            let _ = sync_directory(&self.root);
        }
        result
    }

    pub fn ensure_no_pending(&self) -> Result<(), TransactionError> {
        // Verified/rolled-back operations need no recovery decision or grant.
        // Retry only their operation-owned cleanup before excluding new writes;
        // genuinely consumable pending journals still block immediately after
        // any terminal cleanup has been attempted.
        let mut terminal_ids = self.cleanup_marker_operation_ids()?;
        let pending = self.pending_operations()?;
        terminal_ids.extend(
            pending
                .iter()
                .filter(|manifest| matches!(manifest.phase, Phase::Verified | Phase::RolledBack))
                .map(|manifest| manifest.operation_id.clone()),
        );
        terminal_ids.sort();
        terminal_ids.dedup();
        for operation_id in terminal_ids {
            let mut result = self.cleanup_verified(&operation_id);
            if result.is_err() {
                // Cleanup can be interrupted between any two steps. Repeating
                // the same verified transition is safe and requires no grant.
                result = self.cleanup_verified(&operation_id);
            }
            result?;
        }
        if self.pending_operations()?.is_empty() {
            Ok(())
        } else {
            Err(TransactionError::PendingOperation)
        }
    }

    pub fn pending_operations(&self) -> Result<Vec<OperationManifest>, TransactionError> {
        let mut operations = Vec::new();
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(operations),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or(TransactionError::UnknownState)?;
            if let Some(id) = name.strip_prefix(BEGIN_PREFIX) {
                if entry.file_type()?.is_dir() && uuid::Uuid::parse_str(id).is_ok() {
                    continue;
                }
                return Err(TransactionError::UnknownState);
            }
            if let Some(id) = name.strip_prefix(CLEANUP_PREFIX) {
                let id = id.strip_suffix(".json").unwrap_or_default();
                if entry.file_type()?.is_file() && uuid::Uuid::parse_str(id).is_ok() {
                    continue;
                }
                return Err(TransactionError::UnknownState);
            }
            if let Some(id) = name.strip_prefix(STATE_TEMP_PREFIX) {
                let id = id.strip_suffix(".tmp").unwrap_or_default();
                if entry.file_type()?.is_file() && uuid::Uuid::parse_str(id).is_ok() {
                    // Atomic cleanup-marker writes briefly create this private
                    // temporary file beside the marker. It is never an operation.
                    continue;
                }
                return Err(TransactionError::UnknownState);
            }
            if !entry.file_type()?.is_dir() {
                return Err(TransactionError::UnknownState);
            }
            let journal = entry.path().join("journal.json");
            match self.read_manifest(&journal) {
                Ok(manifest) => operations.push(manifest),
                Err(TransactionError::Io(io::ErrorKind::NotFound)) => {
                    if uuid::Uuid::parse_str(name).is_ok() {
                        operations.push(self.read_cleanup_marker(name)?.terminal);
                    } else {
                        return Err(TransactionError::UnknownState);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        operations.sort_by(|left, right| left.operation_id.cmp(&right.operation_id));
        Ok(operations)
    }

    /// Build a read-only recovery plan. This method never mutates the journal,
    /// staging, backups, targets, or legacy writers.
    pub fn recover_plan(&self, operation_id: &str) -> Result<RecoveryPlan, TransactionError> {
        let manifest = self.read_manifest(&self.journal_path(operation_id)?)?;
        let journal_digest = manifest.digest()?;
        let allowed_directions = if manifest.phase == Phase::Blocked {
            manifest
                .blocked_from
                .map_or_else(Vec::new, allowed_directions)
        } else {
            allowed_directions(manifest.phase)
        };
        Ok(RecoveryPlan {
            blocked: manifest.phase == Phase::Blocked || manifest.phase == Phase::Unknown,
            operation: manifest,
            journal_digest,
            allowed_directions,
        })
    }

    pub fn recovery_digest(
        plan: &RecoveryPlan,
        direction: RecoveryDirection,
        implementation: &str,
    ) -> Result<String, TransactionError> {
        let binding = Self::recovery_binding(plan, direction, implementation)?;
        Ok(sha256_hex(
            &canonical_json(&binding).map_err(|_| TransactionError::InvalidJournal)?,
        ))
    }

    /// Construct the exact binding that a new recovery grant must approve.
    pub fn recovery_binding(
        plan: &RecoveryPlan,
        direction: RecoveryDirection,
        current_implementation_digest: &str,
    ) -> Result<GrantBinding, TransactionError> {
        if !plan.allowed_directions.contains(&direction) {
            return Err(TransactionError::InvalidPhase);
        }
        let params = canonical_json(&serde_json::json!({
            "operation_id": plan.operation.operation_id,
            "direction": direction,
        }))
        .map_err(|_| TransactionError::InvalidJournal)?;
        GrantBinding::from_digests(
            plan.operation.binding.device_id().to_owned(),
            RECOVERY_ACTION.to_owned(),
            plan.journal_digest.clone(),
            sha256_hex(&params),
            current_implementation_digest.to_owned(),
        )
        .map_err(|_| TransactionError::GrantMismatch)
    }

    /// Execute an explicitly approved recovery. Handler errors become blocked;
    /// only the caller's successful complete-state verification permits cleanup.
    pub fn recover<E, V>(
        &self,
        _locks: &LockSet,
        grant: &ConsumedGrant,
        direction: RecoveryDirection,
        execute: E,
        verify: V,
    ) -> Result<RecoveryPlan, TransactionError>
    where
        E: FnOnce(&RecoveryContext<'_>) -> Result<(), TransactionError>,
        V: FnOnce(&RecoveryContext<'_>) -> Result<(), TransactionError>,
    {
        let plan = self.recover_plan(grant.operation_id())?;
        let expected =
            Self::recovery_binding(&plan, direction, grant.binding().implementation_digest())?;
        if grant.binding() != &expected {
            return Err(TransactionError::GrantMismatch);
        }
        let mut operation = Operation {
            store: self.clone(),
            manifest: plan.operation,
        };
        if let Some(backups) = &operation.manifest.backups {
            backups.verify(
                &self
                    .operation_root(&operation.manifest.operation_id)
                    .join("backups"),
            )?;
        }
        let recovering = match direction {
            RecoveryDirection::RollForward => Phase::RecoveringRollForward,
            RecoveryDirection::Rollback => Phase::RecoveringRollback,
        };
        operation.manifest.phase = recovering;
        operation.manifest.blocked_reason = None;
        operation.manifest.blocked_from = None;
        self.write_manifest(&operation.manifest)?;
        let context = RecoveryContext {
            operation: &operation.manifest,
            direction,
        };
        let result = execute(&context).and_then(|_| verify(&context));
        if let Err(error) = result {
            operation.block("recovery_handler_failed")?;
            return Err(error);
        }
        operation.transition(match direction {
            RecoveryDirection::RollForward => Phase::Verified,
            RecoveryDirection::Rollback => Phase::RolledBack,
        })?;
        self.recover_plan(grant.operation_id())
    }

    /// Cleanup is idempotent and restricted to operation-owned staging/backups.
    /// A terminal marker outside the operation directory authenticates retries
    /// after the journal has been removed; an arbitrary incomplete directory is
    /// never mistaken for a completed cleanup.
    pub fn cleanup_verified(&self, operation_id: &str) -> Result<(), TransactionError> {
        let journal = self.journal_path(operation_id)?;
        let root = self.operation_root(operation_id);
        let marker_path = self.cleanup_marker_path(operation_id)?;
        let manifest = match self.read_manifest(&journal) {
            Ok(manifest) => {
                if marker_path.exists() {
                    let marker = self.read_cleanup_marker(operation_id)?;
                    if marker.terminal != manifest {
                        return Err(TransactionError::InvalidJournal);
                    }
                }
                manifest
            }
            Err(TransactionError::Io(io::ErrorKind::NotFound)) => {
                match self.read_cleanup_marker(operation_id) {
                    Ok(marker) => marker.terminal,
                    Err(TransactionError::Io(io::ErrorKind::NotFound)) if !root.exists() => {
                        return Ok(());
                    }
                    Err(TransactionError::Io(io::ErrorKind::NotFound)) => {
                        return Err(TransactionError::UnknownState);
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        };
        if !matches!(manifest.phase, Phase::Verified | Phase::RolledBack) {
            return Err(TransactionError::CleanupBeforeVerification);
        }
        remove_if_exists(&root.join("staging"))?;
        remove_if_exists(&root.join("backups"))?;
        // PlatformService persists its exact plan and legacy evidence beside the
        // journal. They are operation-owned, explicitly named metadata and must
        // be removed before the journal/root, never via recursive deletion of
        // unknown files.
        for name in ["service-plan.json", "legacy-evidence.json"] {
            match fs::remove_file(root.join(name)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        if root.exists() {
            sync_directory(&root)?;
        }
        let marker = CleanupMarker {
            schema: JOURNAL_SCHEMA,
            operation_id: operation_id.to_owned(),
            terminal: manifest,
        };
        let bytes = serde_json::to_vec(&marker).map_err(|_| TransactionError::InvalidJournal)?;
        write_private_atomic(&marker_path, &bytes)?;
        test_failpoint("cleanup_marker_durable");
        if test_error("cleanup_before_journal_remove") {
            return Err(TransactionError::Handler("cleanup_test_error"));
        }
        match fs::remove_file(&journal) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if root.exists() {
            sync_directory(&root)?;
            match fs::remove_dir(&root) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        sync_directory(&self.root)?;
        match fs::remove_file(&marker_path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        sync_directory(&self.root)?;
        Ok(())
    }

    fn cleanup_marker_path(&self, operation_id: &str) -> Result<PathBuf, TransactionError> {
        if uuid::Uuid::parse_str(operation_id).is_err() {
            return Err(TransactionError::InvalidJournal);
        }
        Ok(self
            .root
            .join(format!("{CLEANUP_PREFIX}{operation_id}.json")))
    }

    fn read_cleanup_marker(&self, operation_id: &str) -> Result<CleanupMarker, TransactionError> {
        let path = self.cleanup_marker_path(operation_id)?;
        let file = File::open(path)?;
        if file.metadata()?.len() > MAX_JOURNAL_BYTES {
            return Err(TransactionError::InvalidJournal);
        }
        let marker: CleanupMarker = serde_json::from_reader(io::BufReader::new(file))
            .map_err(|_| TransactionError::InvalidJournal)?;
        if marker.schema != JOURNAL_SCHEMA
            || marker.operation_id != operation_id
            || marker.terminal.operation_id != operation_id
            || !matches!(marker.terminal.phase, Phase::Verified | Phase::RolledBack)
            || uuid::Uuid::parse_str(&marker.terminal.grant_nonce).is_err()
        {
            return Err(TransactionError::InvalidJournal);
        }
        marker.terminal.prestate.validate()?;
        Ok(marker)
    }

    fn cleanup_marker_operation_ids(&self) -> Result<Vec<String>, TransactionError> {
        let mut ids = Vec::new();
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(ids),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or(TransactionError::UnknownState)?;
            if !name.starts_with(CLEANUP_PREFIX) {
                continue;
            }
            let id = name
                .strip_prefix(CLEANUP_PREFIX)
                .and_then(|value| value.strip_suffix(".json"))
                .filter(|value| uuid::Uuid::parse_str(value).is_ok())
                .ok_or(TransactionError::UnknownState)?;
            if !entry.file_type()?.is_file() {
                return Err(TransactionError::UnknownState);
            }
            self.read_cleanup_marker(id)?;
            ids.push(id.to_owned());
        }
        Ok(ids)
    }

    fn cleanup_abandoned_begins(&self) -> Result<(), TransactionError> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or(TransactionError::UnknownState)?;
            if !name.starts_with(BEGIN_PREFIX) {
                continue;
            }
            let id = name.strip_prefix(BEGIN_PREFIX).unwrap_or_default();
            if !entry.file_type()?.is_dir() || uuid::Uuid::parse_str(id).is_err() {
                return Err(TransactionError::UnknownState);
            }
            remove_if_exists(&entry.path())?;
            sync_directory(&self.root)?;
        }
        Ok(())
    }

    fn transition_for(&self, operation: &Operation, next: Phase) -> Result<(), TransactionError> {
        let _ = self;
        use Phase::*;
        let allowed = matches!(
            (operation.manifest.phase, next),
            (IntentPersisted, Staging)
                | (Staging, Staged)
                | (IntentPersisted, BackedUp)
                | (BackedUp, WritesComplete)
                | (Staged, BackingUp)
                | (BackingUp, BackedUp)
                | (BackedUp, Committing)
                | (Committing, Committed)
                | (Committed, WritesComplete)
                | (WritesComplete, Verified)
                | (RecoveringRollForward, Verified)
                | (RecoveringRollback, RolledBack)
                | (RollingBack, RolledBack)
                | (IntentPersisted, RollingBack)
                | (Staging, RollingBack)
                | (Staged, RollingBack)
                | (BackingUp, RollingBack)
                | (BackedUp, RollingBack)
                | (Committing, RollingBack)
                | (Committed, RollingBack)
                | (WritesComplete, RollingBack)
        );
        if !allowed {
            return Err(TransactionError::InvalidPhase);
        }
        Ok(())
    }

    fn write_manifest(&self, manifest: &OperationManifest) -> Result<(), TransactionError> {
        let root = self.operation_root(&manifest.operation_id);
        self.write_manifest_at(&root, manifest)
    }

    fn write_manifest_at(
        &self,
        root: &Path,
        manifest: &OperationManifest,
    ) -> Result<(), TransactionError> {
        if manifest.schema != JOURNAL_SCHEMA
            || uuid::Uuid::parse_str(&manifest.operation_id).is_err()
        {
            return Err(TransactionError::InvalidJournal);
        }
        let bytes = serde_json::to_vec(manifest).map_err(|_| TransactionError::InvalidJournal)?;
        write_private_atomic(&root.join("journal.json"), &bytes)?;
        Ok(())
    }

    fn read_manifest(&self, path: &Path) -> Result<OperationManifest, TransactionError> {
        let file = File::open(path)?;
        if file.metadata()?.len() > MAX_JOURNAL_BYTES {
            return Err(TransactionError::InvalidJournal);
        }
        let manifest: OperationManifest = serde_json::from_reader(io::BufReader::new(file))
            .map_err(|_| TransactionError::InvalidJournal)?;
        if manifest.schema != JOURNAL_SCHEMA {
            return Err(TransactionError::UnknownState);
        }
        manifest.prestate.validate()?;
        let parent_matches = path
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            == Some(manifest.operation_id.as_str());
        if !parent_matches || uuid::Uuid::parse_str(&manifest.grant_nonce).is_err() {
            return Err(TransactionError::InvalidJournal);
        }
        Ok(manifest)
    }

    /// Read and authenticate a file backup through one open handle. The caller
    /// must deserialize the returned bytes, not reopen the path after proof
    /// verification, so a rename/content swap cannot turn snapshot A into B.
    pub(crate) fn read_authenticated_backup(
        &self,
        manifest: &OperationManifest,
        file_name: &str,
    ) -> Result<Vec<u8>, TransactionError> {
        if file_name.contains('/') || file_name.contains('\\') || file_name.is_empty() {
            return Err(TransactionError::InvalidArtifact);
        }
        let expected_path = self
            .operation_root(&manifest.operation_id)
            .join("backups")
            .join(file_name);
        let artifacts = manifest
            .backups
            .as_ref()
            .ok_or(TransactionError::InvalidArtifact)?;
        let mut matching = artifacts
            .artifacts
            .iter()
            .filter(|artifact| artifact.path == expected_path);
        let artifact = matching.next().ok_or(TransactionError::InvalidArtifact)?;
        if matching.next().is_some() || artifact.kind != ArtifactKind::File {
            return Err(TransactionError::InvalidArtifact);
        }
        read_file_artifact(artifact)
    }

    fn operation_root(&self, operation_id: &str) -> PathBuf {
        self.root.join(operation_id)
    }

    fn journal_path(&self, operation_id: &str) -> Result<PathBuf, TransactionError> {
        if uuid::Uuid::parse_str(operation_id).is_err() {
            return Err(TransactionError::InvalidJournal);
        }
        Ok(self.operation_root(operation_id).join("journal.json"))
    }
}

impl Operation {
    pub fn manifest(&self) -> &OperationManifest {
        &self.manifest
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.store
            .operation_root(&self.manifest.operation_id)
            .join("staging")
    }

    pub fn backup_dir(&self) -> PathBuf {
        self.store
            .operation_root(&self.manifest.operation_id)
            .join("backups")
    }

    /// Persist a service-owned batch prestate before invoking an existing Core
    /// batch writer. Unlike the single-artifact pipeline, the Core writer owns
    /// staging and ordinary rollback; this journal owns crash blocking and
    /// operation-pinned manual recovery.
    pub fn record_external_backups(
        &mut self,
        backups: ArtifactManifest,
    ) -> Result<(), TransactionError> {
        if self.manifest.phase != Phase::IntentPersisted {
            return Err(TransactionError::InvalidPhase);
        }
        backups.verify(&self.backup_dir())?;
        self.manifest.backups = Some(backups);
        self.transition(Phase::BackedUp)
    }

    /// Persist the commit boundary immediately after the existing batch writer
    /// returns and before final target-state verification. A crash on either
    /// side remains pending; no automatic roll-forward is attempted.
    pub fn external_writes_complete(
        &mut self,
        artifacts: Vec<Artifact>,
    ) -> Result<(), TransactionError> {
        if self.manifest.phase != Phase::BackedUp {
            return Err(TransactionError::InvalidPhase);
        }
        for artifact in &artifacts {
            artifact.verify()?;
        }
        self.manifest.committed_state = Some(artifacts);
        self.transition(Phase::WritesComplete)
    }

    pub fn start_staging(&mut self) -> Result<(), TransactionError> {
        self.transition(Phase::Staging)
    }

    pub fn record_staging(&mut self, staging: ArtifactManifest) -> Result<(), TransactionError> {
        if self.manifest.phase != Phase::Staging {
            return Err(TransactionError::InvalidPhase);
        }
        staging.verify(&self.staging_dir())?;
        self.manifest.staging = Some(staging);
        self.transition(Phase::Staged)
    }

    pub fn start_backups(&mut self) -> Result<(), TransactionError> {
        self.transition(Phase::BackingUp)
    }

    pub fn record_backups(&mut self, backups: ArtifactManifest) -> Result<(), TransactionError> {
        if self.manifest.phase != Phase::BackingUp {
            return Err(TransactionError::InvalidPhase);
        }
        backups.verify(&self.backup_dir())?;
        self.manifest.backups = Some(backups);
        self.transition(Phase::BackedUp)
    }

    /// Record and fsync the commit point before the service publishes a target.
    pub fn before_commit(&mut self, point: CommitPoint) -> Result<(), TransactionError> {
        if self.manifest.phase != Phase::BackedUp {
            return Err(TransactionError::InvalidPhase);
        }
        point.expected.verify()?;
        self.manifest.commit_point = Some(point);
        self.transition(Phase::Committing)
    }

    pub fn after_commit(&mut self) -> Result<(), TransactionError> {
        self.transition(Phase::Committed)
    }

    /// Persist the fully written state before final verification. A crash in
    /// this phase is intentionally still blocked, never auto-finalized.
    pub fn writes_complete(&mut self, artifacts: Vec<Artifact>) -> Result<(), TransactionError> {
        if self.manifest.phase != Phase::Committed {
            return Err(TransactionError::InvalidPhase);
        }
        for artifact in &artifacts {
            artifact.verify()?;
        }
        let point = self
            .manifest
            .commit_point
            .as_ref()
            .ok_or(TransactionError::InvalidPhase)?;
        let committed = Artifact::capture(point.target.clone())?;
        if committed.kind != point.expected.kind || committed.digest != point.expected.digest {
            return Err(TransactionError::ArtifactChanged);
        }
        self.manifest.committed_state = Some(artifacts);
        self.transition(Phase::WritesComplete)
    }

    pub fn mark_verified(&mut self) -> Result<(), TransactionError> {
        self.transition(Phase::Verified)
    }

    pub fn start_rollback(&mut self) -> Result<(), TransactionError> {
        self.transition(Phase::RollingBack)
    }

    pub fn finish_rollback<V>(&mut self, verify: V) -> Result<(), TransactionError>
    where
        V: FnOnce(&CanonicalPrestate) -> Result<(), TransactionError>,
    {
        if self.manifest.phase != Phase::RollingBack {
            return Err(TransactionError::InvalidPhase);
        }
        verify(&self.manifest.prestate)?;
        self.transition(Phase::RolledBack)
    }

    /// Ordinary-error rollback. If either restoration or complete prestate
    /// verification fails, the operation remains blocked for manual recovery.
    pub fn rollback<R, V>(&mut self, restore: R, verify: V) -> Result<(), TransactionError>
    where
        R: FnOnce(&OperationManifest) -> Result<(), TransactionError>,
        V: FnOnce(&CanonicalPrestate) -> Result<(), TransactionError>,
    {
        self.start_rollback()?;
        if let Err(error) = restore(&self.manifest) {
            self.block("rollback_handler_failed")?;
            return Err(error);
        }
        if let Err(error) = self.finish_rollback(verify) {
            self.block("rollback_verification_failed")?;
            return Err(error);
        }
        Ok(())
    }

    pub fn block(&mut self, reason: &'static str) -> Result<(), TransactionError> {
        self.manifest.blocked_from = Some(self.manifest.phase);
        self.manifest.phase = Phase::Blocked;
        self.manifest.blocked_reason = Some(reason.to_owned());
        self.store.write_manifest(&self.manifest)
    }

    pub fn cleanup(&self) -> Result<(), TransactionError> {
        self.store.cleanup_verified(&self.manifest.operation_id)
    }

    fn transition(&mut self, next: Phase) -> Result<(), TransactionError> {
        self.store.transition_for(self, next)?;
        self.manifest.phase = next;
        self.manifest.blocked_reason = None;
        self.manifest.blocked_from = None;
        self.store.write_manifest(&self.manifest)
    }
}

/// Atomically publish a previously staged file, directory, or symlink and fsync
/// its parent. Backups and the commit-point journal must already be durable.
pub fn atomic_publish(staged: &Path, target: &Path) -> Result<(), TransactionError> {
    let metadata = fs::symlink_metadata(staged)?;
    if metadata.is_file() {
        File::open(staged)?.sync_all()?;
    }
    #[cfg(unix)]
    if metadata.is_dir() {
        sync_directory(staged)?;
    }
    let parent = target.parent().ok_or(TransactionError::InvalidArtifact)?;
    super::device::replace_file_for_transaction(staged, target)?;
    sync_directory(parent)?;
    Ok(())
}

fn allowed_directions(phase: Phase) -> Vec<RecoveryDirection> {
    match phase {
        Phase::IntentPersisted
        | Phase::Staging
        | Phase::Staged
        | Phase::BackingUp
        | Phase::BackedUp
        | Phase::RollingBack
        | Phase::RecoveringRollback => vec![RecoveryDirection::Rollback],
        Phase::Committing | Phase::Committed | Phase::WritesComplete => {
            vec![RecoveryDirection::RollForward, RecoveryDirection::Rollback]
        }
        Phase::RecoveringRollForward => vec![RecoveryDirection::RollForward],
        // A generic Blocked record has no reliable resume evidence. A service
        // must inspect it and create a fresh journal rather than guessing.
        Phase::Verified | Phase::RolledBack | Phase::Blocked | Phase::Unknown => vec![],
    }
}

fn validate_logical_path(path: &str) -> Result<(), TransactionError> {
    if path.is_empty()
        || path.len() > 1024
        || path.starts_with('/')
        || path.contains('\\')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(TransactionError::InvalidPrestate);
    }
    Ok(())
}

fn is_descendant(path: &Path, root: &Path) -> bool {
    if !path.is_absolute()
        || !root.is_absolute()
        || path == root
        || !path.starts_with(root)
        || path
            .components()
            .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return false;
    }
    let Ok(root) = fs::canonicalize(root) else {
        return false;
    };
    let Some(parent) = path.parent() else {
        return false;
    };
    let Ok(parent) = fs::canonicalize(parent) else {
        return false;
    };
    parent.starts_with(root)
}

fn remap_artifacts(
    mut artifacts: ArtifactManifest,
    setup_root: &Path,
    operation_root: &Path,
) -> Result<ArtifactManifest, TransactionError> {
    for artifact in &mut artifacts.artifacts {
        let relative = artifact
            .path
            .strip_prefix(setup_root)
            .map_err(|_| TransactionError::ArtifactOutsideOperation)?;
        artifact.path = operation_root.join(relative);
    }
    Ok(artifacts)
}

fn publish_operation_directory(setup: &Path, target: &Path) -> Result<(), TransactionError> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        use std::os::unix::ffi::OsStrExt;
        let setup = std::ffi::CString::new(setup.as_os_str().as_bytes())
            .map_err(|_| TransactionError::InvalidJournal)?;
        let target = std::ffi::CString::new(target.as_os_str().as_bytes())
            .map_err(|_| TransactionError::InvalidJournal)?;
        if unsafe { libc::renamex_np(setup.as_ptr(), target.as_ptr(), libc::RENAME_EXCL) } == 0 {
            return Ok(());
        }
        Err(io::Error::last_os_error().into())
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::unix::ffi::OsStrExt;
        let setup = std::ffi::CString::new(setup.as_os_str().as_bytes())
            .map_err(|_| TransactionError::InvalidJournal)?;
        let target = std::ffi::CString::new(target.as_os_str().as_bytes())
            .map_err(|_| TransactionError::InvalidJournal)?;
        if unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                setup.as_ptr(),
                libc::AT_FDCWD,
                target.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        } == 0
        {
            return Ok(());
        }
        Err(io::Error::last_os_error().into())
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "android"
    )))]
    {
        if target.exists() {
            return Err(TransactionError::PendingOperation);
        }
        fs::rename(setup, target)?;
        Ok(())
    }
}

fn read_file_artifact(artifact: &Artifact) -> Result<Vec<u8>, TransactionError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file = options.open(&artifact.path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_BACKUP_BYTES {
        return Err(TransactionError::InvalidArtifact);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 || metadata.mode() & 0o7000 != 0 {
            return Err(TransactionError::InvalidArtifact);
        }
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    Read::by_ref(&mut file)
        .take(MAX_BACKUP_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BACKUP_BYTES || bytes.len() as u64 != metadata.len() {
        return Err(TransactionError::ArtifactChanged);
    }
    let content: [u8; 32] = Sha256::digest(&bytes).into();
    #[cfg(unix)]
    let (executable, unix_mode) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.mode() & 0o111 != 0, metadata.mode())
    };
    #[cfg(not(unix))]
    let executable = false;
    let entry = Entry {
        path: String::new(),
        size: bytes.len() as u64,
        content,
        exec: executable,
        #[cfg(unix)]
        unix_mode,
    };
    let proof = prove_entries(vec![entry]).map_err(|_| TransactionError::InvalidArtifact)?;
    if proof.digest != artifact.digest {
        return Err(TransactionError::ArtifactChanged);
    }
    Ok(bytes)
}

fn remove_if_exists(path: &Path) -> Result<(), TransactionError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            fs::remove_dir_all(path)?;
        }
        Ok(_) => {
            fs::remove_file(path)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::approval::GrantStore;
    use super::super::device::DeviceIdentity;
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::time::{Instant, SystemTime};

    const IMPLEMENTATION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const ORIGINAL: &[u8] = b"original\n";
    const DESIRED: &[u8] = b"desired\n";

    struct Fixture {
        _root: tempfile::TempDir,
        device: DeviceIdentity,
        grants: GrantStore,
        operations: OperationStore,
        locks: LockSet,
        target: PathBuf,
        prestate: CanonicalPrestate,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let device = DeviceIdentity::load_or_create(root.path()).unwrap();
            let grants = GrantStore::new(root.path(), &device).unwrap();
            let operations = OperationStore::new(root.path()).unwrap();
            let locks = LockSet::acquire(vec![ProcessLock::new(
                root.path().join("locks/platform.lock"),
                LockRole::Desktop,
            )])
            .unwrap();
            let target = root.path().join("fixture/target");
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(&target, ORIGINAL).unwrap();
            let original = Artifact::capture(&target).unwrap();
            let prestate = CanonicalPrestate::new(vec![PrestateEntry::present(
                "target",
                PrestateKind::File,
                original.digest,
            )])
            .unwrap();
            Self {
                _root: root,
                device,
                grants,
                operations,
                locks,
                target,
                prestate,
            }
        }

        fn begin(&self) -> Operation {
            let operation_id = random_token();
            let binding = GrantBinding::new(
                &self.device,
                "platform.apply",
                self.prestate.digest.clone(),
                &serde_json::json!({"target": "fixture/target"}),
                IMPLEMENTATION,
            )
            .unwrap();
            let grant = self.grants.issue(&binding).unwrap();
            let consumed = self
                .grants
                .consume(&grant, &binding, &operation_id)
                .unwrap();
            self.operations
                .begin(
                    &self.locks,
                    &consumed,
                    OperationSpec {
                        operation_id,
                        action: "platform.apply".to_owned(),
                        prestate: self.prestate.clone(),
                        params_digest: binding.params_digest().to_owned(),
                        implementation_digest: IMPLEMENTATION.to_owned(),
                    },
                )
                .unwrap()
        }

        fn fresh_recovery_grant(
            &self,
            plan: &RecoveryPlan,
            direction: RecoveryDirection,
        ) -> ConsumedGrant {
            let binding = Fixture::recovery_binding(plan, direction).unwrap();
            let grant = self.grants.issue(&binding).unwrap();
            self.grants
                .consume(&grant, &binding, &plan.operation.operation_id)
                .unwrap()
        }

        fn recovery_binding(
            plan: &RecoveryPlan,
            direction: RecoveryDirection,
        ) -> Result<GrantBinding, TransactionError> {
            OperationStore::recovery_binding(plan, direction, IMPLEMENTATION)
        }
    }

    fn stage_and_commit(operation: &mut Operation, target: &Path) {
        operation.start_staging().unwrap();
        let staged = operation.staging_dir().join("target");
        fs::write(&staged, DESIRED).unwrap();
        let expected = Artifact::capture(&staged).unwrap();
        operation
            .record_staging(ArtifactManifest {
                artifacts: vec![expected.clone()],
            })
            .unwrap();
        operation.start_backups().unwrap();
        let backup = operation.backup_dir().join("target");
        fs::copy(target, &backup).unwrap();
        let backup = Artifact::capture(&backup).unwrap();
        operation
            .record_backups(ArtifactManifest {
                artifacts: vec![backup],
            })
            .unwrap();
        operation
            .before_commit(CommitPoint::new(target, expected))
            .unwrap();
        atomic_publish(&staged, target).unwrap();
        operation.after_commit().unwrap();
    }

    #[test]
    fn commit_point_verification_and_reentrant_cleanup() {
        let fixture = Fixture::new();
        let mut operation = fixture.begin();
        stage_and_commit(&mut operation, &fixture.target);
        assert_eq!(fs::read(&fixture.target).unwrap(), DESIRED);
        operation
            .writes_complete(vec![Artifact::capture(&fixture.target).unwrap()])
            .unwrap();
        operation.mark_verified().unwrap();
        operation.cleanup().unwrap();
        operation.cleanup().unwrap();
        fixture.operations.ensure_no_pending().unwrap();
    }

    #[test]
    fn abandoned_crash_points_stay_pending_and_plan_is_read_only() {
        for stop_after_commit in [false, true] {
            let fixture = Fixture::new();
            let mut operation = fixture.begin();
            if stop_after_commit {
                stage_and_commit(&mut operation, &fixture.target);
                operation
                    .writes_complete(vec![Artifact::capture(&fixture.target).unwrap()])
                    .unwrap();
            }
            let id = operation.manifest.operation_id.clone();
            drop(operation); // models process abandonment, not a caught error
            assert!(fixture.operations.ensure_no_pending().is_err());
            let before = fs::read(fixture.operations.journal_path(&id).unwrap()).unwrap();
            let plan = fixture.operations.recover_plan(&id).unwrap();
            let after = fs::read(fixture.operations.journal_path(&id).unwrap()).unwrap();
            assert_eq!(before, after);
            assert!(!plan.allowed_directions.is_empty());
        }
    }

    #[test]
    fn recovery_requires_new_direction_bound_grant_and_verifies_before_cleanup() {
        let fixture = Fixture::new();
        let mut operation = fixture.begin();
        stage_and_commit(&mut operation, &fixture.target);
        operation
            .writes_complete(vec![Artifact::capture(&fixture.target).unwrap()])
            .unwrap();
        let id = operation.manifest.operation_id.clone();
        drop(operation);

        let plan = fixture.operations.recover_plan(&id).unwrap();
        let wrong_direction = fixture.fresh_recovery_grant(&plan, RecoveryDirection::RollForward);
        assert!(matches!(
            fixture.operations.recover(
                &fixture.locks,
                &wrong_direction,
                RecoveryDirection::Rollback,
                |_| Ok(()),
                |_| Ok(()),
            ),
            Err(TransactionError::GrantMismatch)
        ));
        let consumed = fixture.fresh_recovery_grant(&plan, RecoveryDirection::Rollback);
        let target = fixture.target.clone();
        let verify_target = fixture.target.clone();
        let expected = fixture.prestate.clone();
        let plan = fixture
            .operations
            .recover(
                &fixture.locks,
                &consumed,
                RecoveryDirection::Rollback,
                move |_| {
                    let temporary = target.with_extension("rollback");
                    fs::write(&temporary, ORIGINAL).unwrap();
                    atomic_publish(&temporary, &target)
                },
                move |_| {
                    let actual = Artifact::capture(&verify_target).unwrap();
                    if actual.digest == expected.entries[0].digest.clone().unwrap() {
                        Ok(())
                    } else {
                        Err(TransactionError::ArtifactChanged)
                    }
                },
            )
            .unwrap();
        assert_eq!(plan.operation.phase, Phase::RolledBack);
        assert_eq!(fs::read(&fixture.target).unwrap(), ORIGINAL);
        assert!(Fixture::recovery_binding(&plan, RecoveryDirection::Rollback).is_err());
        fixture.operations.cleanup_verified(&id).unwrap();
        fixture.operations.cleanup_verified(&id).unwrap();
    }

    #[test]
    fn crash_during_rollback_requires_and_accepts_repeat_recovery() {
        let fixture = Fixture::new();
        let mut operation = fixture.begin();
        stage_and_commit(&mut operation, &fixture.target);
        operation.start_rollback().unwrap();
        let id = operation.manifest.operation_id.clone();
        drop(operation); // rollback was interrupted before restoration completed

        let plan = fixture.operations.recover_plan(&id).unwrap();
        assert_eq!(plan.allowed_directions, vec![RecoveryDirection::Rollback]);
        let grant = fixture.fresh_recovery_grant(&plan, RecoveryDirection::Rollback);
        let target = fixture.target.clone();
        let verify_target = fixture.target.clone();
        let original_digest = fixture.prestate.entries[0].digest.clone().unwrap();
        fixture
            .operations
            .recover(
                &fixture.locks,
                &grant,
                RecoveryDirection::Rollback,
                move |_| {
                    fs::write(&target, ORIGINAL).unwrap();
                    Ok(())
                },
                move |_| {
                    if Artifact::capture(&verify_target).unwrap().digest == original_digest {
                        Ok(())
                    } else {
                        Err(TransactionError::ArtifactChanged)
                    }
                },
            )
            .unwrap();
        fixture.operations.cleanup_verified(&id).unwrap();
        assert_eq!(fs::read(&fixture.target).unwrap(), ORIGINAL);
    }

    #[test]
    fn ordinary_failure_has_explicit_verified_rollback() {
        let fixture = Fixture::new();
        let mut operation = fixture.begin();
        stage_and_commit(&mut operation, &fixture.target);
        let target = fixture.target.clone();
        let digest = fixture.prestate.entries[0].digest.clone().unwrap();
        operation
            .rollback(
                move |_| {
                    fs::write(&target, ORIGINAL).unwrap();
                    Ok(())
                },
                move |_| {
                    if Artifact::capture(&fixture.target).unwrap().digest == digest {
                        Ok(())
                    } else {
                        Err(TransactionError::ArtifactChanged)
                    }
                },
            )
            .unwrap();
        operation.cleanup().unwrap();
    }

    #[test]
    fn journal_prestate_digest_is_recomputed() {
        let fixture = Fixture::new();
        let operation = fixture.begin();
        let id = operation.manifest.operation_id.clone();
        let path = fixture.operations.journal_path(&id).unwrap();
        let mut json: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        json["prestate"]["entries"][0]["path"] =
            serde_json::Value::String("substituted".to_owned());
        write_private_atomic(&path, &serde_json::to_vec(&json).unwrap()).unwrap();
        assert!(matches!(
            fixture.operations.recover_plan(&id),
            Err(TransactionError::InvalidPrestate)
        ));
        assert!(fixture.operations.ensure_no_pending().is_err());
    }

    #[test]
    fn unknown_phase_fails_closed() {
        let fixture = Fixture::new();
        let operation = fixture.begin();
        let id = operation.manifest.operation_id.clone();
        let path = fixture.operations.journal_path(&id).unwrap();
        let mut json: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        json["phase"] = serde_json::Value::String("future-phase".to_owned());
        write_private_atomic(&path, &serde_json::to_vec(&json).unwrap()).unwrap();
        let plan = fixture.operations.recover_plan(&id).unwrap();
        assert_eq!(plan.operation.phase, Phase::Unknown);
        assert!(plan.blocked);
        assert!(plan.allowed_directions.is_empty());
    }

    #[test]
    fn desktop_cli_and_recovery_threads_are_serialized() {
        let root = tempfile::tempdir().unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut threads = Vec::new();
        for role in [LockRole::Desktop, LockRole::Cli, LockRole::Recovery] {
            let path = root.path().join("platform.lock");
            let barrier = Arc::clone(&barrier);
            let active = Arc::clone(&active);
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                let _guard = ProcessLock::new(path, role).acquire().unwrap();
                assert_eq!(active.fetch_add(1, std::sync::atomic::Ordering::SeqCst), 0);
                std::thread::sleep(Duration::from_millis(30));
                active.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
    }

    #[test]
    fn live_lock_file_is_never_treated_as_stale() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("platform.lock");
        let guard = ProcessLock::new(path.clone(), LockRole::Desktop)
            .acquire()
            .unwrap();
        assert!(matches!(
            ProcessLock::new(path.clone(), LockRole::Recovery).try_acquire(),
            Err(TransactionError::LockBusy)
        ));
        let token = guard.owner_token().to_owned();
        drop(guard);
        let next = ProcessLock::new(path.clone(), LockRole::Recovery)
            .acquire()
            .unwrap();
        assert_ne!(next.owner_token(), token);
        assert!(path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_lock_never_truncates_its_target() {
        let root = tempfile::tempdir().unwrap();
        let device = root.path().join("device");
        let locks = device.join("locks");
        fs::create_dir_all(&locks).unwrap();
        let outside = root.path().join("outside");
        fs::write(&outside, b"must survive").unwrap();
        let path = locks.join("platform.lock");
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert!(matches!(
            ProcessLock::new(path, LockRole::Desktop).acquire(),
            Err(TransactionError::InvalidLock)
        ));
        assert_eq!(fs::read(&outside).unwrap(), b"must survive");
        assert_eq!(fs::read_link(locks.join("platform.lock")).unwrap(), outside);
    }

    #[cfg(unix)]
    #[test]
    fn replacing_lock_parent_cannot_split_platform_lock_inodes() {
        let root = tempfile::tempdir().unwrap();
        let device = root.path().join("device");
        let locks = device.join("locks");
        let path = locks.join("platform.lock");
        let first = ProcessLock::new(path.clone(), LockRole::Desktop)
            .acquire()
            .unwrap();
        let old_inode = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&path).unwrap().ino()
        };
        fs::rename(&locks, device.join("locks-old")).unwrap();
        fs::create_dir(&locks).unwrap();
        assert!(matches!(
            ProcessLock::new(path.clone(), LockRole::Recovery).try_acquire(),
            Err(TransactionError::LockBusy)
        ));
        drop(first);
        let _second = ProcessLock::new(path.clone(), LockRole::Recovery)
            .acquire()
            .unwrap();
        use std::os::unix::fs::MetadataExt;
        assert_ne!(fs::metadata(&path).unwrap().ino(), old_inode);
        assert!(device.join("locks-old/platform.lock").is_file());
    }

    #[test]
    fn terminal_cleanup_failure_retries_without_a_recovery_grant() {
        for terminal in [Phase::Verified, Phase::RolledBack] {
            let fixture = Fixture::new();
            let mut operation = fixture.begin();
            match terminal {
                Phase::Verified => {
                    stage_and_commit(&mut operation, &fixture.target);
                    operation
                        .writes_complete(vec![Artifact::capture(&fixture.target).unwrap()])
                        .unwrap();
                    operation.mark_verified().unwrap();
                }
                Phase::RolledBack => {
                    operation.start_rollback().unwrap();
                    operation.finish_rollback(|_| Ok(())).unwrap();
                }
                _ => unreachable!(),
            }
            let id = operation.manifest.operation_id.clone();
            let root = fixture.operations.operation_root(&id);
            // An unknown file makes remove_dir fail after the authenticated
            // terminal marker is durable. The next exclusion pass must resume
            // that exact cleanup rather than demanding an impossible grant.
            fs::write(root.join("cleanup-blocker"), b"transient").unwrap();
            assert!(fixture.operations.ensure_no_pending().is_err());
            assert!(fixture
                .operations
                .cleanup_marker_path(&id)
                .unwrap()
                .is_file());
            let temporary = fixture
                .operations
                .root
                .join(format!("{STATE_TEMP_PREFIX}{}.tmp", random_token()));
            fs::write(&temporary, b"atomic cleanup temporary").unwrap();
            assert_eq!(
                fixture.operations.pending_operations().unwrap()[0].phase,
                terminal
            );
            fs::remove_file(temporary).unwrap();
            fs::remove_file(root.join("cleanup-blocker")).unwrap();
            fixture.operations.ensure_no_pending().unwrap();
            assert!(!root.exists());
            assert!(fixture.operations.pending_operations().unwrap().is_empty());
        }
    }

    #[test]
    fn missing_journal_without_terminal_marker_stays_blocked() {
        let fixture = Fixture::new();
        let operation = fixture.begin();
        let id = operation.manifest.operation_id.clone();
        let root = fixture.operations.operation_root(&id);
        fs::remove_file(fixture.operations.journal_path(&id).unwrap()).unwrap();
        assert!(fixture.operations.ensure_no_pending().is_err());
        assert!(root.exists());
    }

    #[test]
    fn lock_child_process() {
        let Ok(root) = std::env::var("CC_SWITCH_TEST_LOCK_CHILD") else {
            return;
        };
        let root = PathBuf::from(root);
        let _guard = ProcessLock::new(root.join("platform.lock"), LockRole::Cli)
            .acquire()
            .unwrap();
        fs::write(root.join("ready"), b"locked").unwrap();
        std::thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn real_subprocess_lock_competition_and_sigkill_release() {
        let root = tempfile::tempdir().unwrap();
        let executable = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(executable)
            .args([
                "--exact",
                "platform::transaction::tests::lock_child_process",
                "--nocapture",
            ])
            .env("CC_SWITCH_TEST_LOCK_CHILD", root.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !root.path().join("ready").exists() {
            assert!(Instant::now() < deadline, "lock child did not become ready");
            std::thread::sleep(Duration::from_millis(10));
        }
        let path = root.path().join("platform.lock");
        assert!(matches!(
            ProcessLock::new(path.clone(), LockRole::Desktop).try_acquire(),
            Err(TransactionError::LockBusy)
        ));
        child.kill().unwrap(); // real SIGKILL on Unix
        child.wait().unwrap();
        let _guard = ProcessLock::new(path, LockRole::Recovery)
            .acquire()
            .unwrap();
    }

    #[test]
    fn fixed_lock_order_rejects_duplicates() {
        assert!(matches!(
            LockSet::acquire(vec![]),
            Err(TransactionError::InvalidLockOrder)
        ));
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("one.lock");
        assert!(matches!(
            LockSet::acquire(vec![
                ProcessLock::new(path.clone(), LockRole::Desktop),
                ProcessLock::new(path, LockRole::Cli),
            ]),
            Err(TransactionError::InvalidLockOrder)
        ));
    }

    #[test]
    fn staged_artifact_cannot_escape_operation_root() {
        let fixture = Fixture::new();
        let mut operation = fixture.begin();
        operation.start_staging().unwrap();
        let outside = Artifact::capture(&fixture.target).unwrap();
        assert!(matches!(
            operation.record_staging(ArtifactManifest {
                artifacts: vec![outside],
            }),
            Err(TransactionError::ArtifactOutsideOperation)
        ));
    }

    #[test]
    fn time_source_is_not_part_of_journal_digest() {
        let fixture = Fixture::new();
        let operation = fixture.begin();
        let first = operation.manifest.digest().unwrap();
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(first, operation.manifest.digest().unwrap());
        let _ = SystemTime::now();
    }
}
