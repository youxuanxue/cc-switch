//! Stable machine-local mirror of bundled platform skills and Cursor rules
//! (`~/.cc-switch/platform/current/`).
//!
//! Consumer repositories symlink `.cursor/rules/cc-switch-*.mdc` and
//! `.agents/skills/<name>` into this fixed directory (and ignore them via
//! `.git/info/exclude`). Updating CC Switch only refreshes the mirror —
//! governed projects see the latest rules and skills immediately with zero
//! Git diff and zero PRs.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use super::device::random_token;

pub const CONSTITUTION_CURSOR_RULE: &str = "cc-switch-constitution.mdc";
pub const CURSOR_RULE_PREFIX: &str = "cc-switch-";
const MAX_CATALOG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FILES: usize = 2048;

#[derive(Debug, Deserialize)]
struct MirrorSkillsYaml {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    skills: Vec<MirrorSkillEntry>,
}

#[derive(Debug, Deserialize)]
struct MirrorSkillEntry {
    name: String,
    source: MirrorSkillSource,
}

#[derive(Debug, Deserialize)]
struct MirrorSkillSource {
    kind: String,
    #[serde(default)]
    path: String,
}

/// `~/.cc-switch/platform/current` (respects `CC_SWITCH_TEST_HOME` / `HOME`).
pub fn mirror_dir() -> PathBuf {
    crate::config::get_app_config_dir()
        .join("platform")
        .join("current")
}

/// Map a bundled rule filename (e.g. `product-dev.mdc`) to its namespaced
/// local symlink filename (`cc-switch-product-dev.mdc`).
pub fn cursor_rule_filename_for_source(source_rel: &str) -> String {
    let base = Path::new(source_rel)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(source_rel);
    if base.starts_with(CURSOR_RULE_PREFIX) {
        base.to_owned()
    } else {
        format!("{CURSOR_RULE_PREFIX}{base}")
    }
}

/// Sorted list of local `.cursor/rules/` symlink filenames expected for
/// `governance_root` (`cc-switch-constitution.mdc` + `cc-switch-<rule>.mdc`).
pub fn expected_cursor_rule_filenames(governance_root: &Path) -> Result<Vec<String>, String> {
    let rules_dir = governance_root.join("rules");
    ensure_real_existing_dir(&rules_dir, "governance rules dir")?;
    let mut paths = Vec::new();
    collect_regular_source_files(&rules_dir, 0, &mut paths)?;
    if paths.is_empty() {
        return Err("missing governance rules".to_owned());
    }
    paths.sort();

    let mut names = Vec::with_capacity(paths.len() + 1);
    let mut seen = HashSet::new();
    names.push(CONSTITUTION_CURSOR_RULE.to_owned());
    seen.insert(CONSTITUTION_CURSOR_RULE.to_ascii_lowercase());

    for path in paths {
        let rel = path
            .strip_prefix(&rules_dir)
            .map_err(|_| "invalid governance rule path".to_owned())?
            .to_str()
            .ok_or_else(|| "non-utf8 governance rule path".to_owned())?
            .replace('\\', "/");
        if rel.contains('/') {
            return Err(format!("nested governance rule not supported: {rel}"));
        }
        let name = cursor_rule_filename_for_source(&rel);
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(format!("duplicate cursor rule filename: {name}"));
        }
        names.push(name);
    }
    names.sort();
    Ok(names)
}

pub fn is_platform_mirror_synced(platform_root: &Path) -> bool {
    is_platform_mirror_synced_at(platform_root, &mirror_dir())
}

pub fn is_platform_mirror_synced_at(platform_root: &Path, target_dir: &Path) -> bool {
    let Ok(expected) = generate_mirror_files(platform_root) else {
        return false;
    };
    if let Some(parent) = target_dir.parent() {
        if is_symlink(parent) {
            return false;
        }
    }
    if is_symlink(target_dir) || !target_dir.is_dir() {
        return false;
    }
    let mut actual_files = Vec::new();
    if collect_relative_target_files(target_dir, target_dir, &mut actual_files).is_err() {
        return false;
    }
    if actual_files.len() != expected.len() {
        return false;
    }
    for (rel, (expected_bytes, expected_exec)) in &expected {
        let path = target_dir.join(rel);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return false;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return false;
        }
        if is_executable(&meta) != *expected_exec {
            return false;
        }
        let Ok(actual_bytes) = fs::read(&path) else {
            return false;
        };
        if actual_bytes != *expected_bytes {
            return false;
        }
    }
    true
}

