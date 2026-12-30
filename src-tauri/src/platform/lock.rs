//! OS-backed cross-process locks for serializing Desktop, CLI, and CloudSync writers.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::device::{create_private_dir_all, random_token};

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("lock I/O failed: {0}")]
    Io(io::ErrorKind),
    #[error("cross-process lock is busy")]
    LockBusy,
    #[error("lock definition is invalid")]
    InvalidLock,
    #[error("lock order contains duplicates")]
    InvalidLockOrder,
}

impl From<io::Error> for LockError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::WouldBlock {
            Self::LockBusy
        } else {
            Self::Io(error.kind())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockRole {
    Desktop,
    Cli,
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
    /// `path` is an explicit device-local lock file. `LockSet` imposes a global
    /// order across multiple locks.
    pub fn new(path: impl Into<PathBuf>, role: LockRole) -> Self {
        Self {
            path: path.into(),
            role,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn acquire(&self) -> Result<LockGuard, LockError> {
        self.acquire_inner(true)
    }

    pub fn try_acquire(&self) -> Result<LockGuard, LockError> {
        self.acquire_inner(false)
    }

    #[cfg(unix)]
    fn acquire_inner(&self, wait: bool) -> Result<LockGuard, LockError> {
        let parent = self.path.parent().ok_or(LockError::InvalidLock)?;
        let name = self.path.file_name().ok_or(LockError::InvalidLock)?;
        let anchored = parent.file_name().and_then(|value| value.to_str()) == Some("locks")
            && name.to_str() == Some("platform.lock");
        let anchor_path = if anchored {
            Some(parent.parent().ok_or(LockError::InvalidLock)?)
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
                let anchor = directory_anchor.as_ref().ok_or(LockError::InvalidLock)?;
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
                    return Err(LockError::InvalidLock)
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
                return Err(LockError::InvalidLock);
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
                    return Err(LockError::LockBusy);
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
            let bytes = serde_json::to_vec(&owner).map_err(|_| LockError::InvalidLock)?;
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
    fn acquire_inner(&self, _wait: bool) -> Result<LockGuard, LockError> {
        Err(LockError::InvalidLock)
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
    #[allow(clippy::unnecessary_cast)]
    let st_dev = stat.st_dev as u64;
    Ok(stat.st_mode & libc::S_IFMT == libc::S_IFREG
        && st_dev == expected.dev()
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

/// Guards acquired in deterministic path order. Duplicates are rejected to
/// avoid self-deadlock.
#[derive(Debug)]
pub struct LockSet {
    guards: Vec<LockGuard>,
}

impl LockSet {
    pub fn acquire(mut locks: Vec<ProcessLock>) -> Result<Self, LockError> {
        if locks.is_empty() {
            return Err(LockError::InvalidLockOrder);
        }
        locks.sort_by(|left, right| left.path.cmp(&right.path));
        for pair in locks.windows(2) {
            if pair[0].path == pair[1].path {
                return Err(LockError::InvalidLockOrder);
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

    pub fn holds_path(&self, path: &Path) -> bool {
        self.guards.iter().any(|guard| guard.path == path)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Instant;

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
                "platform::lock::tests::lock_child_process",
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
            Err(LockError::LockBusy)
        ));
        child.kill().unwrap();
        child.wait().unwrap();
        let _guard = ProcessLock::new(path, LockRole::Desktop).acquire().unwrap();
    }

    #[test]
    fn fixed_lock_order_rejects_duplicates() {
        assert!(matches!(
            LockSet::acquire(vec![]),
            Err(LockError::InvalidLockOrder)
        ));
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("one.lock");
        assert!(matches!(
            LockSet::acquire(vec![
                ProcessLock::new(path.clone(), LockRole::Desktop),
                ProcessLock::new(path, LockRole::Cli),
            ]),
            Err(LockError::InvalidLockOrder)
        ));
    }
}
