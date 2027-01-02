//! WorkBuddy 会话：`<data dir>/projects/<sanitized cwd>/<sessionId>.jsonl`。
//!
//! 引擎是 CodeBuddy，每行一个事件，带 `id` / `parentId` / `timestamp`（毫秒）/
//! `sessionId` / `cwd`：
//! - `message`：`role` 为 user / assistant，`content` 是 `{type, text}` 数组
//!   （`input_text` / `output_text`）；用户消息把真实提问包在 `<user_query>` 里，前面是
//!   引擎注入的上下文。
//! - 每次模型请求的 `providerData.rawUsage`（模型和用量）记在该请求的最后一个事件上：
//!   assistant `message` 或 `function_call`；同一请求的事件共享 `providerData.messageId`。
//! - 子代理的记录在 `<sessionId>/subagents/agent-*.jsonl`，用量算父会话的。
//! - `reasoning`：`rawContent` 数组里是思考文本。
//! - `function_call`：`callId` / `name` / `arguments`（JSON 字符串）。
//! - `function_call_result`：`callId` / `status` / `output{type,text}`。
//! - `ai-title`：`aiTitle`；`session-meta` / `file-history-snapshot` 不是对话内容。
//!
//! WorkBuddy 没有可在终端里恢复会话的 CLI，所以不提供恢复命令。
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::Value;

use crate::session_manager::model::{MessageMeta, SessionBlock, ToolStatus};
use crate::session_manager::{SessionMessage, SessionMeta};

use super::blocks::{
    assign_turn_ids, parse_arguments, thinking_block, tool_call_block, tool_result_block,
    ToolSource,
};
use super::utils::{
    for_each_jsonl_value, parse_timestamp_to_ms, truncate_summary, TITLE_MAX_CHARS,
};

pub(crate) fn projects_dir() -> PathBuf {
    crate::workbuddy_config::data_dir().join("projects")
}

pub(crate) fn projects_dirs() -> Vec<PathBuf> {
    crate::workbuddy_config::all_existing_data_dirs()
        .into_iter()
        .map(|dir| dir.join("projects"))
        .collect()
}

pub(crate) fn session_roots() -> Vec<PathBuf> {
    let dirs = projects_dirs();
    if dirs.is_empty() {
        vec![projects_dir()]
    } else {
        dirs
    }
}

pub fn scan_sessions() -> Vec<SessionMeta> {
    let mut sessions = Vec::new();
    for dir in session_roots() {
        sessions.extend(scan(&dir));
    }
    sessions
}

/// 每个项目目录下的顶层 `*.jsonl`（子目录里的子代理记录不是独立会话）。
pub(crate) fn session_files(projects: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(projects) = fs::read_dir(projects) else {
        return files;
    };
    for project in projects.flatten() {
        let Ok(entries) = fs::read_dir(project.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
                files.push(path);
            }
        }
    }
    files
}

/// 导入用量要读的文件：顶层会话文件，加上 `<sessionId>/subagents/*.jsonl`。
/// 子代理不是独立会话，但它的请求算在父会话头上；返回 `(文件, 父会话 ID)`，
/// 顶层文件的父会话 ID 为 `None`（用记录里的 `sessionId`）。
pub(crate) fn usage_files(projects: &Path) -> Vec<(PathBuf, Option<String>)> {
    let mut files: Vec<_> = session_files(projects)
        .into_iter()
        .map(|path| (path, None))
        .collect();
    let Ok(projects) = fs::read_dir(projects) else {
        return files;
    };
    for project in projects.flatten() {
        let Ok(sessions) = fs::read_dir(project.path()) else {
            continue;
        };
        for session in sessions.flatten() {
            let session_dir = session.path();
            let Some(parent_id) = session_dir
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            let Ok(entries) = fs::read_dir(session_dir.join("subagents")) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
                {
                    files.push((path, Some(parent_id.clone())));
                }
            }
        }
    }
    files
}

fn wal_sibling_path(path: &Path) -> PathBuf {
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    PathBuf::from(wal)
}

fn has_nonempty_wal(path: &Path) -> bool {
    let wal_nonempty = |db: &Path| match fs::metadata(wal_sibling_path(db)) {
        Ok(meta) => meta.len() > 0,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
    };
    if wal_nonempty(path) {
        return true;
    }
    path.canonicalize()
        .ok()
        .filter(|canonical| canonical != path)
        .is_some_and(|canonical| wal_nonempty(&canonical))
}

fn open_db_readonly(path: &Path) -> Option<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    match Connection::open_with_flags(path, flags) {
        Ok(conn) => {
            let _ = conn.busy_timeout(Duration::from_millis(200));
            let probe = conn.prepare("SELECT 1 FROM sqlite_master LIMIT 1").err();
            match probe {
                None => return Some(conn),
                Some(rusqlite::Error::SqliteFailure(err, _))
                    if err.code == rusqlite::ErrorCode::CannotOpen => {}
                Some(_) => return None,
            }
        }
        Err(rusqlite::Error::SqliteFailure(err, _))
            if err.code == rusqlite::ErrorCode::CannotOpen && path.is_file() => {}
        Err(_) => return None,
    }
    open_db_immutable(path, flags)
}

