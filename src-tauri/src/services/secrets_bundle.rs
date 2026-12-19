//! Native encrypted secrets & machine-state bundle (replaces the standalone `secrets-bundle` skill).
//!
//! Packs selected files/directories under `$HOME` (with SQLite hot-backup for `.db` files)
//! into a ZIP archive with per-file SHA-256 manifest, then encrypts with OpenSSL
//! `aes-256-cbc -pbkdf2 -iter 600000 -salt` passing the passphrase strictly via process env
//! (`CC_SWITCH_BUNDLE_PASS`) so it never appears on command lines or in logs.

use rusqlite::{backup::Backup, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const BUNDLE_FORMAT_VERSION: u32 = 1;
const MANIFEST_ENTRY_NAME: &str = "bundle-manifest.json";
const OPENSSL_PBKDF2_ITERS: &str = "600000";
const PASS_ENV_KEY: &str = "CC_SWITCH_BUNDLE_PASS";
const DIR_SKIP_NAMES: &[&str] = &[".DS_Store", ".git", ".gitignore", "node_modules"];
const CUSTOM_PATHS_REL_PATH: &str = ".cc-switch/secrets-bundle-custom.json";
const CUSTOM_PATHS_VERSION: u32 = 1;

struct PresetSpec {
    id: &'static str,
    rel_path: &'static str,
    kind: &'static str,
}

const PRESETS: &[PresetSpec] = &[
    PresetSpec {
        id: "cc-switch-db",
        rel_path: ".cc-switch/cc-switch.db",
        kind: "file",
    },
    PresetSpec {
        id: "cc-switch-settings",
        rel_path: ".cc-switch/settings.json",
        kind: "file",
    },
    PresetSpec {
        id: "cc-switch-skills-control",
        rel_path: ".cc-switch/skills-control.json",
        kind: "file",
    },
    PresetSpec {
        id: "cc-switch-bundle-custom",
        rel_path: CUSTOM_PATHS_REL_PATH,
        kind: "file",
    },
    PresetSpec {
        id: "cc-switch-network-governance",
        rel_path: ".cc-switch/network-governance.json",
        kind: "file",
    },
    PresetSpec {
        id: "ssh",
        rel_path: ".ssh",
        kind: "dir",
    },
    PresetSpec {
        id: "zshrc",
        rel_path: ".zshrc",
        kind: "file",
    },
    PresetSpec {
        id: "zshenv",
        rel_path: ".zshenv",
        kind: "file",
    },
    PresetSpec {
        id: "gitconfig",
        rel_path: ".gitconfig",
        kind: "file",
    },
    PresetSpec {
        id: "npmrc",
        rel_path: ".npmrc",
        kind: "file",
    },
    PresetSpec {
        id: "aws",
        rel_path: ".aws",
        kind: "dir",
    },
    PresetSpec {
        id: "gh-config",
        rel_path: ".config/gh",
        kind: "dir",
    },
    PresetSpec {
        id: "gcloud-config",
        rel_path: ".config/gcloud",
        kind: "dir",
    },
    PresetSpec {
        id: "clash-config",
        rel_path: ".config/clash",
        kind: "dir",
    },
    PresetSpec {
        id: "docker-config",
        rel_path: ".docker/config.json",
        kind: "file",
    },
    PresetSpec {
        id: "claude-settings",
        rel_path: ".claude/settings.json",
        kind: "file",
    },
    PresetSpec {
        id: "claude-global",
        rel_path: ".claude.json",
        kind: "file",
    },
    PresetSpec {
        id: "codex-config",
        rel_path: ".codex/config.toml",
        kind: "file",
    },
    PresetSpec {
        id: "codex-auth",
        rel_path: ".codex/auth.json",
        kind: "file",
    },
    PresetSpec {
        id: "codex-tokenkey",
        rel_path: ".codex/tokenkey.env",
        kind: "file",
    },
    PresetSpec {
        id: "gemini-settings",
        rel_path: ".gemini/settings.json",
        kind: "file",
    },
    PresetSpec {
        id: "gemini-env",
        rel_path: ".gemini/.env",
        kind: "file",
    },
    PresetSpec {
        id: "grok-config",
        rel_path: ".grok/config.toml",
        kind: "file",
    },
    PresetSpec {
        id: "documents-important",
        rel_path: "Documents/important",
        kind: "dir",
    },
    PresetSpec {
        id: "documents-keys",
        rel_path: "Documents/keys",
        kind: "dir",
    },
];

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct CustomPathsStore {
    version: u32,
    items: Vec<CustomPathEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct CustomPathEntry {
    rel_path: String,
    kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SecretsBundleCandidate {
    pub id: String,
    pub rel_path: String,
    pub kind: String, // "file" | "dir"
    pub exists: bool,
    pub size_bytes: u64,
    pub file_count: u32,
    pub is_custom: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SecretsBundleExportResult {
    pub output_path: String,
    pub file_count: u32,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SecretsBundlePreviewEntry {
    pub rel_path: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub will_overwrite: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SecretsBundlePreviewResult {
    pub format_version: u32,
    pub created_at: String,
    pub entries: Vec<SecretsBundlePreviewEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SecretsBundleRestoreResult {
    pub restored_count: u32,
    pub restored_bytes: u64,
    pub skipped_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BundleManifest {
    version: u32,
    created_at: String,
    files: Vec<BundleManifestFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BundleManifestFile {
    rel_path: String,
    size_bytes: u64,
    sha256: String,
}

fn resolve_home() -> Result<PathBuf, String> {
    dirs::home_dir().ok_or_else(|| "Unable to determine user home directory".to_owned())
}

fn validate_rel_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.starts_with('~') {
        return Err(format!("Path must be relative to HOME: {raw}"));
    }
    let path = Path::new(&trimmed);
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .ok_or_else(|| format!("Invalid UTF-8 path segment: {raw}"))?;
                if s.is_empty() || s.contains('\0') {
                    return Err(format!("Unsafe path segment: {raw}"));
                }
                parts.push(s.to_owned());
            }
            _ => return Err(format!("Unsafe path traversal: {raw}")),
        }
    }
    if parts.is_empty() {
        return Err("Empty relative path".to_owned());
    }
    Ok(parts.join("/"))
}

fn validate_passphrase(passphrase: &str) -> Result<(), String> {
    if passphrase.trim().len() < 4 {
        return Err("Passphrase must be at least 4 characters".to_owned());
    }
    Ok(())
}

fn dir_stats(root: &Path) -> (u64, u32) {
    let Ok(meta) = fs::symlink_metadata(root) else {
        return (0, 0);
    };
    if meta.file_type().is_symlink() {
        return (0, 0);
    }
    if meta.is_file() {
        return (meta.len(), 1);
    }
    if !meta.is_dir() {
        return (0, 0);
    }
    let mut bytes = 0u64;
    let mut count = 0u32;
    let Ok(entries) = fs::read_dir(root) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(s) = name.to_str() {
            if DIR_SKIP_NAMES.contains(&s) {
                continue;
            }
        }
        let (b, c) = dir_stats(&entry.path());
        bytes = bytes.saturating_add(b);
        count = count.saturating_add(c);
    }
    (bytes, count)
}

fn collect_regular_files(
    base_home: &Path,
    abs_target: &Path,
    out: &mut Vec<String>,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(abs_target)
        .map_err(|e| format!("Failed to stat {}: {e}", abs_target.display()))?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_file() {
        let rel = abs_target
            .strip_prefix(base_home)
            .map_err(|_| format!("Path outside HOME: {}", abs_target.display()))?;
        let rel_str = validate_rel_path(&rel.to_string_lossy())?;
        out.push(rel_str);
        return Ok(());
    }
    if meta.is_dir() {
        let mut children: Vec<PathBuf> = fs::read_dir(abs_target)
            .map_err(|e| format!("Failed to read dir {}: {e}", abs_target.display()))?
            .flatten()
            .map(|e| e.path())
            .collect();
        children.sort();
        for child in children {
            if let Some(name) = child.file_name().and_then(|n| n.to_str()) {
                if DIR_SKIP_NAMES.contains(&name) {
                    continue;
                }
            }
            collect_regular_files(base_home, &child, out)?;
        }
    }
    Ok(())
}

fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

fn is_sqlite_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "db" | "sqlite" | "sqlite3"
            )
        })
}

