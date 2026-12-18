//! Offline verification of the committed `platform-release-envelope-v1` tree.
//!
//! The envelope is part of the tree, not a detached synthetic package list. The
//! release proof covers every file below `platform` except `catalog/release.json`.
//! External Git pins remain declarations: infra source snapshots are evidence,
//! never proof that an external Git package was offline-verified.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::fs;
use std::net::Ipv4Addr;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use sha2::{Digest, Sha256};

use crate::skills_core::{
    validate_package_typed, validate_source, CatalogFile, CatalogSource, PackageValidationError,
};

use super::proof::{collect_entries, prove_entries, Entry, ProofError, ALGORITHM};

const RELEASE_SCHEMA: &str = "platform-release-envelope-v1";
const RELEASE_PATH: &str = "catalog/release.json";
const CATALOG_PATH: &str = "catalog/skills.yaml";
const PROVENANCE_PATH: &str = "catalog/provenance.json";
const ALLOWLIST_PATH: &str = "catalog/allowlist.json";
const EXCLUSIONS_PATH: &str = "catalog/exclusions.json";
const OFFLINE_REPORT_PATH: &str = "catalog/offline-report.json";
const GOVERNANCE_MANIFEST_PATH: &str = "governance/governance.json";
pub const GENERATOR_CONTRACT: &str = "platform-generator-v1";
const MAX_ENVELOPE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CATALOG_BYTES: u64 = 1024 * 1024;
const GENERATED_FILES: [&str; 7] = [
    "catalog/allowlist.json",
    "catalog/exclusions.json",
    "catalog/offline-report.json",
    "catalog/provenance.json",
    "catalog/release.json",
    "governance/governance.json",
    "governance/templates/preflight.sh",
];
const REQUIRED_EXCLUSIONS: [&str; 11] = [
    "gemini0-launcher",
    "untracked-business-directories",
    "launchagent",
    "token-launcher",
    "auto-merge",
    "skill-reflect",
    "device-registration",
    "symlink-gitlink-escape",
    "persistent-scheduling",
    "legacy-sync-writer",
    "private-network-config",
];
const PRIVATE_REDACTION: &str = "redact-private-identifiers";
const LEGACY_GENERATOR_TRANSFORMATIONS: [&str; 2] = [
    "remove-legacy-sync-attribution",
    "remove-legacy-sync-remediation",
];

/// Only two transformations are approved: private-identifier redaction (any
/// source; platform/ ships in a public repository) and the legacy generator
/// rewrite, optionally followed by redaction.
fn approved_transformation(destination: &str, transformations: &[String]) -> bool {
    let names: Vec<&str> = transformations.iter().map(String::as_str).collect();
    if names == [PRIVATE_REDACTION] {
        return true;
    }
    destination == "governance/scripts/gen_codex_agents.py"
        && (names == LEGACY_GENERATOR_TRANSFORMATIONS
            || names
                == [
                    LEGACY_GENERATOR_TRANSFORMATIONS[0],
                    LEGACY_GENERATOR_TRANSFORMATIONS[1],
                    PRIVATE_REDACTION,
                ])
}
const FORBIDDEN_NAMES: &[&str] = &[
    "gemini0-launcher",
    ".registered-projects",
    "claude-with-token",
    "auto-merge-low-risk",
    "sync.sh",
    "sync-stats.sh",
    "check_sync_pull_main.py",
    "check_preflight_stage_drift.py",
    "install-launchagent.sh",
    "launchagent.plist",
    "install-upstream-merge-notify.sh",
];

fn valid_git_pin(repo: &str, revision: &str, path: &str) -> bool {
    let source = CatalogSource {
        kind: "git".to_string(),
        repo: Some(repo.to_string()),
        revision: Some(revision.to_string()),
        path: Some(path.to_string()),
    };
    validate_source(&source).is_ok()
}

fn is_public_safe_ipv4(text: &str) -> bool {
    let Ok(address) = text.parse::<Ipv4Addr>() else {
        return true;
    };
    let octets = address.octets();
    address.is_loopback()
        || address.is_unspecified()
        || address.is_multicast()
        || octets[0] == 255
        || matches!(
            (octets[0], octets[1], octets[2]),
            (192, 0, 2) | (198, 51, 100) | (203, 0, 113)
        )
}

fn is_allowed_home_user(user: &str) -> bool {
    matches!(user, "example" | "Shared" | "runner")
}

fn is_allowed_email_domain(domain: &str) -> bool {
    let lower = domain.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "example.com"
            | "example.org"
            | "example.net"
            | "example.invalid"
            | "users.noreply.github.com"
    ) || lower.ends_with(".example.com")
        || lower.ends_with(".example.org")
        || lower.ends_with(".example.net")
        || lower.ends_with(".example.invalid")
        || lower.ends_with(".users.noreply.github.com")
        || lower.ends_with(".example")
        || lower.ends_with(".invalid")
        || lower.ends_with(".test")
}

fn scan_private_identifiers_text(text: &str) -> Result<(), ReleaseError> {
    static IPV4_RE: OnceLock<Regex> = OnceLock::new();
    static SLASH_HOME_RE: OnceLock<Regex> = OnceLock::new();
    static ENCODED_USERS_RE: OnceLock<Regex> = OnceLock::new();
    static EMAIL_RE: OnceLock<Regex> = OnceLock::new();

    let ipv4_re = IPV4_RE.get_or_init(|| Regex::new(r"(?:\d{1,3}\.){3}\d{1,3}").unwrap());
    let slash_home_re =
        SLASH_HOME_RE.get_or_init(|| Regex::new(r"/(?:Users|home)/([A-Za-z0-9._-]+)").unwrap());
    let encoded_users_re =
        ENCODED_USERS_RE.get_or_init(|| Regex::new(r"[-_]Users[-_]([A-Za-z0-9.]+)").unwrap());
    let email_re = EMAIL_RE.get_or_init(|| {
        Regex::new(r"[A-Za-z0-9._%+-]+@([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,})").unwrap()
    });

    let bytes = text.as_bytes();
    for m in ipv4_re.find_iter(text) {
        let prev_bad = m
            .start()
            .checked_sub(1)
            .is_some_and(|i| bytes[i].is_ascii_digit() || bytes[i] == b'.');
        let next_bad = match bytes.get(m.end()) {
            Some(b) if b.is_ascii_digit() => true,
            Some(b'.') => bytes.get(m.end() + 1).is_some_and(u8::is_ascii_digit),
            _ => false,
        };
        if prev_bad || next_bad {
            continue;
        }
        if !is_public_safe_ipv4(m.as_str()) {
            return Err(error(
                ReleaseErrorKind::Unsafe,
                "private_network_address_present",
            ));
        }
    }
    for cap in slash_home_re.captures_iter(text) {
        if let Some(user) = cap.get(1) {
            if !is_allowed_home_user(user.as_str()) {
                return Err(error(ReleaseErrorKind::Unsafe, "private_home_path_present"));
            }
        }
    }
    for cap in encoded_users_re.captures_iter(text) {
        if let Some(user) = cap.get(1) {
            if !is_allowed_home_user(user.as_str()) {
                return Err(error(ReleaseErrorKind::Unsafe, "private_home_path_present"));
            }
        }
    }
    for cap in email_re.captures_iter(text) {
        if let Some(domain) = cap.get(1) {
            if !is_allowed_email_domain(domain.as_str()) {
                return Err(error(ReleaseErrorKind::Unsafe, "private_email_present"));
            }
        }
    }
    Ok(())
}

fn verify_private_identifiers(
    root: &Path,
    actual: &BTreeMap<String, Entry>,
) -> Result<(), ReleaseError> {
    for path in actual.keys() {
        let bytes = read_regular(
            &secure_join(root, path, false)?,
            super::proof::MAX_TOTAL_BYTES,
            "release_path_unavailable",
        )?;
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        scan_private_identifiers_text(text)?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseErrorKind {
    Format,
    Identity,
    Unsafe,
    Unavailable,
    Drift,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseError {
    pub kind: ReleaseErrorKind,
    pub code: &'static str,
}

impl ReleaseError {
    fn new(kind: ReleaseErrorKind, code: &'static str) -> Self {
        Self { kind, code }
    }
}

impl fmt::Display for ReleaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.code)
    }
}

