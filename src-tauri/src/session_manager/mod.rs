pub mod build_cache;
pub mod cache;
pub mod codeg;
pub mod content;
#[cfg(windows)]
pub(crate) mod hermes_wsl;
pub mod model;
pub mod providers;
pub mod prune;
pub mod pty;
pub mod resume;
pub mod search;
mod search_revision;
pub mod terminal;
pub mod wts;

use crate::codex_config::get_codex_config_dir;
use crate::sync_utils::MutexExt;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

// 其余模型类型从 `session_manager::model` 引用
pub use model::SessionMessage;
use providers::{
    agy, claude, codebuddy, codex, copilot, cursor, dsh, gemini, grokbuild, hermes, kimi, mcode,
    omp, openclaw, opencode, pi, qoder, stepcode, workbuddy, zcode,
};
use resume::{is_session_live, LiveProcessView, ProcessView};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    pub provider_id: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_active_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSessionRequest {
    pub provider_id: String,
    pub session_id: String,
    pub source_path: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLiveProbe {
    pub provider_id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionLiveState {
    pub provider_id: String,
    pub session_id: String,
    pub is_live: bool,
}

struct CachedProcessesView<'a> {
    inner: &'a dyn ProcessView,
    processes: OnceLock<Result<Vec<resume::ProcessInfo>, String>>,
}

impl<'a> CachedProcessesView<'a> {
    fn new(inner: &'a dyn ProcessView) -> Self {
        Self {
            inner,
            processes: OnceLock::new(),
        }
    }
}

impl ProcessView for CachedProcessesView<'_> {
    fn lock_holder_pids(&self, path: &Path) -> Result<Vec<u32>, String> {
        self.inner.lock_holder_pids(path)
    }

    fn process_info(&self, pid: u32) -> Option<resume::ProcessInfo> {
        self.inner.process_info(pid)
    }

    fn processes(&self) -> Result<Vec<resume::ProcessInfo>, String> {
        self.processes
            .get_or_init(|| self.inner.processes())
            .clone()
    }
}

pub fn classify_session_live_states(
    probes: &[SessionLiveProbe],
    view: &dyn ProcessView,
) -> Result<Vec<SessionLiveState>, String> {
    let codeg_sidebar = codeg::load_default_codeg_sidebar_snapshot()?;
    classify_session_live_states_with_codeg(probes, view, &codeg_sidebar)
}

pub fn classify_session_live_states_with_codeg(
    probes: &[SessionLiveProbe],
    view: &dyn ProcessView,
    codeg_sidebar: &codeg::CodegSidebarSnapshot,
) -> Result<Vec<SessionLiveState>, String> {
    let agy_live = agy::AgyLiveSnapshot::load_for_probes(probes)?;
    let workbuddy_live = workbuddy::WorkBuddyLiveSnapshot::load_for_probes(probes);
    let cached_view = CachedProcessesView::new(view);
    probes
        .iter()
        .map(|probe| {
            let is_live = session_is_protected_with_snapshots(
                &probe.provider_id,
                &probe.session_id,
                probe.source_path.as_deref(),
                &cached_view,
                codeg_sidebar,
                &agy_live,
                &workbuddy_live,
            )?;
            Ok(SessionLiveState {
                provider_id: probe.provider_id.clone(),
                session_id: probe.session_id.clone(),
                is_live,
            })
        })
        .collect()
}

fn session_is_protected_with_snapshots(
    provider_id: &str,
    session_id: &str,
    source_path: Option<&str>,
    view: &dyn ProcessView,
    codeg_sidebar: &codeg::CodegSidebarSnapshot,
    agy_live: &agy::AgyLiveSnapshot,
    workbuddy_live: &workbuddy::WorkBuddyLiveSnapshot,
) -> Result<bool, String> {
    if codeg_sidebar.is_session_protected(session_id) {
        return Ok(true);
    }
    if provider_id == "agy" && agy_live.is_session_live(session_id, source_path)? {
        return Ok(true);
    }
    if provider_id == "workbuddy" && workbuddy_live.is_session_protected(session_id, source_path) {
        return Ok(true);
    }
    let lock_dir = (provider_id == "codex").then(get_codex_config_dir);
    let probe_path =
        source_path.and_then(|source| session_live_probe_source_path(provider_id, source));
    is_session_live(session_id, probe_path.as_deref(), lock_dir.as_deref(), view)
}

pub(crate) struct SessionProtectionContext<'a> {
    view: CachedProcessesView<'a>,
    agy: agy::AgyDeleteContext,
    workbuddy: workbuddy::WorkBuddyLiveSnapshot,
}

impl<'a> SessionProtectionContext<'a> {
    pub(crate) fn new(view: &'a dyn ProcessView) -> Self {
        Self {
            view: CachedProcessesView::new(view),
            agy: agy::AgyDeleteContext::default(),
            workbuddy: workbuddy::WorkBuddyLiveSnapshot::default(),
        }
    }

    pub(crate) fn is_session_protected(
        &mut self,
        provider_id: &str,
        session_id: &str,
        source_path: Option<&str>,
        codeg_sidebar: &codeg::CodegSidebarSnapshot,
    ) -> Result<bool, String> {
        if codeg_sidebar.is_session_protected(session_id) {
            return Ok(true);
        }
        if provider_id == "agy"
            && agy::is_session_live_single(session_id, source_path, &mut self.agy.daemons)?
        {
            return Ok(true);
        }
        if provider_id == "workbuddy"
            && self
                .workbuddy
                .is_session_protected_cached(session_id, source_path)
        {
            return Ok(true);
        }
        let lock_dir = (provider_id == "codex").then(get_codex_config_dir);
        let probe_path =
            source_path.and_then(|source| session_live_probe_source_path(provider_id, source));
        is_session_live(
            session_id,
            probe_path.as_deref(),
            lock_dir.as_deref(),
            &self.view,
        )
    }
}