fn reject_symlink_ancestors(home: &Path, rel: &str) -> Result<(), String> {
    let mut cur = home.to_path_buf();
    for seg in rel.split('/') {
        cur.push(seg);
        if let Ok(meta) = fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "Refusing to traverse or overwrite symlink at {}",
                    cur.display()
                ));
            }
        }
    }
    Ok(())
}

fn write_private_file_atomic(dst: &Path, payload: &[u8]) -> Result<(), String> {
    let parent = dst
        .parent()
        .ok_or_else(|| format!("Invalid destination path: {}", dst.display()))?;
    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("Invalid destination filename: {}", dst.display()))?;
    let tmp_path = parent.join(format!(".{file_name}.cc-switch-tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp_path);

    let mut file = create_private_file(&tmp_path)?;
    if let Err(e) = file.write_all(payload).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to write {}: {e}", dst.display()));
    }
    drop(file);
    set_private_file_permissions(&tmp_path);
    if let Err(e) = fs::rename(&tmp_path, dst) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to replace {}: {e}", dst.display()));
    }
    Ok(())
}

#[cfg(unix)]
fn create_private_file(path: &Path) -> Result<File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("Failed to create temp file {}: {e}", path.display()))
}

#[cfg(not(unix))]
fn create_private_file(path: &Path) -> Result<File, String> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("Failed to create temp file {}: {e}", path.display()))
}

