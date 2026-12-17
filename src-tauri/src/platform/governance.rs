//! Project-lock verification for real `platform-governance-v1` content.
//!
//! The release envelope authenticates the complete governance tree. A sole,
//! reviewed project lock then binds that tree to version, digest, generator and
//! the legacy gitlink. Missing/conflicting locks and every identity mismatch fail
//! closed; no latest-version discovery or package command execution exists here.

use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::release::{self, ReleaseError, ReleaseErrorKind};

pub const PROJECT_LOCK_PATH: &str = ".cc-switch/governance.lock.json";
pub const ALTERNATE_PROJECT_LOCK_PATH: &str = ".cc-switch.governance.lock.json";
pub const GOVERNANCE_MANIFEST: &str = "governance.json";
/// Retained as a wire constant for the pre-production project projection. Real
/// governance verification returns the package root, not a synthetic `payload`.
pub const GOVERNANCE_PAYLOAD: &str = "payload";
pub const RELEASE_GENERATOR_CONTRACT: &str = "platform-generator-v1";

pub const GENERATOR_ID: &str = "platform-generator";
pub const GENERATOR_VERSION: &str = "1";
pub const GENERATOR_CONTRACT_DIGEST: &str =
    "b66d675f7a976fd1e88e0f61ac57f7c15e9c8d716ee6bdc5ce5cfc917648fde0";
#[cfg(test)]
const GENERATOR_CONTRACT_TEXT: &str =
    "platform-generator-v1\nsource=governance\ncommands=none\nlegacy_sync=false\n";