fn session_is_protected_single(
    provider_id: &str,
    session_id: &str,
    source_path: Option<&str>,
    view: &dyn ProcessView,
    codeg_sidebar: &codeg::CodegSidebarSnapshot,
    agy_ctx: &mut agy::AgyDeleteContext,
) -> Result<bool, String> {
    if codeg_sidebar.is_session_protected(session_id) {
        return Ok(true);
    }
    if provider_id == "agy"
        && agy::is_session_live_single(session_id, source_path, &mut agy_ctx.daemons)?
    {
        return Ok(true);
    }
    if provider_id == "workbuddy" && workbuddy::is_session_protected_single(session_id, source_path)
    {
        return Ok(true);
    }
    let lock_dir = (provider_id == "codex").then(get_codex_config_dir);
    let probe_path =
        source_path.and_then(|source| session_live_probe_source_path(provider_id, source));
    is_session_live(session_id, probe_path.as_deref(), lock_dir.as_deref(), view)
}

pub fn session_live_probe_source_path(provider_id: &str, source_path: &str) -> Option<PathBuf> {
    let path = Path::new(source_path);
    match provider_id {
        // Shared databases have no per-conversation file holder. Still check process IDs.
        "opencode" | "hermes" if source_path.starts_with("sqlite:") => None,
        // Managed Antigravity CLI/Desktop sessions are probed via presence.lock + ConversationService
        // and process command lines, avoiding redundant lsof spawns on transcript_full.jsonl.
        "agy" if agy::managed_app_dir_from_path(path).is_some() => None,
        "codex" => Some(content::codex_source_or_sibling(provider_id, path).into_owned()),
        "cursor" => {
            if path.file_name().and_then(|name| name.to_str()) == Some("store.db") {
                Some(path.to_path_buf())
            } else {
                Some(cursor::live_writer_source_path(path))
            }
        }
        _ => Some(path.to_path_buf()),
    }
}

#[cfg(test)]
pub fn reject_if_session_live(
    provider_id: &str,
    session_id: &str,
    source_path: &str,
    view: &dyn ProcessView,
) -> Result<(), String> {
    let codeg_sidebar = codeg::load_default_codeg_sidebar_snapshot()?;
    let mut agy_ctx = agy::AgyDeleteContext::default();
    reject_if_session_live_with_context(
        provider_id,
        session_id,
        source_path,
        view,
        &codeg_sidebar,
        &mut agy_ctx,
    )
}