#[cfg(unix)]
fn set_private_dir_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_private_dir_permissions(_path: &Path) {}

fn cleanup_sqlite_sidecars(dst: &Path) {
    if !is_sqlite_path(dst) {
        return;
    }
    let mut wal = dst.as_os_str().to_os_string();
    wal.push("-wal");
    let _ = fs::remove_file(PathBuf::from(wal));

    let mut shm = dst.as_os_str().to_os_string();
    shm.push("-shm");
    let _ = fs::remove_file(PathBuf::from(shm));
}

fn read_file_for_pack(path: &Path, temp_dir: &Path) -> Result<Vec<u8>, String> {
    let is_sqlite = is_sqlite_path(path);
    if is_sqlite {
        let snap_path = temp_dir.join("sqlite-snapshot.db");
        let _ = fs::remove_file(&snap_path);
        if let Ok(src) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            if let Ok(mut dst) = Connection::open(&snap_path) {
                let backup_ok = Backup::new(&src, &mut dst)
                    .and_then(|b| b.run_to_completion(64, Duration::from_millis(10), None))
                    .is_ok();
                drop(dst);
                drop(src);
                if backup_ok {
                    let bytes = fs::read(&snap_path)
                        .map_err(|e| format!("Failed to read SQLite snapshot: {e}"))?;
                    let _ = fs::remove_file(&snap_path);
                    return Ok(bytes);
                }
            }
        }
    }
    fs::read(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))
}

fn run_openssl_encrypt(input: &Path, output: &Path, passphrase: &str) -> Result<(), String> {
    let status = Command::new("openssl")
        .args([
            "enc",
            "-aes-256-cbc",
            "-pbkdf2",
            "-iter",
            OPENSSL_PBKDF2_ITERS,
            "-salt",
            "-in",
        ])
        .arg(input)
        .arg("-out")
        .arg(output)
        .args(["-pass", &format!("env:{PASS_ENV_KEY}")])
        .env(PASS_ENV_KEY, passphrase)
        .output()
        .map_err(|e| format!("Failed to launch openssl: {e}"))?;
    if !status.status.success() {
        let stderr = String::from_utf8_lossy(&status.stderr);
        return Err(format!("OpenSSL encryption failed: {}", stderr.trim()));
    }
    set_private_file_permissions(output);
    Ok(())
}

fn run_openssl_decrypt(input: &Path, output: &Path, passphrase: &str) -> Result<(), String> {
    let status = Command::new("openssl")
        .args([
            "enc",
            "-d",
            "-aes-256-cbc",
            "-pbkdf2",
            "-iter",
            OPENSSL_PBKDF2_ITERS,
            "-in",
        ])
        .arg(input)
        .arg("-out")
        .arg(output)
        .args(["-pass", &format!("env:{PASS_ENV_KEY}")])
        .env(PASS_ENV_KEY, passphrase)
        .output()
        .map_err(|e| format!("Failed to launch openssl: {e}"))?;
    if !status.status.success() {
        return Err("Failed to decrypt bundle (invalid passphrase or corrupted file)".to_owned());
    }
    Ok(())
}

#[cfg(unix)]
fn set_private_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_private_file_permissions(_path: &Path) {}

fn is_builtin_preset(rel_path: &str) -> bool {
    PRESETS.iter().any(|spec| spec.rel_path == rel_path)
}

fn load_custom_paths_for_home(home: &Path) -> Vec<CustomPathEntry> {
    if reject_symlink_ancestors(home, CUSTOM_PATHS_REL_PATH).is_err() {
        return Vec::new();
    }
    let store_path = home.join(CUSTOM_PATHS_REL_PATH);
    let Ok(meta) = fs::symlink_metadata(&store_path) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Vec::new();
    }
    let Ok(raw) = fs::read(&store_path) else {
        return Vec::new();
    };
    let Ok(store) = serde_json::from_slice::<CustomPathsStore>(&raw) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in store.items {
        let Ok(rel_path) = validate_rel_path(&item.rel_path) else {
            continue;
        };
        if is_builtin_preset(&rel_path) || !seen.insert(rel_path.clone()) {
            continue;
        }
        let kind = if item.kind == "dir" { "dir" } else { "file" };
        out.push(CustomPathEntry {
            rel_path,
            kind: kind.to_owned(),
        });
    }
    out
}