pub fn sync_platform_mirror(platform_root: &Path) -> Result<PathBuf, String> {
    sync_platform_mirror_to(platform_root, &mirror_dir())
}

pub fn sync_platform_mirror_to(platform_root: &Path, target_dir: &Path) -> Result<PathBuf, String> {
    let files = generate_mirror_files(platform_root)?;
    let parent = target_dir
        .parent()
        .ok_or_else(|| format!("invalid mirror dir: {}", target_dir.display()))?;
    ensure_real_dir_if_exists(parent, "mirror parent dir")?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("create mirror parent {}: {e}", parent.display()))?;
    ensure_real_dir_if_exists(target_dir, "mirror dir")?;

    let dir_name = target_dir
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("invalid mirror dir name: {}", target_dir.display()))?;
    let token = random_token();
    let staging = parent.join(format!(".{dir_name}.tmp.{token}"));
    let backup = parent.join(format!(".{dir_name}.bak.{token}"));
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }

    let stage_result: Result<(), String> = (|| {
        fs::create_dir_all(&staging).map_err(|e| format!("create mirror staging dir: {e}"))?;
        for (rel, (bytes, executable)) in &files {
            let dst = staging.join(rel);
            if let Some(dst_parent) = dst.parent() {
                fs::create_dir_all(dst_parent)
                    .map_err(|e| format!("create mirror subdir {}: {e}", dst_parent.display()))?;
            }
            fs::write(&dst, bytes)
                .map_err(|e| format!("write mirror file {}: {e}", dst.display()))?;
            set_permissions(&dst, *executable)?;
        }
        Ok(())
    })();

    if let Err(err) = stage_result {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }

    let had_target = target_dir.exists();
    if had_target {
        if let Err(err) = fs::rename(target_dir, &backup) {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("backup existing mirror dir: {err}"));
        }
    }
    if let Err(err) = fs::rename(&staging, target_dir) {
        if had_target {
            let _ = fs::rename(&backup, target_dir);
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(format!("install mirror dir: {err}"));
    }
    if had_target {
        let _ = fs::remove_dir_all(&backup);
    }

    Ok(fs::canonicalize(target_dir).unwrap_or_else(|_| target_dir.to_path_buf()))
}

