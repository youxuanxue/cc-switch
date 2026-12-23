//! Native encrypted secrets & machine-state bundle (replaces the standalone `secrets-bundle` skill).
//!
//! Packs selected files/directories under `$HOME` (with SQLite hot-backup for `.db` files)
//! into a ZIP archive with per-file SHA-256 manifest, then encrypts with OpenSSL
//! `aes-256-cbc -pbkdf2 -iter 600000 -salt` passing the passphrase strictly via process env
//! (`CC_SWITCH_BUNDLE_PASS`) so it never appears on command lines or in logs.

use rusqlite::{
    backup::{Backup, StepResult},
    Connection, OpenFlags,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const BUNDLE_FORMAT_VERSION: u32 = 1;
const MANIFEST_ENTRY_NAME: &str = "bundle-manifest.json";
const OPENSSL_PBKDF2_ITERS: &str = "600000";
const PASS_ENV_KEY: &str = "CC_SWITCH_BUNDLE_PASS";
const DIR_SKIP_NAMES: &[&str] = &[
    ".DS_Store",
    ".git",
    ".gitignore",
    "node_modules",
    "cache.db",
    "Country.mmdb",
    "geoip.metadb",
    "GeoLite2-Country.mmdb",
    "GeoLite2-ASN.mmdb",
    "geosite.dat",
    "geoip.dat",
];
const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const CUSTOM_PATHS_REL_PATH: &str = ".cc-switch/secrets-bundle-custom.json";
const CUSTOM_PATHS_VERSION: u32 = 1;
const SCHEDULE_REL_PATH: &str = ".cc-switch/secrets-bundle-schedule.json";
const KEYCHAIN_SERVICE: &str = "secrets-bundle";
const LATEST_BUNDLE_NAME: &str = "cc-switch-secrets-latest.enc";

static SCHEDULE_RUN_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn schedule_run_lock() -> &'static Mutex<()> {
    SCHEDULE_RUN_LOCK.get_or_init(|| Mutex::new(()))
}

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
        id: "cc-switch-bundle-schedule",
        rel_path: SCHEDULE_REL_PATH,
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