fn save_custom_paths_for_home(home: &Path, items: &[CustomPathEntry]) -> Result<(), String> {
    reject_symlink_ancestors(home, CUSTOM_PATHS_REL_PATH)?;
    let store_path = home.join(CUSTOM_PATHS_REL_PATH);
    if items.is_empty() {
        if fs::symlink_metadata(&store_path).is_ok() {
            fs::remove_file(&store_path)
                .map_err(|e| format!("Failed to remove {}: {e}", store_path.display()))?;
        }
        return Ok(());
    }
    if let Some(parent) = store_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create dir {}: {e}", parent.display()))?;
    }
    let store = CustomPathsStore {
        version: CUSTOM_PATHS_VERSION,
        items: items.to_vec(),
    };
    let payload = serde_json::to_vec_pretty(&store)
        .map_err(|e| format!("Failed to serialize custom paths: {e}"))?;
    write_private_file_atomic(&store_path, &payload)
}

pub fn list_candidates() -> Result<Vec<SecretsBundleCandidate>, String> {
    let home = resolve_home()?;
    Ok(list_candidates_for_home(&home))
}

fn list_candidates_for_home(home: &Path) -> Vec<SecretsBundleCandidate> {
    let mut out: Vec<SecretsBundleCandidate> = PRESETS
        .iter()
        .filter_map(|spec| {
            let full = home.join(spec.rel_path);
            let exists = fs::symlink_metadata(&full)
                .map(|m| !m.file_type().is_symlink() && (m.is_file() || m.is_dir()))
                .unwrap_or(false);
            if !exists {
                return None;
            }
            let (size_bytes, file_count) = dir_stats(&full);
            Some(SecretsBundleCandidate {
                id: spec.id.to_owned(),
                rel_path: spec.rel_path.to_owned(),
                kind: spec.kind.to_owned(),
                exists: true,
                size_bytes,
                file_count,
                is_custom: false,
            })
        })
        .collect();

    for custom in load_custom_paths_for_home(home) {
        let full = home.join(&custom.rel_path);
        let meta = fs::symlink_metadata(&full).ok();
        let exists = meta
            .as_ref()
            .is_some_and(|m| !m.file_type().is_symlink() && (m.is_file() || m.is_dir()));
        let kind = meta
            .as_ref()
            .filter(|m| !m.file_type().is_symlink())
            .map(|m| if m.is_dir() { "dir" } else { "file" })
            .unwrap_or(custom.kind.as_str());
        let (size_bytes, file_count) = if exists { dir_stats(&full) } else { (0, 0) };
        out.push(SecretsBundleCandidate {
            id: format!("custom:{}", custom.rel_path),
            rel_path: custom.rel_path,
            kind: kind.to_owned(),
            exists,
            size_bytes,
            file_count,
            is_custom: true,
        });
    }

    out
}

pub fn inspect_custom_path(abs_path: &str) -> Result<SecretsBundleCandidate, String> {
    let home = resolve_home()?;
    inspect_custom_path_for_home(&home, Path::new(abs_path))
}

