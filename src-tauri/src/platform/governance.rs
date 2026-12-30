//! Project-lock verification for bundled platform governance.
//!
//! A sole project lock binds a consumer repository to a governance version.
//! Missing/conflicting/symlinked locks and version mismatches fail closed.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const PROJECT_LOCK_PATH: &str = ".cc-switch/governance.lock.json";
pub const ALTERNATE_PROJECT_LOCK_PATH: &str = ".cc-switch.governance.lock.json";
const MAX_LOCK_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GovernanceErrorKind {
    Format,
    Conflict,
    Unsafe,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GovernanceError {
    pub kind: GovernanceErrorKind,
    pub code: &'static str,
}

impl fmt::Display for GovernanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.code)
    }
}

impl std::error::Error for GovernanceError {}

/// Bundled `platform/governance/governance.json` manifest.
/// Intentionally omits `deny_unknown_fields` so both minimal `v2` manifests and
/// legacy `v1` manifests with extra fields parse seamlessly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GovernanceManifest {
    #[serde(default)]
    pub schema: Option<String>,
    pub version: String,
}

/// Reviewed consumer project lock at `.cc-switch/governance.lock.json`.
/// Intentionally omits `deny_unknown_fields` so existing consumer repositories
/// with legacy `{version, digest, generator_contract}` locks read and upgrade
/// seamlessly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectLock {
    pub version: String,
}

impl ProjectLock {
    pub fn for_version(version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
        }
    }
}

/// A governance tree verified against the project's sole lock file.
#[derive(Debug, Clone)]
pub struct VerifiedGovernance {
    version: String,
    payload: PathBuf,
}

impl VerifiedGovernance {
    pub fn version(&self) -> &str {
        &self.version
    }

    pub(crate) fn payload(&self) -> &Path {
        &self.payload
    }
}

/// Read and validate `governance.json` from `<platform>/governance`.
pub fn read_bundled_governance(package_root: &Path) -> Result<GovernanceManifest, GovernanceError> {
    validate_directory(package_root, "governance_unavailable")?;
    let bytes = read_regular(
        &package_root.join("governance.json"),
        MAX_LOCK_BYTES,
        "governance_manifest_missing",
    )?;
    let manifest: GovernanceManifest = serde_json::from_slice(&bytes)
        .map_err(|_| error(GovernanceErrorKind::Format, "invalid_governance_manifest"))?;
    if let Some(schema) = manifest.schema.as_deref() {
        if !matches!(schema, "platform-governance-v1" | "platform-governance-v2") {
            return Err(error(
                GovernanceErrorKind::Format,
                "unsupported_governance_schema",
            ));
        }
    }
    validate_version(&manifest.version)?;
    Ok(manifest)
}

/// Verify the sole project lock against the bundled governance manifest.
pub fn verify(
    project_root: &Path,
    package_root: &Path,
) -> Result<VerifiedGovernance, GovernanceError> {
    validate_directory(project_root, "project_unavailable")?;
    let manifest = read_bundled_governance(package_root)?;
    let lock_path = sole_lock(project_root)?;
    let lock_bytes = read_regular(&lock_path, MAX_LOCK_BYTES, "lock_unavailable")?;
    let lock: ProjectLock = serde_json::from_slice(&lock_bytes)
        .map_err(|_| error(GovernanceErrorKind::Format, "invalid_project_lock"))?;
    validate_version(&lock.version)?;

    if lock.version != manifest.version {
        return Err(error(GovernanceErrorKind::Conflict, "version_mismatch"));
    }
    Ok(VerifiedGovernance {
        version: lock.version,
        payload: package_root.to_path_buf(),
    })
}

fn sole_lock(project_root: &Path) -> Result<PathBuf, GovernanceError> {
    let primary = project_root.join(PROJECT_LOCK_PATH);
    let alternate = project_root.join(ALTERNATE_PROJECT_LOCK_PATH);
    let lock_directory = project_root.join(".cc-switch");
    match fs::symlink_metadata(&lock_directory) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => return Err(error(GovernanceErrorKind::Unsafe, "unsafe_lock_parent")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(error(GovernanceErrorKind::Unavailable, "lock_unavailable")),
    }
    let primary_exists = lock_exists(&primary)?;
    let alternate_exists = lock_exists(&alternate)?;
    match (primary_exists, alternate_exists) {
        (true, true) => Err(error(GovernanceErrorKind::Conflict, "conflicting_locks")),
        (true, false) => Ok(primary),
        (false, true) => Ok(alternate),
        (false, false) => Err(error(
            GovernanceErrorKind::Unavailable,
            "project_lock_missing",
        )),
    }
}

fn lock_exists(path: &Path) -> Result<bool, GovernanceError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                Err(error(
                    GovernanceErrorKind::Unsafe,
                    "symlink_lock_not_allowed",
                ))
            } else {
                Ok(true)
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(error(GovernanceErrorKind::Unavailable, "lock_unavailable")),
    }
}

pub(crate) fn validate_version(version: &str) -> Result<(), GovernanceError> {
    if version.is_empty()
        || version.len() > 128
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err(error(
            GovernanceErrorKind::Format,
            "invalid_governance_version",
        ));
    }
    Ok(())
}

