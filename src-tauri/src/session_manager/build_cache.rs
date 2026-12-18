//! Safe Go & Cargo build-cache scanner and pruner (replaces the standalone `host-clean` skill).
//!
//! Only inspects/prunes stale top-level entries inside cleanable build-cache buckets
//! (`go/build`, `go/tmp`, `golangci-lint`, `cargo/target`, plus any explicitly configured
//! `GOCACHE`, `GOTMPDIR`, `GOLANGCI_LINT_CACHE`, `CARGO_TARGET_DIR`).
//! Never touches `GOMODCACHE` (`go/mod`), never follows symlinks, and never touches
//! any directory that looks like a Git repository (`.git`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const DEFAULT_STALE_DAYS: u32 = 14;
const DEFAULT_VOLUME_ROOT: &str = "/Volumes/DevCache";
const CLEANABLE_SUBDIRS: &[&str] = &["go/build", "go/tmp", "golangci-lint", "cargo/target"];
const CLEANABLE_ENV_VARS: &[&str] = &[
    "GOCACHE",
    "GOTMPDIR",
    "GOLANGCI_LINT_CACHE",
    "CARGO_TARGET_DIR",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BuildCacheScanReport {
    pub cache_root: String,
    pub days: u32,
    pub stale_entries: u32,
    pub reclaimable_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BuildCachePruneReport {
    pub removed_entries: u32,
    pub reclaimed_bytes: u64,
    pub errors: Vec<String>,
}

fn clamp_days(days: Option<u32>) -> u32 {
    days.unwrap_or(DEFAULT_STALE_DAYS).clamp(1, 3650)
}

fn resolve_cache_root() -> PathBuf {
    if let Ok(raw) = std::env::var("HOST_CLEAN_CACHE_ROOT") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let vol = Path::new(DEFAULT_VOLUME_ROOT);
    if vol.is_dir() {
        return vol.to_path_buf();
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cache")
        .join("dev-boundary")
}

fn is_forbidden_bucket(path: &Path) -> bool {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    // Reject filesystem root or shallow top-level dirs like /tmp, /Users, /Volumes.
    if canonical.components().count() <= 2 {
        return true;
    }
    // Reject $HOME or any ancestor of $HOME.
    if let Some(home) = dirs::home_dir() {
        let home_canon = fs::canonicalize(&home).unwrap_or(home);
        if home_canon.starts_with(&canonical) {
            return true;
        }
    }
    // Reject system temp directories.
    let mut forbidden_temps = vec![
        PathBuf::from("/tmp"),
        PathBuf::from("/private/tmp"),
        PathBuf::from("/var/tmp"),
        PathBuf::from("/private/var/tmp"),
        std::env::temp_dir(),
    ];
    for t in forbidden_temps.drain(..) {
        let tc = fs::canonicalize(&t).unwrap_or(t);
        if canonical == tc {
            return true;
        }
    }
    false
}

fn collect_cleanable_buckets(root: &Path, include_env_overrides: bool) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut buckets = Vec::new();
    let mut push_if_safe = |candidate: PathBuf| {
        let Ok(meta) = fs::symlink_metadata(&candidate) else {
            return;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return;
        }
        // Guard: never clean inside a Git repository root or system/home root.
        if candidate.join(".git").exists() || is_forbidden_bucket(&candidate) {
            return;
        }
        let canonical = fs::canonicalize(&candidate).unwrap_or(candidate);
        if seen.insert(canonical.clone()) {
            buckets.push(canonical);
        }
    };

    for rel in CLEANABLE_SUBDIRS {
        push_if_safe(root.join(rel));
    }
    if include_env_overrides {
        for var in CLEANABLE_ENV_VARS {
            if let Ok(raw) = std::env::var(var) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    push_if_safe(PathBuf::from(trimmed));
                }
            }
        }
    }
    buckets
}

fn entry_size_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total: u64 = 0;
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        total = total.saturating_add(entry_size_bytes(&entry.path()));
    }
    total
}

fn latest_modified(path: &Path) -> Option<SystemTime> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    let mut newest = meta.modified().ok()?;
    if meta.is_dir() {
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                if let Some(child_ts) = latest_modified(&entry.path()) {
                    if child_ts > newest {
                        newest = child_ts;
                    }
                }
            }
        }
    }
    Some(newest)
}

fn collect_stale_entries(buckets: &[PathBuf], cutoff: SystemTime) -> Vec<(PathBuf, u64)> {
    let mut stale = Vec::new();
    for bucket in buckets {
        let Ok(entries) = fs::read_dir(bucket) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            // Extra safety: skip any child that looks like a Git repo.
            if meta.is_dir() && path.join(".git").exists() {
                continue;
            }
            let Some(modified) = latest_modified(&path) else {
                continue;
            };
            if modified < cutoff {
                let size = entry_size_bytes(&path);
                stale.push((path, size));
            }
        }
    }
    stale
}

pub fn scan_stale_build_caches(days: Option<u32>) -> Result<BuildCacheScanReport, String> {
    let days = clamp_days(days);
    let root = resolve_cache_root();
    let buckets = collect_cleanable_buckets(&root, true);
    scan_buckets(&root, &buckets, days, SystemTime::now())
}

pub fn prune_stale_build_caches(days: Option<u32>) -> Result<BuildCachePruneReport, String> {
    let days = clamp_days(days);
    let root = resolve_cache_root();
    let buckets = collect_cleanable_buckets(&root, true);
    prune_buckets(&buckets, days, SystemTime::now())
}