fn inspect_custom_path_for_home(
    home: &Path,
    abs_path: &Path,
) -> Result<SecretsBundleCandidate, String> {
    let meta = fs::symlink_metadata(abs_path).map_err(|e| format!("Path not accessible: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err("Symlinks are not allowed in encrypted secrets bundles".to_owned());
    }
    let home_canon = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let target_canon = fs::canonicalize(abs_path).unwrap_or_else(|_| abs_path.to_path_buf());
    let rel = target_canon
        .strip_prefix(&home_canon)
        .map_err(|_| "Custom path must be located inside your HOME directory".to_owned())?;
    let rel_path = validate_rel_path(&rel.to_string_lossy())?;
    reject_symlink_ancestors(home, &rel_path)?;
    let kind = if meta.is_dir() { "dir" } else { "file" };
    let (size_bytes, file_count) = dir_stats(&target_canon);

    if let Some(preset) = PRESETS.iter().find(|spec| spec.rel_path == rel_path) {
        return Ok(SecretsBundleCandidate {
            id: preset.id.to_owned(),
            rel_path,
            kind: preset.kind.to_owned(),
            exists: true,
            size_bytes,
            file_count,
            is_custom: false,
        });
    }

    let mut entries = load_custom_paths_for_home(home);
    if !entries.iter().any(|e| e.rel_path == rel_path) {
        entries.push(CustomPathEntry {
            rel_path: rel_path.clone(),
            kind: kind.to_owned(),
        });
        save_custom_paths_for_home(home, &entries)?;
    }

    Ok(SecretsBundleCandidate {
        id: format!("custom:{rel_path}"),
        rel_path,
        kind: kind.to_owned(),
        exists: true,
        size_bytes,
        file_count,
        is_custom: true,
    })
}

pub fn remove_custom_path(rel_path: &str) -> Result<(), String> {
    let home = resolve_home()?;
    remove_custom_path_for_home(&home, rel_path)
}

fn remove_custom_path_for_home(home: &Path, rel_path: &str) -> Result<(), String> {
    let normalized = validate_rel_path(rel_path)?;
    let mut entries = load_custom_paths_for_home(home);
    let before = entries.len();
    entries.retain(|entry| entry.rel_path != normalized);
    if entries.len() != before {
        save_custom_paths_for_home(home, &entries)?;
    }
    Ok(())
}

pub fn export_bundle(
    selected_rel_paths: Vec<String>,
    output_path: &str,
    passphrase: &str,
) -> Result<SecretsBundleExportResult, String> {
    let home = resolve_home()?;
    export_bundle_for_home(
        &home,
        &selected_rel_paths,
        Path::new(output_path),
        passphrase,
    )
}

fn export_bundle_for_home(
    home: &Path,
    selected_rel_paths: &[String],
    output_path: &Path,
    passphrase: &str,
) -> Result<SecretsBundleExportResult, String> {
    validate_passphrase(passphrase)?;
    if selected_rel_paths.is_empty() {
        return Err("Select at least one file or directory to pack".to_owned());
    }

    let mut expanded = Vec::new();
    for raw in selected_rel_paths {
        let rel = validate_rel_path(raw)?;
        reject_symlink_ancestors(home, &rel)?;
        let abs = home.join(&rel);
        if abs.exists() {
            collect_regular_files(home, &abs, &mut expanded)?;
        }
    }
    let unique_files: BTreeSet<String> = expanded.into_iter().collect();
    if unique_files.is_empty() {
        return Err("No existing files found in the selected items".to_owned());
    }

    let temp = tempfile::tempdir().map_err(|e| format!("Failed to create temp dir: {e}"))?;
    let zip_path = temp.path().join("bundle.zip");
    let zip_file = File::create(&zip_path).map_err(|e| format!("Failed to create zip: {e}"))?;
    let mut writer = ZipWriter::new(zip_file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let mut manifest_files = Vec::new();
    let mut total_bytes = 0u64;

    for rel in &unique_files {
        let abs = home.join(rel);
        let bytes = read_file_for_pack(&abs, temp.path())?;
        let digest = sha256_bytes(&bytes);
        let size = bytes.len() as u64;
        writer
            .start_file(format!("files/{rel}"), options)
            .map_err(|e| format!("Failed to write zip entry {rel}: {e}"))?;
        writer
            .write_all(&bytes)
            .map_err(|e| format!("Failed to write zip data {rel}: {e}"))?;
        manifest_files.push(BundleManifestFile {
            rel_path: rel.clone(),
            size_bytes: size,
            sha256: digest,
        });
        total_bytes = total_bytes.saturating_add(size);
    }

    let manifest = BundleManifest {
        version: BUNDLE_FORMAT_VERSION,
        created_at: chrono::Utc::now().to_rfc3339(),
        files: manifest_files,
    };
    let manifest_json = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("Failed to serialize manifest: {e}"))?;
    writer
        .start_file(MANIFEST_ENTRY_NAME, options)
        .map_err(|e| format!("Failed to write manifest entry: {e}"))?;
    writer
        .write_all(&manifest_json)
        .map_err(|e| format!("Failed to write manifest bytes: {e}"))?;
    writer
        .finish()
        .map_err(|e| format!("Failed to finalize zip archive: {e}"))?;

    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create output dir: {e}"))?;
    }
    run_openssl_encrypt(&zip_path, output_path, passphrase)?;

    Ok(SecretsBundleExportResult {
        output_path: output_path.to_string_lossy().into_owned(),
        file_count: unique_files.len() as u32,
        total_bytes,
    })
}