fn open_db_immutable(path: &Path, flags: OpenFlags) -> Option<Connection> {
    if has_nonempty_wal(path) {
        return None;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let mut uri = url::Url::from_file_path(&abs).ok()?;
    uri.set_query(Some("immutable=1"));
    let conn =
        Connection::open_with_flags(uri.as_str(), flags | OpenFlags::SQLITE_OPEN_URI).ok()?;
    conn.busy_timeout(Duration::from_millis(200)).ok()?;
    conn.prepare("SELECT 1 FROM sqlite_master LIMIT 1").ok()?;
    Some(conn)
}

fn is_row_archived(status: Option<&str>, deleted_at: Option<i64>) -> bool {
    status == Some("archived") || deleted_at.is_some_and(|ts| ts > 0)
}

fn read_archived_map(data_dir: &Path) -> HashMap<String, bool> {
    let mut map = HashMap::new();
    let Some(conn) = open_db_readonly(&data_dir.join("workbuddy.db")) else {
        return map;
    };
    let Ok(mut stmt) = conn.prepare("SELECT id, status, deleted_at FROM sessions") else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<i64>>(2)?,
        ))
    }) else {
        return map;
    };
    for row in rows.flatten() {
        let (id, status, deleted_at) = row;
        map.insert(id, is_row_archived(status.as_deref(), deleted_at));
    }
    map
}

fn is_session_archived_in_db(data_dir: &Path, session_id: &str) -> bool {
    let Some(conn) = open_db_readonly(&data_dir.join("workbuddy.db")) else {
        return false;
    };
    conn.query_row(
        "SELECT status, deleted_at FROM sessions WHERE id = ?1",
        [session_id],
        |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<i64>>(1)?,
            ))
        },
    )
    .optional()
    .ok()
    .flatten()
    .is_some_and(|(status, deleted_at)| is_row_archived(status.as_deref(), deleted_at))
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && !id.contains("..")
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn data_dir_from_source(source_path: &Path, session_id: &str) -> Option<PathBuf> {
    if !valid_session_id(session_id) {
        return None;
    }
    if source_path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
        return None;
    }
    if source_path.file_stem().and_then(|stem| stem.to_str()) != Some(session_id) {
        return None;
    }
    let project_dir = source_path.parent()?;
    let projects_dir = project_dir.parent()?;
    if projects_dir.file_name().and_then(|name| name.to_str()) != Some("projects") {
        return None;
    }
    projects_dir.parent().map(Path::to_path_buf)
}

#[derive(Default)]
pub(crate) struct WorkBuddyLiveSnapshot {
    archived_by_dir: HashMap<PathBuf, HashMap<String, bool>>,
}

impl WorkBuddyLiveSnapshot {
    pub(crate) fn load_for_probes(probes: &[crate::session_manager::SessionLiveProbe]) -> Self {
        let mut archived_by_dir = HashMap::new();
        for probe in probes {
            if probe.provider_id != "workbuddy" {
                continue;
            }
            let Some(source_path) = probe.source_path.as_deref() else {
                continue;
            };
            let Some(data_dir) = data_dir_from_source(Path::new(source_path), &probe.session_id)
            else {
                continue;
            };
            let key = data_dir.canonicalize().unwrap_or(data_dir.clone());
            archived_by_dir
                .entry(key)
                .or_insert_with(|| read_archived_map(&data_dir));
        }
        Self { archived_by_dir }
    }

    pub(crate) fn is_session_protected(&self, session_id: &str, source_path: Option<&str>) -> bool {
        let Some(source_path) = source_path else {
            return true;
        };
        let Some(data_dir) = data_dir_from_source(Path::new(source_path), session_id) else {
            return true;
        };
        let key = data_dir.canonicalize().unwrap_or(data_dir.clone());
        let archived = self
            .archived_by_dir
            .get(&key)
            .map(|map| map.get(session_id).copied().unwrap_or(false))
            .unwrap_or_else(|| is_session_archived_in_db(&data_dir, session_id));
        !archived
    }

    pub(crate) fn is_session_protected_cached(
        &mut self,
        session_id: &str,
        source_path: Option<&str>,
    ) -> bool {
        let Some(source_path) = source_path else {
            return true;
        };
        let Some(data_dir) = data_dir_from_source(Path::new(source_path), session_id) else {
            return true;
        };
        let key = data_dir.canonicalize().unwrap_or(data_dir.clone());
        let map = self
            .archived_by_dir
            .entry(key)
            .or_insert_with(|| read_archived_map(&data_dir));
        !map.get(session_id).copied().unwrap_or(false)
    }
}

pub(crate) fn is_session_protected_single(session_id: &str, source_path: Option<&str>) -> bool {
    let Some(source_path) = source_path else {
        return true;
    };
    let Some(data_dir) = data_dir_from_source(Path::new(source_path), session_id) else {
        return true;
    };
    !is_session_archived_in_db(&data_dir, session_id)
}

