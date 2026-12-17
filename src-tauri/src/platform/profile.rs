//! Pure `portable-profile-v1` modeling, validation and deterministic planning.
//!
//! A profile is a portable workset, not a device backup. It deliberately has no
//! Agent selection, local paths, markers, grants, caches, schedules or secrets.
//! Those belong to the target machine. A plan adds only the newly selected Agent
//! targets to a validated profile; apply, approval and recovery live elsewhere.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use url::Url;

pub const PROFILE_SCHEMA: &str = "portable-profile-v1";
pub const PLAN_SCHEMA: &str = "portable-profile-plan-v1";
pub const CONTENT_DIGEST_ALGORITHM: &str = "sha256-tree-v1";

const PROFILE_DIGEST_DOMAIN: &[u8] = b"cc-switch/portable-profile-v1\0";
const PLAN_DIGEST_DOMAIN: &[u8] = b"cc-switch/portable-profile-plan-v1\0";
const AGENT_TOKENS: &[&str] = &[
    "claude",
    "cursor",
    "codex",
    "gemini",
    "grokbuild",
    "opencode",
    "hermes",
    "pi",
    "antigravity",
];

#[derive(Debug, Error)]
pub enum ProfileError {
    #[error("profile schema must be {PROFILE_SCHEMA}")]
    InvalidProfileSchema,
    #[error("plan schema must be {PLAN_SCHEMA}")]
    InvalidPlanSchema,
    #[error("invalid catalog or source repository: {0}")]
    InvalidRepository(String),
    #[error("revision must be a non-zero, full lowercase Git commit SHA: {0}")]
    InvalidRevision(String),
    #[error("digest must be 64 lowercase hexadecimal characters")]
    InvalidDigest,
    #[error("invalid portable skill name: {0}")]
    InvalidName(String),
    #[error("source path must be a canonical portable relative path: {0}")]
    InvalidPath(String),
    #[error("only catalog-managed members can be exported: {name} has {provenance}")]
    UnsupportedProvenance { name: String, provenance: String },
    #[error("catalog-managed member is missing catalog_revision: {0}")]
    MissingCatalogRevision(String),
    #[error("member has no installation source and no frozen source was supplied: {0}")]
    MissingSource(String),
    #[error("frozen catalog does not contain the required member: {0}")]
    MissingFrozenSource(String),
    #[error("frozen catalog is not pinned to the member's catalog identity and revision: {0}")]
    FrozenCatalogMismatch(String),
    #[error("frozen catalog contains duplicate member: {0}")]
    DuplicateFrozenMember(String),
    #[error("multiple frozen catalogs match the member's catalog repo/revision: {0}")]
    AmbiguousFrozenCatalog(String),
    #[error("frozen self source must inherit repo/revision from its frozen catalog: {0}")]
    AmbiguousFrozenSource(String),
    #[error("frozen Git source requires explicit repo and revision: {0}")]
    IncompleteFrozenSource(String),
    #[error("self source must be bound to the member's catalog repo/revision: {0}")]
    SourceCatalogMismatch(String),
    #[error("duplicate profile member: {0}")]
    DuplicateMember(String),
    #[error("profile members must be sorted by name: {0}")]
    UnsortedMembers(String),
    #[error("unknown target Agent token: {0}")]
    InvalidAgent(String),
    #[error("a plan requires at least one explicitly selected Agent target")]
    EmptyTargets,
    #[error("duplicate target Agent: {0}")]
    DuplicateAgent(String),
    #[error("plan targets must be sorted by Agent token: {0}")]
    UnsortedTargets(String),
    #[error("target path must be a non-empty absolute path without NUL: {0}")]
    InvalidTargetPath(String),
    #[error("JSON decoding or encoding failed")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogRef {
    pub repo: String,
    pub revision: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceKind {
    #[serde(rename = "self")]
    Self_,
    #[serde(rename = "git")]
    Git,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillSource {
    pub kind: SourceKind,
    pub repo: String,
    pub revision: String,
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemberProvenance {
    #[serde(rename = "catalog-managed")]
    CatalogManaged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileMember {
    pub name: String,
    pub provenance: MemberProvenance,
    pub source: SkillSource,
    pub catalog_revision: String,
    /// A bare SHA-256 hex digest produced by `sha256-tree-v1`.
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableProfile {
    pub schema: String,
    pub catalog: CatalogRef,
    pub follow_catalog: bool,
    /// Canonical member order is ascending UTF-8 byte order by `name`.
    /// An empty list means an explicitly empty workset; it never means "install
    /// everything from the catalog".
    pub members: Vec<ProfileMember>,
}

/// Portable subset of the existing Skills state. The caller adapts the historical
/// ledger to this DTO and computes `digest` with `sha256-tree-v1`; the legacy
/// `content_hash` is not silently reinterpreted as the new algorithm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillsStateSnapshot {
    pub catalog: CatalogRef,
    pub follow_catalog: bool,
    pub members: Vec<SkillsStateMember>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillsStateMember {
    pub name: String,
    pub provenance: String,
    pub catalog_revision: Option<String>,
    pub digest: String,
    /// New ledgers may retain the installation source. Historical ledgers leave
    /// this absent and must supply a matching frozen catalog to `build_profile`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SkillSource>,
}

/// Explicit, immutable catalog input used only to reconstruct a missing source.
/// It is data supplied by the caller, never the process-global/latest catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenCatalog {
    pub catalog: CatalogRef,
    pub skills: Vec<FrozenCatalogSkill>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenCatalogSkill {
    pub name: String,
    pub source: FrozenSource,
}

/// Source shape used by existing catalogs. `self` inherits repo/revision from the
/// frozen catalog; `git` must carry its own complete repo/revision/path pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenSource {
    pub kind: SourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentTarget {
    pub agent: String,
    /// Target-machine adapter root. It is intentionally confined to local plans
    /// and is never copied into a portable profile.
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortablePlan {
    pub schema: String,
    pub profile: PortableProfile,
    /// Canonical target order is ascending by Agent token.
    pub targets: Vec<AgentTarget>,
}

impl PortableProfile {
    pub fn from_json(raw: &str) -> Result<Self, ProfileError> {
        let profile: Self = serde_json::from_str(raw)?;
        profile.validate()?;
        Ok(profile)
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.schema != PROFILE_SCHEMA {
            return Err(ProfileError::InvalidProfileSchema);
        }
        validate_catalog(&self.catalog)?;
        let mut previous: Option<&str> = None;
        for member in &self.members {
            validate_member(member, &self.catalog)?;
            if let Some(previous_name) = previous {
                if previous_name == member.name {
                    return Err(ProfileError::DuplicateMember(member.name.clone()));
                }
                if previous_name > member.name.as_str() {
                    return Err(ProfileError::UnsortedMembers(member.name.clone()));
                }
            }
            previous = Some(&member.name);
        }
        Ok(())
    }

    /// Minified JSON with stable struct-field and member ordering. Parsing rejects
    /// non-canonical member order rather than silently rewriting a signed artifact.
    pub fn canonical_json(&self) -> Result<String, ProfileError> {
        self.validate()?;
        Ok(serde_json::to_string(self)?)
    }

    pub fn digest(&self) -> Result<String, ProfileError> {
        Ok(domain_digest(
            PROFILE_DIGEST_DOMAIN,
            self.canonical_json()?.as_bytes(),
        ))
    }
}

impl PortablePlan {
    pub fn from_json(raw: &str) -> Result<Self, ProfileError> {
        let plan: Self = serde_json::from_str(raw)?;
        plan.validate()?;
        Ok(plan)
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.schema != PLAN_SCHEMA {
            return Err(ProfileError::InvalidPlanSchema);
        }
        self.profile.validate()?;
        if self.targets.is_empty() {
            return Err(ProfileError::EmptyTargets);
        }
        let mut previous: Option<&str> = None;
        for target in &self.targets {
            validate_target(target)?;
            if let Some(previous_agent) = previous {
                if previous_agent == target.agent {
                    return Err(ProfileError::DuplicateAgent(target.agent.clone()));
                }
                if previous_agent > target.agent.as_str() {
                    return Err(ProfileError::UnsortedTargets(target.agent.clone()));
                }
            }
            previous = Some(&target.agent);
        }
        Ok(())
    }

    pub fn canonical_json(&self) -> Result<String, ProfileError> {
        self.validate()?;
        Ok(serde_json::to_string(self)?)
    }

    pub fn digest(&self) -> Result<String, ProfileError> {
        Ok(domain_digest(
            PLAN_DIGEST_DOMAIN,
            self.canonical_json()?.as_bytes(),
        ))
    }
}

/// Build a canonical portable profile from the portable subset of Skills state.
/// Missing installation sources are reconstructed only from an explicitly passed
/// frozen catalog whose repo equals the state catalog repo and whose revision
/// exactly equals that member's `catalog_revision`.
pub fn build_profile(
    state: &SkillsStateSnapshot,
    frozen_catalog: Option<&FrozenCatalog>,
) -> Result<PortableProfile, ProfileError> {
    build_profile_with_catalogs(state, frozen_catalog.map_or(&[], std::slice::from_ref))
}

/// Reconstruct missing sources from multiple immutable catalogs indexed by the
/// member's exact `(repo, catalog_revision)`. A member with no unique matching
/// catalog fails closed; catalogs are never selected by their order or latest
/// revision. The single-catalog `build_profile` API remains a compatibility
/// wrapper around this function.
pub fn build_profile_with_catalogs(
    state: &SkillsStateSnapshot,
    frozen_catalogs: &[FrozenCatalog],
) -> Result<PortableProfile, ProfileError> {
    validate_catalog(&state.catalog)?;
    let mut members = Vec::with_capacity(state.members.len());
    for member in &state.members {
        validate_name(&member.name)?;
        validate_digest(&member.digest)?;
        if member.provenance != "catalog-managed" {
            return Err(ProfileError::UnsupportedProvenance {
                name: member.name.clone(),
                provenance: member.provenance.clone(),
            });
        }
        let catalog_revision = member
            .catalog_revision
            .as_deref()
            .ok_or_else(|| ProfileError::MissingCatalogRevision(member.name.clone()))?;
        validate_revision(catalog_revision)?;
        let source = match &member.source {
            Some(source) => {
                validate_source(source)?;
                if source.kind == SourceKind::Self_
                    && (source.repo != state.catalog.repo || source.revision != catalog_revision)
                {
                    return Err(ProfileError::SourceCatalogMismatch(member.name.clone()));
                }
                source.clone()
            }
            None => frozen_source_for(member, catalog_revision, state, frozen_catalogs)?,
        };
        members.push(ProfileMember {
            name: member.name.clone(),
            provenance: MemberProvenance::CatalogManaged,
            source,
            catalog_revision: catalog_revision.to_string(),
            digest: member.digest.clone(),
        });
    }
    members.sort_by(|a, b| a.name.cmp(&b.name));
    let profile = PortableProfile {
        schema: PROFILE_SCHEMA.to_string(),
        catalog: state.catalog.clone(),
        follow_catalog: state.follow_catalog,
        members,
    };
    profile.validate()?;
    Ok(profile)
}

/// Construct a deterministic local plan. This performs no path discovery, device
/// detection, filesystem access or writes; callers explicitly supply reselected
/// Agent tokens and the target-machine adapter paths.
pub fn plan_profile(
    profile: &PortableProfile,
    mut targets: Vec<AgentTarget>,
) -> Result<PortablePlan, ProfileError> {
    profile.validate()?;
    targets.sort_by(|a, b| a.agent.cmp(&b.agent));
    let plan = PortablePlan {
        schema: PLAN_SCHEMA.to_string(),
        profile: profile.clone(),
        targets,
    };
    plan.validate()?;
    Ok(plan)
}

fn frozen_source_for(
    member: &SkillsStateMember,
    catalog_revision: &str,
    state: &SkillsStateSnapshot,
    frozen_catalogs: &[FrozenCatalog],
) -> Result<SkillSource, ProfileError> {
    if frozen_catalogs.is_empty() {
        return Err(ProfileError::MissingSource(member.name.clone()));
    }
    let mut catalogs = frozen_catalogs.iter().filter(|catalog| {
        catalog.catalog.repo == state.catalog.repo && catalog.catalog.revision == catalog_revision
    });
    let frozen = catalogs
        .next()
        .ok_or_else(|| ProfileError::FrozenCatalogMismatch(member.name.clone()))?;
    if catalogs.next().is_some() {
        return Err(ProfileError::AmbiguousFrozenCatalog(member.name.clone()));
    }
    validate_catalog(&frozen.catalog)?;
    let mut matches = frozen
        .skills
        .iter()
        .filter(|skill| skill.name == member.name);
    let skill = matches
        .next()
        .ok_or_else(|| ProfileError::MissingFrozenSource(member.name.clone()))?;
    if matches.next().is_some() {
        return Err(ProfileError::DuplicateFrozenMember(member.name.clone()));
    }
    validate_name(&skill.name)?;
    if skill.source.path.is_empty() {
        return Err(ProfileError::InvalidPath(skill.source.path.clone()));
    }
    match skill.source.kind {
        SourceKind::Self_ => {
            if skill.source.repo.is_some() || skill.source.revision.is_some() {
                return Err(ProfileError::AmbiguousFrozenSource(member.name.clone()));
            }
            let source = SkillSource {
                kind: SourceKind::Self_,
                repo: frozen.catalog.repo.clone(),
                revision: frozen.catalog.revision.clone(),
                path: skill.source.path.clone(),
            };
            validate_source(&source)?;
            Ok(source)
        }
        SourceKind::Git => {
            let (Some(repo), Some(revision)) = (&skill.source.repo, &skill.source.revision) else {
                return Err(ProfileError::IncompleteFrozenSource(member.name.clone()));
            };
            let source = SkillSource {
                kind: SourceKind::Git,
                repo: repo.clone(),
                revision: revision.clone(),
                path: skill.source.path.clone(),
            };
            validate_source(&source)?;
            Ok(source)
        }
    }
}

fn validate_member(member: &ProfileMember, catalog: &CatalogRef) -> Result<(), ProfileError> {
    validate_name(&member.name)?;
    validate_revision(&member.catalog_revision)?;
    validate_digest(&member.digest)?;
    validate_source(&member.source)?;
    if member.source.kind == SourceKind::Self_
        && (member.source.repo != catalog.repo || member.source.revision != member.catalog_revision)
    {
        return Err(ProfileError::SourceCatalogMismatch(member.name.clone()));
    }
    Ok(())
}

fn validate_catalog(catalog: &CatalogRef) -> Result<(), ProfileError> {
    validate_repository(&catalog.repo)?;
    validate_revision(&catalog.revision)
}

fn validate_repository(repo: &str) -> Result<(), ProfileError> {
    let invalid = || ProfileError::InvalidRepository(repo.to_string());
    let url = Url::parse(repo).map_err(|_| invalid())?;
    let parts: Vec<_> = url.path().trim_start_matches('/').split('/').collect();
    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || parts.len() != 2
        || !parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
        })
        || parts[1].len() <= 4
        || !parts[1].ends_with(".git")
        || url.as_str() != repo
    {
        return Err(invalid());
    }
    Ok(())
}

fn validate_revision(revision: &str) -> Result<(), ProfileError> {
    if revision.len() != 40
        || !revision
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || revision.bytes().all(|byte| byte == b'0')
    {
        return Err(ProfileError::InvalidRevision(revision.to_string()));
    }
    Ok(())
}

fn validate_digest(digest: &str) -> Result<(), ProfileError> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ProfileError::InvalidDigest);
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<(), ProfileError> {
    if name.is_empty()
        || !name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
    {
        return Err(ProfileError::InvalidName(name.to_string()));
    }
    Ok(())
}

fn validate_source(source: &SkillSource) -> Result<(), ProfileError> {
    validate_repository(&source.repo)?;
    validate_revision(&source.revision)?;
    validate_relative_path(&source.path)
}

fn validate_relative_path(path: &str) -> Result<(), ProfileError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains(['\\', ':', '\0'])
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
        || !path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-/".contains(&byte))
    {
        return Err(ProfileError::InvalidPath(path.to_string()));
    }
    Ok(())
}

fn validate_target(target: &AgentTarget) -> Result<(), ProfileError> {
    if !AGENT_TOKENS.contains(&target.agent.as_str()) {
        return Err(ProfileError::InvalidAgent(target.agent.clone()));
    }
    if !is_absolute_target(&target.path) || target.path.contains('\0') {
        return Err(ProfileError::InvalidTargetPath(target.path.clone()));
    }
    Ok(())
}

fn is_absolute_target(path: &str) -> bool {
    if path.starts_with('/') {
        return true;
    }
    let bytes = path.as_bytes();
    let windows_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    let unc = path.starts_with("\\\\") && path[2..].contains(['\\', '/']);
    windows_drive || unc
}

fn domain_digest(domain: &[u8], canonical_json: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update((canonical_json.len() as u64).to_le_bytes());
    hasher.update(canonical_json);
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const CATALOG_REPO: &str = "https://github.com/youxuanxue/agent-skills.git";
    const SOURCE_REPO: &str = "https://github.com/example/skill-source.git";
    const CATALOG_REV: &str = "1111111111111111111111111111111111111111";
    const MEMBER_REV: &str = "2222222222222222222222222222222222222222";
    const SOURCE_REV: &str = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";
    const DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const DIGEST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn catalog() -> CatalogRef {
        CatalogRef {
            repo: CATALOG_REPO.to_string(),
            revision: CATALOG_REV.to_string(),
        }
    }

    fn git_source() -> SkillSource {
        SkillSource {
            kind: SourceKind::Git,
            repo: SOURCE_REPO.to_string(),
            revision: SOURCE_REV.to_string(),
            path: "skills/alpha".to_string(),
        }
    }

    fn state_member(name: &str, digest: &str) -> SkillsStateMember {
        let mut source = git_source();
        source.path = format!("skills/{name}");
        SkillsStateMember {
            name: name.to_string(),
            provenance: "catalog-managed".to_string(),
            catalog_revision: Some(MEMBER_REV.to_string()),
            digest: digest.to_string(),
            source: Some(source),
        }
    }

    fn state() -> SkillsStateSnapshot {
        SkillsStateSnapshot {
            catalog: catalog(),
            follow_catalog: true,
            members: vec![state_member("alpha", DIGEST_A)],
        }
    }

    fn profile() -> PortableProfile {
        build_profile(&state(), None).unwrap()
    }

    fn target(path: &str) -> AgentTarget {
        AgentTarget {
            agent: "claude".to_string(),
            path: path.to_string(),
        }
    }

    fn frozen_for(member: &SkillsStateMember, revision: &str) -> FrozenCatalog {
        let source = member.source.as_ref().unwrap();
        FrozenCatalog {
            catalog: CatalogRef {
                repo: CATALOG_REPO.to_string(),
                revision: revision.to_string(),
            },
            skills: vec![FrozenCatalogSkill {
                name: member.name.clone(),
                source: FrozenSource {
                    kind: source.kind,
                    repo: Some(source.repo.clone()),
                    revision: Some(source.revision.clone()),
                    path: source.path.clone(),
                },
            }],
        }
    }

    #[test]
    fn valid_profile_roundtrip_is_canonical() {
        let profile = profile();
        let raw = profile.canonical_json().unwrap();
        let parsed = PortableProfile::from_json(&raw).unwrap();
        assert_eq!(parsed, profile);
        assert_eq!(parsed.canonical_json().unwrap(), raw);
        assert_eq!(parsed.digest().unwrap(), profile.digest().unwrap());
        assert!(raw.starts_with("{\"schema\":\"portable-profile-v1\""));
        assert!(raw.contains("\"kind\":\"git\""));
        assert!(raw.contains("\"provenance\":\"catalog-managed\""));
    }

    #[test]
    fn local_draft_is_explicitly_rejected() {
        let mut input = state();
        input.members[0].provenance = "local-draft".to_string();
        assert!(matches!(
            build_profile(&input, None),
            Err(ProfileError::UnsupportedProvenance { .. })
        ));

        let raw = profile()
            .canonical_json()
            .unwrap()
            .replace("catalog-managed", "local-draft");
        assert!(PortableProfile::from_json(&raw).is_err());
    }

    #[test]
    fn unknown_device_secret_and_agent_fields_are_rejected() {
        let base = serde_json::to_value(profile()).unwrap();
        for field in [
            "agents",
            "in_use_agents",
            "marker",
            "device",
            "device_grant",
            "cache",
            "schedule",
            "secret",
            "secrets",
        ] {
            let mut value = base.clone();
            value[field] = json!("forbidden");
            assert!(
                PortableProfile::from_json(&value.to_string()).is_err(),
                "accepted top-level {field}"
            );
        }
        for (pointer, field) in [
            ("/members/0", "agent"),
            ("/members/0", "secret"),
            ("/members/0/source", "device_grant"),
            ("/members/0/source", "cache"),
        ] {
            let mut value = base.clone();
            value.pointer_mut(pointer).unwrap()[field] = json!("forbidden");
            assert!(PortableProfile::from_json(&value.to_string()).is_err());
        }
    }

    #[test]
    fn absolute_and_noncanonical_source_paths_are_rejected() {
        for path in [
            "/tmp/alpha",
            "C:/skills/alpha",
            "C:\\skills\\alpha",
            "../alpha",
            "skills//alpha",
            "skills/./alpha",
            "skills/../alpha",
            "~/skills/alpha",
            "skills\\alpha",
            "",
        ] {
            let mut value = serde_json::to_value(profile()).unwrap();
            value["members"][0]["source"]["path"] = json!(path);
            assert!(
                PortableProfile::from_json(&value.to_string()).is_err(),
                "accepted path {path:?}"
            );
        }
    }

    #[test]
    fn missing_source_requires_exact_frozen_catalog() {
        let mut input = state();
        let installed_member = input.members[0].clone();
        input.members[0].source = None;
        assert!(matches!(
            build_profile(&input, None),
            Err(ProfileError::MissingSource(_))
        ));

        let latest = frozen_for(&installed_member, CATALOG_REV);
        assert!(matches!(
            build_profile(&input, Some(&latest)),
            Err(ProfileError::FrozenCatalogMismatch(_))
        ));

        let frozen = frozen_for(&installed_member, MEMBER_REV);
        let rebuilt = build_profile(&input, Some(&frozen)).unwrap();
        assert_eq!(rebuilt, profile());
        assert_eq!(rebuilt.members[0].source.revision, SOURCE_REV);
        assert_eq!(rebuilt.members[0].catalog_revision, MEMBER_REV);
    }

    #[test]
    fn mixed_revision_frozen_catalogs_are_selected_per_member() {
        let mut input = state();
        let mut beta = state_member("beta", DIGEST_B);
        beta.catalog_revision = Some(CATALOG_REV.to_string());
        input.members.push(beta);
        let installed = input.members.clone();
        for member in &mut input.members {
            member.source = None;
        }
        let alpha_catalog = frozen_for(&installed[0], MEMBER_REV);
        let beta_catalog = frozen_for(&installed[1], CATALOG_REV);

        let rebuilt =
            build_profile_with_catalogs(&input, &[beta_catalog.clone(), alpha_catalog.clone()])
                .unwrap();
        assert_eq!(rebuilt.members[0].name, "alpha");
        assert_eq!(rebuilt.members[0].catalog_revision, MEMBER_REV);
        assert_eq!(rebuilt.members[0].source.path, "skills/alpha");
        assert_eq!(rebuilt.members[1].name, "beta");
        assert_eq!(rebuilt.members[1].catalog_revision, CATALOG_REV);
        assert_eq!(rebuilt.members[1].source.path, "skills/beta");

        let mut ambiguous = input.clone();
        ambiguous.members.pop();
        assert!(matches!(
            build_profile_with_catalogs(
                &ambiguous,
                &[alpha_catalog.clone(), alpha_catalog]
            ),
            Err(ProfileError::AmbiguousFrozenCatalog(name)) if name == "alpha"
        ));
        assert!(matches!(
            build_profile_with_catalogs(&input, &[beta_catalog]),
            Err(ProfileError::FrozenCatalogMismatch(name)) if name == "alpha"
        ));
    }

    #[test]
    fn frozen_self_source_inherits_only_the_frozen_identity() {
        let mut input = state();
        input.members[0].source = None;
        let frozen = FrozenCatalog {
            catalog: CatalogRef {
                repo: CATALOG_REPO.to_string(),
                revision: MEMBER_REV.to_string(),
            },
            skills: vec![FrozenCatalogSkill {
                name: "alpha".to_string(),
                source: FrozenSource {
                    kind: SourceKind::Self_,
                    repo: None,
                    revision: None,
                    path: "packages/alpha".to_string(),
                },
            }],
        };
        let rebuilt = build_profile(&input, Some(&frozen)).unwrap();
        let source = &rebuilt.members[0].source;
        assert_eq!(source.kind, SourceKind::Self_);
        assert_eq!(source.repo, CATALOG_REPO);
        assert_eq!(source.revision, MEMBER_REV);
        assert_ne!(rebuilt.catalog.revision, MEMBER_REV);
    }

    #[test]
    fn duplicate_names_fail_and_input_order_does_not_matter() {
        let mut duplicate = state();
        duplicate.members.push(state_member("alpha", DIGEST_B));
        assert!(matches!(
            build_profile(&duplicate, None),
            Err(ProfileError::DuplicateMember(_))
        ));

        let mut forward = state();
        forward.members.push(state_member("beta", DIGEST_B));
        let mut reverse = forward.clone();
        reverse.members.reverse();
        let a = build_profile(&forward, None).unwrap();
        let b = build_profile(&reverse, None).unwrap();
        assert_eq!(a.members[0].name, "alpha");
        assert_eq!(a.members[1].name, "beta");
        assert_eq!(a.canonical_json().unwrap(), b.canonical_json().unwrap());
        assert_eq!(a.digest().unwrap(), b.digest().unwrap());

        let mut unsorted = a;
        unsorted.members.reverse();
        assert!(matches!(
            unsorted.validate(),
            Err(ProfileError::UnsortedMembers(_))
        ));
    }

    #[test]
    fn source_and_catalog_revisions_are_independent_digest_inputs() {
        let original = profile();
        let mut member_revision = original.clone();
        member_revision.members[0].catalog_revision = CATALOG_REV.to_string();
        assert_ne!(
            original.digest().unwrap(),
            member_revision.digest().unwrap()
        );
        assert_eq!(
            member_revision.members[0].source.revision,
            original.members[0].source.revision
        );

        let mut source_revision = original.clone();
        source_revision.members[0].source.revision = MEMBER_REV.to_string();
        assert_ne!(
            original.digest().unwrap(),
            source_revision.digest().unwrap()
        );
    }

    #[test]
    fn member_digest_change_changes_profile_and_plan_digests() {
        let original = profile();
        let original_plan =
            plan_profile(&original, vec![target("/tmp/home/.claude/skills")]).unwrap();
        let mut changed = original.clone();
        changed.members[0].digest = DIGEST_B.to_string();
        let changed_plan =
            plan_profile(&changed, vec![target("/tmp/home/.claude/skills")]).unwrap();
        assert_ne!(original.digest().unwrap(), changed.digest().unwrap());
        assert_ne!(
            original_plan.digest().unwrap(),
            changed_plan.digest().unwrap()
        );
    }

    #[test]
    fn repeated_plan_is_stable_and_target_path_changes_digest() {
        let profile = profile();
        let targets = vec![
            AgentTarget {
                agent: "codex".to_string(),
                path: "/tmp/home/.codex/skills".to_string(),
            },
            target("/tmp/home/.claude/skills"),
        ];
        let first = plan_profile(&profile, targets.clone()).unwrap();
        let second = plan_profile(&profile, targets.into_iter().rev().collect()).unwrap();
        assert_eq!(first, second);
        assert_eq!(
            first.canonical_json().unwrap(),
            second.canonical_json().unwrap()
        );
        assert_eq!(first.digest().unwrap(), second.digest().unwrap());

        let moved = plan_profile(&profile, vec![target("/tmp/other/.claude/skills")]).unwrap();
        let one_target = plan_profile(&profile, vec![target("/tmp/home/.claude/skills")]).unwrap();
        assert_ne!(one_target.digest().unwrap(), moved.digest().unwrap());
        assert_ne!(one_target.targets[0].path, moved.targets[0].path);
    }

    #[test]
    fn hypothetical_homes_never_leak_into_portable_profile() {
        let home_a = "/tmp/portable-home-a";
        let home_b = "/tmp/portable-home-b";
        let profile_a = profile();
        let profile_b = build_profile(&state(), None).unwrap();
        let raw_a = profile_a.canonical_json().unwrap();
        let raw_b = profile_b.canonical_json().unwrap();
        assert_eq!(raw_a, raw_b);
        assert!(!raw_a.contains(home_a));
        assert!(!raw_a.contains(home_b));
        assert!(!raw_a.contains("in_use_agents"));

        let plan_a = plan_profile(
            &profile_a,
            vec![target(&format!("{home_a}/.claude/skills"))],
        )
        .unwrap();
        let plan_b = plan_profile(
            &profile_b,
            vec![target(&format!("{home_b}/.claude/skills"))],
        )
        .unwrap();
        assert_ne!(plan_a.digest().unwrap(), plan_b.digest().unwrap());
        assert_eq!(plan_a.profile, plan_b.profile);
    }

    #[test]
    fn empty_members_mean_empty_workset_not_whole_catalog() {
        let mut input = state();
        input.members.clear();
        let empty = build_profile(&input, None).unwrap();
        assert!(empty.members.is_empty());
        let raw = empty.canonical_json().unwrap();
        assert!(raw.contains("\"members\":[]"));
        assert_eq!(PortableProfile::from_json(&raw).unwrap(), empty);
        let plan = plan_profile(&empty, vec![target("/tmp/home/.claude/skills")]).unwrap();
        assert!(plan.profile.members.is_empty());
        assert_eq!(plan.targets.len(), 1);
    }

    #[test]
    fn malformed_pins_and_plan_fields_fail_closed() {
        for revision in ["main", "", &SOURCE_REV.to_uppercase(), &"0".repeat(40)] {
            let mut value = serde_json::to_value(profile()).unwrap();
            value["members"][0]["source"]["revision"] = json!(revision);
            assert!(PortableProfile::from_json(&value.to_string()).is_err());
        }

        assert!(matches!(
            plan_profile(&profile(), Vec::new()),
            Err(ProfileError::EmptyTargets)
        ));
        assert!(matches!(
            plan_profile(&profile(), vec![target("relative/skills")]),
            Err(ProfileError::InvalidTargetPath(_))
        ));
        assert!(matches!(
            plan_profile(
                &profile(),
                vec![AgentTarget {
                    agent: "claude-cursor".to_string(),
                    path: "/tmp/skills".to_string(),
                }]
            ),
            Err(ProfileError::InvalidAgent(_))
        ));

        let mut value =
            serde_json::to_value(plan_profile(&profile(), vec![target("/tmp/skills")]).unwrap())
                .unwrap();
        value["device_grant"] = json!("forbidden");
        assert!(PortablePlan::from_json(&value.to_string()).is_err());
    }

    #[test]
    fn profile_and_plan_digests_have_distinct_domains() {
        let profile = profile();
        let plan = plan_profile(&profile, vec![target("/tmp/skills")]).unwrap();
        assert_ne!(profile.digest().unwrap(), plan.digest().unwrap());

        // Pin the canonical digest so unrelated refactors cannot silently change
        // the wire identity. The expected value covers the complete fixture.
        assert_eq!(
            profile.digest().unwrap(),
            "ce03555def99fb0fe9c41760fd9bac4d5f6141dd7e945ad0c8822d2c6c46d8ee"
        );
    }

    #[test]
    fn serialized_source_kind_is_exactly_self() {
        let source = SkillSource {
            kind: SourceKind::Self_,
            repo: CATALOG_REPO.to_string(),
            revision: MEMBER_REV.to_string(),
            path: "alpha".to_string(),
        };
        let value = serde_json::to_value(source).unwrap();
        assert_eq!(value["kind"], Value::String("self".to_string()));
    }
}
