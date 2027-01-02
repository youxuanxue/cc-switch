use super::*;
use crate::session_manager::{
    self,
    providers::{agy, agy_daemon::DesktopDaemonCache, workbuddy},
    resume::LiveProcessView,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::time::{Duration, SystemTime};

pub(super) const WORKTREE_COOLDOWN: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Default)]
pub(super) struct NativeWorktreeProtectionCache {
    daemons: DesktopDaemonCache,
    agy_dirs: HashMap<PathBuf, Result<HashSet<PathBuf>, String>>,
    workbuddy_dirs: Option<Result<HashSet<PathBuf>, String>>,
}

impl NativeWorktreeProtectionCache {
    pub(super) fn is_worktree_protected(
        &mut self,
        worktree: &Path,
        roots: &ManagedWorktreeRoots,
    ) -> bool {
        let worktree = canonical_path(worktree);
        for agy_root in &roots.antigravity_roots {
            let Some(app_dir) = agy_root.parent().map(canonical_path) else {
                continue;
            };
            let entry = self.agy_dirs.entry(app_dir.clone()).or_insert_with(|| {
                agy::collect_protected_desktop_worktree_dirs(&app_dir, &mut self.daemons)
            });
            match entry {
                Ok(dirs) => {
                    if dirs.iter().any(|dir| dir.starts_with(&worktree)) {
                        return true;
                    }
                }
                Err(_) => return true,
            }
        }
        let wb_entry = self.workbuddy_dirs.get_or_insert_with(|| {
            let mut all = HashSet::new();
            for data_dir in &roots.workbuddy_data_dirs {
                all.extend(workbuddy::collect_protected_worktree_dirs(data_dir)?);
            }
            Ok(all)
        });
        match wb_entry {
            Ok(dirs) => {
                if dirs.iter().any(|dir| dir.starts_with(&worktree)) {
                    return true;
                }
            }
            Err(_) => return true,
        }
        false
    }
}

pub(super) struct WorktreeAssessContext<'a> {
    pub sessions: &'a [SessionMeta],
    pub sidebar: &'a CodegSidebarSnapshot,
    pub active: &'a ActivePaths,
    pub roots: &'a ManagedWorktreeRoots,
    pub protection: &'a mut session_manager::SessionProtectionContext<'a>,
    pub native_guard: &'a mut NativeWorktreeProtectionCache,
    pub now: SystemTime,
    pub min_age: Duration,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CleanupTarget {
    pub path: String,
    pub repo_path: String,
    pub head: String,
    #[serde(default)]
    pub branch: Option<String>,
}

pub(super) struct ActivePaths(Option<(Vec<PathBuf>, String)>);

impl ActivePaths {
    pub(super) fn scan() -> Self {
        let cwd = Command::new("lsof")
            .args(["-n", "-a", "-d", "cwd", "-Fn"])
            .output();
        let ps = Command::new("ps").args(["-axo", "command="]).output();
        match (cwd, ps) {
            (Ok(cwd), Ok(ps)) if cwd.status.success() && ps.status.success() => {
                let paths = String::from_utf8_lossy(&cwd.stdout)
                    .lines()
                    .filter_map(|l| l.strip_prefix("n/").map(|p| Path::new("/").join(p)))
                    .collect();
                Self(Some((
                    paths,
                    String::from_utf8_lossy(&ps.stdout).into_owned(),
                )))
            }
            _ => Self(None),
        }
    }

    fn reason(&self, path: &Path) -> Option<&'static str> {
        let Some((paths, commands)) = &self.0 else {
            return Some("unknown");
        };
        (paths.iter().any(|p| p.starts_with(path))
            || commands.contains(path.to_string_lossy().as_ref()))
        .then_some("active")
    }
}

fn output(repo: &Path, args: &[&str]) -> Option<String> {
    let result = run_git(repo, args).ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8_lossy(&result.stdout).trim().to_owned())
}