/// Collect canonical `cwd` directories referenced by any unarchived and non-deleted WorkBuddy
/// session directly from `workbuddy.db` (including promptless/new sessions that `scan_sessions`
/// skips). Fails closed (`Err`) when `workbuddy.db` cannot be read or is missing while session
/// directories exist.
pub(crate) fn collect_protected_worktree_dirs(data_dir: &Path) -> Result<HashSet<PathBuf>, String> {
    let db_path = data_dir.join("workbuddy.db");
    if !db_path.exists() {
        if data_dir.join("projects").is_dir() || data_dir.join("sessions").is_dir() {
            return Err(format!(
                "WorkBuddy session database missing while session data exists under {}",
                data_dir.display()
            ));
        }
        return Ok(HashSet::new());
    }
    let Some(conn) = open_db_readonly(&db_path) else {
        return Err(format!(
            "Failed to read WorkBuddy session database: {}",
            db_path.display()
        ));
    };
    let mut stmt = conn
        .prepare("SELECT cwd, status, deleted_at FROM sessions")
        .map_err(|e| format!("Failed to query WorkBuddy sessions: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })
        .map_err(|e| format!("Failed to read WorkBuddy sessions: {e}"))?;

    let mut protected_dirs = HashSet::new();
    for row in rows {
        let (cwd, status, deleted_at) =
            row.map_err(|e| format!("Failed to decode WorkBuddy session row: {e}"))?;
        if is_row_archived(status.as_deref(), deleted_at) {
            continue;
        }
        let trimmed = cwd.trim();
        if !trimmed.is_empty() {
            protected_dirs.insert(super::utils::canonicalize_existing_ancestor(Path::new(
                trimmed,
            )));
        }
    }
    Ok(protected_dirs)
}

fn is_no_such_table_err(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(_, Some(msg)) if msg.contains("no such table")
    )
}

fn delete_optional_table_row(
    tx: &rusqlite::Transaction<'_>,
    sql: &str,
    session_id: &str,
) -> Result<(), String> {
    match tx.execute(sql, [session_id]) {
        Ok(_) => Ok(()),
        Err(err) if is_no_such_table_err(&err) => Ok(()),
        Err(err) => Err(format!("Failed to update WorkBuddy database: {err}")),
    }
}

pub fn delete_session(root: &Path, path: &Path, session_id: &str) -> Result<bool, String> {
    if !valid_session_id(session_id) {
        return Err("Invalid WorkBuddy session ID".into());
    }
    if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl")
        || path.file_stem().and_then(|stem| stem.to_str()) != Some(session_id)
    {
        return Err(format!(
            "Unexpected WorkBuddy session source: {}",
            path.display()
        ));
    }
    let project_dir = path
        .parent()
        .filter(|dir| dir.parent() == Some(root))
        .ok_or_else(|| format!("Unexpected WorkBuddy session source: {}", path.display()))?;
    let data_dir = root
        .parent()
        .filter(|_| root.file_name().and_then(|n| n.to_str()) == Some("projects"))
        .ok_or_else(|| format!("Unexpected WorkBuddy projects root: {}", root.display()))?;

    let db_path = data_dir.join("workbuddy.db");
    if !db_path.is_file() {
        return Err(
            "WorkBuddy session database not found; delete this session in WorkBuddy".into(),
        );
    }

    let mut conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("Failed to open WorkBuddy database: {e}"))?;
    conn.busy_timeout(Duration::from_secs(3))
        .map_err(|e| format!("Failed to configure WorkBuddy database timeout: {e}"))?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(|e| format!("Failed to enable foreign keys on WorkBuddy database: {e}"))?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("Failed to begin WorkBuddy database transaction: {e}"))?;

    let row = tx
        .query_row(
            "SELECT status, deleted_at FROM sessions WHERE id = ?1",
            [session_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                ))
            },
        )
        .optional()
        .map_err(|e| format!("Failed to query WorkBuddy session status: {e}"))?;

    let Some((status, deleted_at)) = row else {
        return Err("Archive or delete this session in WorkBuddy before deleting".into());
    };
    if !is_row_archived(status.as_deref(), deleted_at) {
        return Err("Archive or delete this session in WorkBuddy before deleting".into());
    }

    delete_optional_table_row(
        &tx,
        "DELETE FROM session_usage WHERE session_id = ?1",
        session_id,
    )?;
    delete_optional_table_row(
        &tx,
        "DELETE FROM session_turn_interruptions WHERE session_id = ?1",
        session_id,
    )?;
    delete_optional_table_row(
        &tx,
        "DELETE FROM session_model_switch_events WHERE session_id = ?1",
        session_id,
    )?;
    tx.execute("DELETE FROM sessions WHERE id = ?1", [session_id])
        .map_err(|e| format!("Failed to delete WorkBuddy session row: {e}"))?;
    tx.commit()
        .map_err(|e| format!("Failed to commit WorkBuddy session deletion: {e}"))?;

    let sidecars = [
        path.to_path_buf(),
        project_dir.join(format!("{session_id}.acp-session.json")),
        project_dir.join(format!("{session_id}.file-rollback.ndjson")),
        project_dir.join(session_id),
        data_dir.join("tasks").join(session_id),
        data_dir.join("file-history").join(session_id),
        data_dir.join("changes-detail").join(session_id),
        data_dir
            .join("changes-index")
            .join(format!("{session_id}.json")),
        data_dir
            .join("file-tree-manifests")
            .join(format!("{session_id}.json")),
        data_dir
            .join("user-display")
            .join(format!("{session_id}.json")),
        data_dir
            .join("artifact-index")
            .join(format!("{session_id}.json")),
    ];
    for target in &sidecars {
        super::utils::remove_path_no_follow(target).map_err(|e| {
            format!(
                "Failed to delete WorkBuddy session artifact {}: {e}",
                target.display()
            )
        })?;
    }

    let _ = fs::remove_dir(project_dir);
    Ok(true)
}

pub fn prune_empty_partitions() -> Result<u32, String> {
    let mut removed = 0u32;
    for root in session_roots() {
        removed += super::utils::remove_empty_dirs_under(&root, "WorkBuddy session partition")?;
    }
    Ok(removed)
}

fn scan(projects: &Path) -> Vec<SessionMeta> {
    let archived_map = projects.parent().map(read_archived_map).unwrap_or_default();
    session_files(projects)
        .iter()
        .filter_map(|path| parse_session(path, &archived_map))
        .collect()
}

fn kind(record: &Value) -> &str {
    record.get("type").and_then(Value::as_str).unwrap_or("")
}

fn role(record: &Value) -> &str {
    record.get("role").and_then(Value::as_str).unwrap_or("")
}