fn is_sqlite_file(path: &Path) -> bool {
    if !is_sqlite_path(path) {
        return false;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    file.read_exact(&mut header).is_ok() && &header == SQLITE_HEADER_MAGIC
}

fn try_sqlite_hot_backup(path: &Path, snap_path: &Path) -> bool {
    let _ = fs::remove_file(snap_path);
    let Ok(src) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return false;
    };
    let _ = src.busy_timeout(Duration::from_millis(50));
    let Ok(mut dst) = Connection::open(snap_path) else {
        return false;
    };
    let Ok(backup) = Backup::new(&src, &mut dst) else {
        return false;
    };

    let mut busy_retries = 0u32;
    loop {
        match backup.step(256) {
            Ok(StepResult::Done) => return true,
            Ok(StepResult::More) => {
                busy_retries = 0;
            }
            Ok(StepResult::Busy | StepResult::Locked) => {
                busy_retries += 1;
                if busy_retries > 20 {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(_) | Err(_) => return false,
        }
    }
}

fn read_file_for_pack(path: &Path, temp_dir: &Path) -> Result<Vec<u8>, String> {
    if is_sqlite_file(path) {
        let snap_path = temp_dir.join("sqlite-snapshot.db");
        let backup_ok = try_sqlite_hot_backup(path, &snap_path);
        if backup_ok {
            let bytes =
                fs::read(&snap_path).map_err(|e| format!("Failed to read SQLite snapshot: {e}"))?;
            let _ = fs::remove_file(&snap_path);
            return Ok(bytes);
        }
        let _ = fs::remove_file(&snap_path);
    }
    fs::read(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))
}

fn copy_private_file_atomic(src: &Path, dst: &Path) -> Result<(), String> {
    if fs::symlink_metadata(dst).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!(
            "Refusing to overwrite symlink destination: {}",
            dst.display()
        ));
    }
    let parent = dst
        .parent()
        .ok_or_else(|| format!("Invalid destination path: {}", dst.display()))?;
    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("Invalid destination filename: {}", dst.display()))?;
    let tmp_path = parent.join(format!(".{file_name}.cc-switch-tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp_path);

    let mut reader =
        File::open(src).map_err(|e| format!("Failed to open {}: {e}", src.display()))?;
    let mut file = create_private_file(&tmp_path)?;
    if let Err(e) = std::io::copy(&mut reader, &mut file).and_then(|_| file.sync_all()) {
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

fn run_openssl_encrypt(input: &Path, output: &Path, passphrase: &str) -> Result<(), String> {
    if fs::symlink_metadata(output).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!(
            "Refusing to overwrite symlink destination: {}",
            output.display()
        ));
    }
    let parent = output
        .parent()
        .ok_or_else(|| format!("Invalid destination path: {}", output.display()))?;
    let file_name = output
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("Invalid destination filename: {}", output.display()))?;
    let tmp_out = parent.join(format!(".{file_name}.cc-switch-tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp_out);
    // Create the hidden temp file with 0o600 upfront so iCloud / other readers never see partial or world-readable output.
    let tmp_file = create_private_file(&tmp_out)?;
    drop(tmp_file);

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
        .arg(&tmp_out)
        .args(["-pass", &format!("env:{PASS_ENV_KEY}")])
        .env(PASS_ENV_KEY, passphrase)
        .output()
        .map_err(|e| {
            let _ = fs::remove_file(&tmp_out);
            format!("Failed to launch openssl: {e}")
        })?;
    if !status.status.success() {
        let _ = fs::remove_file(&tmp_out);
        let stderr = String::from_utf8_lossy(&status.stderr);
        return Err(format!("OpenSSL encryption failed: {}", stderr.trim()));
    }
    set_private_file_permissions(&tmp_out);
    if let Err(e) = File::open(&tmp_out).and_then(|f| f.sync_all()) {
        let _ = fs::remove_file(&tmp_out);
        return Err(format!("Failed to sync {}: {e}", output.display()));
    }
    if let Err(e) = fs::rename(&tmp_out, output) {
        let _ = fs::remove_file(&tmp_out);
        return Err(format!("Failed to replace {}: {e}", output.display()));
    }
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

// ---------------------------------------------------------------------------
// Scheduled Encrypted Backup (iCloud Drive + Keychain)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SecretsBundleScheduleConfig {
    pub enabled: bool,
    pub interval_hours: u32,
    pub retain_count: u32,
    pub target_dir: String,
    #[serde(default)]
    pub selected_rel_paths: Vec<String>,
    #[serde(default)]
    pub last_backup_at: Option<String>,
    #[serde(default)]
    pub last_backup_file: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SecretsBundleScheduleSnapshot {
    pub config: SecretsBundleScheduleConfig,
    pub keychain_passphrase_set: bool,
    pub default_icloud_dir: Option<String>,
}

fn default_icloud_bundle_dir_display(home: &Path) -> Option<String> {
    let icloud_root = home.join("Library/Mobile Documents/com~apple~CloudDocs");
    if icloud_root.is_dir() {
        Some("~/Library/Mobile Documents/com~apple~CloudDocs/secrets-bundle".to_owned())
    } else {
        None
    }
}

fn default_schedule_for_home(home: &Path) -> SecretsBundleScheduleConfig {
    let target = default_icloud_bundle_dir_display(home)
        .unwrap_or_else(|| "~/.cc-switch/secrets-backups".to_owned());
    SecretsBundleScheduleConfig {
        enabled: false,
        interval_hours: 24,
        retain_count: 5,
        target_dir: target,
        selected_rel_paths: Vec::new(),
        last_backup_at: None,
        last_backup_file: None,
        last_error: None,
    }
}

fn normalize_target_dir_for_home(home: &Path, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Backup target directory cannot be empty".to_owned());
    }
    if trimmed == "~" {
        return Ok("~".to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let rel = validate_rel_path(rest)?;
        reject_symlink_ancestors(home, &rel)?;
        return Ok(format!("~/{rel}"));
    }
    let path = Path::new(trimmed);
    if let Ok(rel_os) = path.strip_prefix(home) {
        let rel_str = rel_os.to_string_lossy();
        if rel_str.is_empty() {
            return Ok("~".to_owned());
        }
        let rel = validate_rel_path(&rel_str)?;
        reject_symlink_ancestors(home, &rel)?;
        return Ok(format!("~/{rel}"));
    }
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!(
            "Refusing symlink backup target directory: {trimmed}"
        ));
    }
    Ok(trimmed.to_owned())
}

fn expand_target_dir(home: &Path, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Backup target directory cannot be empty".to_owned());
    }
    let expanded = if trimmed == "~" {
        home.to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        let rel = validate_rel_path(rest)?;
        home.join(rel)
    } else {
        PathBuf::from(trimmed)
    };
    if let Ok(rel_os) = expanded.strip_prefix(home) {
        let rel_str = rel_os.to_string_lossy();
        if !rel_str.is_empty() {
            let rel = validate_rel_path(&rel_str)?;
            reject_symlink_ancestors(home, &rel)?;
        }
    }
    Ok(expanded)
}