fn ancestor(repo: &Path, commit: &str, base: &str) -> bool {
    output(repo, &["merge-base", "--is-ancestor", commit, base]).is_some()
}

fn merged_pr(pr: &serde_json::Value, head: &str, base: &str) -> Option<String> {
    if pr["head"]["sha"] != head || pr["base"]["ref"] != base || !pr["merged_at"].is_string() {
        return None;
    }
    let sha = pr["merge_commit_sha"].as_str()?;
    (sha.len() == 40 && sha.bytes().all(|c| c.is_ascii_hexdigit())).then(|| sha.to_owned())
}

#[test]
fn squash_requires_exact_final_head_and_merged_base() {
    let sha = "f".repeat(40);
    let pr = serde_json::json!({"head":{"sha":"abc"},"base":{"ref":"main"},"merged_at":"2026-12-15","merge_commit_sha":sha});
    assert_eq!(merged_pr(&pr, "abc", "main"), Some(sha));
    assert_eq!(merged_pr(&pr, "later", "main"), None);
    assert_eq!(merged_pr(&pr, "abc", "other"), None);
}

fn merged(repo: &Path, head: &str) -> bool {
    let origin = output(repo, &["remote", "get-url", "origin"]);
    let base = ["main", "master"].into_iter().find_map(|name| {
        let reference = if origin.is_some() {
            format!("refs/remotes/origin/{name}")
        } else {
            format!("refs/heads/{name}")
        };
        output(repo, &["rev-parse", "--verify", &reference]).map(|sha| (name, sha))
    });
    let Some((name, base)) = base else {
        return false;
    };
    if ancestor(repo, head, &base) {
        return true;
    }
    let Some(url) = origin else { return false };
    let Some(project) = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|prefix| url.strip_prefix(prefix)) else {
        return false;
    };
    let project = project.trim_end_matches(".git");
    if project.split('/').count() != 2
        || !project
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-./".contains(&c))
    {
        return false;
    }
    let result = tauri::async_runtime::block_on(async {
        tokio::time::timeout(
            std::time::Duration::from_secs(6),
            tokio::process::Command::new("gh")
                .kill_on_drop(true)
                .env("GH_PROMPT_DISABLED", "1")
                .args([
                    "api",
                    "--hostname",
                    "github.com",
                    &format!("repos/{project}/commits/{head}/pulls"),
                ])
                .output(),
        )
        .await
    });
    let Ok(Ok(result)) = result else { return false };
    if !result.status.success() {
        return false;
    }
    let Ok(prs) = serde_json::from_slice::<Vec<serde_json::Value>>(&result.stdout) else {
        return false;
    };
    prs.iter()
        .filter_map(|pr| merged_pr(pr, head, name))
        .any(|sha| ancestor(repo, &sha, &base))
}

fn busy_git(path: &Path, repo: &Path) -> bool {
    let Some(dir) = output(path, &["rev-parse", "--absolute-git-dir"]) else {
        return true;
    };
    let dir = Path::new(&dir);
    !canonical_path(dir).starts_with(repo.join(".git/worktrees"))
        || [
            "locked",
            "index.lock",
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "REBASE_HEAD",
            "sequencer",
            "rebase-apply",
            "rebase-merge",
            "BISECT_START",
        ]
        .iter()
        .any(|name| dir.join(name).exists())
}

fn worktree_is_recent(canon_path: &Path, now: SystemTime, min_age: Duration) -> bool {
    let Some(git_dir) = output(canon_path, &["rev-parse", "--absolute-git-dir"]) else {
        return true;
    };
    let git_dir = PathBuf::from(git_dir);
    let candidates = [
        canon_path.to_path_buf(),
        git_dir.clone(),
        git_dir.join("HEAD"),
        git_dir.join("index"),
        git_dir.join("logs").join("HEAD"),
    ];
    let Some(latest) = candidates
        .iter()
        .filter_map(|p| fs::metadata(p).ok().and_then(|m| m.modified().ok()))
        .max()
    else {
        return true;
    };
    match now.duration_since(latest) {
        Ok(age) => age < min_age,
        Err(_) => true,
    }
}

