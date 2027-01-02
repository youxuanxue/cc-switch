//! Device-local managed projects registry shared by Desktop UI and `cc-switch platform` CLI.
//!
//! Stored privately under `<device_root>/projects.json` (never cloud-synced).
//! Writes are atomic (`0600`) and serialized under `locks/platform.lock`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::device::write_private_atomic;
use super::lock::{LockRole, ProcessLock};

const REGISTRY_SCHEMA: u32 = 1;
const REGISTRY_FILE: &str = "projects.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ManagedProjectsFile {
    schema: u32,
    projects: Vec<String>,
}

fn registry_path(device_root: &Path) -> PathBuf {
    device_root.join(REGISTRY_FILE)
}

pub(crate) fn canonicalize_or_normalize(path: &Path) -> String {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon.to_string_lossy().into_owned();
    }

    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                } else {
                    normalized.push(comp.as_os_str());
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                normalized.push(comp.as_os_str());
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        normalized = path.to_path_buf();
    }

    let mut ancestor = normalized.as_path();
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        if let Ok(canon_ancestor) = fs::canonicalize(ancestor) {
            let mut result = canon_ancestor;
            for seg in tail.into_iter().rev() {
                result.push(seg);
            }
            return result.to_string_lossy().into_owned();
        }
        match (ancestor.parent(), ancestor.file_name()) {
            (Some(parent), Some(name)) if parent != ancestor => {
                tail.push(name.to_os_string());
                ancestor = parent;
            }
            _ => break,
        }
    }

    normalized.to_string_lossy().into_owned()
}

fn read_registry(device_root: &Path) -> Result<Vec<String>, String> {
    let path = registry_path(device_root);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&path).map_err(|e| format!("read managed projects: {e}"))?;
    let parsed: ManagedProjectsFile =
        serde_json::from_str(&raw).map_err(|e| format!("parse managed projects: {e}"))?;
    if parsed.schema != REGISTRY_SCHEMA {
        return Err(format!(
            "unsupported managed projects schema: {}",
            parsed.schema
        ));
    }
    let mut set = BTreeSet::new();
    for entry in parsed.projects {
        let trimmed = entry.trim();
        if !trimmed.is_empty() {
            set.insert(trimmed.to_owned());
        }
    }
    Ok(set.into_iter().collect())
}

fn write_registry(device_root: &Path, projects: &[String]) -> Result<(), String> {
    let payload = ManagedProjectsFile {
        schema: REGISTRY_SCHEMA,
        projects: projects.to_vec(),
    };
    let mut bytes =
        serde_json::to_vec_pretty(&payload).map_err(|e| format!("encode managed projects: {e}"))?;
    bytes.push(b'\n');
    write_private_atomic(&registry_path(device_root), &bytes)
        .map_err(|e| format!("write managed projects: {e}"))
}

/// Read the canonical sorted list of device-registered managed project paths.
pub fn list_managed_projects(device_root: &Path) -> Result<Vec<String>, String> {
    read_registry(device_root)
}

/// Register project path(s) while the caller already holds `locks/platform.lock`.
pub(crate) fn register_managed_projects_unlocked(
    device_root: &Path,
    paths: &[PathBuf],
) -> Result<Vec<String>, String> {
    let mut set: BTreeSet<String> = read_registry(device_root)?.into_iter().collect();
    for path in paths {
        if path.as_os_str().is_empty() {
            continue;
        }
        set.insert(canonicalize_or_normalize(path));
    }
    let next: Vec<String> = set.into_iter().collect();
    write_registry(device_root, &next)?;
    Ok(next)
}

/// Acquire the cross-process platform lock and register project path(s).
pub fn register_managed_projects(
    device_root: &Path,
    paths: &[PathBuf],
    role: LockRole,
) -> Result<Vec<String>, String> {
    let _lock = ProcessLock::new(device_root.join("locks/platform.lock"), role)
        .acquire()
        .map_err(|_| "operation_lock_busy".to_owned())?;
    register_managed_projects_unlocked(device_root, paths)
}