fn load_schedule_for_home(home: &Path) -> SecretsBundleScheduleConfig {
    if reject_symlink_ancestors(home, SCHEDULE_REL_PATH).is_err() {
        return default_schedule_for_home(home);
    }
    let path = home.join(SCHEDULE_REL_PATH);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return default_schedule_for_home(home);
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return default_schedule_for_home(home);
    }
    let Ok(raw) = fs::read(&path) else {
        return default_schedule_for_home(home);
    };
    serde_json::from_slice::<SecretsBundleScheduleConfig>(&raw)
        .unwrap_or_else(|_| default_schedule_for_home(home))
}

fn write_schedule_file_unlocked(
    home: &Path,
    config: &SecretsBundleScheduleConfig,
) -> Result<(), String> {
    reject_symlink_ancestors(home, SCHEDULE_REL_PATH)?;
    let path = home.join(SCHEDULE_REL_PATH);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create dir {}: {e}", parent.display()))?;
    }
    let payload = serde_json::to_vec_pretty(config)
        .map_err(|e| format!("Failed to serialize schedule config: {e}"))?;
    write_private_file_atomic(&path, &payload)
}

fn validate_user_schedule_unlocked(
    home: &Path,
    mut config: SecretsBundleScheduleConfig,
) -> Result<SecretsBundleScheduleConfig, String> {
    if config.interval_hours == 0 || config.interval_hours > 720 {
        return Err("Backup interval must be between 1 and 720 hours".to_owned());
    }
    if config.retain_count == 0 || config.retain_count > 100 {
        return Err("Retain count must be between 1 and 100".to_owned());
    }
    config.target_dir = normalize_target_dir_for_home(home, &config.target_dir)?;

    let mut seen = BTreeSet::new();
    let mut validated = Vec::with_capacity(config.selected_rel_paths.len());
    for raw in &config.selected_rel_paths {
        let rel = validate_rel_path(raw)?;
        if seen.insert(rel.clone()) {
            validated.push(rel);
        }
    }
    config.selected_rel_paths = validated;

    if config.enabled && config.selected_rel_paths.is_empty() {
        return Err(
            "Select at least one file or directory before enabling scheduled backup".to_owned(),
        );
    }
    Ok(config)
}

fn save_schedule_for_home(
    home: &Path,
    config: SecretsBundleScheduleConfig,
) -> Result<SecretsBundleScheduleConfig, String> {
    let _guard = schedule_run_lock()
        .lock()
        .map_err(|_| "Schedule lock poisoned".to_owned())?;
    let mut normalized = validate_user_schedule_unlocked(home, config)?;

    let path = home.join(SCHEDULE_REL_PATH);
    if path.is_file() {
        let prev = load_schedule_for_home(home);
        normalized.last_backup_at = prev.last_backup_at;
        normalized.last_backup_file = prev.last_backup_file;
        normalized.last_error = prev.last_error;
    }

    write_schedule_file_unlocked(home, &normalized)?;
    Ok(normalized)
}