impl std::error::Error for ReleaseError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseEnvelope {
    pub schema: String,
    pub version: String,
    pub digest_algorithm: String,
    pub digest: String,
    pub proof_scope: ProofScope,
    pub proof_file_count: u64,
    pub proof_size: u64,
    pub catalog: CatalogDocument,
    pub governance: GovernanceReference,
    pub infra_source_snapshots: Vec<InfraSourceSnapshot>,
    pub execution_enabled: bool,
    pub provenance: String,
    pub allowlist: String,
    pub exclusions: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProofScope {
    pub root: String,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogDocument {
    pub path: String,
    pub schema: u64,
    pub sha256: String,
    pub size: u64,
    pub skill_count: u64,
    pub self_packages: Vec<SelfPackage>,
    pub git_packages_verified: bool,
    pub not_offline_verified_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelfPackage {
    pub name: String,
    pub path: String,
    pub proof: PackageProof,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceReference {
    pub path: String,
    pub version: String,
    pub generator_contract: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_gitlink: Option<String>,
    pub proof: PackageProof,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InfraSourceSnapshot {
    pub package: String,
    pub revision: String,
    pub path: String,
    pub complete_source_tree: bool,
    pub excluded_source_paths: Vec<String>,
    pub execution_enabled: bool,
    pub proof: PackageProof,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageProof {
    pub algorithm: String,
    pub digest: String,
    pub size: u64,
    pub file_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseReport {
    pub version: String,
    pub digest: String,
    pub self_packages: usize,
    pub git_packages: usize,
    pub git_packages_verified: bool,
    pub not_offline_verified: usize,
    pub external_packages_not_read: usize,
    pub infra_source_snapshots: usize,
    pub provenance_files_checked: usize,
    pub license_conclusion: String,
    pub distribution_clearance: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Allowlist {
    schema: String,
    sources: Vec<AllowlistSource>,
    generated: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AllowlistSource {
    repository: String,
    revision: String,
    include: Vec<String>,
    exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Provenance {
    schema: String,
    version: String,
    source_repositories: Vec<SourceRepository>,
    infra_ancestry: Vec<InfraAncestry>,
    files: Vec<ProvenanceFile>,
    generated_files: Vec<String>,
    license_conclusion: String,
    license_blocker: serde_json::Value,
    distribution_clearance: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceRepository {
    name: String,
    revision: String,
    tree: String,
    parents: Vec<String>,
    notice_paths: Vec<String>,
    license_conclusion: RepositoryLicense,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepositoryLicense {
    spdx: String,
    review_required: bool,
    distribution_clearance: String,
    reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InfraAncestry {
    ancestor: String,
    descendant: String,
    is_ancestor: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProvenanceFile {
    repository: String,
    revision: String,
    source_path: String,
    source_mode: String,
    git_blob: String,
    destination: String,
    size: u64,
    sha256: String,
    executable: bool,
    license: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transformations: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exclusions {
    schema: String,
    exclusions: Vec<Exclusion>,
    infra_source_exclusions: Vec<InfraSourceExclusion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exclusion {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InfraSourceExclusion {
    revision: String,
    source_path: String,
    reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfflineReport {
    schema: String,
    git_packages_verified: bool,
    git_package_count: usize,
    not_offline_verified_count: usize,
    external_packages_not_read_count: usize,
    infra_source_snapshots_only_count: usize,
    packages: Vec<OfflinePackage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfflinePackage {
    name: String,
    repo: String,
    revision: String,
    path: String,
    offline_package_verified: bool,
    reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_snapshot: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GovernanceManifest {
    schema: String,
    version: String,
    generator_contract: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    legacy_gitlink: Option<String>,
    legacy_sync_enabled: bool,
    arbitrary_package_commands: bool,
    generated_preflight: String,
}

/// Verify exactly the committed production format below `root`.
pub fn verify(root: &Path, envelope_path: &Path) -> Result<ReleaseReport, ReleaseError> {
    let verified = verify_content(root, envelope_path)?;
    let envelope = verified.envelope;
    let git_packages = envelope.catalog.not_offline_verified_count as usize;
    Ok(ReleaseReport {
        version: envelope.version,
        digest: envelope.digest,
        self_packages: envelope.catalog.self_packages.len(),
        git_packages,
        git_packages_verified: envelope.catalog.git_packages_verified,
        not_offline_verified: git_packages,
        external_packages_not_read: verified.external_packages_not_read,
        infra_source_snapshots: envelope.infra_source_snapshots.len(),
        provenance_files_checked: verified.provenance_files_checked,
        license_conclusion: "NOASSERTION".to_string(),
        distribution_clearance: "not_granted".to_string(),
    })
}

struct VerifiedContent {
    envelope: ReleaseEnvelope,
    external_packages_not_read: usize,
    provenance_files_checked: usize,
}

pub(crate) fn verify_envelope(
    root: &Path,
    envelope_path: &Path,
) -> Result<ReleaseEnvelope, ReleaseError> {
    Ok(verify_content(root, envelope_path)?.envelope)
}

fn verify_content(root: &Path, envelope_path: &Path) -> Result<VerifiedContent, ReleaseError> {
    validate_directory(root)?;
    let expected_envelope = secure_join(root, RELEASE_PATH, false)?;
    if envelope_path != expected_envelope {
        return Err(error(ReleaseErrorKind::Identity, "envelope_path_mismatch"));
    }
    let envelope_bytes = read_regular(envelope_path, MAX_ENVELOPE_BYTES, "envelope_unavailable")?;
    let envelope: ReleaseEnvelope = serde_json::from_slice(&envelope_bytes)
        .map_err(|_| error(ReleaseErrorKind::Format, "invalid_envelope"))?;
    validate_envelope_identity(&envelope)?;

    let entries = collect_entries(root).map_err(map_proof_error)?;
    let actual = inventory_map(&entries)?;
    let catalog_bytes = read_regular(
        &secure_join(root, CATALOG_PATH, false)?,
        MAX_CATALOG_BYTES,
        "catalog_unavailable",
    )?;
    if envelope.catalog.size != catalog_bytes.len() as u64
        || envelope.catalog.sha256 != hex_sha256(&catalog_bytes)
    {
        return Err(error(ReleaseErrorKind::Drift, "catalog_sha256_mismatch"));
    }
    let catalog_raw = String::from_utf8(catalog_bytes)
        .map_err(|_| error(ReleaseErrorKind::Format, "catalog_not_utf8"))?;
    let catalog = parse_catalog(&catalog_raw)?;
    if envelope.catalog.skill_count != catalog.skills.len() as u64 {
        return Err(error(
            ReleaseErrorKind::Identity,
            "catalog_skill_count_mismatch",
        ));
    }

    let allowlist: Allowlist = read_json(root, ALLOWLIST_PATH)?;
    let sources = verify_allowlist(&allowlist)?;
    let exclusions: Exclusions = read_json(root, EXCLUSIONS_PATH)?;
    verify_exclusions(&exclusions, &actual, &sources)?;
    let provenance: Provenance = read_json(root, PROVENANCE_PATH)?;
    let declared_executables = verify_provenance(root, &provenance, &actual, &sources)?;
    verify_host_modes(&actual, &declared_executables)?;

    let excluded = BTreeSet::from([RELEASE_PATH.to_string()]);
    let release_proof = scoped_proof(&entries, "", &excluded, &declared_executables)?;
    if envelope.digest != release_proof.digest
        || envelope.proof_file_count != release_proof.file_count
        || envelope.proof_size != release_proof.size
    {
        return Err(error(ReleaseErrorKind::Drift, "release_digest_mismatch"));
    }
    if provenance.version != envelope.version {
        return Err(error(
            ReleaseErrorKind::Identity,
            "release_version_mismatch",
        ));
    }

    let git_count = catalog
        .skills
        .iter()
        .filter(|skill| skill.source.kind == "git")
        .count();
    let self_skills: Vec<_> = catalog
        .skills
        .iter()
        .filter(|skill| skill.source.kind == "self")
        .collect();
    if envelope.catalog.git_packages_verified
        || envelope.catalog.not_offline_verified_count != git_count as u64
        || envelope.catalog.self_packages.len() != self_skills.len()
        || (git_count + self_skills.len()) != catalog.skills.len()
    {
        return Err(error(ReleaseErrorKind::Identity, "offline_claim_mismatch"));
    }

    for (package, skill) in envelope.catalog.self_packages.iter().zip(self_skills) {
        let expected_path = format!("catalog/{}", skill.source.path.as_deref().unwrap_or(""));
        if package.name != skill.name || package.path != expected_path {
            return Err(error(ReleaseErrorKind::Identity, "self_package_mismatch"));
        }
        validate_package(root, &package.path, &package.name)?;
        let proof = scoped_proof(
            &entries,
            &package.path,
            &BTreeSet::new(),
            &declared_executables,
        )?;
        verify_proof(&package.proof, &proof, "self_package_proof_mismatch")?;
    }

    let snapshots = verify_snapshots(root, &envelope, &entries, &declared_executables, &sources)?;
    let offline: OfflineReport = read_json(root, OFFLINE_REPORT_PATH)?;
    let external_packages_not_read =
        verify_offline_report(&offline, &catalog, &envelope, &snapshots, git_count)?;

    verify_governance(root, &envelope, &entries, &declared_executables, &sources)?;
    verify_private_identifiers(root, &actual)?;

    Ok(VerifiedContent {
        envelope,
        external_packages_not_read,
        provenance_files_checked: provenance.files.len(),
    })
}

fn validate_envelope_identity(envelope: &ReleaseEnvelope) -> Result<(), ReleaseError> {
    validate_version(&envelope.version)?;
    validate_hex(&envelope.digest, "invalid_release_digest")?;
    if envelope.schema != RELEASE_SCHEMA
        || envelope.digest_algorithm != ALGORITHM
        || envelope.proof_scope.root != "platform"
        || envelope.proof_scope.exclude != [RELEASE_PATH]
        || envelope.execution_enabled
        || envelope.catalog.path != CATALOG_PATH
        || envelope.catalog.schema != 1
        || envelope.provenance != PROVENANCE_PATH
        || envelope.allowlist != ALLOWLIST_PATH
        || envelope.exclusions != EXCLUSIONS_PATH
        || envelope.governance.path != "governance"
        || envelope.governance.version != envelope.version
        || envelope.governance.generator_contract != GENERATOR_CONTRACT
    {
        return Err(error(
            ReleaseErrorKind::Identity,
            "release_identity_mismatch",
        ));
    }
    validate_hex(&envelope.catalog.sha256, "invalid_catalog_digest")?;
    if let Some(gitlink) = &envelope.governance.legacy_gitlink {
        validate_git_revision(gitlink)?;
    }
    validate_proof_declaration(&envelope.governance.proof)?;
    for package in &envelope.catalog.self_packages {
        validate_relative(&package.path)?;
        validate_proof_declaration(&package.proof)?;
    }
    for snapshot in &envelope.infra_source_snapshots {
        validate_relative(&snapshot.path)?;
        validate_git_revision(&snapshot.revision)?;
        validate_proof_declaration(&snapshot.proof)?;
    }
    Ok(())
}

fn inventory_map(entries: &[Entry]) -> Result<BTreeMap<String, Entry>, ReleaseError> {
    let mut actual = BTreeMap::new();
    for entry in entries {
        validate_relative(&entry.path)?;
        if !entry.path.is_ascii() {
            // The frozen production contract is deliberately portable across
            // case-folding and Unicode-normalizing filesystems.
            return Err(error(ReleaseErrorKind::Unsafe, "non_portable_release_path"));
        }
        if actual.insert(entry.path.clone(), entry.clone()).is_some() {
            return Err(error(ReleaseErrorKind::Identity, "duplicate_release_path"));
        }
    }
    Ok(actual)
}

fn parse_catalog(raw: &str) -> Result<CatalogFile, ReleaseError> {
    let document: Value = serde_yaml::from_str(raw)
        .map_err(|_| error(ReleaseErrorKind::Format, "invalid_catalog_yaml"))?;
    fields(&document, &["schema", "skills"])?;
    if document.get("schema").and_then(Value::as_u64) != Some(1) {
        return Err(error(
            ReleaseErrorKind::Format,
            "unsupported_catalog_schema",
        ));
    }
    let entries = document
        .get("skills")
        .and_then(Value::as_sequence)
        .ok_or_else(|| error(ReleaseErrorKind::Format, "invalid_catalog_skills"))?;
    if entries.is_empty() {
        return Err(error(ReleaseErrorKind::Format, "empty_catalog"));
    }
    let catalog =
        CatalogFile::parse(raw).map_err(|_| error(ReleaseErrorKind::Format, "invalid_catalog"))?;
    if catalog.skills.len() != entries.len()
        || catalog
            .skills
            .windows(2)
            .any(|pair| pair[0].name >= pair[1].name)
    {
        return Err(error(
            ReleaseErrorKind::Identity,
            "unsorted_or_duplicate_catalog",
        ));
    }

    let mut folded_names = HashSet::new();
    for (entry, skill) in entries.iter().zip(&catalog.skills) {
        fields(entry, &["name", "recommended", "source"])?;
        if !valid_name(&skill.name) || !folded_names.insert(skill.name.to_ascii_lowercase()) {
            return Err(error(
                ReleaseErrorKind::Identity,
                "invalid_or_duplicate_name",
            ));
        }
        if entry.get("name").and_then(Value::as_str) != Some(skill.name.as_str())
            || entry.get("recommended").and_then(Value::as_bool).is_none()
        {
            return Err(error(ReleaseErrorKind::Format, "invalid_catalog_entry"));
        }
        let source = &skill.source;
        let relative = source.path.as_deref().unwrap_or("");
        validate_relative(relative)?;
        if relative.rsplit('/').next() != Some(skill.name.as_str()) {
            return Err(error(ReleaseErrorKind::Identity, "package_path_identity"));
        }
        match source.kind.as_str() {
            "self" => {
                fields(&entry["source"], &["kind", "path"])?;
                if source.repo.is_some() || source.revision.is_some() {
                    return Err(error(ReleaseErrorKind::Format, "invalid_self_source"));
                }
            }
            "git" => {
                fields(&entry["source"], &["kind", "repo", "revision", "path"])?;
                let repo = source.repo.as_deref().unwrap_or("");
                let revision = source.revision.as_deref().unwrap_or("");
                if !valid_git_pin(repo, revision, relative)
                    || revision == "0000000000000000000000000000000000000000"
                    || entry["source"]["repo"].as_str() != Some(repo)
                    || entry["source"]["revision"].as_str() != Some(revision)
                    || entry["source"]["path"].as_str() != Some(relative)
                {
                    return Err(error(ReleaseErrorKind::Identity, "invalid_git_pin"));
                }
            }
            _ => return Err(error(ReleaseErrorKind::Identity, "unknown_source")),
        }
    }
    Ok(catalog)
}

fn fields(value: &Value, allowed: &[&str]) -> Result<(), ReleaseError> {
    let mapping = value
        .as_mapping()
        .ok_or_else(|| error(ReleaseErrorKind::Format, "invalid_catalog_mapping"))?;
    if mapping
        .keys()
        .any(|key| !key.as_str().is_some_and(|key| allowed.contains(&key)))
    {
        return Err(error(ReleaseErrorKind::Format, "unknown_catalog_field"));
    }
    Ok(())
}

fn verify_allowlist(
    document: &Allowlist,
) -> Result<BTreeMap<(String, String), AllowlistSource>, ReleaseError> {
    if document.schema != "platform-content-allowlist-v1" || document.generated != generated_files()
    {
        return Err(error(ReleaseErrorKind::Identity, "allowlist_schema_drift"));
    }
    let mut result = BTreeMap::new();
    let mut repositories = BTreeSet::new();
    for source in &document.sources {
        validate_git_revision(&source.revision)?;
        if !matches!(
            source.repository.as_str(),
            "cc-switch" | "agent-skills" | "dev-rules" | "infra-skills"
        ) || source.include.is_empty()
        {
            return Err(error(
                ReleaseErrorKind::Identity,
                "invalid_allowlist_source",
            ));
        }
        let key = (source.repository.clone(), source.revision.clone());
        let mut includes = HashSet::new();
        let mut excludes = HashSet::new();
        for path in &source.include {
            validate_relative(path)?;
            if !includes.insert(path) {
                return Err(error(
                    ReleaseErrorKind::Identity,
                    "duplicate_allowlist_path",
                ));
            }
        }
        for path in &source.exclude {
            validate_relative(path)?;
            if !excludes.insert(path)
                || !source
                    .include
                    .iter()
                    .any(|include| path == include || path.starts_with(&format!("{include}/")))
            {
                return Err(error(
                    ReleaseErrorKind::Identity,
                    "invalid_allowlist_exclude",
                ));
            }
        }
        if result.insert(key, source.clone()).is_some() {
            return Err(error(
                ReleaseErrorKind::Identity,
                "duplicate_allowlist_source",
            ));
        }
        repositories.insert(source.repository.as_str());
    }
    if repositories != BTreeSet::from(["cc-switch"])
        && repositories != BTreeSet::from(["agent-skills", "dev-rules", "infra-skills"])
    {
        return Err(error(
            ReleaseErrorKind::Identity,
            "allowlist_source_coverage",
        ));
    }
    Ok(result)
}

fn verify_provenance(
    root: &Path,
    provenance: &Provenance,
    actual: &BTreeMap<String, Entry>,
    sources: &BTreeMap<(String, String), AllowlistSource>,
) -> Result<BTreeMap<String, bool>, ReleaseError> {
    if provenance.schema != "platform-provenance-v1"
        || provenance.generated_files != generated_files()
        || provenance.license_conclusion != "NOASSERTION"
        || !provenance.license_blocker.is_null()
        || provenance.distribution_clearance != "not_granted"
        || provenance.files.is_empty()
    {
        return Err(error(ReleaseErrorKind::Identity, "provenance_schema_drift"));
    }
    let mut declared = generated_executables();
    let mut destinations = BTreeSet::new();
    let mut source_objects = BTreeSet::new();
    for record in &provenance.files {
        validate_relative(&record.destination)?;
        validate_relative(&record.source_path)?;
        validate_git_revision(&record.revision)?;
        validate_git_revision(&record.git_blob)?;
        if record.license != "NOASSERTION"
            || !destinations.insert(record.destination.clone())
            || !source_objects.insert((
                record.repository.clone(),
                record.revision.clone(),
                record.source_path.clone(),
            ))
        {
            return Err(error(ReleaseErrorKind::Identity, "provenance_entry_drift"));
        }
        let entry = actual.get(&record.destination).ok_or_else(|| {
            error(
                ReleaseErrorKind::Unavailable,
                "provenance_destination_missing",
            )
        })?;
        let expected_mode = if record.executable {
            "100755"
        } else {
            "100644"
        };
        if record.source_mode != expected_mode {
            return Err(error(ReleaseErrorKind::Drift, "provenance_mode_mismatch"));
        }
        if record.size != entry.size || record.sha256 != hex_bytes(&entry.content) {
            return Err(error(
                ReleaseErrorKind::Drift,
                "provenance_content_mismatch",
            ));
        }
        let key = (record.repository.clone(), record.revision.clone());
        let source = sources.get(&key).ok_or_else(|| {
            error(
                ReleaseErrorKind::Identity,
                "provenance_source_not_allowlisted",
            )
        })?;
        if !source.include.iter().any(|include| {
            record.source_path == *include || record.source_path.starts_with(&format!("{include}/"))
        }) || source.exclude.iter().any(|exclude| {
            record.source_path == *exclude || record.source_path.starts_with(&format!("{exclude}/"))
        }) {
            return Err(error(
                ReleaseErrorKind::Identity,
                "provenance_source_not_allowlisted",
            ));
        }
        let expected_destination =
            source_destination(&record.repository, &record.revision, &record.source_path);
        if record.destination != expected_destination {
            return Err(error(
                ReleaseErrorKind::Identity,
                "provenance_destination_mismatch",
            ));
        }
        match &record.transformations {
            None => {
                let bytes = read_regular(
                    &secure_join(root, &record.destination, false)?,
                    super::proof::MAX_TOTAL_BYTES,
                    "provenance_unavailable",
                )?;
                if record.git_blob != git_blob_sha1(&bytes) {
                    return Err(error(
                        ReleaseErrorKind::Drift,
                        "provenance_git_blob_mismatch",
                    ));
                }
            }
            Some(transformations)
                if approved_transformation(&record.destination, transformations) => {}
            Some(_) => {
                return Err(error(
                    ReleaseErrorKind::Identity,
                    "unapproved_provenance_transformation",
                ));
            }
        }
        declared.insert(record.destination.clone(), record.executable);
    }
    for ((repository, revision), source) in sources {
        for include in &source.include {
            if !provenance.files.iter().any(|record| {
                (record.repository.as_str(), record.revision.as_str())
                    == (repository.as_str(), revision.as_str())
                    && (record.source_path == *include
                        || record.source_path.starts_with(&format!("{include}/")))
            }) {
                return Err(error(
                    ReleaseErrorKind::Identity,
                    "allowlist_include_coverage",
                ));
            }
        }
    }
    let generated: BTreeSet<String> = generated_files().into_iter().collect();
    let expected: BTreeSet<String> = actual
        .keys()
        .filter(|path| !generated.contains(*path))
        .cloned()
        .collect();
    if destinations != expected {
        return Err(error(
            ReleaseErrorKind::Identity,
            "provenance_coverage_mismatch",
        ));
    }
    verify_source_repositories(provenance, sources)?;
    Ok(declared)
}

fn verify_source_repositories(
    provenance: &Provenance,
    sources: &BTreeMap<(String, String), AllowlistSource>,
) -> Result<(), ReleaseError> {
    let mut seen = BTreeSet::new();
    for repository in &provenance.source_repositories {
        let key = (repository.name.clone(), repository.revision.clone());
        if !sources.contains_key(&key) || !seen.insert(key.clone()) {
            return Err(error(
                ReleaseErrorKind::Identity,
                "source_repository_mismatch",
            ));
        }
        validate_git_revision(&repository.tree)?;
        for parent in &repository.parents {
            validate_git_revision(parent)?;
        }
        let mut notices: Vec<String> = provenance
            .files
            .iter()
            .filter(|record| {
                (record.repository.as_str(), record.revision.as_str())
                    == (key.0.as_str(), key.1.as_str())
            })
            .filter(|record| {
                record.source_path.rsplit('/').next().is_some_and(|name| {
                    matches!(
                        name.to_ascii_uppercase().as_str(),
                        "NOTICE" | "NOTICE.TXT" | "NOTICE.MD"
                    )
                })
            })
            .map(|record| record.source_path.clone())
            .collect();
        notices.sort();
        notices.dedup();
        let license = &repository.license_conclusion;
        if repository.notice_paths != notices
            || license.spdx != "NOASSERTION"
            || !license.review_required
            || license.distribution_clearance != "not_granted"
            || license.reason.trim().is_empty()
        {
            return Err(error(
                ReleaseErrorKind::Identity,
                "repository_license_mismatch",
            ));
        }
    }
    let expected: BTreeSet<(String, String)> = sources.keys().cloned().collect();
    if seen != expected {
        return Err(error(
            ReleaseErrorKind::Identity,
            "source_repository_coverage",
        ));
    }

    let infra: Vec<String> = sources
        .keys()
        .filter(|(repository, _)| repository == "infra-skills")
        .map(|(_, revision)| revision.clone())
        .collect();
    let expected_pairs: BTreeSet<(String, String)> = infra
        .iter()
        .enumerate()
        .flat_map(|(index, left)| {
            infra[index + 1..]
                .iter()
                .map(move |right| (left.clone(), right.clone()))
        })
        .collect();
    let mut actual_pairs = BTreeSet::new();
    for ancestry in &provenance.infra_ancestry {
        let pair = (ancestry.ancestor.clone(), ancestry.descendant.clone());
        if !expected_pairs.contains(&pair) || !actual_pairs.insert(pair) {
            return Err(error(ReleaseErrorKind::Identity, "infra_ancestry_mismatch"));
        }
    }
    if actual_pairs != expected_pairs {
        return Err(error(ReleaseErrorKind::Identity, "infra_ancestry_mismatch"));
    }
    Ok(())
}

fn verify_host_modes(
    actual: &BTreeMap<String, Entry>,
    declared: &BTreeMap<String, bool>,
) -> Result<(), ReleaseError> {
    #[cfg(unix)]
    for (path, entry) in actual {
        let executable = declared
            .get(path)
            .ok_or_else(|| error(ReleaseErrorKind::Identity, "provenance_coverage_mismatch"))?;
        let expected = if *executable { 0o755 } else { 0o644 };
        if entry.unix_mode & 0o777 != expected {
            return Err(error(ReleaseErrorKind::Drift, "provenance_mode_mismatch"));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (actual, declared);
    }
    Ok(())
}

fn verify_exclusions(
    document: &Exclusions,
    actual: &BTreeMap<String, Entry>,
    sources: &BTreeMap<(String, String), AllowlistSource>,
) -> Result<(), ReleaseError> {
    if document.schema != "platform-content-exclusions-v1" {
        return Err(error(ReleaseErrorKind::Identity, "exclusion_schema_drift"));
    }
    let mut ids = HashSet::new();
    let mut patterns = Vec::new();
    for exclusion in &document.exclusions {
        if !ids.insert(exclusion.id.as_str()) {
            return Err(error(
                ReleaseErrorKind::Identity,
                "duplicate_exclusion_policy",
            ));
        }
        match (&exclusion.paths, &exclusion.policy) {
            (Some(paths), None) if !paths.is_empty() => {
                for pattern in paths {
                    if pattern.is_empty() || pattern.contains(['\0', '\\']) {
                        return Err(error(ReleaseErrorKind::Format, "invalid_exclusion_pattern"));
                    }
                    patterns.push(pattern.as_str());
                }
            }
            (None, Some(policy)) if !policy.is_empty() => {}
            _ => return Err(error(ReleaseErrorKind::Format, "invalid_exclusion_entry")),
        }
    }
    if !REQUIRED_EXCLUSIONS.iter().all(|id| ids.contains(id)) {
        return Err(error(
            ReleaseErrorKind::Identity,
            "required_exclusion_missing",
        ));
    }
    for path in actual.keys() {
        let components: HashSet<&str> = path.split('/').collect();
        if FORBIDDEN_NAMES.iter().any(|name| components.contains(name))
            || path
                .split('/')
                .any(|component| component.starts_with("skill-reflect"))
            || path.to_ascii_lowercase().contains("launchagent")
            || patterns
                .iter()
                .any(|pattern| exclusion_match(path, pattern))
        {
            return Err(error(ReleaseErrorKind::Unsafe, "excluded_path_present"));
        }
    }

    let expected: BTreeSet<(String, String)> = sources
        .iter()
        .filter(|((repository, _), _)| repository == "infra-skills")
        .flat_map(|((_, revision), source)| {
            source
                .exclude
                .iter()
                .map(move |path| (revision.clone(), path.clone()))
        })
        .collect();
    let actual_exclusions: BTreeSet<(String, String)> = document
        .infra_source_exclusions
        .iter()
        .map(|record| {
            if record.reason.trim().is_empty() {
                return Err(error(ReleaseErrorKind::Format, "invalid_infra_exclusion"));
            }
            Ok((record.revision.clone(), record.source_path.clone()))
        })
        .collect::<Result<_, ReleaseError>>()?;
    if actual_exclusions.len() != document.infra_source_exclusions.len()
        || actual_exclusions != expected
    {
        return Err(error(
            ReleaseErrorKind::Identity,
            "infra_exclusion_mismatch",
        ));
    }
    Ok(())
}

fn scoped_proof(
    entries: &[Entry],
    prefix: &str,
    exclude: &BTreeSet<String>,
    declared: &BTreeMap<String, bool>,
) -> Result<super::proof::Proof, ReleaseError> {
    let prefix_with_slash = if prefix.is_empty() {
        String::new()
    } else {
        format!("{}/", prefix.trim_end_matches('/'))
    };
    let mut selected = Vec::new();
    for entry in entries {
        if exclude.contains(&entry.path)
            || (!prefix_with_slash.is_empty() && !entry.path.starts_with(&prefix_with_slash))
        {
            continue;
        }
        let mut entry = entry.clone();
        let original = entry.path.clone();
        if !prefix_with_slash.is_empty() {
            entry.path = entry.path[prefix_with_slash.len()..].to_string();
        }
        entry.exec = *declared
            .get(&original)
            .ok_or_else(|| error(ReleaseErrorKind::Identity, "executable_metadata_missing"))?;
        selected.push(entry);
    }
    prove_entries(selected).map_err(map_proof_error)
}

fn verify_snapshots(
    root: &Path,
    envelope: &ReleaseEnvelope,
    entries: &[Entry],
    declared: &BTreeMap<String, bool>,
    sources: &BTreeMap<(String, String), AllowlistSource>,
) -> Result<BTreeMap<(String, String), InfraSourceSnapshot>, ReleaseError> {
    let expected: BTreeSet<(String, String)> = sources
        .iter()
        .filter(|((repository, _), _)| repository == "infra-skills")
        .flat_map(|((_, revision), source)| {
            source
                .include
                .iter()
                .map(move |package| (revision.clone(), package.clone()))
        })
        .collect();
    let mut snapshots = BTreeMap::new();
    for snapshot in &envelope.infra_source_snapshots {
        let key = (snapshot.revision.clone(), snapshot.package.clone());
        if !expected.contains(&key) || snapshots.contains_key(&key) {
            return Err(error(
                ReleaseErrorKind::Identity,
                "unexpected_infra_snapshot",
            ));
        }
        let expected_path = format!(
            "catalog/source-snapshots/infra-skills/{}/{}",
            snapshot.revision, snapshot.package
        );
        if snapshot.path != expected_path || snapshot.execution_enabled {
            return Err(error(ReleaseErrorKind::Identity, "infra_snapshot_identity"));
        }
        let source = &sources[&("infra-skills".to_string(), snapshot.revision.clone())];
        let excluded: Vec<String> = source
            .exclude
            .iter()
            .filter(|path| {
                **path == snapshot.package || path.starts_with(&format!("{}/", snapshot.package))
            })
            .cloned()
            .collect();
        if snapshot.excluded_source_paths != excluded
            || snapshot.complete_source_tree != excluded.is_empty()
        {
            return Err(error(
                ReleaseErrorKind::Identity,
                "infra_snapshot_exclusions",
            ));
        }
        validate_package(root, &snapshot.path, &snapshot.package)?;
        let proof = scoped_proof(entries, &snapshot.path, &BTreeSet::new(), declared)?;
        verify_proof(&snapshot.proof, &proof, "infra_snapshot_proof_mismatch")?;
        snapshots.insert(key, snapshot.clone());
    }
    if snapshots.len() != expected.len() {
        return Err(error(ReleaseErrorKind::Identity, "infra_snapshot_coverage"));
    }
    Ok(snapshots)
}

fn verify_offline_report(
    actual: &OfflineReport,
    catalog: &CatalogFile,
    envelope: &ReleaseEnvelope,
    snapshots: &BTreeMap<(String, String), InfraSourceSnapshot>,
    git_count: usize,
) -> Result<usize, ReleaseError> {
    let mut packages = Vec::new();
    for skill in &catalog.skills {
        if skill.source.kind != "git" {
            continue;
        }
        let source = &skill.source;
        let path = source.path.clone().unwrap_or_default();
        let revision = source.revision.clone().unwrap_or_default();
        let snapshot = snapshots.get(&(revision.clone(), path.clone()));
        packages.push(OfflinePackage {
            name: skill.name.clone(),
            repo: source.repo.clone().unwrap_or_default(),
            revision,
            path,
            offline_package_verified: false,
            reason: if snapshot.is_some() {
                "filtered-or-inert-source-snapshot-only".to_string()
            } else {
                "external-repository-not-read".to_string()
            },
            source_snapshot: snapshot.map(|snapshot| snapshot.path.clone()),
        });
    }
    let not_read = packages
        .iter()
        .filter(|package| package.reason == "external-repository-not-read")
        .count();
    let expected = OfflineReport {
        schema: "platform-offline-verification-v1".to_string(),
        git_packages_verified: false,
        git_package_count: git_count,
        not_offline_verified_count: git_count,
        external_packages_not_read_count: not_read,
        infra_source_snapshots_only_count: envelope.infra_source_snapshots.len(),
        packages,
    };
    if actual != &expected {
        return Err(error(ReleaseErrorKind::Identity, "offline_report_mismatch"));
    }
    Ok(not_read)
}

fn verify_governance(
    root: &Path,
    envelope: &ReleaseEnvelope,
    entries: &[Entry],
    declared: &BTreeMap<String, bool>,
    sources: &BTreeMap<(String, String), AllowlistSource>,
) -> Result<(), ReleaseError> {
    let reference = &envelope.governance;
    let proof = scoped_proof(entries, &reference.path, &BTreeSet::new(), declared)?;
    verify_proof(&reference.proof, &proof, "governance_proof_mismatch")?;
    let manifest: GovernanceManifest = read_json(root, GOVERNANCE_MANIFEST_PATH)?;
    if manifest.schema != "platform-governance-v1"
        || manifest.version != reference.version
        || manifest.generator_contract != reference.generator_contract
        || manifest.legacy_gitlink != reference.legacy_gitlink
        || manifest.legacy_sync_enabled
        || manifest.arbitrary_package_commands
        || manifest.generated_preflight != "templates/preflight.sh"
    {
        return Err(error(
            ReleaseErrorKind::Identity,
            "governance_manifest_mismatch",
        ));
    }
    let dev_rules: Vec<&str> = sources
        .keys()
        .filter(|(repository, _)| repository == "dev-rules")
        .map(|(_, revision)| revision.as_str())
        .collect();
    if !dev_rules.is_empty() {
        if reference.legacy_gitlink.as_deref() != dev_rules.first().copied() || dev_rules.len() != 1
        {
            return Err(error(
                ReleaseErrorKind::Identity,
                "governance_source_mismatch",
            ));
        }
    } else if let Some(gitlink) = &reference.legacy_gitlink {
        validate_git_revision(gitlink)?;
    }
    Ok(())
}

fn verify_proof(
    expected: &PackageProof,
    actual: &super::proof::Proof,
    code: &'static str,
) -> Result<(), ReleaseError> {
    if expected.algorithm != actual.algorithm
        || expected.digest != actual.digest
        || expected.size != actual.size
        || expected.file_count != actual.file_count
    {
        return Err(error(ReleaseErrorKind::Drift, code));
    }
    Ok(())
}

fn validate_proof_declaration(proof: &PackageProof) -> Result<(), ReleaseError> {
    if proof.algorithm != ALGORITHM {
        return Err(error(
            ReleaseErrorKind::Identity,
            "proof_algorithm_mismatch",
        ));
    }
    validate_hex(&proof.digest, "invalid_proof_digest")
}

fn validate_package(root: &Path, path: &str, name: &str) -> Result<(), ReleaseError> {
    let directory = secure_join(root, path, true)?;
    validate_package_typed(&directory, name, true).map_err(|issue| match issue {
        PackageValidationError::Format(_) => error(ReleaseErrorKind::Format, "invalid_package"),
        PackageValidationError::Identity(_) => {
            error(ReleaseErrorKind::Identity, "package_identity")
        }
        PackageValidationError::Unsafe(_) => error(ReleaseErrorKind::Unsafe, "unsafe_package"),
        PackageValidationError::Unavailable(_) => {
            error(ReleaseErrorKind::Unavailable, "package_unavailable")
        }
    })
}

fn generated_files() -> Vec<String> {
    GENERATED_FILES
        .iter()
        .map(|path| path.to_string())
        .collect()
}

fn generated_executables() -> BTreeMap<String, bool> {
    GENERATED_FILES
        .iter()
        .map(|path| {
            (
                path.to_string(),
                *path == "governance/templates/preflight.sh",
            )
        })
        .collect()
}

fn source_destination(repository: &str, revision: &str, source: &str) -> String {
    match repository {
        "cc-switch" => source.to_string(),
        "agent-skills" => format!("catalog/{source}"),
        "dev-rules" => format!("governance/{source}"),
        "infra-skills" => format!("catalog/source-snapshots/infra-skills/{revision}/{source}"),
        _ => String::new(),
    }
}

fn exclusion_match(path: &str, pattern: &str) -> bool {
    wildcard_match(pattern, path)
        || pattern
            .strip_prefix("**/")
            .is_some_and(|pattern| wildcard_match(pattern, path))
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let mut previous = vec![false; text.len() + 1];
    previous[0] = true;
    for token in pattern {
        let mut current = vec![false; text.len() + 1];
        match token {
            '*' => {
                current[0] = previous[0];
                for index in 1..=text.len() {
                    current[index] = previous[index] || current[index - 1];
                }
            }
            '?' => {
                current[1..].copy_from_slice(&previous[..text.len()]);
            }
            literal => {
                for index in 1..=text.len() {
                    current[index] = previous[index - 1] && text[index - 1] == literal;
                }
            }
        }
        previous = current;
    }
    previous[text.len()]
}

fn validate_version(version: &str) -> Result<(), ReleaseError> {
    if version.is_empty()
        || version.len() > 128
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err(error(ReleaseErrorKind::Format, "invalid_release_version"));
    }
    Ok(())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn validate_git_revision(value: &str) -> Result<(), ReleaseError> {
    if value.len() != 40
        || value == "0000000000000000000000000000000000000000"
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(error(ReleaseErrorKind::Format, "invalid_git_revision"));
    }
    Ok(())
}

fn validate_relative(path: &str) -> Result<(), ReleaseError> {
    if path.is_empty()
        || path.len() > 1024
        || path.split('/').count() > 64
        || path.contains(['\\', ':', '\0'])
        || !Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(error(ReleaseErrorKind::Unsafe, "unsafe_relative_path"));
    }
    Ok(())
}

fn validate_directory(root: &Path) -> Result<(), ReleaseError> {
    let metadata = fs::symlink_metadata(root)
        .map_err(|_| error(ReleaseErrorKind::Unavailable, "release_root_unavailable"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(error(ReleaseErrorKind::Unsafe, "unsafe_release_root"));
    }
    Ok(())
}

fn secure_join(root: &Path, relative: &str, directory: bool) -> Result<PathBuf, ReleaseError> {
    validate_relative(relative)?;
    validate_directory(root)?;
    let mut current = root.to_path_buf();
    let components: Vec<_> = relative.split('/').collect();
    for (index, component) in components.iter().enumerate() {
        current.push(component);
        let last = index + 1 == components.len();
        let metadata = fs::symlink_metadata(&current)
            .map_err(|_| error(ReleaseErrorKind::Unavailable, "release_path_unavailable"))?;
        if metadata.file_type().is_symlink() {
            return Err(error(ReleaseErrorKind::Unsafe, "symlink_not_allowed"));
        }
        if last {
            if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
                return Err(error(ReleaseErrorKind::Unsafe, "unexpected_file_type"));
            }
        } else if !metadata.is_dir() {
            return Err(error(ReleaseErrorKind::Unsafe, "unsafe_parent_component"));
        }
    }
    Ok(current)
}

fn read_json<T: for<'de> Deserialize<'de>>(root: &Path, path: &str) -> Result<T, ReleaseError> {
    let bytes = read_regular(
        &secure_join(root, path, false)?,
        MAX_MANIFEST_BYTES,
        "manifest_unavailable",
    )?;
    serde_json::from_slice(&bytes).map_err(|_| error(ReleaseErrorKind::Format, "invalid_manifest"))
}

fn read_regular(path: &Path, maximum: u64, code: &'static str) -> Result<Vec<u8>, ReleaseError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| error(ReleaseErrorKind::Unavailable, code))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(error(ReleaseErrorKind::Unsafe, "expected_regular_file"));
    }
    if metadata.len() > maximum {
        return Err(error(ReleaseErrorKind::Format, "input_too_large"));
    }
    fs::read(path).map_err(|_| error(ReleaseErrorKind::Unavailable, code))
}

fn validate_hex(value: &str, code: &'static str) -> Result<(), ReleaseError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(error(ReleaseErrorKind::Format, code));
    }
    Ok(())
}

fn hex_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Git blob identity is verified offline; no source checkout or Git process is
/// needed. This is SHA-1 solely for Git's existing blob IDs, not a new proof.
fn git_blob_sha1(bytes: &[u8]) -> String {
    let mut data = format!("blob {}\0", bytes.len()).into_bytes();
    data.extend_from_slice(bytes);
    let bit_len = (data.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    let mut state = [
        0x67452301u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    for chunk in data.chunks_exact(64) {
        let mut words = [0u32; 80];
        for (index, word) in words[..16].iter_mut().enumerate() {
            *word = u32::from_be_bytes(chunk[index * 4..index * 4 + 4].try_into().unwrap());
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5a827999),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }
    state.iter().map(|word| format!("{word:08x}")).collect()
}

fn map_proof_error(error: ProofError) -> ReleaseError {
    match error {
        ProofError::Io(_) => self::error(ReleaseErrorKind::Unavailable, "release_unavailable"),
        ProofError::Symlink(_) | ProofError::InvalidPath(_) | ProofError::NonUtf8Path(_) => {
            self::error(ReleaseErrorKind::Unsafe, "unsafe_release_path")
        }
        ProofError::UnsupportedFileType(_) | ProofError::SpecialPermissionBits(_) => {
            self::error(ReleaseErrorKind::Unsafe, "unsafe_release_mode")
        }
        ProofError::LimitExceeded(_) => self::error(ReleaseErrorKind::Unsafe, "release_limit"),
    }
}

fn error(kind: ReleaseErrorKind, code: &'static str) -> ReleaseError {
    ReleaseError::new(kind, code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf()
    }

    fn real_platform() -> PathBuf {
        repository_root().join("platform")
    }

    fn envelope_path(root: &Path) -> PathBuf {
        root.join(RELEASE_PATH)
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

    struct RealFixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
    }

    impl RealFixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("platform");
            copy_tree(&real_platform(), &root);
            Self { _temp: temp, root }
        }

        fn envelope(&self) -> ReleaseEnvelope {
            serde_json::from_slice(&fs::read(envelope_path(&self.root)).unwrap()).unwrap()
        }

        fn save_envelope(&self, envelope: &ReleaseEnvelope) {
            let mut bytes = serde_json::to_vec_pretty(envelope).unwrap();
            bytes.push(b'\n');
            fs::write(envelope_path(&self.root), bytes).unwrap();
        }

        fn reseal(&self) {
            let provenance: Provenance =
                serde_json::from_slice(&fs::read(self.root.join(PROVENANCE_PATH)).unwrap())
                    .unwrap();
            let entries = collect_entries(&self.root).unwrap();
            let mut declared = generated_executables();
            for record in provenance.files {
                declared.insert(record.destination, record.executable);
            }
            let excluded = BTreeSet::from([RELEASE_PATH.to_string()]);
            let proof = scoped_proof(&entries, "", &excluded, &declared).unwrap();
            let mut envelope = self.envelope();
            envelope.digest = proof.digest;
            envelope.proof_file_count = proof.file_count;
            envelope.proof_size = proof.size;
            self.save_envelope(&envelope);
        }

        fn verify(&self) -> Result<ReleaseReport, ReleaseError> {
            verify(&self.root, &envelope_path(&self.root))
        }
    }

    #[test]
    fn verifies_committed_real_platform_content() {
        let root = real_platform();
        let report = verify(&root, &envelope_path(&root)).unwrap();
        assert_eq!(report.version, "2026-12-18-production.4");
        assert_eq!(
            report.digest,
            "c0a924be3a399416af95352dd8cf93d3b408bc4afad98cac1d2bdcef4d74ed33"
        );
        assert_eq!(report.self_packages, 8);
        assert_eq!(report.git_packages, 0);
        assert_eq!(report.not_offline_verified, 0);
        assert_eq!(report.external_packages_not_read, 0);
        assert_eq!(report.infra_source_snapshots, 0);
        assert_eq!(report.provenance_files_checked, 47);
        assert!(!report.git_packages_verified);
        assert_eq!(report.license_conclusion, "NOASSERTION");
        assert_eq!(report.distribution_clearance, "not_granted");
    }

    #[test]
    fn real_catalog_byte_drift_fails_closed() {
        let fixture = RealFixture::new();
        let path = fixture.root.join(CATALOG_PATH);
        let mut bytes = fs::read(&path).unwrap();
        bytes.push(b'\n');
        fs::write(path, bytes).unwrap();
        assert_eq!(
            fixture.verify().unwrap_err().code,
            "catalog_sha256_mismatch"
        );
    }

    #[test]
    fn real_self_proof_and_provenance_drift_fail_closed() {
        let proof = RealFixture::new();
        let mut envelope = proof.envelope();
        envelope.catalog.self_packages[0].proof.digest = "0".repeat(64);
        proof.save_envelope(&envelope);
        assert_eq!(
            proof.verify().unwrap_err().code,
            "self_package_proof_mismatch"
        );

        let provenance = RealFixture::new();
        let path = provenance.root.join(PROVENANCE_PATH);
        let mut document: Provenance = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        document.files[0].git_blob = "1".repeat(40);
        fs::write(&path, serde_json::to_vec_pretty(&document).unwrap()).unwrap();
        assert_eq!(
            provenance.verify().unwrap_err().code,
            "provenance_git_blob_mismatch"
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_executable_mode_drift_fails_closed() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = RealFixture::new();
        fs::set_permissions(
            fixture
                .root
                .join("catalog/git-worktree-submodule/scripts/wtree.py"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert_eq!(
            fixture.verify().unwrap_err().code,
            "provenance_mode_mismatch"
        );
    }

    #[test]
    fn release_version_is_excluded_but_ui_is_unrelated() {
        let fixture = RealFixture::new();
        let before = fixture.envelope().digest;
        let mut changed = fixture.envelope();
        changed.version = "2099-01-01-test.1".to_string();
        changed.governance.version = changed.version.clone();
        fixture.save_envelope(&changed);
        // The root proof still matches; only the provenance version binding rejects it.
        assert_eq!(
            fixture.verify().unwrap_err().code,
            "release_version_mismatch"
        );
        assert_eq!(fixture.envelope().digest, before);

        let fixture = RealFixture::new();
        let ui = fixture.root.parent().unwrap().join("ui");
        fs::create_dir(&ui).unwrap();
        fs::write(ui.join("unrelated.js"), b"ui").unwrap();
        let report = fixture.verify().unwrap();
        assert_eq!(report.digest, before);
    }

    #[test]
    fn deleted_include_and_provenance_resealed_fail_closed() {
        let fixture = RealFixture::new();
        let destination = "governance/docs/agent-guides/high-risk-development.md";
        fs::remove_file(fixture.root.join(destination)).unwrap();
        let path = fixture.root.join(PROVENANCE_PATH);
        let mut provenance: Provenance = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let original_count = provenance.files.len();
        provenance
            .files
            .retain(|record| record.destination != destination);
        assert_eq!(provenance.files.len(), original_count - 1);
        fs::write(&path, serde_json::to_vec_pretty(&provenance).unwrap()).unwrap();
        fixture.reseal();
        assert_eq!(
            fixture.verify().unwrap_err().code,
            "allowlist_include_coverage"
        );
    }

    #[test]
    fn empty_allowlist_include_fails_closed() {
        let fixture = RealFixture::new();
        let path = fixture.root.join(ALLOWLIST_PATH);
        let mut allowlist: Allowlist = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        allowlist.sources[0].include.clear();
        fs::write(&path, serde_json::to_vec_pretty(&allowlist).unwrap()).unwrap();
        fixture.reseal();
        assert_eq!(
            fixture.verify().unwrap_err().code,
            "invalid_allowlist_source"
        );
    }

    #[test]
    fn duplicate_top_level_and_nested_envelope_versions_fail_closed() {
        for nested in [false, true] {
            let fixture = RealFixture::new();
            let path = envelope_path(&fixture.root);
            let text = fs::read_to_string(&path).unwrap();
            let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
            let prefix = if nested { "    " } else { "  " }.to_string() + "\"version\":";
            let matches: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter_map(|(index, line)| line.starts_with(&prefix).then_some(index))
                .collect();
            assert_eq!(matches.len(), 1);
            let duplicate = format!("{},", lines[matches[0]]);
            lines.insert(matches[0], duplicate);
            fs::write(&path, lines.join("\n") + "\n").unwrap();
            assert_eq!(fixture.verify().unwrap_err().code, "invalid_envelope");
        }
    }

    #[test]
    fn normalization_equivalent_release_paths_fail_closed() {
        let entry = |path: &str| Entry {
            path: path.to_string(),
            size: 0,
            content: [0; 32],
            exec: false,
            #[cfg(unix)]
            unix_mode: 0o100644,
        };
        let entries = vec![entry("catalog/caf\u{00e9}"), entry("catalog/cafe\u{0301}")];
        assert_eq!(
            inventory_map(&entries).unwrap_err().code,
            "non_portable_release_path"
        );
    }

    #[test]
    fn legacy_synthetic_envelope_is_not_a_competing_format() {
        let fixture = RealFixture::new();
        fs::write(
            envelope_path(&fixture.root),
            br#"{"version":"1","digest":"0000000000000000000000000000000000000000000000000000000000000000","catalog":{"path":"catalog/skills.yaml","sha256":"0000000000000000000000000000000000000000000000000000000000000000","raw":"schema: 1\nskills: []\n"},"packages":[]}"#,
        )
        .unwrap();
        assert_eq!(fixture.verify().unwrap_err().code, "invalid_envelope");
    }

    #[test]
    fn private_identifier_scan_rejects_private_ipv4_home_paths_and_emails() {
        // Allowed values pass
        scan_private_identifiers_text(
            "docs: 192.0.2.1 198.51.100.42 203.0.113.9 127.0.0.1 0.0.0.0 255.255.255.0 \
             /Users/example/work /Users/Shared/bin /home/runner/repo --Users-example-Codes-- \
             _Users_runner_cache owner@example.com dev@sub.example.org ci@foo.test \
             bot@users.noreply.github.com version=1.2.3.4.5",
        )
        .unwrap();

        // Non-documentation IPv4 rejected
        assert_eq!(
            scan_private_identifiers_text("host = 10.0.0.1")
                .unwrap_err()
                .code,
            "private_network_address_present"
        );
        assert_eq!(
            scan_private_identifiers_text("host = 192.168.1.50")
                .unwrap_err()
                .code,
            "private_network_address_present"
        );

        // Personal home paths rejected (slash and dash/underscore encoded)
        assert_eq!(
            scan_private_identifiers_text("path = /Users/alice/project")
                .unwrap_err()
                .code,
            "private_home_path_present"
        );
        assert_eq!(
            scan_private_identifiers_text("path = /home/alice/project")
                .unwrap_err()
                .code,
            "private_home_path_present"
        );
        assert_eq!(
            scan_private_identifiers_text("session = --Users-alice-Codes-unrelated--")
                .unwrap_err()
                .code,
            "private_home_path_present"
        );
        assert_eq!(
            scan_private_identifiers_text("session = _Users_bob_work")
                .unwrap_err()
                .code,
            "private_home_path_present"
        );

        // Non-example e-mails rejected
        assert_eq!(
            scan_private_identifiers_text("contact alice@corp.com")
                .unwrap_err()
                .code,
            "private_email_present"
        );
    }

    #[test]
    fn verify_rejects_private_identifiers_in_release_tree_even_with_redaction_marker() {
        let cases = [
            ("10.0.0.1", "private_network_address_present"),
            ("/Users/alice/repo", "private_home_path_present"),
            ("/home/alice/repo", "private_home_path_present"),
            ("--Users-alice-Codes--", "private_home_path_present"),
            ("alice@corp.com", "private_email_present"),
        ];
        let target_rel = "catalog/clash-overlay/scripts/merge_clash_config.py";
        for (payload, expected_code) in cases {
            let fixture = RealFixture::new();
            let target_path = fixture.root.join(target_rel);
            let mut text = fs::read_to_string(&target_path).unwrap();
            text.push_str(&format!("\n# {payload}\n"));
            let bytes = text.into_bytes();
            fs::write(&target_path, &bytes).unwrap();

            // Update provenance sha256/size and mark redact-private-identifiers, then reseal.
            let prov_path = fixture.root.join(PROVENANCE_PATH);
            let mut provenance: Provenance =
                serde_json::from_slice(&fs::read(&prov_path).unwrap()).unwrap();
            let record = provenance
                .files
                .iter_mut()
                .find(|r| r.destination == target_rel)
                .unwrap();
            record.size = bytes.len() as u64;
            record.sha256 = hex_sha256(&bytes);
            record.transformations = Some(vec![PRIVATE_REDACTION.to_string()]);
            fs::write(&prov_path, serde_json::to_vec_pretty(&provenance).unwrap()).unwrap();

            // Update snapshot proof in envelope too.
            let entries = collect_entries(&fixture.root).unwrap();
            let mut declared = generated_executables();
            for r in &provenance.files {
                declared.insert(r.destination.clone(), r.executable);
            }
            let mut envelope = fixture.envelope();
            for package in &mut envelope.catalog.self_packages {
                if target_rel.starts_with(&package.path) {
                    let p =
                        scoped_proof(&entries, &package.path, &BTreeSet::new(), &declared).unwrap();
                    package.proof.digest = p.digest;
                    package.proof.size = p.size;
                    package.proof.file_count = p.file_count;
                }
            }
            for snapshot in &mut envelope.infra_source_snapshots {
                if target_rel.starts_with(&snapshot.path) {
                    let p = scoped_proof(&entries, &snapshot.path, &BTreeSet::new(), &declared)
                        .unwrap();
                    snapshot.proof.digest = p.digest;
                    snapshot.proof.size = p.size;
                    snapshot.proof.file_count = p.file_count;
                }
            }
            fixture.save_envelope(&envelope);
            fixture.reseal();

            let err = fixture.verify().unwrap_err();
            assert_eq!(err.code, expected_code, "payload={payload}");
        }
    }
}
