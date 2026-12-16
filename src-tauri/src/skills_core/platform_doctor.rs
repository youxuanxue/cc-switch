//! Offline prototype: check one explicit catalog, not the installed working set.
//! Never call load_catalog (Git HEAD fallback), resolve, or Database::init here.
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_yaml::Value;

use super::{agent::sanitize_skill_name, catalog::CatalogFile, git_source};
use crate::error::AppError;

#[derive(Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Approval {
    None,
    ExplicitScope,
    ConfirmOnce,
    ManualPlan,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Risk {
    R0,
    R1,
    R2,
    R3,
}

// No command, args, credentials or execution switch is accepted from the catalog.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Capability {
    capability_id: String,
    minimum_risk: Risk,
    approval: Approval,
}

#[derive(Serialize)]
struct Preview {
    #[serde(flatten)]
    declaration: Capability,
    executable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    sample: Option<serde_json::Value>,
}

impl Capability {
    fn preview(self, skill: &str) -> Result<Preview, Issue> {
        let floor = match (skill, self.capability_id.as_str()) {
            ("host-clean", "host-clean.doctor") => Risk::R0,
            ("host-clean", "host-clean.apply") => Risk::R3,
            _ => return Err(Issue::Blocked("unknown_capability")),
        };
        let approval = match self.minimum_risk {
            Risk::R0 => Approval::None,
            Risk::R1 => Approval::ExplicitScope,
            Risk::R2 => Approval::ConfirmOnce,
            Risk::R3 => Approval::ManualPlan,
        };
        if self.minimum_risk < floor || self.approval < approval {
            return Err(Issue::Blocked("policy_downgrade"));
        }
        // This is illustrative data, never an observation about this machine.
        let sample = (self.minimum_risk == Risk::R0 && self.approval == Approval::None)
            .then(|| json!({"source":"fixture", "stale_cache_count":2}));
        Ok(Preview {
            declaration: self,
            executable: false,
            sample,
        })
    }
}