fn record_schedule_error_for_home(home: &Path, err: &str) {
    let Ok(_guard) = schedule_run_lock().lock() else {
        return;
    };
    let mut config = load_schedule_for_home(home);
    config.last_error = Some(err.to_owned());
    let _ = write_schedule_file_unlocked(home, &config);
}

fn keychain_account_name() -> String {
    std::env::var("USER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            resolve_home()
                .ok()
                .and_then(|h| h.file_name().map(|n| n.to_string_lossy().into_owned()))
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "default".to_owned())
}

fn has_keychain_passphrase() -> bool {
    if std::env::consts::OS != "macos" {
        return false;
    }
    let acct = keychain_account_name();
    let by_acct = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", KEYCHAIN_SERVICE, "-a", &acct])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if by_acct {
        return true;
    }
    Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", KEYCHAIN_SERVICE])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn read_keychain_passphrase() -> Result<String, String> {
    if std::env::consts::OS != "macos" {
        return Err("Keychain passphrase storage is only available on macOS".to_owned());
    }
    let acct = keychain_account_name();
    let out = Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            &acct,
            "-w",
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Failed to run security CLI: {e}"))?;
    let out = if out.status.success() {
        out
    } else {
        Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", KEYCHAIN_SERVICE, "-w"])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("Failed to run security CLI: {e}"))?
    };
    if !out.status.success() {
        return Err("No secrets-bundle passphrase found in macOS Login Keychain".to_owned());
    }
    let raw = String::from_utf8(out.stdout)
        .map_err(|_| "Keychain passphrase is not valid UTF-8".to_owned())?;
    let phrase = raw.trim_end_matches(['\r', '\n']).to_owned();
    validate_passphrase(&phrase)?;
    Ok(phrase)
}