pub(super) fn assess_registered_wts_worktree(
    repo: &Path,
    path: &Path,
    ctx: &mut WorktreeAssessContext<'_>,
) -> Result<Option<WtsRegisteredWorktreeAssessment>, String> {
    let canon_path = canonical_path(path);
    if !is_managed_worktree(repo, &canon_path, ctx.roots) {
        return Ok(None);
    }
    let branch = git_current_branch(&canon_path);
    let head = output(&canon_path, &["rev-parse", "--verify", "HEAD"]).unwrap_or_default();
    let mut live = || {
        if ctx
            .native_guard
            .is_worktree_protected(&canon_path, ctx.roots)
        {
            return true;
        }
        ctx.sessions.iter().any(|s| {
            let in_worktree = s
                .project_dir
                .as_deref()
                .is_some_and(|dir| canonical_path(Path::new(dir)).starts_with(&canon_path));
            if !in_worktree {
                return false;
            }
            if (s.provider_id == "agy" && s.archived == Some(false))
                || (s.provider_id == "workbuddy" && s.archived != Some(true))
            {
                return true;
            }
            ctx.protection
                .is_session_protected(
                    &s.provider_id,
                    &s.session_id,
                    s.source_path.as_deref(),
                    ctx.sidebar,
                )
                .unwrap_or(true)
        })
    };
    let reason = if sidebar_contains(ctx.sidebar, &canon_path) {
        Some("in_sidebar")
    } else if !git_working_tree_clean(&canon_path)? {
        Some("dirty")
    } else if head.is_empty()
        || matches!(branch.as_deref(), Some("main" | "master"))
        || busy_git(&canon_path, repo)
    {
        Some("git_busy")
    } else if let Some(reason) = ctx.active.reason(&canon_path) {
        Some(reason)
    } else if live() {
        Some("active")
    } else if worktree_is_recent(&canon_path, ctx.now, ctx.min_age) {
        Some("recent")
    } else if !merged(repo, &head) {
        Some("unmerged")
    } else {
        None
    };
    Ok(Some(WtsRegisteredWorktreeAssessment {
        path: canon_path.to_string_lossy().replace('\\', "/"),
        repo_path: repo.to_string_lossy().replace('\\', "/"),
        head,
        branch,
        skip_reason: reason.map(str::to_owned),
    }))
}