/// Acquire the cross-process platform lock and remove project path(s).
/// Matches both the raw path and its canonicalized form so deleted directories
/// can still be unregistered cleanly.
pub fn unregister_managed_projects(
    device_root: &Path,
    paths: &[PathBuf],
    role: LockRole,
) -> Result<Vec<String>, String> {
    let _lock = ProcessLock::new(device_root.join("locks/platform.lock"), role)
        .acquire()
        .map_err(|_| "operation_lock_busy".to_owned())?;
    let mut remove_set = BTreeSet::new();
    for path in paths {
        let raw = path.to_string_lossy().into_owned();
        if !raw.trim().is_empty() {
            remove_set.insert(raw);
            remove_set.insert(canonicalize_or_normalize(path));
        }
    }
    let next: Vec<String> = read_registry(device_root)?
        .into_iter()
        .filter(|entry| {
            !remove_set.contains(entry)
                && !remove_set.contains(&canonicalize_or_normalize(Path::new(entry)))
        })
        .collect();
    write_registry(device_root, &next)?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_missing_registry_returns_empty() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            list_managed_projects(temp.path()).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn register_dedups_sorts_and_unregister_handles_missing_dir() {
        let temp = tempfile::tempdir().unwrap();
        let device = temp.path().join("device");
        let alpha = temp.path().join("alpha");
        let beta = temp.path().join("beta");
        fs::create_dir_all(&alpha).unwrap();
        fs::create_dir_all(&beta).unwrap();

        let alpha_canon = fs::canonicalize(&alpha)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let beta_canon = fs::canonicalize(&beta)
            .unwrap()
            .to_string_lossy()
            .into_owned();

        let registered = register_managed_projects(
            &device,
            &[beta.clone(), alpha.clone(), alpha.clone()],
            LockRole::Cli,
        )
        .unwrap();
        assert_eq!(registered, vec![alpha_canon.clone(), beta_canon.clone()]);
        assert_eq!(list_managed_projects(&device).unwrap(), registered);

        // Delete beta on disk and ensure unregister still removes it even with a trailing slash.
        fs::remove_dir_all(&beta).unwrap();
        let beta_with_slash = format!("{beta_canon}/");
        let after = unregister_managed_projects(
            &device,
            &[PathBuf::from(&beta_with_slash)],
            LockRole::Desktop,
        )
        .unwrap();
        assert_eq!(after, vec![alpha_canon]);
    }

    #[cfg(unix)]
    #[test]
    fn unregister_deleted_project_through_symlinked_ancestor_and_trailing_slash() {
        let temp = tempfile::tempdir().unwrap();
        let device = temp.path().join("device");
        let real_parent = temp.path().join("real_parent");
        let proj = real_parent.join("proj");
        fs::create_dir_all(&proj).unwrap();

        let link_parent = temp.path().join("link_parent");
        std::os::unix::fs::symlink(&real_parent, &link_parent).unwrap();

        let registered =
            register_managed_projects(&device, std::slice::from_ref(&proj), LockRole::Cli).unwrap();
        assert_eq!(registered.len(), 1);

        // Delete the project directory, then remove via symlinked parent + trailing slash
        fs::remove_dir_all(&proj).unwrap();
        let via_symlink = format!("{}/", link_parent.join("proj").display());
        let after =
            unregister_managed_projects(&device, &[PathBuf::from(via_symlink)], LockRole::Cli)
                .unwrap();
        assert!(after.is_empty());
    }

    #[test]
    fn rejects_unsupported_registry_schema() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            temp.path().join(REGISTRY_FILE),
            b"{\"schema\":99,\"projects\":[]}\n",
        )
        .unwrap();
        let err = list_managed_projects(temp.path()).unwrap_err();
        assert!(err.contains("unsupported managed projects schema"));
    }
}