fn set_keychain_passphrase(passphrase: Option<&str>) -> Result<bool, String> {
    if std::env::consts::OS != "macos" {
        return Err("Keychain passphrase storage is only available on macOS".to_owned());
    }
    let acct = keychain_account_name();
    match passphrase.filter(|s| !s.trim().is_empty()) {
        None => {
            let _ = Command::new("/usr/bin/security")
                .args([
                    "delete-generic-password",
                    "-s",
                    KEYCHAIN_SERVICE,
                    "-a",
                    &acct,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = Command::new("/usr/bin/security")
                .args(["delete-generic-password", "-s", KEYCHAIN_SERVICE])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            Ok(false)
        }
        Some(phrase) => {
            validate_passphrase(phrase)?;
            if phrase.contains('\n') || phrase.contains('\r') {
                return Err("Passphrase cannot contain newline characters".to_owned());
            }
            let escaped = phrase.replace('\\', "\\\\").replace('"', "\\\"");
            let line = format!(
                "add-generic-password -U -s \"{KEYCHAIN_SERVICE}\" -a \"{acct}\" -w \"{escaped}\" -T \"/usr/bin/security\"\n"
            );
            let mut child = Command::new("/usr/bin/security")
                .arg("-i")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("Failed to spawn security -i: {e}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(line.as_bytes())
                    .map_err(|e| format!("Failed to write Keychain command: {e}"))?;
            }
            let output = child
                .wait_with_output()
                .map_err(|e| format!("Failed waiting for security -i: {e}"))?;
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !output.status.success() || !stderr.trim().is_empty() {
                return Err(format!(
                    "Failed to save passphrase to Keychain: {}",
                    stderr.trim()
                ));
            }
            Ok(true)
        }
    }
}

fn prune_old_scheduled_bundles(target_dir: &Path, retain_count: usize) {
    let Ok(entries) = fs::read_dir(target_dir) else {
        return;
    };
    let mut bundles: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let Ok(meta) = fs::symlink_metadata(p) else {
                return false;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                return false;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            name.starts_with("cc-switch-secrets-")
                && name.ends_with(".enc")
                && name != LATEST_BUNDLE_NAME
        })
        .collect();
    bundles.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    for old in bundles.into_iter().skip(retain_count) {
        let _ = fs::remove_file(old);
    }
}

fn is_schedule_due(
    config: &SecretsBundleScheduleConfig,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    if !config.enabled || config.interval_hours == 0 {
        return false;
    }
    let Some(last_str) = &config.last_backup_at else {
        return true;
    };
    let Ok(last_dt) = chrono::DateTime::parse_from_rfc3339(last_str) else {
        return true;
    };
    (now - last_dt.with_timezone(&chrono::Utc))
        >= chrono::Duration::hours(i64::from(config.interval_hours))
}

fn execute_scheduled_backup_for_home(
    home: &Path,
    passphrase: &str,
    force: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<SecretsBundleExportResult>, String> {
    let _guard = schedule_run_lock()
        .lock()
        .map_err(|_| "Schedule lock poisoned".to_owned())?;
    let mut config = load_schedule_for_home(home);
    if !force && !is_schedule_due(&config, now) {
        return Ok(None);
    }

    let target_dir = match expand_target_dir(home, &config.target_dir) {
        Ok(dir) => dir,
        Err(err) => {
            config.last_error = Some(err.clone());
            let _ = write_schedule_file_unlocked(home, &config);
            return Err(err);
        }
    };
    if fs::symlink_metadata(&target_dir).is_ok_and(|m| m.file_type().is_symlink()) {
        let err = format!(
            "Refusing symlink backup target directory: {}",
            target_dir.display()
        );
        config.last_error = Some(err.clone());
        let _ = write_schedule_file_unlocked(home, &config);
        return Err(err);
    }
    if let Err(e) = fs::create_dir_all(&target_dir) {
        let err = format!("Failed to create target dir {}: {e}", target_dir.display());
        config.last_error = Some(err.clone());
        let _ = write_schedule_file_unlocked(home, &config);
        return Err(err);
    }

    if config.selected_rel_paths.is_empty() {
        let err = "Select at least one file or directory for scheduled backup".to_owned();
        config.last_error = Some(err.clone());
        let _ = write_schedule_file_unlocked(home, &config);
        return Err(err);
    }

    let mut rel_paths: Vec<String> = config
        .selected_rel_paths
        .iter()
        .filter(|p| home.join(p).exists())
        .cloned()
        .collect();
    for extra in [CUSTOM_PATHS_REL_PATH, SCHEDULE_REL_PATH] {
        if home.join(extra).is_file() && !rel_paths.iter().any(|p| p == extra) {
            rel_paths.push(extra.to_owned());
        }
    }

    let filename = format!("cc-switch-secrets-{}.enc", now.format("%Y%m%d-%H%M%S"));
    let out_path = target_dir.join(&filename);
    let res = match export_bundle_for_home(home, &rel_paths, &out_path, passphrase) {
        Ok(r) => r,
        Err(err) => {
            config.last_error = Some(err.clone());
            let _ = write_schedule_file_unlocked(home, &config);
            return Err(err);
        }
    };

    // Update cc-switch-secrets-latest.enc atomically
    let latest_path = target_dir.join(LATEST_BUNDLE_NAME);
    let _ = copy_private_file_atomic(&out_path, &latest_path);

    prune_old_scheduled_bundles(&target_dir, config.retain_count as usize);

    config.last_backup_at = Some(now.to_rfc3339());
    config.last_backup_file = Some(out_path.to_string_lossy().into_owned());
    config.last_error = None;
    let _ = write_schedule_file_unlocked(home, &config);

    Ok(Some(res))
}

fn run_scheduled_backup_with_passphrase<F>(
    home: &Path,
    force: bool,
    now: chrono::DateTime<chrono::Utc>,
    load_passphrase: F,
) -> Result<Option<SecretsBundleExportResult>, String>
where
    F: FnOnce() -> Result<String, String>,
{
    if !force {
        let config = load_schedule_for_home(home);
        if !is_schedule_due(&config, now) {
            return Ok(None);
        }
    }
    let passphrase = match load_passphrase() {
        Ok(phrase) => phrase,
        Err(err) => {
            record_schedule_error_for_home(home, &err);
            return Err(err);
        }
    };
    execute_scheduled_backup_for_home(home, &passphrase, force, now)
}

pub fn get_schedule_snapshot() -> Result<SecretsBundleScheduleSnapshot, String> {
    let home = resolve_home()?;
    Ok(SecretsBundleScheduleSnapshot {
        config: load_schedule_for_home(&home),
        keychain_passphrase_set: has_keychain_passphrase(),
        default_icloud_dir: default_icloud_bundle_dir_display(&home),
    })
}

pub fn save_schedule(
    config: SecretsBundleScheduleConfig,
) -> Result<SecretsBundleScheduleSnapshot, String> {
    let home = resolve_home()?;
    let saved = save_schedule_for_home(&home, config)?;
    Ok(SecretsBundleScheduleSnapshot {
        config: saved,
        keychain_passphrase_set: has_keychain_passphrase(),
        default_icloud_dir: default_icloud_bundle_dir_display(&home),
    })
}

pub fn update_keychain_passphrase(
    passphrase: Option<String>,
) -> Result<SecretsBundleScheduleSnapshot, String> {
    let home = resolve_home()?;
    let set = set_keychain_passphrase(passphrase.as_deref())?;
    Ok(SecretsBundleScheduleSnapshot {
        config: load_schedule_for_home(&home),
        keychain_passphrase_set: set,
        default_icloud_dir: default_icloud_bundle_dir_display(&home),
    })
}

pub fn run_scheduled_backup_now() -> Result<SecretsBundleScheduleSnapshot, String> {
    let home = resolve_home()?;
    let _ = run_scheduled_backup_with_passphrase(
        &home,
        true,
        chrono::Utc::now(),
        read_keychain_passphrase,
    )?;
    get_schedule_snapshot()
}

pub fn run_scheduled_backup_if_due() -> Result<bool, String> {
    let home = resolve_home()?;
    Ok(run_scheduled_backup_with_passphrase(
        &home,
        false,
        chrono::Utc::now(),
        read_keychain_passphrase,
    )?
    .is_some())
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
    fn scheduled_backup_respects_interval_writes_latest_and_prunes_old_files() {
        let home = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();

        fs::write(home.path().join(".zshrc"), b"export SCHED=1\n").unwrap();
        // Unrelated file in target_dir must never be touched by retention pruning
        fs::write(target_dir.path().join("notes.txt"), b"keep-me").unwrap();

        let cfg = SecretsBundleScheduleConfig {
            enabled: false,
            interval_hours: 24,
            retain_count: 2,
            target_dir: target_dir.path().to_string_lossy().into_owned(),
            selected_rel_paths: vec![".zshrc".to_owned()],
            last_backup_at: None,
            last_backup_file: None,
            last_error: None,
        };
        save_schedule_for_home(home.path(), cfg.clone()).unwrap();

        let t0 = chrono::DateTime::parse_from_rfc3339("2026-12-19T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        // Disabled -> must skip
        assert!(
            execute_scheduled_backup_for_home(home.path(), "sched-pass", false, t0)
                .unwrap()
                .is_none()
        );

        // Enable & run at t0
        let mut enabled_cfg = cfg;
        enabled_cfg.enabled = true;
        save_schedule_for_home(home.path(), enabled_cfg).unwrap();
        let r0 = execute_scheduled_backup_for_home(home.path(), "sched-pass", false, t0)
            .unwrap()
            .expect("first scheduled backup should run");
        assert_eq!(r0.file_count, 2);
        assert!(target_dir
            .path()
            .join("cc-switch-secrets-20261219-000000.enc")
            .is_file());
        assert!(target_dir.path().join(LATEST_BUNDLE_NAME).is_file());

        // 1 hour later (< 24h) -> must skip when force=false
        let t_early = t0 + chrono::Duration::hours(1);
        assert!(
            execute_scheduled_backup_for_home(home.path(), "sched-pass", false, t_early)
                .unwrap()
                .is_none()
        );

        // 25 hours later (t1) and 50 hours later (t2) -> retain_count=2 prunes t0
        let t1 = t0 + chrono::Duration::hours(25);
        let t2 = t0 + chrono::Duration::hours(50);
        execute_scheduled_backup_for_home(home.path(), "sched-pass", false, t1)
            .unwrap()
            .unwrap();
        execute_scheduled_backup_for_home(home.path(), "sched-pass", false, t2)
            .unwrap()
            .unwrap();

        assert!(!target_dir
            .path()
            .join("cc-switch-secrets-20261219-000000.enc")
            .exists());
        assert!(target_dir
            .path()
            .join("cc-switch-secrets-20261220-010000.enc")
            .is_file());
        assert!(target_dir
            .path()
            .join("cc-switch-secrets-20261221-020000.enc")
            .is_file());
        assert!(target_dir.path().join(LATEST_BUNDLE_NAME).is_file());
        assert!(target_dir.path().join("notes.txt").is_file());

        // Verify latest copy is decryptable
        let preview = preview_bundle_for_home(
            home.path(),
            &target_dir.path().join(LATEST_BUNDLE_NAME),
            "sched-pass",
        )
        .unwrap();
        assert_eq!(preview.entries.len(), 2);
        assert!(preview.entries.iter().any(|e| e.rel_path == ".zshrc"));
        assert!(preview
            .entries
            .iter()
            .any(|e| e.rel_path == SCHEDULE_REL_PATH));
    }

    #[test]
    fn schedule_persists_first_failure_and_keychain_error_normalizes_home_paths_and_preserves_runtime_state(
    ) {
        let home = tempfile::tempdir().unwrap();
        fs::write(home.path().join(".zshrc"), b"export DEMO=1\n").unwrap();

        // 1. Empty selection with enabled=true must be rejected
        let empty_enabled = SecretsBundleScheduleConfig {
            enabled: true,
            interval_hours: 24,
            retain_count: 5,
            target_dir: "~/.cc-switch/secrets-backups".to_owned(),
            selected_rel_paths: vec![],
            last_backup_at: None,
            last_backup_file: None,
            last_error: None,
        };
        assert!(save_schedule_for_home(home.path(), empty_enabled).is_err());

        // 2. Absolute path under $HOME normalizes to ~/... for cross-machine portability
        let abs_icloud = home
            .path()
            .join("Library/Mobile Documents/com~apple~CloudDocs/secrets-bundle");
        let saved = save_schedule_for_home(
            home.path(),
            SecretsBundleScheduleConfig {
                enabled: true,
                interval_hours: 12,
                retain_count: 3,
                target_dir: abs_icloud.to_string_lossy().into_owned(),
                selected_rel_paths: vec![".zshrc".to_owned(), ".zshrc".to_owned()],
                last_backup_at: None,
                last_backup_file: None,
                last_error: None,
            },
        )
        .unwrap();
        assert_eq!(
            saved.target_dir,
            "~/Library/Mobile Documents/com~apple~CloudDocs/secrets-bundle"
        );
        assert_eq!(saved.selected_rel_paths, vec![".zshrc".to_owned()]);

        let t0 = chrono::DateTime::parse_from_rfc3339("2026-12-19T04:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);

        // 3. Keychain failure before first backup must persist last_error on disk
        let err = run_scheduled_backup_with_passphrase(home.path(), false, t0, || {
            Err("No secrets-bundle passphrase found in macOS Login Keychain".to_owned())
        })
        .unwrap_err();
        assert!(err.contains("Keychain"));
        let after_kc_err = load_schedule_for_home(home.path());
        assert_eq!(
            after_kc_err.last_error.as_deref(),
            Some("No secrets-bundle passphrase found in macOS Login Keychain")
        );
        assert!(after_kc_err.last_backup_at.is_none());

        // 4. First execution failure (short passphrase) must also persist last_error when last_backup_at is None
        let exec_err =
            run_scheduled_backup_with_passphrase(home.path(), true, t0, || Ok("bad".to_owned()))
                .unwrap_err();
        assert!(exec_err.contains("4 characters"));
        let after_exec_err = load_schedule_for_home(home.path());
        assert_eq!(
            after_exec_err.last_error.as_deref(),
            Some("Passphrase must be at least 4 characters")
        );

        // 5. Successful run clears last_error & records last_backup_at; subsequent save_schedule preserves it
        run_scheduled_backup_with_passphrase(home.path(), true, t0, || {
            Ok(" valid-pass ".to_owned())
        })
        .unwrap()
        .expect("backup should succeed");
        let after_ok = load_schedule_for_home(home.path());
        assert!(after_ok.last_error.is_none());
        assert_eq!(
            after_ok.last_backup_at.as_deref(),
            Some("2026-12-19T04:00:00+00:00")
        );

        // User saves updated interval with stale last_backup_at: None -> runtime fields stay intact
        let updated = save_schedule_for_home(
            home.path(),
            SecretsBundleScheduleConfig {
                enabled: true,
                interval_hours: 6,
                retain_count: 3,
                target_dir: saved.target_dir,
                selected_rel_paths: vec![".zshrc".to_owned()],
                last_backup_at: None,
                last_backup_file: None,
                last_error: None,
            },
        )
        .unwrap();
        assert_eq!(updated.interval_hours, 6);
        assert_eq!(
            updated.last_backup_at.as_deref(),
            Some("2026-12-19T04:00:00+00:00")
        );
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

    #[test]
    fn skips_clash_runtime_caches_and_does_not_hang_on_non_sqlite_or_exclusively_locked_db() {
        let src_home = tempfile::tempdir().unwrap();
        let dst_home = tempfile::tempdir().unwrap();
        let out_dir = tempfile::tempdir().unwrap();

        // 1. Clash directory with runtime caches (bbolt cache.db + Country.mmdb) + real config.yaml
        let clash_dir = src_home.path().join(".config/clash");
        fs::create_dir_all(&clash_dir).unwrap();
        fs::write(clash_dir.join("config.yaml"), b"port: 7890\n").unwrap();
        fs::write(
            clash_dir.join("flclash-or4.yaml"),
            b"mixed-port: 7890\nallow-lan: true\nbind-address: 0.0.0.0\n",
        )
        .unwrap();
        fs::write(clash_dir.join("cache.db"), b"bbolt-non-sqlite-cache").unwrap();
        fs::write(clash_dir.join("Country.mmdb"), vec![0xab; 1024]).unwrap();

        // 2. Non-SQLite .db file outside skip list must bypass SQLite hot-backup cleanly
        let bbolt_path = src_home.path().join(".custom-bbolt.db");
        fs::write(&bbolt_path, b"not-a-sqlite-file-at-all").unwrap();
        assert!(!is_sqlite_file(&bbolt_path));

        // 3. Real SQLite DB held under an exclusive write transaction must not hang forever
        let locked_db_path = src_home.path().join(".locked.db");
        let locker = Connection::open(&locked_db_path).unwrap();
        locker
            .execute("CREATE TABLE items (id INTEGER PRIMARY KEY, val TEXT)", [])
            .unwrap();
        locker
            .execute("INSERT INTO items (id, val) VALUES (1, 'ok')", [])
            .unwrap();
        assert!(is_sqlite_file(&locked_db_path));
        locker
            .execute_batch("BEGIN EXCLUSIVE; INSERT INTO items (id, val) VALUES (2, 'pending');")
            .unwrap();

        let bundle_path = out_dir.path().join("lock-safe.enc");
        let started = std::time::Instant::now();
        let export = export_bundle_for_home(
            src_home.path(),
            &[
                ".config/clash".to_owned(),
                ".custom-bbolt.db".to_owned(),
                ".locked.db".to_owned(),
            ],
            &bundle_path,
            "lock-pass",
        )
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(export.file_count, 4);

        drop(locker);

        let preview = preview_bundle_for_home(dst_home.path(), &bundle_path, "lock-pass").unwrap();
        let rels: Vec<&str> = preview
            .entries
            .iter()
            .map(|e| e.rel_path.as_str())
            .collect();
        assert!(rels.contains(&".config/clash/config.yaml"));
        assert!(rels.contains(&".config/clash/flclash-or4.yaml"));
        assert!(!rels.contains(&".config/clash/cache.db"));
        assert!(!rels.contains(&".config/clash/Country.mmdb"));
        assert!(rels.contains(&".custom-bbolt.db"));
        assert!(rels.contains(&".locked.db"));
    }
}