fn open_decrypted_bundle(
    bundle_path: &Path,
    passphrase: &str,
) -> Result<(tempfile::TempDir, PathBuf, BundleManifest), String> {
    validate_passphrase(passphrase)?;
    if !bundle_path.is_file() {
        return Err(format!("Bundle file not found: {}", bundle_path.display()));
    }
    let temp = tempfile::tempdir().map_err(|e| format!("Failed to create temp dir: {e}"))?;
    let zip_path = temp.path().join("decrypted.zip");
    run_openssl_decrypt(bundle_path, &zip_path, passphrase)?;

    let file =
        File::open(&zip_path).map_err(|e| format!("Failed to open decrypted archive: {e}"))?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| format!("Invalid decrypted archive: {e}"))?;
    let mut manifest_entry = archive
        .by_name(MANIFEST_ENTRY_NAME)
        .map_err(|_| "Archive is missing bundle-manifest.json".to_owned())?;
    let mut raw = Vec::new();
    manifest_entry
        .read_to_end(&mut raw)
        .map_err(|e| format!("Failed to read manifest: {e}"))?;
    let manifest: BundleManifest =
        serde_json::from_slice(&raw).map_err(|e| format!("Invalid bundle manifest: {e}"))?;
    if manifest.version != BUNDLE_FORMAT_VERSION {
        return Err(format!(
            "Unsupported bundle format version: {}",
            manifest.version
        ));
    }
    for entry in &manifest.files {
        validate_rel_path(&entry.rel_path)?;
    }
    Ok((temp, zip_path, manifest))
}

pub fn preview_bundle(
    bundle_path: &str,
    passphrase: &str,
) -> Result<SecretsBundlePreviewResult, String> {
    let home = resolve_home()?;
    preview_bundle_for_home(&home, Path::new(bundle_path), passphrase)
}

fn preview_bundle_for_home(
    home: &Path,
    bundle_path: &Path,
    passphrase: &str,
) -> Result<SecretsBundlePreviewResult, String> {
    let (_temp, _zip_path, manifest) = open_decrypted_bundle(bundle_path, passphrase)?;
    let entries = manifest
        .files
        .into_iter()
        .map(|f| {
            let will_overwrite = home.join(&f.rel_path).exists();
            SecretsBundlePreviewEntry {
                rel_path: f.rel_path,
                size_bytes: f.size_bytes,
                sha256: f.sha256,
                will_overwrite,
            }
        })
        .collect();
    Ok(SecretsBundlePreviewResult {
        format_version: manifest.version,
        created_at: manifest.created_at,
        entries,
    })
}

pub fn restore_bundle(
    bundle_path: &str,
    passphrase: &str,
    selected_rel_paths: Vec<String>,
) -> Result<SecretsBundleRestoreResult, String> {
    let home = resolve_home()?;
    restore_bundle_for_home(
        &home,
        Path::new(bundle_path),
        passphrase,
        &selected_rel_paths,
    )
}