fn remove_one(
    codes: &Path,
    target: &CleanupTarget,
    sessions: &[SessionMeta],
    sidebar: &CodegSidebarSnapshot,
    roots: &ManagedWorktreeRoots,
    now: SystemTime,
    min_age: Duration,
) -> Result<(), String> {
    let repo = canonical_path(Path::new(&target.repo_path));
    let path = Path::new(&target.path);
    let root = canonical_path(codes);
    if !repo.starts_with(&root)
        || repo.strip_prefix(&root).unwrap().components().count() > 2
        || !is_main_git_repo(&repo)
        || !git_worktree_paths(&repo)?.contains(path)
        || path.is_symlink()
        || !path.is_dir()
    {
        return Err("Worktree registration changed".into());
    }
    let active = ActivePaths::scan();
    let mut protection = session_manager::SessionProtectionContext::new(&LiveProcessView);
    let mut native_guard = NativeWorktreeProtectionCache::default();
    let mut ctx = WorktreeAssessContext {
        sessions,
        sidebar,
        active: &active,
        roots,
        protection: &mut protection,
        native_guard: &mut native_guard,
        now,
        min_age,
    };
    let current =
        assess_registered_wts_worktree(&repo, path, &mut ctx)?.ok_or("Invalid checkout")?;
    if let Some(reason) = current.skip_reason {
        return Err(reason);
    }
    if current.branch != target.branch || current.head != target.head {
        return Err("Checkout changed since preview".into());
    }
    let verify = || {
        if git_current_branch(path) != target.branch
            || output(path, &["rev-parse", "HEAD"]).as_ref() != Some(&target.head)
            || busy_git(path, &repo)
            || ActivePaths::scan().reason(path).is_some()
            || NativeWorktreeProtectionCache::default().is_worktree_protected(path, roots)
            || sidebar_contains(&codeg::load_default_codeg_sidebar_snapshot()?, path)
            || !git_working_tree_clean(path)?
        {
            return Err("Checkout changed during cleanup".to_string());
        }
        Ok(())
    };
    let mut modules_to_remove = Vec::new();
    if path.join(".gitmodules").exists() {
        let modules = output(
            path,
            &[
                "config",
                "-f",
                ".gitmodules",
                "--get-regexp",
                r"^submodule\..*\.path$",
            ],
        )
        .ok_or("Unknown submodule layout")?;
        for entry in modules.lines() {
            let (_, rel) = entry.split_once(' ').ok_or("Invalid submodule")?;
            if !Path::new(rel)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                return Err("Invalid submodule path".into());
            }
            let sub = path.join(rel);
            if !sub.join(".git").exists() {
                continue;
            }
            let canonical = repo.join(rel);
            let common = |p: &Path| {
                output(
                    p,
                    &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                )
            };
            let common_dir = common(&sub).ok_or("Cannot resolve submodule repository")?;
            let head =
                output(&sub, &["rev-parse", "HEAD"]).ok_or("Cannot resolve submodule HEAD")?;
            if !canonical_path(&sub).starts_with(path)
                || !sub.join(".git").is_file()
                || !canonical.join(".git").exists()
                || common(&canonical).as_ref() != Some(&common_dir)
                || output(path, &["rev-parse", &format!("HEAD:{rel}")]).as_ref() != Some(&head)
                || git_current_branch(&sub).is_some()
                || !git_working_tree_clean(&sub)?
                || !git_worktree_paths(&canonical)?.contains(&sub)
            {
                return Err("Submodule requires manual review".into());
            }
            modules_to_remove.push((canonical, sub, head));
        }
    }
    verify()?;
    with_detached_modules(path, &modules_to_remove, || {
        if !modules_to_remove.is_empty() {
            verify()?;
        }
        remove_checkout(&repo, path)
    })
}

pub(super) fn with_detached_modules(
    path: &Path,
    modules_to_remove: &[(PathBuf, PathBuf, String)],
    remove_parent: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let mut detached = 0;
    let removal = (|| {
        for (canonical, sub, _) in modules_to_remove {
            remove_checkout(canonical, sub)?;
            detached += 1;
            fs::create_dir_all(sub).map_err(|e| e.to_string())?;
        }
        remove_parent()
    })();
    if let Err(mut error) = removal {
        for (canonical, sub, head) in modules_to_remove[..detached].iter().rev() {
            if !path.is_dir()
                || output(
                    canonical,
                    &[
                        "worktree",
                        "add",
                        "--detach",
                        "--",
                        sub.to_str().ok_or("Invalid path")?,
                        head,
                    ],
                )
                .is_none()
            {
                error.push_str(&format!("; could not restore {} at {head}", sub.display()));
            }
        }
        return Err(error);
    }
    Ok(())
}

fn remove_checkout(repo: &Path, path: &Path) -> Result<(), String> {
    let result = run_git(
        repo,
        &[
            "worktree",
            "remove",
            "--",
            path.to_str().ok_or("Invalid path")?,
        ],
    )?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr).into_owned());
    }
    Ok(())
}

pub fn remove_stale_registered_wts_worktrees(
    codes: &Path,
    targets: &[CleanupTarget],
    sessions: &[SessionMeta],
    delete_branches: bool,
    progress: impl Fn(usize),
) -> RemoveStaleRegisteredWtsResult {
    remove_stale_registered_wts_worktrees_with_roots(
        codes,
        targets,
        sessions,
        delete_branches,
        &ManagedWorktreeRoots::default_from_env(),
        progress,
    )
}

