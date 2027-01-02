use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use crate::session_manager::codeg::{self, CodegSidebarSnapshot};
use crate::session_manager::resume::LiveProcessView;
use crate::session_manager::{SessionMeta, SessionProtectionContext};
mod cleanup;
use cleanup::{
    assess_registered_wts_worktree, ActivePaths, WorktreeAssessContext, WORKTREE_COOLDOWN,
};
pub use cleanup::{remove_stale_registered_wts_worktrees, CleanupTarget};
#[cfg(test)]
use cleanup::{
    remove_stale_registered_wts_worktrees_at, remove_stale_registered_wts_worktrees_in_at,
    remove_stale_registered_wts_worktrees_with_roots_at,
};

const WORKTREE_MARKERS: [&str; 3] = ["-wt-", "-main-", "-task-"];

#[derive(Debug, Clone, Default)]
pub(super) struct ManagedWorktreeRoots {
    pub antigravity_roots: Vec<PathBuf>,
    pub workbuddy_roots: Vec<PathBuf>,
    pub codebuddy_roots: Vec<PathBuf>,
    pub workbuddy_data_dirs: Vec<PathBuf>,
}

impl ManagedWorktreeRoots {
    pub(super) fn default_from_env() -> Self {
        let home = crate::config::get_home_dir();
        let mut roots = Self::from_home(&home);
        if let Some(override_root) = crate::agy_config::override_root_dir() {
            let candidate = override_root.join("antigravity").join("worktrees");
            if !roots.antigravity_roots.contains(&candidate) {
                roots.antigravity_roots.push(candidate);
            }
        }
        let cb_override = crate::codebuddy_config::data_dir().join("worktrees");
        if !roots.codebuddy_roots.contains(&cb_override) {
            roots.codebuddy_roots.push(cb_override);
        }
        for dir in crate::workbuddy_config::all_existing_data_dirs() {
            if !roots.workbuddy_data_dirs.contains(&dir) {
                roots.workbuddy_data_dirs.push(dir);
            }
        }
        roots
    }

    pub(super) fn from_home(home: &Path) -> Self {
        Self {
            antigravity_roots: vec![home.join(".gemini").join("antigravity").join("worktrees")],
            workbuddy_roots: vec![
                home.join("WorkBuddy").join("Worktrees"),
                home.join("WorkBuddy AI").join("Worktrees"),
            ],
            codebuddy_roots: vec![home.join(".codebuddy").join("worktrees")],
            workbuddy_data_dirs: vec![home.join(".workbuddy"), home.join(".workbuddy-ai")],
        }
    }
}

fn is_exact_normal_depth(path: &Path, root: &Path, depth: usize) -> bool {
    let root = canonical_path(root);
    let Ok(rel) = path.strip_prefix(&root) else {
        return false;
    };
    let mut count = 0usize;
    for component in rel.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return false;
        }
        count += 1;
    }
    count == depth
}

pub(super) fn is_managed_worktree(
    main_repo: &Path,
    worktree: &Path,
    roots: &ManagedWorktreeRoots,
) -> bool {
    let main_repo = canonical_path(main_repo);
    let worktree = canonical_path(worktree);
    if sibling_wts_slug(&main_repo, &worktree).is_some() {
        return true;
    }
    if is_exact_normal_depth(
        &worktree,
        &main_repo.join(".codebuddy").join("worktrees"),
        1,
    ) {
        return true;
    }
    roots
        .antigravity_roots
        .iter()
        .chain(&roots.workbuddy_roots)
        .chain(&roots.codebuddy_roots)
        .any(|root| is_exact_normal_depth(&worktree, root, 2))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WtsWorkspace {
    pub slug: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WtsProjectContext {
    pub is_git_repo: bool,
    pub workspaces: Vec<WtsWorkspace>,
}

pub fn is_git_checkout(project_dir: &Path) -> bool {
    project_dir.join(".git").exists()
}

pub fn is_valid_wts_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

pub fn list_wts_workspaces(project_dir: &Path) -> Result<WtsProjectContext, String> {
    let project_dir = fs::canonicalize(project_dir)
        .map_err(|error| format!("项目目录不可用：{} ({error})", project_dir.display()))?;
    if !project_dir.is_dir() {
        return Err(format!("项目目录不是文件夹：{}", project_dir.display()));
    }

    let name = project_dir
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| "项目目录名无效".to_string())?;
    let parent = project_dir
        .parent()
        .ok_or_else(|| "无法读取项目的父目录".to_string())?;

    let mut workspaces = Vec::new();
    for entry in fs::read_dir(parent).map_err(|error| format!("无法列出工作区：{error}"))? {
        let entry = entry.map_err(|error| format!("无法读取工作区：{error}"))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("无法判断工作区类型：{error}"))?;
        if !file_type.is_dir() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        let Some(slug) = extract_sibling_worktree_slug(name, file_name) else {
            continue;
        };
        workspaces.push(WtsWorkspace {
            slug,
            path: entry.path().to_string_lossy().into_owned(),
        });
    }

    workspaces.sort_by(|left, right| left.slug.cmp(&right.slug));
    Ok(WtsProjectContext {
        is_git_repo: is_git_checkout(&project_dir),
        workspaces,
    })
}

fn extract_sibling_worktree_slug(repo_name: &str, dir_name: &str) -> Option<String> {
    for marker in WORKTREE_MARKERS {
        let prefix = format!("{repo_name}{marker}");
        if let Some(slug) = dir_name.strip_prefix(&prefix) {
            if is_valid_wts_slug(slug) {
                return Some(slug.to_string());
            }
        }
    }
    None
}

pub fn default_codes_dir() -> PathBuf {
    crate::config::get_home_dir().join("Codes")
}

pub fn is_main_git_repo(path: &Path) -> bool {
    path.join(".git").is_dir()
}

fn discover_main_git_repos_in(codes_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut repos = Vec::new();
    if !codes_dir.is_dir() {
        return Ok(repos);
    }

    for entry in fs::read_dir(codes_dir)
        .map_err(|error| {
            format!(
                "Failed to read codes directory {}: {error}",
                codes_dir.display()
            )
        })?
        .flatten()
    {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        if is_main_git_repo(&path) {
            repos.push(path);
            continue;
        }
        let Ok(children) = fs::read_dir(&path) else {
            continue;
        };
        for child in children.flatten() {
            if !child.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let child_path = child.path();
            if is_main_git_repo(&child_path) {
                repos.push(child_path);
            }
        }
    }

    Ok(repos)
}

fn canonical_path(path: &Path) -> PathBuf {
    crate::session_manager::providers::utils::canonicalize_existing_ancestor(path)
}