fn restore_bundle_for_home(
    home: &Path,
    bundle_path: &Path,
    passphrase: &str,
    selected_rel_paths: &[String],
) -> Result<SecretsBundleRestoreResult, String> {
    let (_temp, zip_path, manifest) = open_decrypted_bundle(bundle_path, passphrase)?;
    let selected: BTreeSet<String> = selected_rel_paths
        .iter()
        .map(|p| validate_rel_path(p))
        .collect::<Result<_, _>>()?;
    if selected.is_empty() {
        return Err("Select at least one file to restore".to_owned());
    }

    let file = File::open(&zip_path).map_err(|e| format!("Failed to open archive: {e}"))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("Invalid archive: {e}"))?;

    let mut restored_count = 0u32;
    let mut restored_bytes = 0u64;
    let mut skipped_count = 0u32;

    for entry in &manifest.files {
        let rel = validate_rel_path(&entry.rel_path)?;
        if !selected.contains(&rel) {
            skipped_count += 1;
            continue;
        }
        let mut zip_entry = archive
            .by_name(&format!("files/{rel}"))
            .map_err(|_| format!("Missing payload for {rel}"))?;
        let mut payload = Vec::new();
        zip_entry
            .read_to_end(&mut payload)
            .map_err(|e| format!("Failed to read {rel}: {e}"))?;
        let actual = sha256_bytes(&payload);
        if actual != entry.sha256 {
            return Err(format!("Integrity check failed for {rel}"));
        }

        reject_symlink_ancestors(home, &rel)?;
        let dst = home.join(&rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create dir {}: {e}", parent.display()))?;
            if rel.starts_with(".ssh/") {
                set_private_dir_permissions(&home.join(".ssh"));
            }
        }
        write_private_file_atomic(&dst, &payload)?;
        cleanup_sqlite_sidecars(&dst);

        restored_count += 1;
        restored_bytes = restored_bytes.saturating_add(payload.len() as u64);
    }

    if restored_count == 0 {
        return Err("None of the selected files exist in the bundle".to_owned());
    }

    Ok(SecretsBundleRestoreResult {
        restored_count,
        restored_bytes,
        skipped_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_sqlite_file_and_dir_with_encryption_and_rejects_wrong_passphrase() {
        let src_home = tempfile::tempdir().unwrap();
        let dst_home = tempfile::tempdir().unwrap();
        let out_dir = tempfile::tempdir().unwrap();

        // Create SQLite db, single file, and directory with nested file
        let db_path = src_home.path().join(".cc-switch/cc-switch.db");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        conn.execute("CREATE TABLE kv (k TEXT PRIMARY KEY, v TEXT)", [])
            .unwrap();
        conn.execute("INSERT INTO kv VALUES ('hello', 'world')", [])
            .unwrap();
        drop(conn);

        fs::write(src_home.path().join(".zshrc"), b"export DEMO=1\n").unwrap();
        fs::create_dir_all(src_home.path().join("Documents/important")).unwrap();
        fs::write(
            src_home.path().join("Documents/important/token.txt"),
            b"top-secret\n",
        )
        .unwrap();

        let candidates = list_candidates_for_home(src_home.path());
        assert!(candidates
            .iter()
            .any(|c| c.rel_path == ".cc-switch/cc-switch.db" && c.exists));
        assert!(candidates
            .iter()
            .any(|c| c.rel_path == "Documents/important" && c.exists));

        let bundle_path = out_dir.path().join("test.enc");
        let export = export_bundle_for_home(
            src_home.path(),
            &[
                ".cc-switch/cc-switch.db".to_owned(),
                ".zshrc".to_owned(),
                "Documents/important".to_owned(),
            ],
            &bundle_path,
            "s3cr3t-pass",
        )
        .unwrap();
        assert_eq!(export.file_count, 3);
        assert!(bundle_path.is_file());

        // Wrong passphrase must fail
        assert!(preview_bundle_for_home(dst_home.path(), &bundle_path, "wrong-pass").is_err());

        // Correct passphrase previews all 3 files
        let preview =
            preview_bundle_for_home(dst_home.path(), &bundle_path, "s3cr3t-pass").unwrap();
        assert_eq!(preview.entries.len(), 3);
        assert!(preview.entries.iter().all(|e| !e.will_overwrite));

        // Restore only 2 of the 3 files
        let restore = restore_bundle_for_home(
            dst_home.path(),
            &bundle_path,
            "s3cr3t-pass",
            &[
                ".cc-switch/cc-switch.db".to_owned(),
                "Documents/important/token.txt".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(restore.restored_count, 2);
        assert_eq!(restore.skipped_count, 1);
        assert!(!dst_home.path().join(".zshrc").exists());
        assert_eq!(
            fs::read_to_string(dst_home.path().join("Documents/important/token.txt")).unwrap(),
            "top-secret\n"
        );
        // Verify restored SQLite DB is readable and intact
        let restored_conn =
            Connection::open(dst_home.path().join(".cc-switch/cc-switch.db")).unwrap();
        let val: String = restored_conn
            .query_row("SELECT v FROM kv WHERE k = 'hello'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(val, "world");
    }

    #[test]
    fn rejects_path_traversal_and_outside_home_paths() {
        assert!(validate_rel_path("../etc/passwd").is_err());
        assert!(validate_rel_path("/etc/passwd").is_err());
        assert!(validate_rel_path("~/.ssh").is_err());
        assert!(validate_rel_path("a/../../b").is_err());

        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("outside.txt");
        fs::write(&outside_file, b"nope").unwrap();
        assert!(inspect_custom_path_for_home(home.path(), &outside_file).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_ancestors_cleans_sqlite_sidecars_and_errors_on_unmatched_selection() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let src_home = tempfile::tempdir().unwrap();
        let dst_home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let out_dir = tempfile::tempdir().unwrap();

        fs::create_dir_all(src_home.path().join(".ssh")).unwrap();
        fs::write(src_home.path().join(".ssh/id_test"), b"PRIVATE-KEY").unwrap();
        let db_path = src_home.path().join(".cc-switch/cc-switch.db");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        conn.execute("CREATE TABLE t (x INT)", []).unwrap();
        drop(conn);

        let bundle_path = out_dir.path().join("sec.enc");
        export_bundle_for_home(
            src_home.path(),
            &[".ssh".to_owned(), ".cc-switch/cc-switch.db".to_owned()],
            &bundle_path,
            "pass-1234",
        )
        .unwrap();

        // 1. Symlink ancestor in dst_home must be rejected before writing outside $HOME
        symlink(outside.path(), dst_home.path().join(".ssh")).unwrap();
        let err = restore_bundle_for_home(
            dst_home.path(),
            &bundle_path,
            "pass-1234",
            &[".ssh/id_test".to_owned()],
        )
        .unwrap_err();
        assert!(err.contains("symlink"));
        assert!(!outside.path().join("id_test").exists());
        fs::remove_file(dst_home.path().join(".ssh")).unwrap();

        // 2. Unmatched selection must return an error instead of silent 0 restored
        let err = restore_bundle_for_home(
            dst_home.path(),
            &bundle_path,
            "pass-1234",
            &[".does-not-exist".to_owned()],
        )
        .unwrap_err();
        assert!(err.contains("None of the selected files"));

        // 3. Restoring SQLite removes stale -wal/-shm sidecars & sets .ssh 0o700 + file 0o600
        let dst_db_dir = dst_home.path().join(".cc-switch");
        fs::create_dir_all(&dst_db_dir).unwrap();
        fs::write(dst_db_dir.join("cc-switch.db-wal"), b"stale-wal").unwrap();
        fs::write(dst_db_dir.join("cc-switch.db-shm"), b"stale-shm").unwrap();

        let res = restore_bundle_for_home(
            dst_home.path(),
            &bundle_path,
            "pass-1234",
            &[
                ".ssh/id_test".to_owned(),
                ".cc-switch/cc-switch.db".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(res.restored_count, 2);
        assert!(!dst_db_dir.join("cc-switch.db-wal").exists());
        assert!(!dst_db_dir.join("cc-switch.db-shm").exists());

        let ssh_dir_mode = fs::metadata(dst_home.path().join(".ssh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(ssh_dir_mode, 0o700);
        let key_mode = fs::metadata(dst_home.path().join(".ssh/id_test"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(key_mode, 0o600);
    }

    #[test]
    fn hides_missing_presets_and_persists_custom_paths_across_machines() {
        let src_home = tempfile::tempdir().unwrap();
        let dst_home = tempfile::tempdir().unwrap();
        let out_dir = tempfile::tempdir().unwrap();

        fs::write(src_home.path().join(".zshrc"), b"export DEMO=1\n").unwrap();
        let custom_dir = src_home.path().join("Documents/my-workspace");
        fs::create_dir_all(&custom_dir).unwrap();
        fs::write(custom_dir.join("notes.txt"), b"important-notes\n").unwrap();

        // Missing presets (like .aws, .codex/auth.json) must not appear
        let initial = list_candidates_for_home(src_home.path());
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].rel_path, ".zshrc");

        // Adding a custom folder persists it to .cc-switch/secrets-bundle-custom.json
        let added = inspect_custom_path_for_home(src_home.path(), &custom_dir).unwrap();
        assert!(added.is_custom);
        assert_eq!(added.rel_path, "Documents/my-workspace");
        assert!(src_home.path().join(CUSTOM_PATHS_REL_PATH).is_file());

        // Reloading candidates now includes .cc-switch/secrets-bundle-custom.json + custom dir
        let reloaded = list_candidates_for_home(src_home.path());
        assert!(reloaded
            .iter()
            .any(|c| c.rel_path == CUSTOM_PATHS_REL_PATH && !c.is_custom));
        assert!(reloaded
            .iter()
            .any(|c| c.rel_path == "Documents/my-workspace" && c.is_custom));

        // Packing selected items (including persisted custom list) and restoring onto dst_home
        let bundle_path = out_dir.path().join("cross.enc");
        let selected: Vec<String> = reloaded.iter().map(|c| c.rel_path.clone()).collect();
        export_bundle_for_home(src_home.path(), &selected, &bundle_path, "cross-pass").unwrap();

        let preview = preview_bundle_for_home(dst_home.path(), &bundle_path, "cross-pass").unwrap();
        let all_entries: Vec<String> = preview.entries.iter().map(|e| e.rel_path.clone()).collect();
        restore_bundle_for_home(dst_home.path(), &bundle_path, "cross-pass", &all_entries).unwrap();

        // On dst_home, custom dir automatically appears in list_candidates_for_home
        let dst_candidates = list_candidates_for_home(dst_home.path());
        assert!(dst_candidates
            .iter()
            .any(|c| c.rel_path == "Documents/my-workspace" && c.is_custom && c.exists));

        // Removing custom entry cleans up secrets-bundle-custom.json when empty
        remove_custom_path_for_home(dst_home.path(), "Documents/my-workspace").unwrap();
        assert!(!dst_home.path().join(CUSTOM_PATHS_REL_PATH).exists());
    }
}