fn generate_mirror_files(
    platform_root: &Path,
) -> Result<BTreeMap<PathBuf, (Vec<u8>, bool)>, String> {
    ensure_real_existing_dir(platform_root, "platform root")?;
    let gov_dir = platform_root.join("governance");
    ensure_real_existing_dir(&gov_dir, "governance root")?;
    let catalog_dir = platform_root.join("catalog");
    ensure_real_existing_dir(&catalog_dir, "catalog root")?;

    let mut files: BTreeMap<PathBuf, (Vec<u8>, bool)> = BTreeMap::new();

    // 1. Cursor constitution rule (derived from global/CLAUDE.md)
    let constitution_path = gov_dir.join("global/CLAUDE.md");
    let constitution_raw = read_regular_utf8(&constitution_path, MAX_FILE_BYTES, "CLAUDE.md")?;
    let mut constitution_mdc = String::from(
        "---\ndescription: CC Switch Platform 全局工作宪法\nalwaysApply: true\n---\n\n",
    );
    constitution_mdc.push_str(constitution_raw.trim_start_matches(['\r', '\n']));
    if !constitution_mdc.ends_with('\n') {
        constitution_mdc.push('\n');
    }
    files.insert(
        PathBuf::from("cursor-rules").join(CONSTITUTION_CURSOR_RULE),
        (constitution_mdc.into_bytes(), false),
    );

    // 2. Cursor rules copied from governance/rules/*.mdc with cc-switch- prefix
    let rules_dir = gov_dir.join("rules");
    ensure_real_existing_dir(&rules_dir, "governance rules dir")?;
    let mut rule_paths = Vec::new();
    collect_regular_source_files(&rules_dir, 0, &mut rule_paths)?;
    if rule_paths.is_empty() {
        return Err("missing governance rules".to_owned());
    }
    rule_paths.sort();
    for path in rule_paths {
        let rel = path
            .strip_prefix(&rules_dir)
            .map_err(|_| "invalid rule path".to_owned())?
            .to_str()
            .ok_or_else(|| "non-utf8 rule path".to_owned())?
            .replace('\\', "/");
        if rel.contains('/') {
            return Err(format!("nested governance rule not supported: {rel}"));
        }
        let target_name = cursor_rule_filename_for_source(&rel);
        let bytes = read_regular_bytes(&path, MAX_FILE_BYTES, &rel)?;
        let dst = PathBuf::from("cursor-rules").join(&target_name);
        if files.contains_key(&dst) {
            return Err(format!("duplicate mirror cursor rule: {target_name}"));
        }
        files.insert(dst, (bytes, false));
    }

    // 3. Self skills from catalog/skills.yaml
    let skills_yaml_bytes = read_regular_bytes(
        &catalog_dir.join("skills.yaml"),
        MAX_CATALOG_BYTES,
        "skills.yaml",
    )?;
    let parsed: MirrorSkillsYaml = serde_yaml::from_slice(&skills_yaml_bytes)
        .map_err(|e| format!("invalid catalog/skills.yaml: {e}"))?;
    if parsed.schema != 1 {
        return Err("unsupported catalog/skills.yaml schema".to_owned());
    }
    let mut seen_skills = HashSet::new();
    for entry in parsed.skills {
        if entry.source.kind != "self" {
            continue;
        }
        validate_relative_path(&entry.source.path)?;
        if Path::new(&entry.source.path)
            .file_name()
            .and_then(|n| n.to_str())
            != Some(entry.name.as_str())
        {
            return Err(format!("invalid skill source path: {}", entry.name));
        }
        if !seen_skills.insert(entry.name.to_ascii_lowercase()) {
            return Err(format!("duplicate skill name: {}", entry.name));
        }
        let skill_dir = catalog_dir.join(&entry.source.path);
        ensure_real_existing_dir(&skill_dir, &format!("skill {}", entry.name))?;
        let mut skill_files = Vec::new();
        collect_regular_source_files(&skill_dir, 0, &mut skill_files)?;
        skill_files.sort();
        for file_path in skill_files {
            let rel = file_path
                .strip_prefix(&skill_dir)
                .map_err(|_| format!("invalid skill file path in {}", entry.name))?;
            let meta = fs::symlink_metadata(&file_path)
                .map_err(|e| format!("stat {}: {e}", file_path.display()))?;
            let bytes =
                read_regular_bytes(&file_path, MAX_FILE_BYTES, &file_path.to_string_lossy())?;
            let dst = PathBuf::from("catalog").join(&entry.name).join(rel);
            files.insert(dst, (bytes, is_executable(&meta)));
        }
    }

    Ok(files)
}

fn validate_relative_path(path: &str) -> Result<(), String> {
    if path.is_empty()
        || path.len() > 1024
        || path.contains(['\\', ':', '\0'])
        || Path::new(path).is_absolute()
        || !Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(format!("unsafe relative path: {path}"));
    }
    Ok(())
}

fn is_python_bytecode_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("pyc" | "pyo")
    )
}

fn collect_regular_source_files(
    dir: &Path,
    depth: usize,
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    if depth > 64 || out.len() > MAX_FILES {
        return Err("mirror source limit exceeded".to_owned());
    }
    for entry in fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| format!("read entry in {}: {e}", dir.display()))?;
        let path = entry.path();
        let meta =
            fs::symlink_metadata(&path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "symlink not allowed in platform source: {}",
                path.display()
            ));
        }
        if meta.is_dir() {
            if path.file_name().is_some_and(|n| n == "__pycache__") {
                continue;
            }
            collect_regular_source_files(&path, depth + 1, out)?;
        } else if meta.is_file() {
            if is_python_bytecode_file(&path) {
                continue;
            }
            out.push(path);
        } else {
            return Err(format!("special file not allowed: {}", path.display()));
        }
        if out.len() > MAX_FILES {
            return Err("mirror source limit exceeded".to_owned());
        }
    }
    Ok(())
}