/// `content` 数组里的文本（`input_text` / `output_text` / `text`）。
fn content_text(record: &Value, field: &str) -> String {
    record
        .get(field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|part| {
            matches!(
                part.get("type").and_then(Value::as_str),
                None | Some("input_text" | "output_text" | "text" | "reasoning_text")
            )
        })
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 用户真正输入的内容：有 `<user_query>` 就取最后一段里的内容，否则整段。
fn user_query(text: &str) -> String {
    const OPEN: &str = "<user_query>";
    const CLOSE: &str = "</user_query>";
    if let Some(start) = text.rfind(OPEN) {
        let rest = &text[start + OPEN.len()..];
        let end = rest.find(CLOSE).unwrap_or(rest.len());
        return rest[..end].trim().to_string();
    }
    text.trim().to_string()
}

fn user_prompt(record: &Value) -> Option<String> {
    if kind(record) != "message" || role(record) != "user" {
        return None;
    }
    let text = user_query(&content_text(record, "content"));
    (!text.is_empty()).then_some(text)
}

fn parse_session(path: &Path, archived_map: &HashMap<String, bool>) -> Option<SessionMeta> {
    let mut session_id = None;
    let mut project_dir = None;
    let mut prompt = None;
    let mut title = None;
    let mut created_at = None;
    let mut last_active_at = None;
    // 会话文件不大（每轮几条），整份读一遍才能拿到最后的 ai-title 和活动时间。
    for_each_jsonl_value(path, |_, record| {
        if session_id.is_none() {
            session_id = record
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if project_dir.is_none() {
            project_dir = record
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|cwd| !cwd.is_empty())
                .map(str::to_string);
        }
        if let Some(ts) = record.get("timestamp").and_then(parse_timestamp_to_ms) {
            created_at = Some(created_at.map_or(ts, |c: i64| c.min(ts)));
            last_active_at = Some(last_active_at.map_or(ts, |l: i64| l.max(ts)));
        }
        if prompt.is_none() {
            prompt = user_prompt(&record);
        }
        if kind(&record) == "ai-title" {
            if let Some(text) = record
                .get("aiTitle")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                title = Some(text.to_string());
            }
        }
        Ok(())
    })
    .ok()?;
    // 没有真实提问的会话（刚开就关的）只是噪音。
    let prompt = prompt?;
    let session_id = session_id.or_else(|| {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_string)
    })?;
    let title = title.unwrap_or_else(|| prompt.lines().next().unwrap_or_default().to_string());
    let archived = archived_map.get(&session_id).copied().unwrap_or(false);
    Some(SessionMeta {
        provider_id: "workbuddy".into(),
        session_id,
        title: Some(truncate_summary(&title, TITLE_MAX_CHARS)),
        summary: Some(truncate_summary(&prompt, 200)),
        project_dir,
        created_at,
        last_active_at,
        source_path: Some(path.to_string_lossy().into_owned()),
        resume_command: None,
        archived: Some(archived),
    })
}

/// assistant 消息的用量口径，会话阅读器和用量导入共用。
///
/// `prompt_tokens` 是 OpenAI 口径（已含缓存命中：`prompt_cache_hit_tokens +
/// prompt_cache_miss_tokens == prompt_tokens`），`completion_tokens` 已含思考 token。
/// 这里拆成「新输入 / 缓存读 / 缓存写 / 输出」，新输入不含缓存。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    pub model: Option<String>,
    pub fresh_input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
}

impl Usage {
    pub(crate) fn is_empty(&self) -> bool {
        self.fresh_input == 0 && self.output == 0 && self.cache_read == 0 && self.cache_write == 0
    }
}

fn count(value: Option<&Value>, key: &str) -> u64 {
    value
        .and_then(|value| value.get(key))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// 自定义模型在 `requestModelId` 里记成 `custom-local:<id>`；去掉前缀，
/// 让用量里的模型和价格表、用户配置的模型 ID 对得上。
fn strip_custom_prefix(model: &str) -> &str {
    match model.split_once(':') {
        Some((prefix, id)) if prefix.starts_with("custom-") && !id.trim().is_empty() => id.trim(),
        _ => model,
    }
}

/// 从模型产出的事件里取用量；没有任何用量字段时返回 `None`。
///
/// 一次请求的 `rawUsage` 记在这次请求的最后一个事件上：只回文本时是 assistant
/// `message`，调用工具时是最后一个 `function_call`（实际日志里大部分 token 在这里），
/// 所以只要带 `rawUsage` 就算，不看事件类型。
pub(crate) fn assistant_usage(record: &Value) -> Option<Usage> {
    if role(record) == "user" {
        return None;
    }
    let data = record.get("providerData");
    let model = data
        .and_then(|data| data.get("model").or_else(|| data.get("requestModelId")))
        .and_then(Value::as_str)
        .map(|model| strip_custom_prefix(model.trim()))
        .filter(|model| !model.is_empty())
        .map(str::to_string);
    let raw = data.and_then(|data| data.get("rawUsage"));
    if raw.is_some_and(Value::is_object) {
        let details = raw.and_then(|raw| raw.get("prompt_tokens_details"));
        let cache_read = [
            count(raw, "prompt_cache_hit_tokens"),
            count(raw, "cache_read_input_tokens"),
            count(raw, "cached_tokens"),
            count(details, "cached_tokens"),
        ]
        .into_iter()
        .max()
        .unwrap_or(0);
        let cache_write =
            count(raw, "cache_creation_input_tokens").max(count(raw, "prompt_cache_write_tokens"));
        let reasoning = count(raw, "completion_thinking_tokens").max(count(
            raw.and_then(|raw| raw.get("completion_tokens_details")),
            "reasoning_tokens",
        ));
        return Some(Usage {
            model,
            fresh_input: count(raw, "prompt_tokens")
                .saturating_sub(cache_read)
                .saturating_sub(cache_write),
            output: count(raw, "completion_tokens"),
            cache_read,
            cache_write,
            reasoning,
        });
    }
    // 没有 rawUsage 时退回 agents SDK 的 usage（同样是含缓存的输入），只认 assistant 消息。
    if kind(record) != "message" || role(record) != "assistant" {
        return None;
    }
    let usage = data.and_then(|data| data.get("usage"))?;
    let cache_read = usage
        .get("inputTokensDetails")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|detail| count(Some(detail), "cached_tokens"))
        .sum::<u64>();
    let reasoning = usage
        .get("outputTokensDetails")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|detail| count(Some(detail), "reasoning_tokens"))
        .sum::<u64>();
    Some(Usage {
        model,
        fresh_input: count(Some(usage), "inputTokens").saturating_sub(cache_read),
        output: count(Some(usage), "outputTokens"),
        cache_read,
        cache_write: 0,
        reasoning,
    })
}