fn validate_directory(path: &Path, code: &'static str) -> Result<(), GovernanceError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| error(GovernanceErrorKind::Unavailable, code))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(error(GovernanceErrorKind::Unsafe, "unsafe_root_directory"));
    }
    Ok(())
}

fn read_regular(path: &Path, maximum: u64, code: &'static str) -> Result<Vec<u8>, GovernanceError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| error(GovernanceErrorKind::Unavailable, code))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(error(GovernanceErrorKind::Unsafe, "expected_regular_file"));
    }
    if metadata.len() > maximum {
        return Err(error(GovernanceErrorKind::Format, "input_too_large"));
    }
    fs::read(path).map_err(|_| error(GovernanceErrorKind::Unavailable, code))
}

fn error(kind: GovernanceErrorKind, code: &'static str) -> GovernanceError {
    GovernanceError { kind, code }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn real_platform() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("platform")
    }

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    struct ProjectFixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        lock: ProjectLock,
    }

    impl ProjectFixture {
        fn new(platform: &Path) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("project");
            fs::create_dir(&root).unwrap();
            let manifest = read_bundled_governance(&platform.join("governance")).unwrap();
            let fixture = Self {
                _temp: temp,
                root,
                lock: ProjectLock::for_version(manifest.version),
            };
            fixture.save_lock(PROJECT_LOCK_PATH);
            fixture
        }

        fn save_lock(&self, path: &str) {
            write(
                &self.root.join(path),
                serde_json::to_vec_pretty(&self.lock).unwrap().as_slice(),
            );
        }

        fn verify(&self, platform: &Path) -> Result<VerifiedGovernance, GovernanceError> {
            verify(&self.root, &platform.join("governance"))
        }
    }

    #[test]
    fn verifies_real_and_minimal_v2_governance_with_project_lock() {
        let platform = real_platform();
        let project = ProjectFixture::new(&platform);
        let verified = project.verify(&platform).unwrap();
        assert_eq!(verified.version(), project.lock.version);
        assert_eq!(verified.payload(), platform.join("governance"));

        // Minimal v2 manifest fixture
        let temp = tempfile::tempdir().unwrap();
        let gov = temp.path().join("platform/governance");
        write(
            &gov.join("governance.json"),
            br#"{"schema":"platform-governance-v2","version":"2026-12-30"}"#,
        );
        let v2_project = temp.path().join("repo");
        write(
            &v2_project.join(PROJECT_LOCK_PATH),
            br#"{"version":"2026-12-30"}"#,
        );
        let verified = verify(&v2_project, &gov).unwrap();
        assert_eq!(verified.version(), "2026-12-30");
    }

    #[test]
    fn legacy_locks_with_extra_fields_parse_and_minimal_lock_writes_version_only() {
        let platform = real_platform();
        let manifest = read_bundled_governance(&platform.join("governance")).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        write(
            &project.join(PROJECT_LOCK_PATH),
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": manifest.version,
                "digest": "0".repeat(64),
                "generator_contract": {
                    "id": "platform-generator",
                    "version": "1",
                    "contract_digest": "a".repeat(64),
                }
            }))
            .unwrap()
            .as_slice(),
        );
        let verified = verify(&project, &platform.join("governance")).unwrap();
        assert_eq!(verified.version(), manifest.version);

        let serialized: serde_json::Value =
            serde_json::to_value(ProjectLock::for_version("2026-12-30")).unwrap();
        assert_eq!(serialized, serde_json::json!({ "version": "2026-12-30" }));
    }

    #[test]
    fn missing_dual_and_mismatched_locks_fail_closed() {
        let platform = real_platform();
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        fs::create_dir(&project).unwrap();
        assert_eq!(
            verify(&project, &platform.join("governance"))
                .unwrap_err()
                .code,
            "project_lock_missing"
        );

        let project = ProjectFixture::new(&platform);
        project.save_lock(ALTERNATE_PROJECT_LOCK_PATH);
        assert_eq!(
            project.verify(&platform).unwrap_err().code,
            "conflicting_locks"
        );

        let mut project = ProjectFixture::new(&platform);
        project.lock.version = "2099.01.01".to_string();
        project.save_lock(PROJECT_LOCK_PATH);
        assert_eq!(
            project.verify(&platform).unwrap_err().code,
            "version_mismatch"
        );
    }

    #[cfg(unix)]
    #[test]
    fn lock_parent_and_lock_file_symlinks_fail_closed() {
        let platform = real_platform();
        let project = ProjectFixture::new(&platform);
        fs::rename(
            project.root.join(".cc-switch"),
            project.root.join("actual-lock"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            project.root.join("actual-lock"),
            project.root.join(".cc-switch"),
        )
        .unwrap();
        assert_eq!(
            project.verify(&platform).unwrap_err().code,
            "unsafe_lock_parent"
        );

        let project2 = ProjectFixture::new(&platform);
        let outside = project2.root.join("outside-lock.json");
        fs::rename(project2.root.join(PROJECT_LOCK_PATH), &outside).unwrap();
        std::os::unix::fs::symlink(&outside, project2.root.join(PROJECT_LOCK_PATH)).unwrap();
        assert_eq!(
            project2.verify(&platform).unwrap_err().code,
            "symlink_lock_not_allowed"
        );
    }
}