fn collect_relative_target_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err(format!("unexpected symlink: {}", path.display()));
        }
        if meta.is_dir() {
            collect_relative_target_files(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_path_buf();
            out.push(rel);
        } else {
            return Err(format!("unexpected file type: {}", path.display()));
        }
    }
    Ok(())
}

fn read_regular_bytes(path: &Path, max_bytes: u64, label: &str) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("stat {label}: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("expected regular file: {label}"));
    }
    if meta.len() > max_bytes {
        return Err(format!("file too large: {label}"));
    }
    fs::read(path).map_err(|e| format!("read {label}: {e}"))
}

fn read_regular_utf8(path: &Path, max_bytes: u64, label: &str) -> Result<String, String> {
    let bytes = read_regular_bytes(path, max_bytes, label)?;
    String::from_utf8(bytes).map_err(|e| format!("non-utf8 {label}: {e}"))
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

fn ensure_real_existing_dir(path: &Path, label: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("missing {label} {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("unsafe {label}: {}", path.display()));
    }
    Ok(())
}

fn ensure_real_dir_if_exists(path: &Path, label: &str) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!("unsafe {label}: {}", path.display()));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("inspect {label} {}: {err}", path.display())),
    }
}

fn is_executable(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

fn set_permissions(path: &Path, executable: bool) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| format!("chmod {}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = (path, executable);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundled_platform_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("platform")
    }

    #[test]
    fn syncs_mirror_preserves_exec_bits_and_detects_drift() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("platform/current");
        let platform = bundled_platform_root();

        assert!(!is_platform_mirror_synced_at(&platform, &target));

        let synced = sync_platform_mirror_to(&platform, &target).unwrap();
        assert_eq!(synced, fs::canonicalize(&target).unwrap());
        assert!(is_platform_mirror_synced_at(&platform, &target));

        let constitution =
            fs::read_to_string(target.join("cursor-rules").join(CONSTITUTION_CURSOR_RULE)).unwrap();
        assert!(constitution.contains("alwaysApply: true"));
        assert!(constitution.contains("# 全局工作宪法"));

        assert_eq!(
            fs::read(target.join("cursor-rules/cc-switch-product-dev.mdc")).unwrap(),
            fs::read(platform.join("governance/rules/product-dev.mdc")).unwrap()
        );
        assert_eq!(
            fs::read(target.join("cursor-rules/cc-switch-test-philosophy.mdc")).unwrap(),
            fs::read(platform.join("governance/rules/test-philosophy.mdc")).unwrap()
        );
        assert!(target.join("catalog/xj-review/SKILL.md").is_file());
        assert!(target.join("catalog/spec-pack/SKILL.md").is_file());

        #[cfg(unix)]
        {
            let ci_wait = target.join("catalog/xj-review/scripts/ci_wait.py");
            if ci_wait.is_file() {
                let src_exec = is_executable(
                    &fs::symlink_metadata(platform.join("catalog/xj-review/scripts/ci_wait.py"))
                        .unwrap(),
                );
                assert_eq!(
                    is_executable(&fs::symlink_metadata(&ci_wait).unwrap()),
                    src_exec
                );
            }
        }

        // Stray file breaks sync and is removed on next sync
        fs::write(target.join("cursor-rules/stray.mdc"), b"stray").unwrap();
        assert!(!is_platform_mirror_synced_at(&platform, &target));
        sync_platform_mirror_to(&platform, &target).unwrap();
        assert!(!target.join("cursor-rules/stray.mdc").exists());
        assert!(is_platform_mirror_synced_at(&platform, &target));

        // Modified file breaks sync
        fs::write(
            target.join("cursor-rules/cc-switch-product-dev.mdc"),
            b"tampered",
        )
        .unwrap();
        assert!(!is_platform_mirror_synced_at(&platform, &target));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_mirror_directory() {
        let temp = tempfile::tempdir().unwrap();
        let platform_parent = temp.path().join("platform");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&platform_parent).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let target = platform_parent.join("current");
        std::os::unix::fs::symlink(&outside, &target).unwrap();

        let platform = bundled_platform_root();
        assert!(!is_platform_mirror_synced_at(&platform, &target));
        assert!(sync_platform_mirror_to(&platform, &target).is_err());
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
    }
}