// Static reason codes only: YAML errors can contain input values, paths and credentials.
enum Issue {
    Invalid(&'static str),
    Blocked(&'static str),
    Unavailable(&'static str),
}

fn fields(value: &Value, allowed: &[&str]) -> Result<(), Issue> {
    let map = value
        .as_mapping()
        .ok_or(Issue::Invalid("invalid_catalog"))?;
    if map
        .keys()
        .any(|key| !key.as_str().is_some_and(|k| allowed.contains(&k)))
    {
        return Err(Issue::Invalid("unknown_field"));
    }
    Ok(())
}

fn inspect(path: &Path) -> Result<serde_json::Value, Issue> {
    let meta = path
        .symlink_metadata()
        .map_err(|_| Issue::Unavailable("catalog_unavailable"))?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return Err(Issue::Invalid("invalid_catalog_file"));
    }
    let raw = fs::read_to_string(path).map_err(|_| Issue::Unavailable("catalog_unavailable"))?;
    let doc: Value = serde_yaml::from_str(&raw).map_err(|_| Issue::Invalid("invalid_yaml"))?;
    let schema = match doc.get("schema").map(Value::as_u64) {
        None => 0, // legacy repo/revision fixtures
        Some(Some(v @ (1 | 2))) => v,
        _ => return Err(Issue::Invalid("unsupported_schema")),
    };
    if schema == 0 {
        fields(&doc, &["repo", "revision", "skills"])?;
    } else {
        // Only the schema-less legacy format carries repo/revision overrides.
        fields(&doc, &["schema", "skills"])?;
    }
    let entries = doc
        .get("skills")
        .and_then(Value::as_sequence)
        .ok_or(Issue::Invalid("invalid_skills"))?;
    if entries.is_empty() {
        return Err(Issue::Invalid("empty_catalog"));
    }
    let mut capabilities = Vec::new();
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    let mut git_pins = 0;
    // Reuse the runtime wire model; the additional checks only apply to this explicit preview.
    let catalog = CatalogFile::parse(&raw).map_err(|_| Issue::Invalid("invalid_catalog"))?;
    if schema != 0
        && catalog
            .skills
            .windows(2)
            .any(|pair| pair[0].name > pair[1].name)
    {
        return Err(Issue::Blocked("unsorted_skills"));
    }
    for (entry, skill) in entries.iter().zip(&catalog.skills) {
        if schema == 2 {
            fields(entry, &["name", "recommended", "source", "capabilities"])?;
        } else {
            fields(entry, &["name", "recommended", "source"])?;
        }
        let name = &skill.name;
        if sanitize_skill_name(name).as_ref().ok() != Some(name)
            || !names.insert(name.to_ascii_lowercase())
        {
            return Err(Issue::Blocked("invalid_or_duplicate_name"));
        }
        let source = &skill.source;
        let relative = source.path.as_deref().unwrap_or(name);
        if schema != 0 {
            if entry.get("recommended").and_then(Value::as_bool).is_none()
                || entry["source"]
                    .get("path")
                    .and_then(Value::as_str)
                    .is_none()
                || entry.get("name").and_then(Value::as_str).is_none()
            {
                return Err(Issue::Invalid("missing_or_invalid_field"));
            }
            if !name.split('-').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            }) || !relative
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
                || relative.rsplit('/').next() != Some(name.as_str())
            {
                return Err(Issue::Blocked("invalid_identity"));
            }
        }
        if relative.contains(['\\', ':', '\0'])
            || relative.split('/').any(|c| matches!(c, "" | "." | ".."))
        {
            return Err(Issue::Blocked("unsafe_path"));
        }
        match source.kind.as_str() {
            "git" => {
                fields(&entry["source"], &["kind", "repo", "revision", "path"])?;
                let (repo, revision, _, url) = git_source::validate_source(source)
                    .map_err(|_| Issue::Blocked("invalid_git_pin"))?;
                if repo != url.as_str()
                    || !repo.starts_with("https://github.com/")
                    || url.path().starts_with("//")
                    || url.path().ends_with("/.git")
                    || revision == "0000000000000000000000000000000000000000"
                    || entry["source"]["revision"].as_str().is_none()
                {
                    return Err(Issue::Blocked("invalid_git_pin"));
                }
                git_pins += 1;
            }
            "self" => {
                fields(&entry["source"], &["kind", "path"])?;
                let mut dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
                for part in relative.split('/') {
                    dir.push(part);
                    match dir.symlink_metadata() {
                        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
                        Ok(_) => return Err(Issue::Blocked("unsafe_package")),
                        Err(_) => return Err(Issue::Unavailable("package_unavailable")),
                    }
                }
                git_source::validate_package_typed(&dir, name, schema != 0).map_err(|error| {
                    use git_source::PackageValidationError as PackageError;
                    match error {
                        PackageError::Format(_) => Issue::Invalid("invalid_package"),
                        PackageError::Identity(_) => Issue::Blocked("invalid_identity"),
                        PackageError::Unsafe(_) => Issue::Blocked("unsafe_package"),
                        PackageError::Unavailable(_) => Issue::Unavailable("package_unavailable"),
                    }
                })?;
            }
            _ => return Err(Issue::Blocked("unknown_source")),
        }
        if let Some(value) = entry.get("capabilities") {
            let declarations: Vec<Capability> = serde_yaml::from_value(value.clone())
                .map_err(|_| Issue::Invalid("invalid_capabilities"))?;
            for declaration in declarations {
                if !ids.insert(declaration.capability_id.clone()) {
                    return Err(Issue::Blocked("duplicate_capability"));
                }
                capabilities.push(declaration.preview(name)?);
            }
        }
    }
    Ok(json!({
        "status":"ok", "catalog_schema":schema, "skills":catalog.skills.len(),
        "recommended":catalog.skills.iter().filter(|s| s.recommended).count(),
        "git_pins":git_pins, "git_packages_verified":false, "capabilities":capabilities,
    }))
}

fn catalog_arg(args: &[String]) -> Result<&Path, Issue> {
    let mut platform = false;
    let mut json = false;
    let mut catalog = None;
    let mut iter = args.iter();
    let usage = Issue::Invalid("expected_platform_json_catalog");
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--platform" if !platform => platform = true,
            "--json" if !json => json = true,
            "--catalog" if catalog.is_none() => {
                catalog = iter
                    .next()
                    .filter(|p| !p.is_empty() && !p.starts_with("--"));
                if catalog.is_none() {
                    return Err(usage);
                }
            }
            _ => return Err(usage),
        }
    }
    catalog
        .filter(|_| platform && json)
        .map(Path::new)
        .ok_or(usage)
}

pub(super) fn run(args: &[String], stdout: &mut impl Write) -> Result<i32, AppError> {
    let (code, mut report) = match catalog_arg(args).and_then(inspect) {
        Ok(result) => (0, result),
        Err(Issue::Blocked(reason)) => (1, json!({"status":"blocked", "reason":reason})),
        Err(Issue::Invalid(reason)) => (2, json!({"status":"blocked", "reason":reason})),
        Err(Issue::Unavailable(reason)) => (2, json!({"status":"unverified", "reason":reason})),
    };
    report["schema"] = json!(1);
    report["scope"] = json!("platform_catalog");
    report["execution_enabled"] = json!(false);
    writeln!(stdout, "{report}").map_err(|e| AppError::Message(e.to_string()))?;
    Ok(code)
}