const MAX_LOCK_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GovernanceErrorKind {
    Format,
    Conflict,
    Identity,
    Unsafe,
    Unavailable,
    Drift,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeneratorContract {
    pub id: String,
    pub version: String,
    pub contract_digest: String,
}

pub fn builtin_generator_contract() -> GeneratorContract {
    GeneratorContract {
        id: GENERATOR_ID.to_string(),
        version: GENERATOR_VERSION.to_string(),
        contract_digest: GENERATOR_CONTRACT_DIGEST.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyGitlink {
    /// Project-local path of the pre-migration writer; never a machine HOME.
    pub path: String,
    pub revision: String,
}

/// Reviewed project trust root. The envelope uses the compact release generator
/// token and bare gitlink SHA; this lock retains the local path and full contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectLock {
    pub version: String,
    pub digest: String,
    pub generator_contract: GeneratorContract,
    pub legacy_gitlink: LegacyGitlink,
}

/// Kept source-compatible for the separate project-projection module. It is not
/// accepted as an alternative real governance manifest by this consumer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceManifest {
    pub version: String,
    pub digest: String,
    pub generator_contract: GeneratorContract,
}

/// A governance tree verified through the real release envelope and project lock.
#[derive(Debug, Clone)]
pub struct VerifiedGovernance {
    version: String,
    digest: String,
    generator_contract: GeneratorContract,
    legacy_gitlink: LegacyGitlink,
    payload: PathBuf,
}

impl VerifiedGovernance {
    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn generator_contract(&self) -> &GeneratorContract {
        &self.generator_contract
    }

    pub fn legacy_gitlink(&self) -> &LegacyGitlink {
        &self.legacy_gitlink
    }

    pub(crate) fn payload(&self) -> &Path {
        &self.payload
    }
}

/// Verify the sole project lock and the exact real governance package it names.
/// `package_root` is `<platform>/governance`; its sibling release envelope is
/// mandatory and is fully verified before any governance identity is returned.
pub fn verify(
    project_root: &Path,
    package_root: &Path,
) -> Result<VerifiedGovernance, GovernanceError> {
    validate_directory(project_root, "project_unavailable")?;
    validate_directory(package_root, "governance_unavailable")?;
    let lock_path = sole_lock(project_root)?;
    let lock_bytes = read_regular(&lock_path, MAX_LOCK_BYTES, "lock_unavailable")?;
    let lock: ProjectLock = serde_json::from_slice(&lock_bytes)
        .map_err(|_| error(GovernanceErrorKind::Format, "invalid_project_lock"))?;
    validate_lock(&lock)?;

    let platform_root = package_root
        .parent()
        .ok_or_else(|| error(GovernanceErrorKind::Unavailable, "release_envelope_missing"))?;
    let envelope_path = platform_root.join("catalog/release.json");
    let envelope =
        release::verify_envelope(platform_root, &envelope_path).map_err(map_release_error)?;
    let reference = envelope.governance;
    if package_root != platform_root.join(&reference.path) {
        return Err(error(
            GovernanceErrorKind::Identity,
            "governance_path_mismatch",
        ));
    }
    if lock.version != reference.version {
        return Err(error(GovernanceErrorKind::Conflict, "version_mismatch"));
    }
    if lock.digest != reference.proof.digest {
        return Err(error(GovernanceErrorKind::Conflict, "digest_mismatch"));
    }
    if reference.generator_contract != RELEASE_GENERATOR_CONTRACT {
        return Err(error(
            GovernanceErrorKind::Conflict,
            "generator_contract_mismatch",
        ));
    }
    if lock.legacy_gitlink.revision != reference.legacy_gitlink {
        return Err(error(
            GovernanceErrorKind::Conflict,
            "legacy_gitlink_mismatch",
        ));
    }

    Ok(VerifiedGovernance {
        version: lock.version,
        digest: lock.digest,
        generator_contract: lock.generator_contract,
        legacy_gitlink: lock.legacy_gitlink,
        payload: package_root.to_path_buf(),
    })
}

fn map_release_error(error: ReleaseError) -> GovernanceError {
    let kind = match error.kind {
        ReleaseErrorKind::Format => GovernanceErrorKind::Format,
        ReleaseErrorKind::Identity => GovernanceErrorKind::Identity,
        ReleaseErrorKind::Unsafe => GovernanceErrorKind::Unsafe,
        ReleaseErrorKind::Unavailable => GovernanceErrorKind::Unavailable,
        ReleaseErrorKind::Drift => GovernanceErrorKind::Drift,
    };
    GovernanceError {
        kind,
        code: error.code,
    }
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

fn validate_lock(lock: &ProjectLock) -> Result<(), GovernanceError> {
    if lock.version.is_empty()
        || lock.version.len() > 128
        || !lock
            .version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err(error(
            GovernanceErrorKind::Format,
            "invalid_governance_version",
        ));
    }
    validate_hex(&lock.digest, "invalid_governance_digest")?;
    if lock.generator_contract != builtin_generator_contract() {
        return Err(error(
            GovernanceErrorKind::Identity,
            "generator_contract_mismatch",
        ));
    }
    let gitlink = &lock.legacy_gitlink;
    if gitlink.path.is_empty()
        || gitlink.path.len() > 1024
        || Path::new(&gitlink.path).is_absolute()
        || gitlink.path.contains(['\\', ':', '\0'])
        || !Path::new(&gitlink.path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        || gitlink
            .path
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(error(GovernanceErrorKind::Unsafe, "unsafe_legacy_gitlink"));
    }
    if gitlink.revision.len() != 40
        || !gitlink
            .revision
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || gitlink.revision == "0000000000000000000000000000000000000000"
    {
        return Err(error(GovernanceErrorKind::Format, "invalid_legacy_gitlink"));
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

fn validate_hex(value: &str, code: &'static str) -> Result<(), GovernanceError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(error(GovernanceErrorKind::Format, code));
    }
    Ok(())
}

fn error(kind: GovernanceErrorKind, code: &'static str) -> GovernanceError {
    GovernanceError { kind, code }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::release::ReleaseEnvelope;
    use sha2::{Digest, Sha256};

    fn real_platform() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("platform")
    }

    fn real_envelope(root: &Path) -> ReleaseEnvelope {
        serde_json::from_slice(&fs::read(root.join("catalog/release.json")).unwrap()).unwrap()
    }

    fn lock(root: &Path) -> ProjectLock {
        let envelope = real_envelope(root);
        ProjectLock {
            version: envelope.governance.version,
            digest: envelope.governance.proof.digest,
            generator_contract: builtin_generator_contract(),
            legacy_gitlink: LegacyGitlink {
                path: "vendor/dev-rules".to_string(),
                revision: envelope.governance.legacy_gitlink,
            },
        }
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
            let fixture = Self {
                _temp: temp,
                root,
                lock: lock(platform),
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

    fn copy_tree(source: &Path, target: &Path) {
        let metadata = fs::symlink_metadata(source).unwrap();
        assert!(!metadata.file_type().is_symlink());
        if metadata.is_dir() {
            fs::create_dir(target).unwrap();
            for child in fs::read_dir(source).unwrap() {
                let child = child.unwrap();
                copy_tree(&child.path(), &target.join(child.file_name()));
            }
        } else {
            fs::copy(source, target).unwrap();
            fs::set_permissions(target, metadata.permissions()).unwrap();
        }
    }

    #[test]
    fn verifies_real_governance_with_reviewed_project_lock() {
        let platform = real_platform();
        let project = ProjectFixture::new(&platform);
        let verified = project.verify(&platform).unwrap();
        assert_eq!(verified.version(), "2026-12-16-production.1");
        assert_eq!(verified.digest(), project.lock.digest);
        assert_eq!(verified.legacy_gitlink().path, "vendor/dev-rules");
        assert_eq!(verified.payload(), platform.join("governance"));
    }

    #[test]
    fn missing_and_dual_locks_fail_closed() {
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
    }

    #[test]
    fn lock_identity_mismatches_fail_closed() {
        let platform = real_platform();

        let mut project = ProjectFixture::new(&platform);
        project.lock.digest = "0".repeat(64);
        project.save_lock(PROJECT_LOCK_PATH);
        assert_eq!(
            project.verify(&platform).unwrap_err().code,
            "digest_mismatch"
        );

        let mut project = ProjectFixture::new(&platform);
        project.lock.version = "2099.01.01".to_string();
        project.save_lock(PROJECT_LOCK_PATH);
        assert_eq!(
            project.verify(&platform).unwrap_err().code,
            "version_mismatch"
        );

        let mut project = ProjectFixture::new(&platform);
        project.lock.generator_contract.version = "2".to_string();
        project.save_lock(PROJECT_LOCK_PATH);
        assert_eq!(
            project.verify(&platform).unwrap_err().code,
            "generator_contract_mismatch"
        );

        let mut project = ProjectFixture::new(&platform);
        project.lock.legacy_gitlink.revision = "1".repeat(40);
        project.save_lock(PROJECT_LOCK_PATH);
        assert_eq!(
            project.verify(&platform).unwrap_err().code,
            "legacy_gitlink_mismatch"
        );
    }

    #[test]
    fn real_governance_proof_drift_is_not_hidden_by_a_matching_lock() {
        let temp = tempfile::tempdir().unwrap();
        let platform = temp.path().join("platform");
        copy_tree(&real_platform(), &platform);
        let project = ProjectFixture::new(&platform);
        let path = platform.join("catalog/release.json");
        let mut envelope = real_envelope(&platform);
        envelope.governance.proof.digest = "0".repeat(64);
        fs::write(&path, serde_json::to_vec_pretty(&envelope).unwrap()).unwrap();
        assert_eq!(
            project.verify(&platform).unwrap_err().code,
            "governance_proof_mismatch"
        );
    }

    #[test]
    fn lock_has_no_machine_paths_and_denies_unknown_fields() {
        let platform = real_platform();
        let mut project = ProjectFixture::new(&platform);
        project.lock.legacy_gitlink.path = "/Users/example/project".to_string();
        project.save_lock(PROJECT_LOCK_PATH);
        assert_eq!(
            project.verify(&platform).unwrap_err().code,
            "unsafe_legacy_gitlink"
        );

        let project = ProjectFixture::new(&platform);
        let path = project.root.join(PROJECT_LOCK_PATH);
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        value["cache"] = serde_json::json!("/Users/example/.cache");
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(
            project.verify(&platform).unwrap_err().code,
            "invalid_project_lock"
        );
    }

    #[test]
    fn generator_contract_digest_is_pinned() {
        assert_eq!(
            GENERATOR_CONTRACT_DIGEST,
            format!("{:x}", Sha256::digest(GENERATOR_CONTRACT_TEXT.as_bytes()))
        );
        assert_eq!(
            format!("{}-v{}", GENERATOR_ID, GENERATOR_VERSION),
            RELEASE_GENERATOR_CONTRACT
        );
    }

    #[cfg(unix)]
    #[test]
    fn lock_parent_symlink_fails_closed() {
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
    }
}