fn reject_if_session_live_with_context(
    provider_id: &str,
    session_id: &str,
    source_path: &str,
    view: &dyn ProcessView,
    codeg_sidebar: &codeg::CodegSidebarSnapshot,
    agy_ctx: &mut agy::AgyDeleteContext,
) -> Result<(), String> {
    if session_is_protected_single(
        provider_id,
        session_id,
        Some(source_path),
        view,
        codeg_sidebar,
        agy_ctx,
    )? {
        return Err(format!(
            "Session {session_id} is still active and cannot be deleted"
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSessionOutcome {
    pub provider_id: String,
    pub session_id: String,
    pub source_path: String,
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub fn scan_sessions() -> Vec<SessionMeta> {
    let scan = scan_sessions_with_status();
    let sessions = scan.sessions.clone();
    *RECENT_SCAN.lock_recover() = Some((Instant::now(), scan));
    sessions
}

// The index request follows list_sessions. Reuse that scan once, including its
// completeness flags; enabling from a cached page or a queued rerun scans afresh.
static RECENT_SCAN: LazyLock<Mutex<Option<(Instant, SessionScan)>>> =
    LazyLock::new(|| Mutex::new(None));
const SCAN_REUSE_WINDOW: Duration = Duration::from_secs(5);

pub(crate) fn scan_for_index() -> SessionScan {
    take_recent_scan(&RECENT_SCAN, Instant::now()).unwrap_or_else(scan_sessions_with_status)
}

fn take_recent_scan(
    slot: &Mutex<Option<(Instant, SessionScan)>>,
    now: Instant,
) -> Option<SessionScan> {
    slot.lock_recover()
        .take()
        .filter(|(created, _)| now.saturating_duration_since(*created) <= SCAN_REUSE_WINDOW)
        .map(|(_, scan)| scan)
}

pub(crate) struct SessionScan {
    pub sessions: Vec<SessionMeta>,
    pub complete_providers: HashSet<String>,
}

pub(crate) fn scan_sessions_with_status() -> SessionScan {
    use providers::utils::ScanStatus;
    type Scanner = fn(&mut ScanStatus) -> Vec<SessionMeta>;
    let scanners: [(&str, Scanner); 20] = [
        ("codex", codex::scan_sessions_with_status),
        ("claude", claude::scan_sessions_with_status),
        ("opencode", opencode::scan_sessions_with_status),
        ("openclaw", openclaw::scan_sessions_with_status),
        ("gemini", gemini::scan_sessions_with_status),
        ("hermes", hermes::scan_sessions_with_status),
        ("grokbuild", grokbuild::scan_sessions_with_status),
        ("pi", pi::scan_sessions_with_status),
        ("cursor", cursor::scan_sessions_with_status),
        ("omp", omp::scan_sessions_with_status),
        ("stepcode", stepcode::scan_sessions_with_status),
        ("mcode", mcode::scan_sessions_with_status),
        ("copilot", copilot::scan_sessions_with_status),
        // 国际版和国内版的会话都归在 qoder 下
        ("qoder", qoder::scan_sessions_with_status),
        // 以下来源的扫描还不报告读取失败，按完整处理
        ("kimi", |_| kimi::scan_sessions()),
        ("dsh", |_| dsh::scan_sessions()),
        ("agy", |_| agy::scan_sessions()),
        ("workbuddy", |_| workbuddy::scan_sessions()),
        ("codebuddy", |_| codebuddy::scan_sessions()),
        ("zcode", |_| zcode::scan_sessions()),
    ];
    let mut scan = SessionScan {
        sessions: Vec::new(),
        complete_providers: HashSet::new(),
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> = scanners
            .into_iter()
            .map(|(provider, scanner)| {
                (
                    provider,
                    scope.spawn(move || {
                        let mut status = ScanStatus::default();
                        let sessions = scanner(&mut status);
                        (sessions, status)
                    }),
                )
            })
            .collect();
        for (provider, handle) in handles {
            // A failed worker is not evidence that all its sessions were deleted.
            if let Ok((sessions, status)) = handle.join() {
                scan.sessions.extend(sessions);
                if !status.incomplete {
                    scan.complete_providers.insert(provider.to_string());
                }
            }
        }
    });
    scan.sessions.sort_by(|a, b| {
        let a_ts = a.last_active_at.or(a.created_at).unwrap_or(0);
        let b_ts = b.last_active_at.or(b.created_at).unwrap_or(0);
        b_ts.cmp(&a_ts)
    });
    scan
}

pub fn load_messages(provider_id: &str, source_path: &str) -> Result<Vec<SessionMessage>, String> {
    if provider_id == "mcode" {
        return mcode::load_messages(source_path);
    }
    // SQLite sessions use a "sqlite:" prefixed source_path
    if provider_id == "opencode" && source_path.starts_with("sqlite:") {
        return opencode::load_messages_sqlite(source_path);
    }
    if provider_id == "hermes" && source_path.starts_with("sqlite:") {
        return hermes::load_messages_sqlite(source_path);
    }
    if provider_id == "openclaw" && openclaw::is_sqlite_source(source_path) {
        return openclaw::load_messages_sqlite(source_path);
    }
    // ZCode 的会话源形如 `zcode:<sessionId>`，读的是自己的 SQLite
    if provider_id == "zcode" {
        return zcode::load_messages(source_path);
    }

    let path = Path::new(source_path);
    match provider_id {
        "codex" => codex::load_messages(path),
        "claude" => claude::load_messages(path),
        "opencode" => opencode::load_messages(path),
        "openclaw" => openclaw::load_messages(path),
        "gemini" => gemini::load_messages(path),
        "agy" => agy::load_messages(path),
        "grokbuild" => grokbuild::load_messages(path),
        "hermes" => hermes::load_messages(path),
        "pi" => pi::load_messages(path),
        "cursor" => cursor::load_messages(path),
        "kimi" => kimi::load_messages(path),
        "omp" => omp::load_messages(path),
        "stepcode" => stepcode::load_messages(path),
        "copilot" => copilot::load_messages(path),
        "codebuddy" => codebuddy::load_messages(path),
        "dsh" => dsh::load_messages(path),
        "workbuddy" => workbuddy::load_messages(path),
        "qoder" => qoder::load_messages(path),
        _ => Err(format!("Unsupported provider: {provider_id}")),
    }
}

/// 一次读取的结果：解析结果、是否命中缓存、耗时（含校验与指纹）
pub struct LoadedTranscript {
    pub transcript: Arc<cache::Transcript>,
    pub cached: bool,
    pub parse_ms: u64,
}

/// 校验 `source_path` 归属后读取会话，未变化的源直接用 [`cache::TranscriptCache`]。
/// 解析仍走上面的 [`load_messages`] 分发。
pub fn load_transcript(provider_id: &str, source_path: &str) -> Result<LoadedTranscript, String> {
    let started = Instant::now();
    let source = content::validate_source(provider_id, source_path)?;
    let fingerprint = cache::source_fingerprint(&source)
        .map_err(|e| format!("Failed to read session source: {e}"))?;
    let key = (source.provider_id.clone(), source.raw.clone());
    let (transcript, cached) = cache::global().get_or_load(key, fingerprint, || {
        load_messages(&source.provider_id, &source.load_path()).map(cache::Transcript::new)
    })?;
    Ok(LoadedTranscript {
        transcript,
        cached,
        parse_ms: started.elapsed().as_millis() as u64,
    })
}

/// 删除成功后同时移除该会话的解析缓存（§5.2）
pub fn delete_session(
    provider_id: &str,
    session_id: &str,
    source_path: &str,
) -> Result<bool, String> {
    let codeg_sidebar = codeg::load_default_codeg_sidebar_snapshot()?;
    let mut agy_ctx = agy::AgyDeleteContext::default();
    delete_session_with_context(
        provider_id,
        session_id,
        source_path,
        &LiveProcessView,
        &codeg_sidebar,
        &mut agy_ctx,
    )
}

fn delete_session_with_context(
    provider_id: &str,
    session_id: &str,
    source_path: &str,
    view: &dyn ProcessView,
    codeg_sidebar: &codeg::CodegSidebarSnapshot,
    agy_ctx: &mut agy::AgyDeleteContext,
) -> Result<bool, String> {
    reject_if_session_live_with_context(
        provider_id,
        session_id,
        source_path,
        view,
        codeg_sidebar,
        agy_ctx,
    )?;
    let deleted =
        delete_session_source_with_context(provider_id, session_id, source_path, agy_ctx)?;
    if deleted {
        forget_deleted_source(provider_id, source_path);
    }
    Ok(deleted)
}

fn forget_deleted_source(provider_id: &str, source_path: &str) {
    RECENT_SCAN.lock_recover().take();
    let forget = |source: &str| {
        cache::global().remove(provider_id, source);
        search::forget_source(provider_id, source);
    };
    forget(source_path);
    let path = Path::new(source_path);
    // A rollout can compress after listing; a metadata-only Cursor chat can acquire a store.
    let alternate = match provider_id {
        "codex" => crate::codex_rollout_file::sibling(path),
        "cursor" if !path.ends_with("store.db") => Some(path.with_file_name("store.db")),
        _ => None,
    };
    if let Some(other) = alternate.as_deref().and_then(Path::to_str) {
        forget(other);
    }
}

fn delete_session_source_with_context(
    provider_id: &str,
    session_id: &str,
    source_path: &str,
    agy_ctx: &mut agy::AgyDeleteContext,
) -> Result<bool, String> {
    if provider_id == "dsh" {
        return Err(
            "Delete this session in DeepSeek Harness to keep its native history consistent".into(),
        );
    }
    if provider_id == "copilot" {
        return Err(
            "Delete this session in GitHub Copilot CLI to keep its session store and history consistent"
                .into(),
        );
    }
    if provider_id == "mcode" {
        return Err(
            "Delete this session in MCode so its runtime state and history are removed together"
                .into(),
        );
    }
    if provider_id == "qoder" {
        return Err(
            "Delete this session in Qoder CLI so its session state and history stay consistent"
                .into(),
        );
    }
    if provider_id == "zcode" {
        return Err(
            "Delete this session in ZCode so its history and usage records stay consistent".into(),
        );
    }
    if provider_id == "openclaw" && openclaw::is_sqlite_source(source_path) {
        return Err(
            "Delete this session in OpenClaw so its database and archives stay consistent".into(),
        );
    }
    // SQLite sessions bypass the file-based deletion path
    if provider_id == "opencode" && source_path.starts_with("sqlite:") {
        return opencode::delete_session_sqlite(session_id, source_path);
    }
    if provider_id == "hermes" && source_path.starts_with("sqlite:") {
        return hermes::delete_session_sqlite(session_id, source_path);
    }

    let roots = provider_roots(provider_id)?;
    // The provider owns local sidecar cleanup. Global pruning requires all-project scope.
    delete_session_with_roots_and_context(
        provider_id,
        session_id,
        Path::new(source_path),
        &roots,
        agy_ctx,
    )
}

pub fn delete_sessions(requests: &[DeleteSessionRequest]) -> Vec<DeleteSessionOutcome> {
    let codeg_sidebar = codeg::load_default_codeg_sidebar_snapshot();
    let cached_view = CachedProcessesView::new(&LiveProcessView);
    let mut agy_ctx = agy::AgyDeleteContext::default();
    collect_delete_session_outcomes(requests, |request| {
        let sidebar = codeg_sidebar.as_ref().map_err(Clone::clone)?;
        delete_session_with_context(
            &request.provider_id,
            &request.session_id,
            &request.source_path,
            &cached_view,
            sidebar,
            &mut agy_ctx,
        )
    })
}

#[cfg(test)]
fn delete_session_with_roots(
    provider_id: &str,
    session_id: &str,
    source_path: &Path,
    roots: &[PathBuf],
) -> Result<bool, String> {
    delete_session_with_roots_and_context(
        provider_id,
        session_id,
        source_path,
        roots,
        &mut agy::AgyDeleteContext::default(),
    )
}

fn delete_session_with_roots_and_context(
    provider_id: &str,
    session_id: &str,
    source_path: &Path,
    roots: &[PathBuf],
    agy_ctx: &mut agy::AgyDeleteContext,
) -> Result<bool, String> {
    let source_path = content::codex_source_or_sibling(provider_id, source_path);
    let (validated_root, validated_source) =
        content::resolve_under_roots(provider_id, &source_path, roots)?;
    match provider_id {
        "codex" => codex::delete_session(&validated_root, &validated_source, session_id),
        "claude" => claude::delete_session(&validated_root, &validated_source, session_id),
        "opencode" => opencode::delete_session(&validated_root, &validated_source, session_id),
        "openclaw" => openclaw::delete_session(&validated_root, &validated_source, session_id),
        "gemini" => gemini::delete_session(&validated_root, &validated_source, session_id),
        "grokbuild" => grokbuild::delete_session(&validated_root, &validated_source, session_id),
        "hermes" => hermes::delete_session(&validated_root, &validated_source, session_id),
        "pi" => pi::delete_session(&validated_root, &validated_source, session_id),
        "cursor" => cursor::delete_session(&validated_root, &validated_source, session_id),
        "omp" => omp::delete_session(&validated_root, &validated_source, session_id),
        "stepcode" => stepcode::delete_session(&validated_root, &validated_source, session_id),
        "kimi" => kimi::delete_session(&validated_root, &validated_source, session_id),
        "codebuddy" => codebuddy::delete_session(&validated_root, &validated_source, session_id),
        "workbuddy" => workbuddy::delete_session(&validated_root, &validated_source, session_id),
        "agy" => agy::delete_session_with_context(
            &validated_root,
            &validated_source,
            session_id,
            agy_ctx,
        ),
        _ => Err(format!("Unsupported provider: {provider_id}")),
    }
}

fn provider_roots(provider_id: &str) -> Result<Vec<PathBuf>, String> {
    let roots = match provider_id {
        "codex" => codex::session_roots(),
        "claude" => vec![crate::config::get_claude_config_dir().join("projects")],
        "opencode" => vec![opencode::get_opencode_data_dir()],
        "openclaw" => vec![crate::openclaw_config::get_openclaw_dir().join("agents")],
        "gemini" => vec![crate::gemini_config::get_gemini_dir().join("tmp")],
        "grokbuild" => grokbuild::session_roots(),
        "hermes" => vec![crate::hermes_config::get_hermes_dir().join("sessions")],
        "pi" => pi::session_roots(),
        "cursor" => cursor::session_roots(),
        "kimi" => kimi::session_roots(),
        "codebuddy" => codebuddy::session_roots(),
        "dsh" => dsh::session_roots(),
        "workbuddy" => workbuddy::session_roots(),
        "agy" => agy::session_roots(),
        "omp" => omp::session_roots(),
        "stepcode" => stepcode::session_roots(),
        "copilot" => copilot::session_roots(),
        "qoder" => qoder::session_roots(),
        _ => return Err(format!("Unsupported provider: {provider_id}")),
    };

    Ok(roots)
}

fn canonicalize_existing_path(path: &Path, label: &str) -> Result<PathBuf, String> {
    if !path.exists() {
        return Err(format!("{label} not found: {}", path.display()));
    }

    path.canonicalize()
        .map_err(|e| format!("Failed to resolve {label} {}: {e}", path.display()))
}

fn collect_delete_session_outcomes<F>(
    requests: &[DeleteSessionRequest],
    mut deleter: F,
) -> Vec<DeleteSessionOutcome>
where
    F: FnMut(&DeleteSessionRequest) -> Result<bool, String>,
{
    requests
        .iter()
        .map(|request| match deleter(request) {
            Ok(true) => DeleteSessionOutcome {
                provider_id: request.provider_id.clone(),
                session_id: request.session_id.clone(),
                source_path: request.source_path.clone(),
                success: true,
                error: None,
            },
            Ok(false) => DeleteSessionOutcome {
                provider_id: request.provider_id.clone(),
                session_id: request.session_id.clone(),
                source_path: request.source_path.clone(),
                success: false,
                error: Some("Session was not deleted".to_string()),
            },
            Err(error) => DeleteSessionOutcome {
                provider_id: request.provider_id.clone(),
                session_id: request.session_id.clone(),
                source_path: request.source_path.clone(),
                success: false,
                error: Some(error),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn index_reuses_a_fresh_scan_once_and_preserves_incomplete_providers() {
        let now = Instant::now();
        let slot = Mutex::new(Some((
            now,
            SessionScan {
                sessions: Vec::new(),
                // Claude failed; Codex really has no sessions. These flags must
                // survive reuse so only Codex's old index is eligible for pruning.
                complete_providers: HashSet::from(["codex".into()]),
            },
        )));
        let scan = take_recent_scan(&slot, now).unwrap();
        assert!(scan.sessions.is_empty());
        assert_eq!(scan.complete_providers, HashSet::from(["codex".into()]));
        assert!(take_recent_scan(&slot, now).is_none());

        *slot.lock().unwrap() = Some((now, scan));
        assert!(
            take_recent_scan(&slot, now + SCAN_REUSE_WINDOW + Duration::from_secs(1)).is_none()
        );
        assert!(slot.lock().unwrap().is_none());
    }

    fn write_codex_session(path: &Path, session_id: &str) {
        std::fs::write(
            path,
            format!(
                "{{\"timestamp\":\"2026-03-06T21:50:12Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{session_id}\",\"cwd\":\"/tmp/project\"}}}}\n\
                 {{\"timestamp\":\"2026-03-06T21:50:13Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":\"hello\"}}}}\n",
            ),
        )
        .expect("write source");
    }

    #[test]
    fn accepts_source_path_under_any_allowed_provider_root() {
        let active_root = tempdir().expect("active root");
        let archived_root = tempdir().expect("archived root");
        let source = archived_root.path().join("session.jsonl");
        write_codex_session(&source, "archived-session");

        let deleted = delete_session_with_roots(
            "codex",
            "archived-session",
            &source,
            &[
                active_root.path().to_path_buf(),
                archived_root.path().to_path_buf(),
            ],
        )
        .expect("delete archived session");

        assert!(deleted);
        assert!(!source.exists());
    }

    #[test]
    fn rejects_source_path_outside_provider_root() {
        let root = tempdir().expect("tempdir");
        let outside = tempdir().expect("tempdir");
        let source = outside.path().join("session.jsonl");
        std::fs::write(&source, "{}").expect("write source");

        let err =
            delete_session_with_roots("codex", "session-1", &source, &[root.path().to_path_buf()])
                .expect_err("expected outside-root path to be rejected");

        assert!(err.contains("outside provider roots"));
    }

    #[test]
    fn rejects_missing_source_path() {
        let root = tempdir().expect("tempdir");
        let missing = root.path().join("missing.jsonl");

        let err =
            delete_session_with_roots("codex", "session-1", &missing, &[root.path().to_path_buf()])
                .expect_err("expected missing source path to fail");

        assert!(err.contains("session source not found"));
    }

    #[test]
    fn us004_rejects_cursor_deletion_outside_agent_cli_chats() {
        let chats_root = tempdir().expect("agent cli chats root");
        let outside = tempdir().expect("desktop-like store");
        let source = outside.path().join("state.vscdb");
        std::fs::write(&source, b"desktop").expect("write desktop store");

        let delete_error = delete_session_with_roots(
            "cursor",
            "11111111-1111-4111-8111-111111111111",
            &source,
            &[chats_root.path().to_path_buf()],
        )
        .expect_err("Desktop app stores must stay undeletable");

        assert!(delete_error.contains("outside"), "{delete_error}");
        assert!(source.is_file());
        assert!(chats_root.path().is_dir());
    }

    #[test]
    fn us005_rejects_non_store_cursor_transcript_through_dispatch() {
        let error = load_messages("cursor", "/tmp/does-not-matter.jsonl")
            .expect_err("only store.db is a Cursor transcript");
        assert_eq!(error, "Unsupported Cursor transcript source");
    }

    struct EmptyProcessView;

    impl ProcessView for EmptyProcessView {
        fn lock_holder_pids(&self, _path: &Path) -> Result<Vec<u32>, String> {
            Ok(Vec::new())
        }

        fn process_info(&self, _pid: u32) -> Option<resume::ProcessInfo> {
            None
        }

        fn processes(&self) -> Result<Vec<resume::ProcessInfo>, String> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn batch_delete_supports_agy_cli_and_archived_desktop_while_rejecting_unarchived_ide_and_live()
    {
        let root = tempdir().unwrap();
        let cli_source = root
            .path()
            .join("antigravity-cli/brain/cli-1/.system_generated/logs/transcript_full.jsonl");
        let desktop_dir = root.path().join("antigravity");
        let desktop_idle =
            desktop_dir.join("brain/desk-idle/.system_generated/logs/transcript_full.jsonl");
        let desktop_unarchived =
            desktop_dir.join("brain/desk-unarchived/.system_generated/logs/transcript_full.jsonl");
        let desktop_run =
            desktop_dir.join("brain/desk-run/.system_generated/logs/transcript_full.jsonl");
        let ide_source = root
            .path()
            .join("antigravity-ide/brain/ide-1/.system_generated/logs/transcript_full.jsonl");
        for path in [
            &cli_source,
            &desktop_idle,
            &desktop_unarchived,
            &desktop_run,
            &ide_source,
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "{}\n").unwrap();
        }
        std::fs::create_dir_all(desktop_dir.join("annotations")).unwrap();
        std::fs::write(
            desktop_dir.join("annotations/desk-idle.pbtxt"),
            "title:\"Archived Idle\"  archived:true",
        )
        .unwrap();
        std::fs::write(
            desktop_dir.join("annotations/desk-unarchived.pbtxt"),
            "title:\"Sidebar Active\"",
        )
        .unwrap();
        std::fs::write(
            desktop_dir.join("annotations/desk-run.pbtxt"),
            "title:\"Archived Running\"  archived:true",
        )
        .unwrap();

        let idle_brain = desktop_dir.join("brain/desk-idle");
        let idle_brain_for_server = idle_brain.clone();
        let server =
            providers::agy_daemon::test_support::MockDaemonServer::start("batch-tok", move |req| {
                match req.path.as_str() {
                    "/product.v1.ConversationService/ListConversations" => {
                        (200, serde_json::json!({ "conversations": [] }).to_string())
                    }
                    "/product.v1.ConversationService/GetConversation" => {
                        match req
                            .body
                            .get("conversationId")
                            .and_then(serde_json::Value::as_str)
                        {
                            Some("desk-run") => (
                                200,
                                serde_json::json!({
                                    "id": "desk-run",
                                    "annotations": { "archived": true },
                                    "state": { "runState": "RUN_STATE_RUNNING" }
                                })
                                .to_string(),
                            ),
                            Some("desk-unarchived") => (
                                200,
                                serde_json::json!({
                                    "id": "desk-unarchived",
                                    "annotations": { "archived": false },
                                    "state": { "runState": "RUN_STATE_IDLE" }
                                })
                                .to_string(),
                            ),
                            _ => (
                                200,
                                serde_json::json!({
                                    "id": "desk-idle",
                                    "annotations": { "archived": true },
                                    "state": { "runState": "RUN_STATE_IDLE" }
                                })
                                .to_string(),
                            ),
                        }
                    }
                    "/product.v1.ConversationService/DeleteConversation" => {
                        let _ = std::fs::remove_dir_all(&idle_brain_for_server);
                        (200, "{}".to_string())
                    }
                    _ => (404, "{}".to_string()),
                }
            });
        server.write_hub_file(&desktop_dir);

        let roots = vec![
            root.path().join("antigravity-cli/brain"),
            desktop_dir.join("brain"),
            root.path().join("antigravity-ide/brain"),
        ];
        let requests = vec![
            DeleteSessionRequest {
                provider_id: "agy".into(),
                session_id: "cli-1".into(),
                source_path: cli_source.to_string_lossy().into_owned(),
            },
            DeleteSessionRequest {
                provider_id: "agy".into(),
                session_id: "desk-idle".into(),
                source_path: desktop_idle.to_string_lossy().into_owned(),
            },
            DeleteSessionRequest {
                provider_id: "agy".into(),
                session_id: "desk-unarchived".into(),
                source_path: desktop_unarchived.to_string_lossy().into_owned(),
            },
            DeleteSessionRequest {
                provider_id: "agy".into(),
                session_id: "desk-run".into(),
                source_path: desktop_run.to_string_lossy().into_owned(),
            },
            DeleteSessionRequest {
                provider_id: "agy".into(),
                session_id: "ide-1".into(),
                source_path: ide_source.to_string_lossy().into_owned(),
            },
        ];

        let sidebar = codeg::CodegSidebarSnapshot::default();
        let mut agy_ctx = agy::AgyDeleteContext::default();
        let outcomes = collect_delete_session_outcomes(&requests, |request| {
            reject_if_session_live_with_context(
                &request.provider_id,
                &request.session_id,
                &request.source_path,
                &EmptyProcessView,
                &sidebar,
                &mut agy_ctx,
            )?;
            delete_session_with_roots_and_context(
                &request.provider_id,
                &request.session_id,
                Path::new(&request.source_path),
                &roots,
                &mut agy_ctx,
            )
        });

        assert!(outcomes[0].success, "{:?}", outcomes[0]);
        assert!(!cli_source.exists());
        assert!(outcomes[1].success, "{:?}", outcomes[1]);
        assert!(!idle_brain.exists());
        assert!(!outcomes[2].success);
        assert!(outcomes[2]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("still active"));
        assert!(desktop_unarchived.exists());
        assert!(!outcomes[3].success);
        assert!(outcomes[3]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("still active"));
        assert!(desktop_run.exists());
        assert!(!outcomes[4].success);
        assert!(ide_source.exists());
    }

    #[test]
    fn classify_session_live_states_protects_unarchived_open_and_running_agy_sessions() {
        let root = tempdir().unwrap();
        let desktop_dir = root.path().join("antigravity");
        let cli_dir = root.path().join("antigravity-cli");

        let desk_idle =
            desktop_dir.join("brain/desk-idle/.system_generated/logs/transcript_full.jsonl");
        let desk_unarchived =
            desktop_dir.join("brain/desk-unarchived/.system_generated/logs/transcript_full.jsonl");
        let desk_open =
            desktop_dir.join("brain/desk-open/.system_generated/logs/transcript_full.jsonl");
        let desk_run =
            desktop_dir.join("brain/desk-run/.system_generated/logs/transcript_full.jsonl");
        let cli_open = cli_dir.join("brain/cli-open/.system_generated/logs/transcript_full.jsonl");
        for path in [
            &desk_idle,
            &desk_unarchived,
            &desk_open,
            &desk_run,
            &cli_open,
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "{}\n").unwrap();
        }
        std::fs::create_dir_all(desktop_dir.join("annotations")).unwrap();
        std::fs::write(
            desktop_dir.join("annotations/desk-idle.pbtxt"),
            "title:\"Archived Idle\"  archived:true",
        )
        .unwrap();
        std::fs::write(
            desktop_dir.join("annotations/desk-unarchived.pbtxt"),
            "title:\"Sidebar Active\"",
        )
        .unwrap();
        std::fs::write(
            desktop_dir.join("annotations/desk-open.pbtxt"),
            "title:\"Archived Open\"  archived:true",
        )
        .unwrap();
        std::fs::write(
            desktop_dir.join("annotations/desk-run.pbtxt"),
            "title:\"Archived Running\"  archived:true",
        )
        .unwrap();

        std::fs::create_dir_all(desktop_dir.join("presence")).unwrap();
        std::fs::create_dir_all(cli_dir.join("presence")).unwrap();
        std::fs::write(desktop_dir.join("presence/desk-open.lock"), "").unwrap();
        std::fs::write(cli_dir.join("presence/cli-open.lock"), "").unwrap();

        let desk_lock = std::fs::File::open(desktop_dir.join("presence/desk-open.lock")).unwrap();
        desk_lock.lock().unwrap();
        let cli_lock = std::fs::File::open(cli_dir.join("presence/cli-open.lock")).unwrap();
        cli_lock.lock().unwrap();

        let server =
            providers::agy_daemon::test_support::MockDaemonServer::start("live-tok", |req| {
                if req.body.get("pageSize").and_then(serde_json::Value::as_u64) == Some(1) {
                    return (200, "{}".to_string());
                }
                (
                    200,
                    serde_json::json!({
                        "conversations": [
                            {
                                "id": "desk-idle",
                                "annotations": { "archived": true },
                                "state": { "runState": "RUN_STATE_IDLE" }
                            },
                            {
                                "id": "desk-unarchived",
                                "annotations": { "archived": false },
                                "state": { "runState": "RUN_STATE_IDLE" }
                            },
                            {
                                "id": "desk-open",
                                "annotations": { "archived": true },
                                "state": { "runState": "RUN_STATE_IDLE" }
                            },
                            {
                                "id": "desk-run",
                                "annotations": { "archived": true },
                                "state": { "runState": "RUN_STATE_RUNNING" }
                            }
                        ]
                    })
                    .to_string(),
                )
            });
        server.write_hub_file(&desktop_dir);

        let probes = vec![
            SessionLiveProbe {
                provider_id: "agy".into(),
                session_id: "desk-idle".into(),
                source_path: Some(desk_idle.to_string_lossy().into_owned()),
            },
            SessionLiveProbe {
                provider_id: "agy".into(),
                session_id: "desk-unarchived".into(),
                source_path: Some(desk_unarchived.to_string_lossy().into_owned()),
            },
            SessionLiveProbe {
                provider_id: "agy".into(),
                session_id: "desk-open".into(),
                source_path: Some(desk_open.to_string_lossy().into_owned()),
            },
            SessionLiveProbe {
                provider_id: "agy".into(),
                session_id: "desk-run".into(),
                source_path: Some(desk_run.to_string_lossy().into_owned()),
            },
            SessionLiveProbe {
                provider_id: "agy".into(),
                session_id: "cli-open".into(),
                source_path: Some(cli_open.to_string_lossy().into_owned()),
            },
        ];

        let states = classify_session_live_states_with_codeg(
            &probes,
            &EmptyProcessView,
            &codeg::CodegSidebarSnapshot::default(),
        )
        .expect("classify live states");
        drop(desk_lock);
        drop(cli_lock);

        assert_eq!(
            states,
            vec![
                SessionLiveState {
                    provider_id: "agy".into(),
                    session_id: "desk-idle".into(),
                    is_live: false,
                },
                SessionLiveState {
                    provider_id: "agy".into(),
                    session_id: "desk-unarchived".into(),
                    is_live: true,
                },
                SessionLiveState {
                    provider_id: "agy".into(),
                    session_id: "desk-open".into(),
                    is_live: true,
                },
                SessionLiveState {
                    provider_id: "agy".into(),
                    session_id: "desk-run".into(),
                    is_live: true,
                },
                SessionLiveState {
                    provider_id: "agy".into(),
                    session_id: "cli-open".into(),
                    is_live: true,
                },
            ]
        );
    }

    #[test]
    fn batch_delete_collects_successes_and_failures_in_order() {
        let requests = vec![
            DeleteSessionRequest {
                provider_id: "codex".to_string(),
                session_id: "s1".to_string(),
                source_path: "/tmp/s1".to_string(),
            },
            DeleteSessionRequest {
                provider_id: "claude".to_string(),
                session_id: "s2".to_string(),
                source_path: "/tmp/s2".to_string(),
            },
            DeleteSessionRequest {
                provider_id: "gemini".to_string(),
                session_id: "s3".to_string(),
                source_path: "/tmp/s3".to_string(),
            },
        ];

        let outcomes = collect_delete_session_outcomes(&requests, |request| {
            match request.session_id.as_str() {
                "s1" => Ok(true),
                "s2" => Err("boom".to_string()),
                _ => Ok(false),
            }
        });

        assert_eq!(outcomes.len(), 3);
        assert!(outcomes[0].success);
        assert_eq!(outcomes[0].error, None);
        assert!(!outcomes[1].success);
        assert_eq!(outcomes[1].error.as_deref(), Some("boom"));
        assert!(!outcomes[2].success);
        assert_eq!(
            outcomes[2].error.as_deref(),
            Some("Session was not deleted")
        );
    }

    #[test]
    fn batch_delete_and_live_probe_support_codebuddy_and_archived_workbuddy_while_protecting_unarchived_workbuddy(
    ) {
        let root = tempdir().unwrap();
        let wb_dir = root.path().join("workbuddy");
        let wb_projects = wb_dir.join("projects");
        let wb_proj = wb_projects.join("work-proj");
        std::fs::create_dir_all(&wb_proj).unwrap();

        let wb_archived = wb_proj.join("wb-arch.jsonl");
        let wb_unarchived = wb_proj.join("wb-open.jsonl");
        for (id, path) in [("wb-arch", &wb_archived), ("wb-open", &wb_unarchived)] {
            std::fs::write(
                path,
                format!(
                    "{{\"id\":\"u1\",\"timestamp\":1792764357000,\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"<user_query>hi</user_query>\"}}],\"sessionId\":\"{id}\",\"cwd\":\"/work/proj\"}}\n"
                ),
            )
            .unwrap();
        }
        let conn = rusqlite::Connection::open(wb_dir.join("workbuddy.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, cwd TEXT NOT NULL, user_id TEXT NOT NULL, status TEXT NOT NULL, deleted_at INTEGER);
             INSERT INTO sessions VALUES ('wb-arch', '/work/proj', 'u1', 'archived', NULL);
             INSERT INTO sessions VALUES ('wb-open', '/work/proj', 'u1', 'active', NULL);",
        )
        .unwrap();
        drop(conn);

        let cb_dir = root.path().join("codebuddy");
        let cb_projects = cb_dir.join("projects");
        let cb_proj = cb_projects.join("work-proj");
        std::fs::create_dir_all(&cb_proj).unwrap();
        let cb_idle = cb_proj.join("cb-idle.jsonl");
        std::fs::write(
            &cb_idle,
            "{\"id\":\"u1\",\"timestamp\":1791900000100,\"sessionId\":\"cb-idle\",\"cwd\":\"/work/proj\",\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"hi\"}]}\n",
        )
        .unwrap();

        let probes = vec![
            SessionLiveProbe {
                provider_id: "workbuddy".into(),
                session_id: "wb-arch".into(),
                source_path: Some(wb_archived.to_string_lossy().into_owned()),
            },
            SessionLiveProbe {
                provider_id: "workbuddy".into(),
                session_id: "wb-open".into(),
                source_path: Some(wb_unarchived.to_string_lossy().into_owned()),
            },
            SessionLiveProbe {
                provider_id: "codebuddy".into(),
                session_id: "cb-idle".into(),
                source_path: Some(cb_idle.to_string_lossy().into_owned()),
            },
        ];

        let states = classify_session_live_states_with_codeg(
            &probes,
            &EmptyProcessView,
            &codeg::CodegSidebarSnapshot::default(),
        )
        .expect("classify");
        assert_eq!(
            states,
            vec![
                SessionLiveState {
                    provider_id: "workbuddy".into(),
                    session_id: "wb-arch".into(),
                    is_live: false,
                },
                SessionLiveState {
                    provider_id: "workbuddy".into(),
                    session_id: "wb-open".into(),
                    is_live: true,
                },
                SessionLiveState {
                    provider_id: "codebuddy".into(),
                    session_id: "cb-idle".into(),
                    is_live: false,
                },
            ]
        );

        let sidebar = codeg::CodegSidebarSnapshot::default();
        let mut agy_ctx = agy::AgyDeleteContext::default();
        let requests = vec![
            DeleteSessionRequest {
                provider_id: "workbuddy".into(),
                session_id: "wb-arch".into(),
                source_path: wb_archived.to_string_lossy().into_owned(),
            },
            DeleteSessionRequest {
                provider_id: "workbuddy".into(),
                session_id: "wb-open".into(),
                source_path: wb_unarchived.to_string_lossy().into_owned(),
            },
            DeleteSessionRequest {
                provider_id: "codebuddy".into(),
                session_id: "cb-idle".into(),
                source_path: cb_idle.to_string_lossy().into_owned(),
            },
        ];
        let outcomes = collect_delete_session_outcomes(&requests, |request| {
            reject_if_session_live_with_context(
                &request.provider_id,
                &request.session_id,
                &request.source_path,
                &EmptyProcessView,
                &sidebar,
                &mut agy_ctx,
            )?;
            let roots = if request.provider_id == "workbuddy" {
                vec![wb_projects.clone()]
            } else {
                vec![cb_projects.clone()]
            };
            delete_session_with_roots_and_context(
                &request.provider_id,
                &request.session_id,
                Path::new(&request.source_path),
                &roots,
                &mut agy_ctx,
            )
        });
        assert!(outcomes[0].success, "{:?}", outcomes[0]);
        assert!(!wb_archived.exists());
        assert!(!outcomes[1].success);
        assert!(wb_unarchived.exists());
        assert!(outcomes[2].success, "{:?}", outcomes[2]);
        assert!(!cb_idle.exists());
    }
}