fn usage_meta(record: &Value) -> Option<MessageMeta> {
    let usage = assistant_usage(record)?;
    let some = |n: u64| (n > 0).then_some(n);
    let meta = MessageMeta {
        model: usage.model,
        input_tokens: some(usage.fresh_input),
        output_tokens: some(usage.output),
        cache_read_tokens: some(usage.cache_read),
        cache_write_tokens: some(usage.cache_write),
        reasoning_tokens: some(usage.reasoning),
        ..MessageMeta::default()
    };
    (meta != MessageMeta::default()).then_some(meta)
}

fn tool_status(record: &Value) -> ToolStatus {
    if record
        .pointer("/providerData/toolResult/error")
        .is_some_and(|error| !error.is_null())
        || record
            .pointer("/providerData/toolResult/rawResponse/is_error")
            .and_then(Value::as_bool)
            == Some(true)
    {
        return ToolStatus::Error;
    }
    match record.get("status").and_then(Value::as_str) {
        Some("completed" | "success") => ToolStatus::Success,
        Some("incomplete" | "failed" | "error") => ToolStatus::Error,
        Some("cancelled" | "canceled" | "interrupted") => ToolStatus::Interrupted,
        _ => ToolStatus::Unknown,
    }
}

pub fn load_messages(path: &Path) -> Result<Vec<SessionMessage>, String> {
    let mut messages = Vec::new();
    for_each_jsonl_value(path, |span, record| {
        let ts = record.get("timestamp").and_then(parse_timestamp_to_ms);
        let (role, blocks) = match kind(&record) {
            "message" if role(&record) == "user" => {
                let text = user_query(&content_text(&record, "content"));
                if text.is_empty() {
                    return Ok(());
                }
                ("user", vec![SessionBlock::text(text)])
            }
            "message" if role(&record) == "assistant" => {
                let text = content_text(&record, "content");
                let blocks = if text.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![SessionBlock::text(text)]
                };
                ("assistant", blocks)
            }
            "reasoning" => {
                let text = content_text(&record, "rawContent");
                if text.trim().is_empty() {
                    return Ok(());
                }
                (
                    "assistant",
                    vec![thinking_block(&text, None, None, || {
                        Some(span.content_ref("/rawContent/0/text"))
                    })],
                )
            }
            "function_call" => {
                let Some(name) = record.get("name").and_then(Value::as_str) else {
                    return Ok(());
                };
                let call_id = record
                    .get("callId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{name}-{}", span.offset));
                let args = parse_arguments(record.get("arguments").unwrap_or(&Value::Null));
                (
                    "assistant",
                    vec![tool_call_block(
                        ToolSource::Claude,
                        call_id,
                        name,
                        &args,
                        || Some(span.content_ref("/arguments")),
                    )],
                )
            }
            "function_call_result" => {
                let call_id = record
                    .get("callId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let (text, pointer) = match record.get("output") {
                    Some(Value::String(text)) => (text.clone(), Some("/output")),
                    Some(output) => match output.get("text") {
                        Some(Value::String(text)) => (text.clone(), Some("/output/text")),
                        _ if output.is_null() => (String::new(), None),
                        _ => (output.to_string(), None),
                    },
                    None => (String::new(), None),
                };
                (
                    "tool",
                    vec![tool_result_block(
                        call_id,
                        tool_status(&record),
                        &text,
                        || pointer.map(|pointer| span.content_ref(pointer)),
                    )],
                )
            }
            _ => return Ok(()),
        };
        let meta = (role == "assistant").then(|| usage_meta(&record)).flatten();
        let mut message = SessionMessage::from_blocks(role, ts, blocks);
        if message.is_empty() && meta.is_none() {
            return Ok(());
        }
        message.id = record.get("id").and_then(Value::as_str).map(str::to_string);
        message.meta = meta;
        messages.push(message);
        Ok(())
    })?;
    assign_turn_ids(&mut messages);
    Ok(messages)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = r#"{"type":"session-meta","id":"m0","sessionId":"wb-1","timestamp":1792764358000,"meta":{"codebuddy.ai/hostKind":"unopted"}}
{"id":"u1","timestamp":1792764357000,"type":"message","role":"user","content":[{"type":"input_text","text":"<system-reminder>injected</system-reminder>\n<user_query>list txt files</user_query>"}],"sessionId":"wb-1","cwd":"/work/proj"}
{"timestamp":1792764359000,"type":"file-history-snapshot","messageId":"u1","snapshot":{},"cwd":"/work/proj"}
{"id":"t1","timestamp":1792764360000,"type":"ai-title","aiTitle":"Find text files","sessionId":"wb-1","cwd":"/work/proj"}
{"id":"r1","parentId":"u1","timestamp":1792764361000,"type":"reasoning","rawContent":[{"type":"reasoning_text","text":"I should glob."}],"content":[],"sessionId":"wb-1","cwd":"/work/proj"}
{"id":"c1","parentId":"r1","timestamp":1792764362000,"type":"function_call","callId":"call_1","name":"Glob","arguments":"{\"pattern\":\"*.txt\"}","sessionId":"wb-1","cwd":"/work/proj"}
{"id":"c2","parentId":"c1","timestamp":1792764363000,"type":"function_call_result","callId":"call_1","name":"Glob","status":"completed","output":{"type":"text","text":"/work/proj/a.txt"},"sessionId":"wb-1","cwd":"/work/proj"}
{"id":"c3","parentId":"c2","timestamp":1792764363500,"type":"function_call","callId":"call_2","name":"Read","arguments":"{\"file_path\":\"/missing\"}","sessionId":"wb-1","cwd":"/work/proj"}
{"id":"c4","parentId":"c3","timestamp":1792764363600,"type":"function_call_result","callId":"call_2","name":"Read","status":"incomplete","output":{"type":"text","text":"Error reading file"},"providerData":{"toolResult":{"error":"Error reading file"}},"sessionId":"wb-1","cwd":"/work/proj"}
{"id":"a1","parentId":"c4","timestamp":1792764364000,"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Found a.txt."}],"providerData":{"model":"glm-test","requestModelId":"fast-model","rawUsage":{"prompt_tokens":1200,"completion_tokens":34,"prompt_cache_hit_tokens":1000,"prompt_cache_miss_tokens":200,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"prompt_cache_write_tokens":0,"completion_thinking_tokens":5,"cached_tokens":0,"prompt_tokens_details":{"cached_tokens":1000}}},"sessionId":"wb-1","cwd":"/work/proj"}
"#;

    fn write_session(root: &Path) -> PathBuf {
        let project = root.join("projects").join("work-proj");
        fs::create_dir_all(&project).unwrap();
        let path = project.join("wb-1.jsonl");
        fs::write(&path, SESSION).unwrap();
        path
    }

    #[test]
    fn workbuddy_scan_reads_ai_title_cwd_and_times() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_session(dir.path());
        let project = dir.path().join("projects/work-proj");
        // 没有用户提问的会话和子目录里的文件都不算。
        fs::write(project.join("empty.jsonl"), SESSION.lines().next().unwrap()).unwrap();
        fs::create_dir_all(project.join("wb-1")).unwrap();
        fs::write(project.join("wb-1/sub.jsonl"), SESSION).unwrap();
        let sessions = scan(&dir.path().join("projects"));
        assert_eq!(sessions.len(), 1);
        let meta = &sessions[0];
        assert_eq!(meta.provider_id, "workbuddy");
        assert_eq!(meta.session_id, "wb-1");
        assert_eq!(meta.title.as_deref(), Some("Find text files"));
        assert_eq!(meta.summary.as_deref(), Some("list txt files"));
        assert_eq!(meta.project_dir.as_deref(), Some("/work/proj"));
        assert_eq!(meta.created_at, Some(1792764357000));
        assert_eq!(meta.last_active_at, Some(1792764364000));
        assert_eq!(meta.resume_command, None);
        assert_eq!(meta.source_path.as_deref(), path.to_str());
    }

    #[test]
    fn workbuddy_messages_pair_tool_calls_and_keep_usage() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_session(dir.path());
        let messages = load_messages(&path).unwrap();
        let roles: Vec<_> = messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(
            roles,
            [
                "user",
                "assistant",
                "assistant",
                "tool",
                "assistant",
                "tool",
                "assistant"
            ]
        );
        assert!(
            matches!(&messages[0].blocks[0], SessionBlock::Text { text, .. } if text == "list txt files")
        );
        assert!(matches!(
            messages[1].blocks[0],
            SessionBlock::Thinking { .. }
        ));
        assert!(matches!(
            &messages[2].blocks[0],
            SessionBlock::ToolCall { id, raw_name, .. } if id == "call_1" && raw_name == "Glob"
        ));
        assert!(matches!(
            &messages[3].blocks[0],
            SessionBlock::ToolResult { call_id, status: ToolStatus::Success, preview, .. }
                if call_id == "call_1" && preview == "/work/proj/a.txt"
        ));
        assert!(matches!(
            &messages[5].blocks[0],
            SessionBlock::ToolResult { call_id, status: ToolStatus::Error, .. } if call_id == "call_2"
        ));
        let last = messages.last().unwrap();
        assert_eq!(last.id.as_deref(), Some("a1"));
        let meta = last.meta.as_ref().unwrap();
        assert_eq!(meta.model.as_deref(), Some("glm-test"));
        assert_eq!(meta.input_tokens, Some(200));
        assert_eq!(meta.cache_read_tokens, Some(1000));
        assert_eq!(meta.output_tokens, Some(34));
        assert_eq!(meta.reasoning_tokens, Some(5));
    }

    #[test]
    fn workbuddy_usage_falls_back_to_sdk_usage() {
        let record: Value = serde_json::json!({
            "type": "message", "role": "assistant",
            "providerData": {"model": "m", "usage": {
                "inputTokens": 900, "outputTokens": 40,
                "inputTokensDetails": [{"cached_tokens": 100}],
                "outputTokensDetails": [{"reasoning_tokens": 7}]
            }}
        });
        let usage = assistant_usage(&record).unwrap();
        assert_eq!(
            usage,
            Usage {
                model: Some("m".into()),
                fresh_input: 800,
                output: 40,
                cache_read: 100,
                cache_write: 0,
                reasoning: 7,
            }
        );
        let user = serde_json::json!({"type": "message", "role": "user"});
        assert!(assistant_usage(&user).is_none());
        // SDK usage 只认 assistant 消息。
        let call =
            serde_json::json!({"type": "function_call", "providerData": record["providerData"]});
        assert!(assistant_usage(&call).is_none());
    }

    #[test]
    fn workbuddy_usage_reads_raw_usage_on_function_calls() {
        let record = serde_json::json!({
            "type": "function_call", "name": "Read", "callId": "c1",
            "providerData": {"model": "hy4-preview", "messageId": "m1", "rawUsage": {
                "prompt_tokens": 32302, "completion_tokens": 505,
                "prompt_cache_hit_tokens": 11968, "prompt_cache_miss_tokens": 20334
            }}
        });
        let usage = assistant_usage(&record).unwrap();
        assert_eq!(
            (usage.fresh_input, usage.cache_read, usage.output),
            (20334, 11968, 505)
        );
        let bare = serde_json::json!({"type": "function_call", "providerData": {"model": "m"}});
        assert!(assistant_usage(&bare).is_none());
    }

    #[test]
    fn workbuddy_usage_files_include_subagents_under_their_parent() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("Users-me-proj");
        let subagents = project.join("parent-1").join("subagents");
        fs::create_dir_all(subagents.join("agent-a")).unwrap();
        fs::write(project.join("parent-1.jsonl"), "").unwrap();
        fs::write(subagents.join("agent-a.jsonl"), "").unwrap();
        fs::write(subagents.join("agent-a").join("note.txt"), "").unwrap();

        let mut files = usage_files(dir.path());
        files.sort();
        assert_eq!(
            files,
            vec![
                (
                    subagents.join("agent-a.jsonl"),
                    Some("parent-1".to_string())
                ),
                (project.join("parent-1.jsonl"), None),
            ]
        );
        // 会话列表仍只有父会话。
        assert_eq!(
            session_files(dir.path()),
            vec![project.join("parent-1.jsonl")]
        );
    }

    #[test]
    fn workbuddy_usage_drops_the_custom_model_prefix() {
        let record = serde_json::json!({
            "type": "message", "role": "assistant",
            "providerData": {"requestModelId": "custom-local:deepseek-flash", "rawUsage": {"prompt_tokens": 10, "completion_tokens": 2}}
        });
        assert_eq!(
            assistant_usage(&record)
                .and_then(|usage| usage.model)
                .as_deref(),
            Some("deepseek-flash")
        );
        assert_eq!(strip_custom_prefix("glm-5"), "glm-5");
    }

    fn init_workbuddy_db(data_dir: &Path) -> Connection {
        let conn = Connection::open(data_dir.join("workbuddy.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                cwd TEXT NOT NULL,
                user_id TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'active',
                deleted_at INTEGER
            );
            CREATE TABLE session_usage (
                session_id TEXT PRIMARY KEY,
                used INTEGER NOT NULL
            );
            CREATE TABLE session_turn_interruptions (
                session_id TEXT NOT NULL,
                request_id TEXT NOT NULL,
                PRIMARY KEY (session_id, request_id)
            );
            CREATE TABLE session_model_switch_events (
                id TEXT PRIMARY KEY NOT NULL,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE
            );",
        )
        .unwrap();
        conn
    }

    fn write_named_session(root: &Path, project_name: &str, session_id: &str) -> PathBuf {
        let project = root.join("projects").join(project_name);
        fs::create_dir_all(&project).unwrap();
        let path = project.join(format!("{session_id}.jsonl"));
        fs::write(&path, SESSION.replace("wb-1", session_id)).unwrap();
        path
    }

    #[test]
    fn workbuddy_scan_populates_archived_from_db_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        write_named_session(dir.path(), "work-proj", "wb-archived");
        write_named_session(dir.path(), "work-proj", "wb-soft-del");
        write_named_session(dir.path(), "work-proj", "wb-active");
        write_named_session(dir.path(), "work-proj", "wb-neg-one");
        write_named_session(dir.path(), "work-proj", "wb-missing-row");

        // Without DB, every session fails closed as unarchived.
        let without_db = scan(&dir.path().join("projects"));
        assert_eq!(without_db.len(), 5);
        assert!(without_db.iter().all(|s| s.archived == Some(false)));

        let conn = init_workbuddy_db(dir.path());
        conn.execute(
            "INSERT INTO sessions (id, cwd, user_id, status, deleted_at) VALUES
             ('wb-archived', '/work/proj', 'u1', 'archived', NULL),
             ('wb-soft-del', '/work/proj', 'u1', 'active', 1796610213414),
             ('wb-active', '/work/proj', 'u1', 'active', NULL),
             ('wb-neg-one', '/work/proj', 'u1', 'completed', -1)",
            [],
        )
        .unwrap();
        drop(conn);

        let sessions = scan(&dir.path().join("projects"));
        let by_id: HashMap<_, _> = sessions
            .into_iter()
            .map(|s| (s.session_id, s.archived))
            .collect();
        assert_eq!(by_id.get("wb-archived"), Some(&Some(true)));
        assert_eq!(by_id.get("wb-soft-del"), Some(&Some(true)));
        assert_eq!(by_id.get("wb-active"), Some(&Some(false)));
        assert_eq!(by_id.get("wb-neg-one"), Some(&Some(false)));
        assert_eq!(by_id.get("wb-missing-row"), Some(&Some(false)));
    }

    #[test]
    fn workbuddy_delete_session_removes_db_rows_and_sidecars_for_archived_and_soft_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let conn = init_workbuddy_db(dir.path());
        conn.execute(
            "INSERT INTO sessions (id, cwd, user_id, status, deleted_at) VALUES
             ('wb-arch', '/work/proj', 'u1', 'archived', NULL),
             ('wb-del', '/work/proj', 'u1', 'completed', 1797467876458)",
            [],
        )
        .unwrap();
        for id in ["wb-arch", "wb-del"] {
            conn.execute(
                "INSERT INTO session_usage (session_id, used) VALUES (?1, 100)",
                [id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session_turn_interruptions (session_id, request_id) VALUES (?1, 'r1')",
                [id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session_model_switch_events (id, session_id) VALUES (?1, ?2)",
                [format!("ev-{id}"), id.to_string()],
            )
            .unwrap();
        }
        drop(conn);

        let projects = dir.path().join("projects");
        for id in ["wb-arch", "wb-del"] {
            let path = write_named_session(dir.path(), "work-proj", id);
            let project = path.parent().unwrap();
            fs::write(project.join(format!("{id}.acp-session.json")), "{}").unwrap();
            fs::write(project.join(format!("{id}.file-rollback.ndjson")), "{}\n").unwrap();
            fs::create_dir_all(project.join(id).join("subagents")).unwrap();
            fs::write(project.join(id).join("subagents/a.jsonl"), "{}\n").unwrap();
            fs::create_dir_all(dir.path().join("tasks").join(id)).unwrap();
            fs::write(dir.path().join("tasks").join(id).join("1.json"), "{}").unwrap();
            fs::create_dir_all(dir.path().join("file-history").join(id)).unwrap();
            fs::create_dir_all(dir.path().join("changes-detail").join(id)).unwrap();
            fs::create_dir_all(dir.path().join("changes-index")).unwrap();
            fs::write(
                dir.path().join("changes-index").join(format!("{id}.json")),
                "{}",
            )
            .unwrap();
            fs::create_dir_all(dir.path().join("file-tree-manifests")).unwrap();
            fs::write(
                dir.path()
                    .join("file-tree-manifests")
                    .join(format!("{id}.json")),
                "{}",
            )
            .unwrap();
            fs::create_dir_all(dir.path().join("user-display")).unwrap();
            fs::write(
                dir.path().join("user-display").join(format!("{id}.json")),
                "{}",
            )
            .unwrap();
            fs::create_dir_all(dir.path().join("artifact-index")).unwrap();
            fs::write(
                dir.path().join("artifact-index").join(format!("{id}.json")),
                "{}",
            )
            .unwrap();

            assert!(delete_session(&projects, &path, id).unwrap());
            assert!(!path.exists());
            assert!(!project.join(format!("{id}.acp-session.json")).exists());
            assert!(!project.join(format!("{id}.file-rollback.ndjson")).exists());
            assert!(!project.join(id).exists());
            assert!(!dir.path().join("tasks").join(id).exists());
            assert!(!dir.path().join("file-history").join(id).exists());
            assert!(!dir.path().join("changes-detail").join(id).exists());
            assert!(!dir
                .path()
                .join("changes-index")
                .join(format!("{id}.json"))
                .exists());
            assert!(!dir
                .path()
                .join("file-tree-manifests")
                .join(format!("{id}.json"))
                .exists());
            assert!(!dir
                .path()
                .join("user-display")
                .join(format!("{id}.json"))
                .exists());
            assert!(!dir
                .path()
                .join("artifact-index")
                .join(format!("{id}.json"))
                .exists());
        }

        // Empty project directory was cleaned up after the last session was removed.
        assert!(!projects.join("work-proj").exists());

        let conn = Connection::open(dir.path().join("workbuddy.db")).unwrap();
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn workbuddy_delete_session_refuses_unarchived_sentinel_missing_db_and_missing_row() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let missing_db_path = write_named_session(dir.path(), "work-proj", "wb-no-db");
        let err = delete_session(&projects, &missing_db_path, "wb-no-db").unwrap_err();
        assert!(err.contains("database not found"), "{err}");
        assert!(missing_db_path.is_file());

        let conn = init_workbuddy_db(dir.path());
        conn.execute(
            "INSERT INTO sessions (id, cwd, user_id, status, deleted_at) VALUES
             ('wb-active', '/work/proj', 'u1', 'active', NULL),
             ('wb-neg-one', '/work/proj', 'u1', 'completed', -1)",
            [],
        )
        .unwrap();
        drop(conn);

        for id in ["wb-active", "wb-neg-one", "wb-missing-row"] {
            let path = write_named_session(dir.path(), "work-proj", id);
            let err = delete_session(&projects, &path, id).unwrap_err();
            assert!(err.contains("Archive or delete"), "{id}: {err}");
            assert!(path.is_file(), "{id} file must be preserved");
        }
    }

    #[test]
    fn workbuddy_delete_rejects_dot_ids_and_unlinks_symlink_sidecars_and_respects_wal() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let project = projects.join("work-proj");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(dir.path().join("tasks")).unwrap();
        let keep_task = dir.path().join("tasks/other-task.json");
        fs::write(&keep_task, "{}").unwrap();

        let dot_file = project.join("..jsonl");
        fs::write(&dot_file, SESSION).unwrap();
        let err = delete_session(&projects, &dot_file, ".").unwrap_err();
        assert!(err.contains("Invalid WorkBuddy session ID"), "{err}");
        assert!(keep_task.is_file());

        // WAL mode with uncheckpointed write still protects unarchived session & worktree.
        let writer = init_workbuddy_db(dir.path());
        writer.pragma_update(None, "journal_mode", "WAL").unwrap();
        writer
            .execute(
                "INSERT INTO sessions (id, cwd, user_id, status, deleted_at) VALUES
                 ('wb-wal-live', '/work/wal-wt', 'u1', 'active', NULL),
                 ('wb-arch-sym', '/work/proj', 'u1', 'archived', NULL)",
                [],
            )
            .unwrap();
        write_named_session(dir.path(), "work-proj", "wb-wal-live");
        let scanned = scan(&projects);
        let wal_meta = scanned
            .iter()
            .find(|s| s.session_id == "wb-wal-live")
            .unwrap();
        assert_eq!(wal_meta.archived, Some(false));
        let protected_dirs = collect_protected_worktree_dirs(dir.path()).unwrap();
        assert!(
            protected_dirs.contains(&super::super::utils::canonicalize_existing_ancestor(
                Path::new("/work/wal-wt")
            ))
        );
        drop(writer);

        #[cfg(unix)]
        {
            let target_dir = dir.path().join("outside-target");
            fs::create_dir_all(&target_dir).unwrap();
            let secret = target_dir.join("keep.txt");
            fs::write(&secret, "precious").unwrap();

            let path = write_named_session(dir.path(), "work-proj", "wb-arch-sym");
            std::os::unix::fs::symlink(&target_dir, project.join("wb-arch-sym")).unwrap();

            assert!(delete_session(&projects, &path, "wb-arch-sym").unwrap());
            assert!(!path.exists());
            assert!(fs::symlink_metadata(project.join("wb-arch-sym")).is_err());
            assert_eq!(fs::read_to_string(&secret).unwrap(), "precious");
        }
    }
}