fn scan_buckets(
    root: &Path,
    buckets: &[PathBuf],
    days: u32,
    now: SystemTime,
) -> Result<BuildCacheScanReport, String> {
    let cutoff = now
        .checked_sub(Duration::from_secs(u64::from(days) * 86_400))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let stale = collect_stale_entries(buckets, cutoff);
    let reclaimable_bytes = stale
        .iter()
        .fold(0u64, |acc, (_, sz)| acc.saturating_add(*sz));
    Ok(BuildCacheScanReport {
        cache_root: root.to_string_lossy().into_owned(),
        days,
        stale_entries: stale.len() as u32,
        reclaimable_bytes,
    })
}

fn prune_buckets(
    buckets: &[PathBuf],
    days: u32,
    now: SystemTime,
) -> Result<BuildCachePruneReport, String> {
    let cutoff = now
        .checked_sub(Duration::from_secs(u64::from(days) * 86_400))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let stale = collect_stale_entries(buckets, cutoff);
    let mut removed_entries: u32 = 0;
    let mut reclaimed_bytes: u64 = 0;
    let mut errors = Vec::new();

    for (path, size) in stale {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let outcome = if meta.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match outcome {
            Ok(()) => {
                removed_entries += 1;
                reclaimed_bytes = reclaimed_bytes.saturating_add(size);
            }
            Err(err) => {
                errors.push(format!("{}: {err}", path.display()));
            }
        }
    }

    Ok(BuildCachePruneReport {
        removed_entries,
        reclaimed_bytes,
        errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::FileTimes;

    fn set_age_days(path: &Path, now: SystemTime, days: u64) {
        let ts = now - Duration::from_secs(days * 86_400);
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_times(FileTimes::new().set_modified(ts)).unwrap();
    }

    #[test]
    fn scans_and_prunes_only_stale_entries_and_preserves_fresh_and_go_mod() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let now = SystemTime::now();

        let go_build = root.join("go/build");
        let go_mod = root.join("go/mod");
        let cargo_target = root.join("cargo/target");
        fs::create_dir_all(&go_build).unwrap();
        fs::create_dir_all(&go_mod).unwrap();
        fs::create_dir_all(&cargo_target).unwrap();

        let stale_file = go_build.join("old-artifact.a");
        fs::write(&stale_file, vec![b'x'; 2048]).unwrap();
        set_age_days(&stale_file, now, 30);

        let fresh_file = cargo_target.join("fresh.rlib");
        fs::write(&fresh_file, vec![b'y'; 4096]).unwrap();

        let mod_file = go_mod.join("module.zip");
        fs::write(&mod_file, vec![b'z'; 1024]).unwrap();
        set_age_days(&mod_file, now, 60);

        let buckets = collect_cleanable_buckets(root, false);
        let scan = scan_buckets(root, &buckets, 14, now).unwrap();
        assert_eq!(scan.stale_entries, 1);
        assert_eq!(scan.reclaimable_bytes, 2048);

        let pruned = prune_buckets(&buckets, 14, now).unwrap();
        assert_eq!(pruned.removed_entries, 1);
        assert_eq!(pruned.reclaimed_bytes, 2048);
        assert!(pruned.errors.is_empty());

        assert!(!stale_file.exists());
        assert!(fresh_file.exists());
        assert!(mod_file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn skips_symlinks_and_git_repositories() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let now = SystemTime::now();

        let cargo_target = root.join("cargo/target");
        fs::create_dir_all(&cargo_target).unwrap();

        let external = temp.path().join("important.txt");
        fs::write(&external, b"keep-me").unwrap();
        set_age_days(&external, now, 45);
        std::os::unix::fs::symlink(&external, cargo_target.join("link-to-external")).unwrap();

        let fake_repo = cargo_target.join("repo-inside-cache");
        fs::create_dir_all(fake_repo.join(".git")).unwrap();
        fs::write(fake_repo.join("README.md"), b"repo").unwrap();

        let buckets = collect_cleanable_buckets(root, false);
        let pruned = prune_buckets(&buckets, 14, now).unwrap();
        assert_eq!(pruned.removed_entries, 0);
        assert!(external.exists());
        assert!(fake_repo.exists());
    }

    #[test]
    fn rejects_system_temp_and_home_root_buckets() {
        assert!(is_forbidden_bucket(Path::new("/")));
        assert!(is_forbidden_bucket(&std::env::temp_dir()));
        if let Some(home) = dirs::home_dir() {
            assert!(is_forbidden_bucket(&home));
        }
    }

    #[test]
    fn preserves_directory_with_fresh_nested_file_even_if_parent_dir_is_old() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();

        let cargo_target = root.join("cargo/target");
        let debug_deps = cargo_target.join("debug/deps");
        fs::create_dir_all(&debug_deps).unwrap();

        let fresh_rlib = debug_deps.join("active.rlib");
        fs::write(&fresh_rlib, vec![b'a'; 1024]).unwrap();

        // Advance logical "now" by 30 days so `debug/` directory mtime is 30d old,
        // while `active.rlib` inside `debug/deps/` is freshly modified at `future_now`.
        let future_now = SystemTime::now() + Duration::from_secs(30 * 86_400);
        let file = fs::File::options().write(true).open(&fresh_rlib).unwrap();
        file.set_times(FileTimes::new().set_modified(future_now))
            .unwrap();

        let buckets = collect_cleanable_buckets(root, false);
        let scan = scan_buckets(root, &buckets, 14, future_now).unwrap();
        assert_eq!(scan.stale_entries, 0);
        assert_eq!(scan.reclaimable_bytes, 0);

        let pruned = prune_buckets(&buckets, 14, future_now).unwrap();
        assert_eq!(pruned.removed_entries, 0);
        assert!(fresh_rlib.exists());
    }
}