fn git_worktree_paths(repo: &Path) -> Result<HashSet<PathBuf>, String> {
    let output = run_git(repo, &["worktree", "list", "--porcelain"])?;
    if !output.status.success() {
        return Err(format!(
            "Failed to list git worktrees for {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let mut paths = HashSet::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some(path) = line.strip_prefix("worktree ") else {
            continue;
        };
        if Path::new(path).is_dir() && !Path::new(path).is_symlink() {
            paths.insert(canonical_path(Path::new(path)));
        }
    }
    Ok(paths)
}

fn git_working_tree_clean(path: &Path) -> Result<bool, String> {
    if !path.join(".git").exists() {
        return Ok(false);
    }
    let output = run_git(
        path,
        &[
            "status",
            "--porcelain",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ],
    )?;
    if !output.status.success() {
        // Fail closed: unknown dirty state must not authorize deletion.
        return Ok(false);
    }
    if !output.stdout.is_empty() {
        return Ok(false);
    }
    // Git removes ignored files, including local credentials, with a clean checkout.
    let ignored = run_git(
        path,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ],
    )?;
    Ok(ignored.status.success() && ignored.stdout.is_empty())
}

fn sidebar_contains(sidebar: &CodegSidebarSnapshot, path: &Path) -> bool {
    sidebar.is_open_folder(path)
        || sidebar
            .open_folder_paths
            .iter()
            .any(|dir| dir.starts_with(path))
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .map_err(|error| format!("Failed to run git in {}: {error}", cwd.display()))
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WtsRegisteredWorktreeAssessment {
    pub head: String,
    pub path: String,
    pub repo_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClassifyStaleRegisteredWtsResult {
    pub removable: Vec<WtsRegisteredWorktreeAssessment>,
    pub skipped: Vec<WtsRegisteredWorktreeAssessment>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WtsWorktreeRemovalFailure {
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoveStaleRegisteredWtsResult {
    pub removed: u32,
    pub branches_removed: u32,
    pub failed: Vec<WtsWorktreeRemovalFailure>,
}

pub fn classify_stale_registered_wts_worktrees(
    sessions: &[SessionMeta],
) -> Result<ClassifyStaleRegisteredWtsResult, String> {
    let sidebar = codeg::load_default_codeg_sidebar_snapshot()?;
    classify_stale_registered_wts_worktrees_with_sidebar(&default_codes_dir(), sessions, &sidebar)
}

#[cfg(test)]
fn classify_stale_registered_wts_worktrees_in_at(
    codes_dir: &Path,
    sessions: &[SessionMeta],
    now: SystemTime,
) -> Result<ClassifyStaleRegisteredWtsResult, String> {
    classify_stale_registered_wts_worktrees_with_sidebar_at(
        codes_dir,
        sessions,
        &CodegSidebarSnapshot::default(),
        now,
    )
}

#[cfg(test)]
fn classify_stale_registered_wts_worktrees_with_sidebar_at(
    codes_dir: &Path,
    sessions: &[SessionMeta],
    sidebar: &CodegSidebarSnapshot,
    now: SystemTime,
) -> Result<ClassifyStaleRegisteredWtsResult, String> {
    classify_stale_registered_wts_worktrees_with_sidebar_and_roots_at(
        codes_dir,
        sessions,
        sidebar,
        &ManagedWorktreeRoots::default_from_env(),
        now,
    )
}

pub fn classify_stale_registered_wts_worktrees_with_sidebar(
    codes_dir: &Path,
    sessions: &[SessionMeta],
    sidebar: &CodegSidebarSnapshot,
) -> Result<ClassifyStaleRegisteredWtsResult, String> {
    classify_stale_registered_wts_worktrees_with_sidebar_and_roots(
        codes_dir,
        sessions,
        sidebar,
        &ManagedWorktreeRoots::default_from_env(),
    )
}

pub(super) fn classify_stale_registered_wts_worktrees_with_sidebar_and_roots(
    codes_dir: &Path,
    sessions: &[SessionMeta],
    sidebar: &CodegSidebarSnapshot,
    roots: &ManagedWorktreeRoots,
) -> Result<ClassifyStaleRegisteredWtsResult, String> {
    classify_stale_registered_wts_worktrees_with_sidebar_and_roots_at(
        codes_dir,
        sessions,
        sidebar,
        roots,
        SystemTime::now(),
    )
}

pub(super) fn classify_stale_registered_wts_worktrees_with_sidebar_and_roots_at(
    codes_dir: &Path,
    sessions: &[SessionMeta],
    sidebar: &CodegSidebarSnapshot,
    roots: &ManagedWorktreeRoots,
    now: SystemTime,
) -> Result<ClassifyStaleRegisteredWtsResult, String> {
    let active = ActivePaths::scan();
    let mut protection = SessionProtectionContext::new(&LiveProcessView);
    let mut native_guard = cleanup::NativeWorktreeProtectionCache::default();
    let mut ctx = WorktreeAssessContext {
        sessions,
        sidebar,
        active: &active,
        roots,
        protection: &mut protection,
        native_guard: &mut native_guard,
        now,
        min_age: WORKTREE_COOLDOWN,
    };
    let mut result = ClassifyStaleRegisteredWtsResult {
        removable: Vec::new(),
        skipped: Vec::new(),
    };

    for repo_path in discover_main_git_repos_in(codes_dir)? {
        let repo_path = canonical_path(&repo_path);
        let registered = git_worktree_paths(&repo_path)?;
        for worktree in registered {
            if canonical_path(&worktree) == canonical_path(&repo_path) {
                continue;
            }
            let Some(assessment) = assess_registered_wts_worktree(&repo_path, &worktree, &mut ctx)?
            else {
                continue;
            };
            if assessment.skip_reason.is_none() {
                result.removable.push(assessment);
            } else {
                result.skipped.push(assessment);
            }
        }
    }

    result
        .removable
        .sort_by(|left, right| left.path.cmp(&right.path));
    result
        .skipped
        .sort_by(|left, right| left.path.cmp(&right.path));
    Ok(result)
}

fn sibling_wts_slug(main_repo: &Path, worktree: &Path) -> Option<String> {
    let main_repo = canonical_path(main_repo);
    let worktree = canonical_path(worktree);
    let repo_name = main_repo.file_name()?.to_str()?;
    if worktree.parent()? != main_repo.parent()? {
        return None;
    }
    let dir_name = worktree.file_name()?.to_str()?;
    extract_sibling_worktree_slug(repo_name, dir_name)
}

fn git_current_branch(path: &Path) -> Option<String> {
    let output = run_git(path, &["symbolic-ref", "--quiet", "HEAD"]).ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    branch.strip_prefix("refs/heads/").map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::{is_valid_wts_slug, list_wts_workspaces};
    use crate::session_manager::codeg::CodegSidebarSnapshot;
    use crate::session_manager::SessionMeta;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};
    use tempfile::tempdir;

    fn past_cooldown_now() -> SystemTime {
        SystemTime::now() + super::WORKTREE_COOLDOWN + Duration::from_secs(60)
    }

    #[test]
    fn accepts_safe_slugs_and_rejects_paths() {
        assert!(is_valid_wts_slug("prob"));
        assert!(is_valid_wts_slug("cursor-official"));
        assert!(!is_valid_wts_slug(""));
        assert!(!is_valid_wts_slug("../escape"));
        assert!(!is_valid_wts_slug("has/slash"));
        assert!(!is_valid_wts_slug("-leading"));
    }

    #[test]
    fn lists_sibling_wts_and_codeg_worktree_directories_and_ignores_noise() {
        let root = tempdir().expect("tempdir");
        let repo = root.path().join("cc-switch");
        fs::create_dir(&repo).expect("repo");
        fs::create_dir(root.path().join("cc-switch-wt-prob")).expect("prob");
        fs::create_dir(root.path().join("cc-switch-main-4k85l7")).expect("codeg main");
        fs::create_dir(root.path().join("cc-switch-task-2")).expect("codeg task");
        fs::create_dir(root.path().join("cc-switch-wt-cursor-official")).expect("cursor");
        fs::create_dir(root.path().join("other-wt-nope")).expect("other");
        fs::write(root.path().join("cc-switch-wt-file"), "nope").expect("file");

        let context = list_wts_workspaces(&repo).expect("list");
        let slugs: Vec<_> = context
            .workspaces
            .iter()
            .map(|item| item.slug.as_str())
            .collect();
        assert!(!context.is_git_repo);
        assert_eq!(slugs, ["2", "4k85l7", "cursor-official", "prob"]);
    }

    #[test]
    fn reports_git_checkout_only_when_dot_git_exists() {
        let root = tempdir().expect("tempdir");
        let repo = root.path().join("cc-switch");
        fs::create_dir(&repo).expect("repo");
        assert!(!super::is_git_checkout(&repo));

        fs::create_dir(repo.join(".git")).expect("git dir");
        assert!(super::is_git_checkout(&repo));
        assert!(list_wts_workspaces(&repo).expect("list").is_git_repo);

        let worktree = root.path().join("linked");
        fs::create_dir(&worktree).expect("worktree");
        fs::write(worktree.join(".git"), "gitdir: ../cc-switch/.git").expect("git file");
        assert!(super::is_git_checkout(&worktree));
    }

    #[test]
    fn rejects_missing_project_dir() {
        let root = tempdir().expect("tempdir");
        let error = list_wts_workspaces(&root.path().join("missing")).expect_err("missing");
        assert!(error.contains("项目目录不可用"));
    }

    fn configure_git(repo: &Path) {
        for (key, value) in [
            ("user.email", "test@example.com"),
            ("user.name", "Test User"),
        ] {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(["config", key, value])
                .status()
                .expect("git config");
            assert!(
                status.success(),
                "git config {key} failed in {}",
                repo.display()
            );
        }
    }

    fn init_git_repo(repo: &Path, default_branch: &str) {
        fs::create_dir_all(repo).expect("repo");
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["init", "-b", default_branch])
            .status()
            .expect("git init");
        assert!(status.success(), "git init failed in {}", repo.display());
        configure_git(repo);
    }

    fn seed_main_repo(repo: &Path) {
        init_git_repo(repo, "main");
        fs::write(repo.join("README.md"), "seed").expect("seed");
        let add = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["add", "README.md"])
            .status()
            .expect("git add");
        assert!(add.success(), "git add failed in {}", repo.display());
        let commit = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["commit", "-m", "seed"])
            .status()
            .expect("git commit");
        assert!(commit.success(), "git commit failed in {}", repo.display());
    }

    fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    #[test]
    fn cleanup_rechecks_head_and_detaches_shared_submodule() {
        let root = tempdir().unwrap();
        let repo = root.path().join("sub2api");
        let rules = root.path().join("rules");
        let path = root.path().join("sub2api-task-20");
        seed_main_repo(&repo);
        seed_main_repo(&rules);
        let git = |dir: &Path, args: &[&str]| {
            let out = super::run_git(dir, args).unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(
            &repo,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                rules.to_str().unwrap(),
                "dev-rules",
            ],
        );
        git(&repo, &["commit", "-am", "add shared rules"]);
        git(
            &repo,
            &["worktree", "add", "-b", "task/20", path.to_str().unwrap()],
        );
        let sub = path.join("dev-rules");
        git(
            &repo.join("dev-rules"),
            &["worktree", "add", "--detach", sub.to_str().unwrap()],
        );
        let plan = super::classify_stale_registered_wts_worktrees_in_at(
            root.path(),
            &[],
            past_cooldown_now(),
        )
        .unwrap();
        let module_head = super::run_git(&sub, &["rev-parse", "HEAD"]).unwrap().stdout;
        let modules = [(
            repo.join("dev-rules"),
            sub.clone(),
            String::from_utf8_lossy(&module_head).trim().to_owned(),
        )];
        let rollback = super::cleanup::with_detached_modules(&path, &modules, || {
            assert!(!sub.join(".git").exists());
            Err("checkout changed".into())
        });
        assert_eq!(rollback.unwrap_err(), "checkout changed");
        assert_eq!(fs::read_to_string(sub.join("README.md")).unwrap(), "seed");
        assert_eq!(
            super::run_git(&sub, &["rev-parse", "HEAD"]).unwrap().stdout,
            module_head
        );
        let item = &plan.removable[0];
        let target = super::CleanupTarget {
            path: item.path.clone(),
            repo_path: item.repo_path.clone(),
            head: item.head.clone(),
            branch: item.branch.clone(),
        };
        git(&path, &["commit", "--allow-empty", "-m", "new work"]);
        let stale = super::remove_stale_registered_wts_worktrees_at(
            root.path(),
            &[target],
            &[],
            true,
            past_cooldown_now(),
            |_| {},
        );
        assert_eq!(stale.failed.len(), 1);
        assert!(sub.join("README.md").exists());
        git(&repo, &["merge", "--ff-only", "task/20"]);
        let result = super::remove_stale_registered_wts_worktrees_in_at(
            root.path(),
            std::slice::from_ref(&item.path),
            &[],
            past_cooldown_now(),
        )
        .unwrap();
        assert!(result.failed.is_empty(), "{result:?}");
        assert_eq!(result.branches_removed, 1);
        assert!(!path.exists());
        assert_eq!(
            super::git_worktree_paths(&repo.join("dev-rules"))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn ignored_file_created_after_preview_blocks_removal() {
        if !git_available() {
            return;
        }

        let root = tempdir().expect("tempdir");
        let repo = root.path().join("sub2api");
        seed_main_repo(&repo);

        let stale = root.path().join("sub2api-wt-stale");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "worktree",
                "add",
                stale.to_str().expect("path"),
                "-b",
                "feature/stale",
            ])
            .status()
            .expect("git worktree add");

        let result = super::classify_stale_registered_wts_worktrees_in_at(
            root.path(),
            &[],
            past_cooldown_now(),
        )
        .expect("classify");
        assert_eq!(result.removable.len(), 1);
        assert_eq!(
            Path::new(&result.removable[0].path),
            stale.canonicalize().unwrap()
        );
        let item = &result.removable[0];
        fs::write(repo.join(".git/info/exclude"), ".env\n").unwrap();
        fs::write(stale.join(".env"), "keep").unwrap();
        let target = super::CleanupTarget {
            path: item.path.clone(),
            repo_path: item.repo_path.clone(),
            head: item.head.clone(),
            branch: item.branch.clone(),
        };
        let result = super::remove_stale_registered_wts_worktrees_at(
            root.path(),
            &[target],
            &[],
            true,
            past_cooldown_now(),
            |_| {},
        );
        assert_eq!(result.removed, 0);
        assert_eq!(result.failed[0].error, "dirty");
        assert_eq!(fs::read_to_string(stale.join(".env")).unwrap(), "keep");
    }

    #[test]
    fn classify_stale_registered_wts_worktrees_skips_unmerged_worktrees_with_sessions() {
        if !git_available() {
            return;
        }

        let root = tempdir().expect("tempdir");
        let repo = root.path().join("sub2api");
        seed_main_repo(&repo);

        let active = root.path().join("sub2api-wt-active");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "worktree",
                "add",
                active.to_str().expect("path"),
                "-b",
                "feature/active",
            ])
            .status()
            .expect("git worktree add");
        fs::write(active.join("change.txt"), "delta").expect("change");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&active)
            .args(["add", "change.txt"])
            .status()
            .expect("git add");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&active)
            .args(["commit", "-m", "active change"])
            .status()
            .expect("git commit");

        let sessions = vec![SessionMeta {
            provider_id: "codex".to_string(),
            session_id: "sess-1".to_string(),
            title: None,
            summary: None,
            project_dir: Some(active.to_string_lossy().replace('\\', "/")),
            created_at: None,
            last_active_at: None,
            source_path: None,
            resume_command: None,
            archived: None,
        }];

        let result = super::classify_stale_registered_wts_worktrees_in_at(
            root.path(),
            &sessions,
            past_cooldown_now(),
        )
        .expect("classify");
        assert!(result.removable.is_empty());
        assert_eq!(result.skipped.len(), 1);
        assert_eq!(result.skipped[0].skip_reason.as_deref(), Some("unmerged"));
    }

    #[test]
    fn classify_protects_open_codeg_sidebar_worktree_and_allows_closed_codeg_worktree() {
        if !git_available() {
            return;
        }

        let root = tempdir().expect("tempdir");
        let repo = root.path().join("sub2api");
        seed_main_repo(&repo);

        let open_wt = root.path().join("sub2api-main-open1");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "worktree",
                "add",
                open_wt.to_str().expect("path"),
                "-b",
                "cv-main-open1",
            ])
            .status()
            .expect("git worktree add open");

        let closed_at_base_wt = root.path().join("sub2api-main-closed1");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "worktree",
                "add",
                closed_at_base_wt.to_str().expect("path"),
                "-b",
                "cv-main-closed1",
            ])
            .status()
            .expect("git worktree add closed at base");

        let closed_unmerged_wt = root.path().join("sub2api-main-unmerged1");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "worktree",
                "add",
                closed_unmerged_wt.to_str().expect("path"),
                "-b",
                "cv-main-unmerged1",
            ])
            .status()
            .expect("git worktree add closed unmerged");
        fs::write(closed_unmerged_wt.join("change.txt"), "delta").expect("change");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&closed_unmerged_wt)
            .args(["add", "change.txt"])
            .status()
            .expect("git add");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&closed_unmerged_wt)
            .args(["commit", "-m", "unmerged worktree change"])
            .status()
            .expect("git commit");

        let sessions = vec![
            SessionMeta {
                provider_id: "codex".to_string(),
                session_id: "sess-closed".to_string(),
                title: None,
                summary: None,
                project_dir: Some(closed_at_base_wt.to_string_lossy().replace('\\', "/")),
                created_at: None,
                last_active_at: None,
                source_path: None,
                resume_command: None,
                archived: None,
            },
            SessionMeta {
                provider_id: "codex".to_string(),
                session_id: "sess-unmerged".to_string(),
                title: None,
                summary: None,
                project_dir: Some(closed_unmerged_wt.to_string_lossy().replace('\\', "/")),
                created_at: None,
                last_active_at: None,
                source_path: None,
                resume_command: None,
                archived: None,
            },
        ];

        let mut sidebar = CodegSidebarSnapshot::default();
        sidebar
            .open_folder_paths
            .insert(open_wt.canonicalize().expect("canon open"));

        let result = super::classify_stale_registered_wts_worktrees_with_sidebar_at(
            root.path(),
            &sessions,
            &sidebar,
            past_cooldown_now(),
        )
        .expect("classify with sidebar");

        assert_eq!(result.removable.len(), 1);
        assert_eq!(
            Path::new(&result.removable[0].path),
            closed_at_base_wt.canonicalize().unwrap()
        );
        assert_eq!(result.skipped.len(), 2);
        assert_eq!(
            Path::new(&result.skipped[0].path),
            open_wt.canonicalize().unwrap()
        );
        assert_eq!(result.skipped[0].skip_reason.as_deref(), Some("in_sidebar"));
        assert_eq!(
            Path::new(&result.skipped[1].path),
            closed_unmerged_wt.canonicalize().unwrap()
        );
        assert_eq!(result.skipped[1].skip_reason.as_deref(), Some("unmerged"));
    }

    #[test]
    fn remove_stale_registered_wts_worktrees_refuses_unmerged_worktrees_with_sessions() {
        if !git_available() {
            return;
        }

        let root = tempdir().expect("tempdir");
        let repo = root.path().join("sub2api");
        seed_main_repo(&repo);

        let active = root.path().join("sub2api-wt-active");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "worktree",
                "add",
                active.to_str().expect("path"),
                "-b",
                "feature/active",
            ])
            .status()
            .expect("git worktree add");
        fs::write(active.join("change.txt"), "delta").expect("change");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&active)
            .args(["add", "change.txt"])
            .status()
            .expect("git add");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&active)
            .args(["commit", "-m", "active change"])
            .status()
            .expect("git commit");

        let sessions = vec![SessionMeta {
            provider_id: "codex".to_string(),
            session_id: "sess-1".to_string(),
            title: None,
            summary: None,
            project_dir: Some(active.to_string_lossy().replace('\\', "/")),
            created_at: None,
            last_active_at: None,
            source_path: None,
            resume_command: None,
            archived: None,
        }];
        let path = active
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");

        let result = super::remove_stale_registered_wts_worktrees_in_at(
            root.path(),
            std::slice::from_ref(&path),
            &sessions,
            past_cooldown_now(),
        )
        .expect("remove");
        assert_eq!(result.removed, 0);
        assert_eq!(result.failed.len(), 1);
        assert_eq!(result.failed[0].path, path);
        assert!(
            result.failed[0].error.contains("unmerged"),
            "expected unmerged refusal, got {}",
            result.failed[0].error
        );
        assert!(active.is_dir());
    }

    #[test]
    fn remove_stale_registered_wts_worktrees_refuses_dirty_worktrees() {
        if !git_available() {
            return;
        }

        let root = tempdir().expect("tempdir");
        let repo = root.path().join("sub2api");
        seed_main_repo(&repo);

        let dirty = root.path().join("sub2api-wt-dirty");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "worktree",
                "add",
                dirty.to_str().expect("path"),
                "-b",
                "feature/dirty",
            ])
            .status()
            .expect("git worktree add");
        fs::write(dirty.join("scratch.txt"), "uncommitted").expect("dirty file");

        let path = dirty
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let result = super::remove_stale_registered_wts_worktrees_in_at(
            root.path(),
            std::slice::from_ref(&path),
            &[],
            past_cooldown_now(),
        )
        .expect("remove");
        assert_eq!(result.removed, 0);
        assert_eq!(result.failed.len(), 1);
        assert!(
            result.failed[0].error.contains("dirty"),
            "expected dirty refusal, got {}",
            result.failed[0].error
        );
        assert!(dirty.is_dir());
    }

    #[test]
    fn git_working_tree_clean_fail_closed_when_status_fails() {
        if !git_available() {
            return;
        }

        let root = tempdir().expect("tempdir");
        let repo = root.path().join("broken");
        fs::create_dir_all(&repo).expect("repo");
        // .git exists but is not a valid repository → status fails → treat as dirty.
        fs::create_dir(repo.join(".git")).expect("git dir");
        assert!(!super::git_working_tree_clean(&repo).expect("clean check"));
    }

    #[test]
    fn remove_stale_registered_wts_worktrees_removes_no_session_worktrees() {
        if !git_available() {
            return;
        }

        let root = tempdir().expect("tempdir");
        let repo = root.path().join("sub2api");
        seed_main_repo(&repo);

        let stale = root.path().join("sub2api-wt-stale");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "worktree",
                "add",
                stale.to_str().expect("path"),
                "-b",
                "feature/stale",
            ])
            .status()
            .expect("git worktree add");

        let path = stale
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let result = super::remove_stale_registered_wts_worktrees_in_at(
            root.path(),
            &[path],
            &[],
            past_cooldown_now(),
        )
        .expect("remove");
        assert_eq!(result.removed, 1);
        assert_eq!(result.branches_removed, 1);
        assert!(
            !super::run_git(&repo, &["show-ref", "--verify", "refs/heads/feature/stale"])
                .unwrap()
                .status
                .success()
        );
        assert!(result.failed.is_empty());
        assert!(!stale.exists());
    }

    #[test]
    fn classify_and_remove_support_antigravity_workbuddy_and_codebuddy_worktrees() {
        if !git_available() {
            return;
        }

        let home = tempdir().expect("home");
        let codes = home.path().join("Codes");
        let repo = codes.join("cc-switch");
        seed_main_repo(&repo);

        let agy_wt = home
            .path()
            .join(".gemini/antigravity/worktrees/cc-switch/agy-task");
        let wb_wt = home.path().join("WorkBuddy/Worktrees/cc-switch/wb-task");
        let wb_ai_wt = home
            .path()
            .join("WorkBuddy AI/Worktrees/cc-switch/wb-ai-unarchived");
        let cb_wt = repo.join(".codebuddy/worktrees/cb-task");
        let foreign_wt = home.path().join("other-worktrees/cc-switch/foreign");

        for wt in [&agy_wt, &wb_wt, &wb_ai_wt, &cb_wt, &foreign_wt] {
            fs::create_dir_all(wt.parent().unwrap()).expect("parent");
        }

        let add_wt = |wt: &Path, branch: &str| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["worktree", "add", wt.to_str().unwrap(), "-b", branch])
                .status()
                .expect("git worktree add");
            assert!(status.success(), "git worktree add failed for {branch}");
        };
        add_wt(&agy_wt, "feat/agy-task");
        add_wt(&wb_wt, "feat/wb-task");
        add_wt(&wb_ai_wt, "feat/wb-ai-unarchived");
        add_wt(&cb_wt, "feat/cb-task");
        add_wt(&foreign_wt, "feat/foreign");

        // Create an unarchived WorkBuddy session inside wb_ai_wt to verify active protection.
        let wb_data = home.path().join(".workbuddy-ai");
        let wb_proj = wb_data.join("projects/cc-switch");
        fs::create_dir_all(&wb_proj).unwrap();
        let wb_source = wb_proj.join("wb-live-1.jsonl");
        fs::write(&wb_source, "{}\n").unwrap();
        let conn = rusqlite::Connection::open(wb_data.join("workbuddy.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, cwd TEXT NOT NULL, user_id TEXT NOT NULL, status TEXT NOT NULL, deleted_at INTEGER);
             INSERT INTO sessions VALUES ('wb-live-1', '/tmp', 'u1', 'active', NULL);",
        )
        .unwrap();
        drop(conn);

        let sessions = vec![SessionMeta {
            provider_id: "workbuddy".into(),
            session_id: "wb-live-1".into(),
            title: None,
            summary: None,
            project_dir: Some(wb_ai_wt.to_string_lossy().replace('\\', "/")),
            created_at: None,
            last_active_at: None,
            source_path: Some(wb_source.to_string_lossy().into_owned()),
            resume_command: None,
            archived: Some(false),
        }];

        let roots = super::ManagedWorktreeRoots::from_home(home.path());
        let plan = super::classify_stale_registered_wts_worktrees_with_sidebar_and_roots_at(
            &codes,
            &sessions,
            &CodegSidebarSnapshot::default(),
            &roots,
            past_cooldown_now(),
        )
        .expect("classify");

        let removable_paths: Vec<PathBuf> = plan
            .removable
            .iter()
            .map(|item| PathBuf::from(&item.path))
            .collect();
        let mut expected_removable = vec![
            agy_wt.canonicalize().unwrap(),
            wb_wt.canonicalize().unwrap(),
            cb_wt.canonicalize().unwrap(),
        ];
        expected_removable.sort();
        assert_eq!(removable_paths, expected_removable);

        // wb_ai_wt must be skipped as active due to the unarchived WorkBuddy session;
        // foreign_wt must be completely ignored.
        assert_eq!(plan.skipped.len(), 1);
        assert_eq!(
            PathBuf::from(&plan.skipped[0].path),
            wb_ai_wt.canonicalize().unwrap()
        );
        assert_eq!(plan.skipped[0].skip_reason.as_deref(), Some("active"));

        let targets: Vec<super::CleanupTarget> = plan
            .removable
            .into_iter()
            .map(|item| super::CleanupTarget {
                path: item.path,
                repo_path: item.repo_path,
                head: item.head,
                branch: item.branch,
            })
            .collect();
        let removed = super::remove_stale_registered_wts_worktrees_with_roots_at(
            &codes,
            &targets,
            &sessions,
            true,
            &roots,
            past_cooldown_now(),
            |_| {},
        );
        assert!(removed.failed.is_empty(), "{:?}", removed.failed);
        assert_eq!(removed.removed, 3);
        assert_eq!(removed.branches_removed, 3);
        assert!(!agy_wt.exists());
        assert!(!wb_wt.exists());
        assert!(!cb_wt.exists());
        assert!(wb_ai_wt.exists());
        assert!(foreign_wt.exists());
    }

    #[test]
    fn native_db_guards_protect_unarchived_antigravity_and_workbuddy_worktrees_even_without_scanned_sessions(
    ) {
        if !git_available() {
            return;
        }

        let home = tempdir().expect("home");
        let codes = home.path().join("Codes");
        let repo = codes.join("cc-switch");
        seed_main_repo(&repo);

        let agy_dir = home.path().join(".gemini/antigravity");
        let agy_wt = agy_dir.join("worktrees/cc-switch/agy-zero-step");
        let wb_wt = home
            .path()
            .join("WorkBuddy/Worktrees/cc-switch/wb-promptless");
        let wb_sentinel_wt = home
            .path()
            .join("WorkBuddy/Worktrees/cc-switch/wb-sentinel");
        for wt in [&agy_wt, &wb_wt, &wb_sentinel_wt] {
            fs::create_dir_all(wt.parent().unwrap()).unwrap();
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args([
                    "worktree",
                    "add",
                    wt.to_str().unwrap(),
                    "-b",
                    wt.file_name().unwrap().to_str().unwrap(),
                ])
                .status()
                .expect("git worktree add");
            assert!(status.success());
        }

        // Antigravity: zero-step conversation in conversation_summaries.db with NO archived:true
        // annotation and NO SessionMeta passed in `sessions`.
        let agy_wt_canon = agy_wt.canonicalize().unwrap();
        let agy_uri = url::Url::from_file_path(&agy_wt_canon).unwrap().to_string();
        let agy_conn =
            rusqlite::Connection::open(agy_dir.join("conversation_summaries.db")).unwrap();
        agy_conn
            .execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT,
                    workspace_uris TEXT,
                    preview TEXT,
                    last_modified_time TEXT,
                    step_count INTEGER,
                    nesting_depth INTEGER,
                    agent_name TEXT
                );",
            )
            .unwrap();
        agy_conn
            .execute(
                "INSERT INTO conversation_summaries VALUES ('agy-zero-1', '', ?1, '', '', 0, 0, '')",
                [serde_json::json!([agy_uri]).to_string()],
            )
            .unwrap();
        drop(agy_conn);

        // WorkBuddy: promptless active row + completed row with deleted_at = -1 sentinel.
        let wb_dir = home.path().join(".workbuddy");
        fs::create_dir_all(&wb_dir).unwrap();
        let wb_conn = rusqlite::Connection::open(wb_dir.join("workbuddy.db")).unwrap();
        wb_conn
            .execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, cwd TEXT NOT NULL, user_id TEXT NOT NULL, status TEXT NOT NULL, deleted_at INTEGER);",
            )
            .unwrap();
        wb_conn
            .execute(
                "INSERT INTO sessions VALUES ('wb-new', ?1, 'u1', 'active', NULL)",
                [wb_wt.to_string_lossy().as_ref()],
            )
            .unwrap();
        wb_conn
            .execute(
                "INSERT INTO sessions VALUES ('wb-sent', ?1, 'u1', 'completed', -1)",
                [wb_sentinel_wt.to_string_lossy().as_ref()],
            )
            .unwrap();
        drop(wb_conn);

        let roots = super::ManagedWorktreeRoots::from_home(home.path());
        let plan = super::classify_stale_registered_wts_worktrees_with_sidebar_and_roots_at(
            &codes,
            &[],
            &CodegSidebarSnapshot::default(),
            &roots,
            past_cooldown_now(),
        )
        .expect("classify");
        assert!(plan.removable.is_empty(), "{:?}", plan.removable);
        assert_eq!(plan.skipped.len(), 3);
        assert!(plan
            .skipped
            .iter()
            .all(|item| item.skip_reason.as_deref() == Some("active")));

        // Archiving the Antigravity conversation releases its worktree.
        fs::create_dir_all(agy_dir.join("annotations")).unwrap();
        fs::write(
            agy_dir.join("annotations/agy-zero-1.pbtxt"),
            "title:\"Done\"  archived:true",
        )
        .unwrap();
        let after_archive =
            super::classify_stale_registered_wts_worktrees_with_sidebar_and_roots_at(
                &codes,
                &[],
                &CodegSidebarSnapshot::default(),
                &roots,
                past_cooldown_now(),
            )
            .expect("classify after archive");
        assert_eq!(after_archive.removable.len(), 1);
        assert_eq!(
            PathBuf::from(&after_archive.removable[0].path),
            agy_wt_canon
        );

        // Corrupt/unreadable workbuddy.db fails closed across all managed worktrees.
        fs::write(wb_dir.join("workbuddy.db"), b"not-a-sqlite-db").unwrap();
        let corrupt = super::classify_stale_registered_wts_worktrees_with_sidebar_and_roots_at(
            &codes,
            &[],
            &CodegSidebarSnapshot::default(),
            &roots,
            past_cooldown_now(),
        )
        .expect("classify corrupt");
        assert!(corrupt.removable.is_empty(), "{:?}", corrupt.removable);
        assert_eq!(corrupt.skipped.len(), 3);
        assert!(corrupt
            .skipped
            .iter()
            .all(|item| item.skip_reason.as_deref() == Some("active")));
    }

    #[test]
    fn native_guards_cover_multi_uri_presence_lock_cross_tool_corrupt_agy_and_toctou() {
        if !git_available() {
            return;
        }

        let home = tempdir().expect("home");
        let codes = home.path().join("Codes");
        let repo = codes.join("cc-switch");
        seed_main_repo(&repo);

        let agy_dir = home.path().join(".gemini/antigravity");
        let agy_multi_wt = agy_dir.join("worktrees/cc-switch/agy-multi-uri");
        let agy_locked_wt = agy_dir.join("worktrees/cc-switch/agy-locked");
        let wts_cross_wt = codes.join("cc-switch-wt-cross");
        let toctou_wt = home.path().join("WorkBuddy/Worktrees/cc-switch/wb-toctou");

        for wt in [&agy_multi_wt, &agy_locked_wt, &wts_cross_wt, &toctou_wt] {
            fs::create_dir_all(wt.parent().unwrap()).unwrap();
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args([
                    "worktree",
                    "add",
                    wt.to_str().unwrap(),
                    "-b",
                    wt.file_name().unwrap().to_str().unwrap(),
                ])
                .status()
                .expect("git worktree add");
            assert!(status.success());
        }

        let multi_uri = url::Url::from_file_path(agy_multi_wt.canonicalize().unwrap())
            .unwrap()
            .to_string();
        let locked_uri = url::Url::from_file_path(agy_locked_wt.canonicalize().unwrap())
            .unwrap()
            .to_string();
        let repo_uri = url::Url::from_file_path(repo.canonicalize().unwrap())
            .unwrap()
            .to_string();

        let agy_conn =
            rusqlite::Connection::open(agy_dir.join("conversation_summaries.db")).unwrap();
        agy_conn
            .execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT,
                    workspace_uris TEXT,
                    preview TEXT,
                    last_modified_time TEXT,
                    step_count INTEGER,
                    nesting_depth INTEGER,
                    agent_name TEXT
                );",
            )
            .unwrap();
        // Multi-URI: worktree is the 2nd URI in the array, unarchived.
        agy_conn
            .execute(
                "INSERT INTO conversation_summaries VALUES ('agy-multi', '', ?1, '', '', 1, 0, '')",
                [serde_json::json!([repo_uri, multi_uri]).to_string()],
            )
            .unwrap();
        // Archived on disk, but actively locked via presence/agy-locked.lock.
        agy_conn
            .execute(
                "INSERT INTO conversation_summaries VALUES ('agy-locked', '', ?1, '', '', 1, 0, '')",
                [serde_json::json!([locked_uri]).to_string()],
            )
            .unwrap();
        drop(agy_conn);

        fs::create_dir_all(agy_dir.join("annotations")).unwrap();
        fs::write(
            agy_dir.join("annotations/agy-locked.pbtxt"),
            "title:\"Archived\"  archived:true",
        )
        .unwrap();
        fs::create_dir_all(agy_dir.join("presence")).unwrap();
        let lock_path = agy_dir.join("presence/agy-locked.lock");
        fs::write(&lock_path, "").unwrap();
        let lock_file = fs::File::open(&lock_path).unwrap();
        lock_file.lock().unwrap();

        // Cross-tool: unarchived WorkBuddy session pointing at a WTS `-wt-` worktree.
        let wb_dir = home.path().join(".workbuddy");
        fs::create_dir_all(&wb_dir).unwrap();
        let wb_conn = rusqlite::Connection::open(wb_dir.join("workbuddy.db")).unwrap();
        wb_conn
            .execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, cwd TEXT NOT NULL, user_id TEXT NOT NULL, status TEXT NOT NULL, deleted_at INTEGER);",
            )
            .unwrap();
        wb_conn
            .execute(
                "INSERT INTO sessions VALUES ('wb-cross', ?1, 'u1', 'active', NULL)",
                [wts_cross_wt.to_string_lossy().as_ref()],
            )
            .unwrap();
        drop(wb_conn);

        let roots = super::ManagedWorktreeRoots::from_home(home.path());
        let plan = super::classify_stale_registered_wts_worktrees_with_sidebar_and_roots_at(
            &codes,
            &[],
            &CodegSidebarSnapshot::default(),
            &roots,
            past_cooldown_now(),
        )
        .expect("classify");

        // Only `toctou_wt` is removable; multi-URI, presence-locked, and cross-tool WTS are active.
        assert_eq!(plan.removable.len(), 1);
        assert_eq!(
            PathBuf::from(&plan.removable[0].path),
            toctou_wt.canonicalize().unwrap()
        );
        assert_eq!(plan.skipped.len(), 3);
        assert!(plan
            .skipped
            .iter()
            .all(|item| item.skip_reason.as_deref() == Some("active")));

        // TOCTOU: insert an unarchived WorkBuddy session for `toctou_wt` after preview, before remove.
        let wb_conn = rusqlite::Connection::open(wb_dir.join("workbuddy.db")).unwrap();
        wb_conn
            .execute(
                "INSERT INTO sessions VALUES ('wb-toctou-new', ?1, 'u1', 'active', NULL)",
                [toctou_wt.to_string_lossy().as_ref()],
            )
            .unwrap();
        drop(wb_conn);

        let target = super::CleanupTarget {
            path: plan.removable[0].path.clone(),
            repo_path: plan.removable[0].repo_path.clone(),
            head: plan.removable[0].head.clone(),
            branch: plan.removable[0].branch.clone(),
        };
        let removed = super::remove_stale_registered_wts_worktrees_with_roots_at(
            &codes,
            &[target],
            &[],
            true,
            &roots,
            past_cooldown_now(),
            |_| {},
        );
        assert_eq!(removed.removed, 0);
        assert_eq!(removed.failed.len(), 1);
        assert_eq!(removed.failed[0].error, "active");
        assert!(toctou_wt.is_dir(), "TOCTOU worktree must be preserved");

        drop(lock_file);

        // Corrupt Antigravity conversation_summaries.db fails closed across all worktrees.
        fs::write(agy_dir.join("conversation_summaries.db"), b"corrupt-db").unwrap();
        let corrupt_agy = super::classify_stale_registered_wts_worktrees_with_sidebar_and_roots_at(
            &codes,
            &[],
            &CodegSidebarSnapshot::default(),
            &roots,
            past_cooldown_now(),
        )
        .expect("classify corrupt agy");
        assert!(corrupt_agy.removable.is_empty());
        assert_eq!(corrupt_agy.skipped.len(), 4);
        assert!(corrupt_agy
            .skipped
            .iter()
            .all(|item| item.skip_reason.as_deref() == Some("active")));
    }

    #[test]
    fn cooldown_skips_brand_new_worktree_and_allows_after_25h() {
        if !git_available() {
            return;
        }

        let root = tempdir().expect("tempdir");
        let repo = root.path().join("sub2api");
        seed_main_repo(&repo);

        let fresh = root.path().join("sub2api-wt-fresh");
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "worktree",
                "add",
                fresh.to_str().expect("path"),
                "-b",
                "feature/fresh",
            ])
            .status()
            .expect("git worktree add");
        assert!(status.success());

        // Real SystemTime::now() + WORKTREE_COOLDOWN skips the newly created 0-commit worktree.
        let now_plan = super::classify_stale_registered_wts_worktrees_with_sidebar(
            root.path(),
            &[],
            &CodegSidebarSnapshot::default(),
        )
        .expect("classify now");
        assert!(now_plan.removable.is_empty(), "{:?}", now_plan.removable);
        assert_eq!(now_plan.skipped.len(), 1);
        assert_eq!(now_plan.skipped[0].skip_reason.as_deref(), Some("recent"));

        // Direct removal with real SystemTime::now() is also rejected by remove_one as "recent".
        let target = super::CleanupTarget {
            path: now_plan.skipped[0].path.clone(),
            repo_path: now_plan.skipped[0].repo_path.clone(),
            head: now_plan.skipped[0].head.clone(),
            branch: now_plan.skipped[0].branch.clone(),
        };
        let rejected =
            super::remove_stale_registered_wts_worktrees(root.path(), &[target], &[], true, |_| {});
        assert_eq!(rejected.removed, 0);
        assert_eq!(rejected.failed.len(), 1);
        assert_eq!(rejected.failed[0].error, "recent");
        assert!(fresh.is_dir());

        // Same worktree at now + 25h is classified as removable.
        let after_25h = SystemTime::now() + Duration::from_secs(25 * 60 * 60);
        let later_plan =
            super::classify_stale_registered_wts_worktrees_in_at(root.path(), &[], after_25h)
                .expect("classify after 25h");
        assert_eq!(later_plan.removable.len(), 1);
        assert!(later_plan.skipped.is_empty(), "{:?}", later_plan.skipped);
        assert_eq!(
            Path::new(&later_plan.removable[0].path),
            fresh.canonicalize().unwrap()
        );
    }

    #[test]
    fn detached_head_clean_merged_worktree_is_removable_without_deleting_branches() {
        if !git_available() {
            return;
        }

        let root = tempdir().expect("tempdir");
        let repo = root.path().join("sub2api");
        seed_main_repo(&repo);

        let detached = root.path().join("sub2api-wt-detached");
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "worktree",
                "add",
                "--detach",
                detached.to_str().expect("path"),
                "HEAD",
            ])
            .status()
            .expect("git worktree add --detach");
        assert!(status.success());

        let now = past_cooldown_now();
        let plan = super::classify_stale_registered_wts_worktrees_in_at(root.path(), &[], now)
            .expect("classify");
        assert_eq!(plan.removable.len(), 1);
        assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
        assert_eq!(plan.removable[0].branch, None);

        let target = super::CleanupTarget {
            path: plan.removable[0].path.clone(),
            repo_path: plan.removable[0].repo_path.clone(),
            head: plan.removable[0].head.clone(),
            branch: plan.removable[0].branch.clone(),
        };
        let removed = super::remove_stale_registered_wts_worktrees_at(
            root.path(),
            &[target],
            &[],
            true,
            now,
            |_| {},
        );
        assert_eq!(removed.removed, 1);
        assert_eq!(removed.branches_removed, 0);
        assert!(removed.failed.is_empty(), "{:?}", removed.failed);
        assert!(!detached.exists());
    }

    #[test]
    fn detached_head_worktree_with_rebase_or_cherry_pick_head_is_git_busy() {
        if !git_available() {
            return;
        }

        let root = tempdir().expect("tempdir");
        let repo = root.path().join("sub2api");
        seed_main_repo(&repo);

        let rebase_wt = root.path().join("sub2api-wt-rebase");
        let cherry_wt = root.path().join("sub2api-wt-cherry");
        for (wt, marker) in [
            (&rebase_wt, "REBASE_HEAD"),
            (&cherry_wt, "CHERRY_PICK_HEAD"),
        ] {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args([
                    "worktree",
                    "add",
                    "--detach",
                    wt.to_str().expect("path"),
                    "HEAD",
                ])
                .status()
                .expect("git worktree add --detach");
            assert!(status.success());

            let git_dir_out = super::run_git(wt, &["rev-parse", "--absolute-git-dir"]).unwrap();
            assert!(git_dir_out.status.success());
            let git_dir = PathBuf::from(String::from_utf8_lossy(&git_dir_out.stdout).trim());
            fs::write(
                git_dir.join(marker),
                "0000000000000000000000000000000000000000\n",
            )
            .unwrap();
        }

        let plan = super::classify_stale_registered_wts_worktrees_in_at(
            root.path(),
            &[],
            past_cooldown_now(),
        )
        .expect("classify");
        assert!(plan.removable.is_empty(), "{:?}", plan.removable);
        assert_eq!(plan.skipped.len(), 2);
        assert!(plan
            .skipped
            .iter()
            .all(|item| item.branch.is_none() && item.skip_reason.as_deref() == Some("git_busy")));
    }

    #[test]
    fn detached_head_worktree_with_unmerged_commit_is_skipped_as_unmerged() {
        if !git_available() {
            return;
        }

        let root = tempdir().expect("tempdir");
        let repo = root.path().join("sub2api");
        seed_main_repo(&repo);

        let detached = root.path().join("sub2api-wt-detached-unmerged");
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "worktree",
                "add",
                "--detach",
                detached.to_str().expect("path"),
                "HEAD",
            ])
            .status()
            .expect("git worktree add --detach");
        assert!(status.success());

        fs::write(detached.join("work.txt"), "unmerged").unwrap();
        assert!(super::run_git(&detached, &["add", "work.txt"])
            .unwrap()
            .status
            .success());
        assert!(
            super::run_git(&detached, &["commit", "-m", "detached work"])
                .unwrap()
                .status
                .success()
        );

        let plan = super::classify_stale_registered_wts_worktrees_in_at(
            root.path(),
            &[],
            past_cooldown_now(),
        )
        .expect("classify");
        assert!(plan.removable.is_empty(), "{:?}", plan.removable);
        assert_eq!(plan.skipped.len(), 1);
        assert_eq!(plan.skipped[0].branch, None);
        assert_eq!(plan.skipped[0].skip_reason.as_deref(), Some("unmerged"));
    }

    #[test]
    fn toctou_transition_between_detached_head_and_branch_is_rejected() {
        if !git_available() {
            return;
        }

        let root = tempdir().expect("tempdir");
        let repo = root.path().join("sub2api");
        seed_main_repo(&repo);

        // Case 1: Previewed as detached HEAD, then switched to a branch before remove.
        let wt_detached_to_branch = root.path().join("sub2api-wt-d2b");
        assert!(super::run_git(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                wt_detached_to_branch.to_str().unwrap(),
                "HEAD",
            ],
        )
        .unwrap()
        .status
        .success());

        // Case 2: Previewed on a branch, then detached before remove.
        let wt_branch_to_detached = root.path().join("sub2api-wt-b2d");
        assert!(super::run_git(
            &repo,
            &[
                "worktree",
                "add",
                wt_branch_to_detached.to_str().unwrap(),
                "-b",
                "feature/b2d",
            ],
        )
        .unwrap()
        .status
        .success());

        let now = past_cooldown_now();
        let plan = super::classify_stale_registered_wts_worktrees_in_at(root.path(), &[], now)
            .expect("classify");
        assert_eq!(plan.removable.len(), 2);

        // Transition both worktrees after preview while keeping the exact same HEAD commit.
        assert!(
            super::run_git(&wt_detached_to_branch, &["checkout", "-b", "feature/d2b"])
                .unwrap()
                .status
                .success()
        );
        assert!(
            super::run_git(&wt_branch_to_detached, &["checkout", "--detach", "HEAD"])
                .unwrap()
                .status
                .success()
        );

        let targets: Vec<super::CleanupTarget> = plan
            .removable
            .into_iter()
            .map(|item| super::CleanupTarget {
                path: item.path,
                repo_path: item.repo_path,
                head: item.head,
                branch: item.branch,
            })
            .collect();
        let result = super::remove_stale_registered_wts_worktrees_at(
            root.path(),
            &targets,
            &[],
            true,
            now,
            |_| {},
        );
        assert_eq!(result.removed, 0);
        assert_eq!(result.failed.len(), 2);
        assert!(result
            .failed
            .iter()
            .all(|f| f.error == "Checkout changed since preview"));
        assert!(wt_detached_to_branch.is_dir());
        assert!(wt_branch_to_detached.is_dir());
    }

    #[test]
    fn cleanup_target_deserializes_null_and_omitted_branch() {
        let with_null: super::CleanupTarget = serde_json::from_value(serde_json::json!({
            "path": "/tmp/wt",
            "repoPath": "/tmp/repo",
            "head": "deadbeef",
            "branch": null
        }))
        .expect("deserialize null branch");
        assert_eq!(with_null.branch, None);

        let omitted: super::CleanupTarget = serde_json::from_value(serde_json::json!({
            "path": "/tmp/wt",
            "repoPath": "/tmp/repo",
            "head": "deadbeef"
        }))
        .expect("deserialize omitted branch");
        assert_eq!(omitted.branch, None);
    }
}