pub(super) fn remove_stale_registered_wts_worktrees_with_roots(
    codes: &Path,
    targets: &[CleanupTarget],
    sessions: &[SessionMeta],
    delete_branches: bool,
    roots: &ManagedWorktreeRoots,
    progress: impl Fn(usize),
) -> RemoveStaleRegisteredWtsResult {
    remove_stale_registered_wts_worktrees_with_roots_at(
        codes,
        targets,
        sessions,
        delete_branches,
        roots,
        SystemTime::now(),
        progress,
    )
}

pub(super) fn remove_stale_registered_wts_worktrees_with_roots_at(
    codes: &Path,
    targets: &[CleanupTarget],
    sessions: &[SessionMeta],
    delete_branches: bool,
    roots: &ManagedWorktreeRoots,
    now: SystemTime,
    progress: impl Fn(usize),
) -> RemoveStaleRegisteredWtsResult {
    let mut result = RemoveStaleRegisteredWtsResult {
        removed: 0,
        branches_removed: 0,
        failed: vec![],
    };
    for (index, target) in targets.iter().enumerate() {
        let sidebar = codeg::load_default_codeg_sidebar_snapshot();
        let removal = sidebar
            .and_then(|sidebar| {
                remove_one(
                    codes,
                    target,
                    sessions,
                    &sidebar,
                    roots,
                    now,
                    WORKTREE_COOLDOWN,
                )
            })
            .and_then(|()| {
                result.removed += 1;
                if delete_branches {
                    if let Some(branch) = target.branch.as_deref().filter(|b| !b.is_empty()) {
                        let repo = Path::new(&target.repo_path);
                        let reference = format!("refs/heads/{branch}");
                        if output(repo, &["worktree", "list", "--porcelain"])
                            .ok_or("Branch check failed")?
                            .lines()
                            .any(|l| l.strip_prefix("branch ") == Some(&reference))
                        {
                            return Err("Branch checked out elsewhere".to_string());
                        }
                        // Compare and delete atomically, including after a squash merge.
                        let deleted = run_git(
                            repo,
                            &["update-ref", "--no-deref", "-d", &reference, &target.head],
                        )?;
                        if !deleted.status.success() {
                            return Err(format!("Branch retained: {branch}"));
                        }
                        result.branches_removed += 1;
                    }
                }
                Ok(())
            });
        if let Err(error) = removal {
            result.failed.push(WtsWorktreeRemovalFailure {
                path: target.path.clone(),
                error,
            });
        }
        progress(index + 1);
    }
    result
}

#[cfg(test)]
pub(super) fn remove_stale_registered_wts_worktrees_at(
    codes: &Path,
    targets: &[CleanupTarget],
    sessions: &[SessionMeta],
    delete_branches: bool,
    now: SystemTime,
    progress: impl Fn(usize),
) -> RemoveStaleRegisteredWtsResult {
    remove_stale_registered_wts_worktrees_with_roots_at(
        codes,
        targets,
        sessions,
        delete_branches,
        &ManagedWorktreeRoots::default_from_env(),
        now,
        progress,
    )
}

#[cfg(test)]
pub(super) fn remove_stale_registered_wts_worktrees_in_at(
    codes: &Path,
    paths: &[String],
    sessions: &[SessionMeta],
    now: SystemTime,
) -> Result<RemoveStaleRegisteredWtsResult, String> {
    let plan = classify_stale_registered_wts_worktrees_in_at(codes, sessions, now)?;
    let targets = plan
        .removable
        .into_iter()
        .chain(plan.skipped)
        .filter(|i| paths.contains(&i.path))
        .map(|i| CleanupTarget {
            path: i.path,
            repo_path: i.repo_path,
            head: i.head,
            branch: i.branch,
        })
        .collect::<Vec<_>>();
    Ok(remove_stale_registered_wts_worktrees_at(
        codes,
        &targets,
        sessions,
        true,
        now,
        |_| {},
    ))
}
