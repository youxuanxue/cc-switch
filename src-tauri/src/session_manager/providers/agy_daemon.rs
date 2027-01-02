//! Local Antigravity Desktop `ConversationService` client.
//!
//! Antigravity Desktop's `language_server` writes `<app_dir>/daemon/hub_<httpPort>.json`
//! with its loopback HTTP port and CSRF token. Stale `hub_*.json` files from previous
//! runs can remain on disk, so discovery probes newest-first against loopback without
//! any HTTP/SOCKS proxy.

use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_LIST_PAGES: usize = 100;
const LIST_PAGE_SIZE: usize = 100;

#[derive(Clone)]
pub(crate) struct DesktopDaemon {
    http_port: u16,
    csrf_token: String,
    client: reqwest::Client,
}

impl fmt::Debug for DesktopDaemon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopDaemon")
            .field("http_port", &self.http_port)
            .field("csrf_token", &"<redacted>")
            .finish()
    }
}

#[derive(Default)]
pub(crate) struct DesktopDaemonCache {
    entries: HashMap<PathBuf, Option<DesktopDaemon>>,
}

impl DesktopDaemonCache {
    pub(crate) fn get_or_discover(
        &mut self,
        app_dir: &Path,
    ) -> Result<Option<&DesktopDaemon>, String> {
        let key = app_dir
            .canonicalize()
            .unwrap_or_else(|_| app_dir.to_path_buf());
        if !self.entries.contains_key(&key) {
            let discovered = discover_daemon(&key)?;
            self.entries.insert(key.clone(), discovered);
        }
        Ok(self.entries.get(&key).and_then(|entry| entry.as_ref()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProtectedConversation {
    pub(crate) id: String,
    pub(crate) project_id: Option<String>,
    pub(crate) environment_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConversationLookup {
    Found { is_idle: bool, archived: bool },
    NotFound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeleteRpcOutcome {
    Deleted,
    NotFound,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HubDaemonFile {
    http_port: Option<u16>,
    csrf_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListConversationsResponse {
    #[serde(default)]
    conversations: Vec<ConversationRecord>,
    #[serde(default)]
    next_page_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConversationRecord {
    #[serde(default)]
    id: String,
    #[serde(default)]
    annotations: ConversationAnnotations,
    #[serde(default)]
    state: ConversationState,
    #[serde(default)]
    metadata: ConversationMetadata,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConversationMetadata {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    environment_id: Option<String>,
}

fn normalize_optional_string(value: Option<String>) -> Option<String> {
    value.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConversationAnnotations {
    #[serde(default)]
    archived: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConversationState {
    run_state: Option<String>,
}

fn build_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| format!("Cannot build Antigravity HTTP client: {e}"))
}

fn block_on<F, T>(future: F) -> Result<T, String>
where
    F: std::future::Future<Output = T> + Send,
    T: Send,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            Ok(tokio::task::block_in_place(|| handle.block_on(future)))
        }
        Ok(_) => std::thread::scope(|scope| {
            scope
                .spawn(move || {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| format!("Cannot create Antigravity HTTP runtime: {e}"))
                        .map(|rt| rt.block_on(future))
                })
                .join()
                .map_err(|_| "Antigravity HTTP request thread panicked".to_string())?
        }),
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("Cannot create Antigravity HTTP runtime: {e}"))
            .map(|rt| rt.block_on(future)),
    }
}

/// Discover a live Antigravity Desktop `language_server` daemon under `<app_dir>/daemon/hub_*.json`.
pub(crate) fn discover_daemon(app_dir: &Path) -> Result<Option<DesktopDaemon>, String> {
    let daemon_dir = app_dir.join("daemon");
    if !fs::symlink_metadata(&daemon_dir).is_ok_and(|meta| meta.file_type().is_dir()) {
        return Ok(None);
    }

    let mut candidates: Vec<(SystemTime, u16, String)> = Vec::new();
    let entries = match fs::read_dir(&daemon_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot read Antigravity daemon directory: {e}")),
    };

    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !(name.starts_with("hub_") && name.ends_with(".json")) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<HubDaemonFile>(&raw) else {
            continue;
        };
        let Some(http_port) = parsed.http_port.filter(|&port| port > 0) else {
            continue;
        };
        let Some(csrf_token) = parsed
            .csrf_token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
        else {
            continue;
        };
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        candidates.push((mtime, http_port, csrf_token));
    }

    if candidates.is_empty() {
        return Ok(None);
    }

    candidates.sort_by_key(|b| std::cmp::Reverse(b.0));
    let client = build_client()?;

    for (_, http_port, csrf_token) in candidates {
        let candidate = DesktopDaemon {
            http_port,
            csrf_token,
            client: client.clone(),
        };
        if candidate.probe_alive()? {
            return Ok(Some(candidate));
        }
    }

    Ok(None)
}

impl DesktopDaemon {
    fn endpoint(&self, method: &str) -> String {
        format!(
            "http://127.0.0.1:{}/product.v1.ConversationService/{method}",
            self.http_port
        )
    }

    fn post_json(&self, method: &str, body: Value) -> Result<(StatusCode, String), String> {
        let url = self.endpoint(method);
        let client = self.client.clone();
        let csrf_token = self.csrf_token.clone();
        block_on(async move {
            let response = client
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Connect-Protocol-Version", "1")
                .header("x-antigravity-csrf-token", csrf_token)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("Antigravity {method} request failed: {e}"))?;
            let status = response.status();
            let text = response
                .text()
                .await
                .map_err(|e| format!("Failed to read Antigravity {method} response: {e}"))?;
            Ok((status, text))
        })?
    }

    fn probe_alive(&self) -> Result<bool, String> {
        let url = self.endpoint("ListConversations");
        let client = self.client.clone();
        let csrf_token = self.csrf_token.clone();
        block_on(async move {
            let response = match client
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Connect-Protocol-Version", "1")
                .header("x-antigravity-csrf-token", csrf_token)
                .json(&json!({ "pageSize": 1 }))
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(_) => return Ok(false),
            };

            let status = response.status();
            if status == StatusCode::UNAUTHORIZED
                || status == StatusCode::FORBIDDEN
                || status == StatusCode::NOT_FOUND
            {
                return Ok(false);
            }
            if !status.is_success() {
                return Ok(false);
            }
            let Ok(text) = response.text().await else {
                return Ok(false);
            };
            let Ok(value) = serde_json::from_str::<Value>(&text) else {
                return Ok(false);
            };
            Ok(value.is_object()
                && value
                    .get("conversations")
                    .is_none_or(|conversations| conversations.is_array()))
        })?
    }

    /// Return all conversations that must be protected from deletion/cleanup:
    /// - unarchived conversations (`annotations.archived == false`, still active on the sidebar)
    /// - running/cancelling conversations (`state.runState` present and not `"RUN_STATE_IDLE"`)
    pub(crate) fn list_protected_conversations(
        &self,
    ) -> Result<Vec<ProtectedConversation>, String> {
        let mut protected = Vec::new();
        let mut page_token = String::new();

        for _ in 0..MAX_LIST_PAGES {
            let mut body = json!({
                "pageSize": LIST_PAGE_SIZE,
                "includeArchived": true,
            });
            if !page_token.is_empty() {
                body["pageToken"] = Value::String(page_token.clone());
            }

            let (status, text) = self.post_json("ListConversations", body)?;
            if !status.is_success() {
                return Err(format!(
                    "Antigravity ListConversations returned HTTP {}",
                    status.as_u16()
                ));
            }
            let parsed: ListConversationsResponse = serde_json::from_str(&text)
                .map_err(|e| format!("Invalid Antigravity ListConversations response: {e}"))?;

            for conv in parsed.conversations {
                let is_running = conv
                    .state
                    .run_state
                    .as_deref()
                    .is_some_and(|state| state != "RUN_STATE_IDLE");
                if !conv.id.is_empty() && (!conv.annotations.archived || is_running) {
                    protected.push(ProtectedConversation {
                        id: conv.id,
                        project_id: normalize_optional_string(conv.metadata.project_id),
                        environment_id: normalize_optional_string(conv.metadata.environment_id),
                    });
                }
            }

            if parsed.next_page_token.is_empty() {
                return Ok(protected);
            }
            page_token = parsed.next_page_token;
        }

        Err("Antigravity ListConversations exceeded pagination limit".into())
    }

    /// Return IDs of all conversations that must be protected from deletion/cleanup.
    pub(crate) fn list_protected_conversation_ids(&self) -> Result<HashSet<String>, String> {
        Ok(self
            .list_protected_conversations()?
            .into_iter()
            .map(|conv| conv.id)
            .collect())
    }

    pub(crate) fn get_conversation_state(
        &self,
        session_id: &str,
    ) -> Result<ConversationLookup, String> {
        let (status, text) =
            self.post_json("GetConversation", json!({ "conversationId": session_id }))?;
        if status == StatusCode::NOT_FOUND {
            return Ok(ConversationLookup::NotFound);
        }
        if !status.is_success() {
            return Err(format!(
                "Antigravity GetConversation returned HTTP {}",
                status.as_u16()
            ));
        }
        let parsed: ConversationRecord = serde_json::from_str(&text)
            .map_err(|e| format!("Invalid Antigravity GetConversation response: {e}"))?;
        let is_idle = parsed
            .state
            .run_state
            .as_deref()
            .is_none_or(|state| state == "RUN_STATE_IDLE");
        Ok(ConversationLookup::Found {
            is_idle,
            archived: parsed.annotations.archived,
        })
    }

    pub(crate) fn delete_conversation(&self, session_id: &str) -> Result<DeleteRpcOutcome, String> {
        let (status, _text) = self.post_json(
            "DeleteConversation",
            json!({ "conversationId": session_id }),
        )?;
        if status == StatusCode::NOT_FOUND {
            return Ok(DeleteRpcOutcome::NotFound);
        }
        if !status.is_success() {
            return Err(format!(
                "Antigravity DeleteConversation returned HTTP {}",
                status.as_u16()
            ));
        }
        Ok(DeleteRpcOutcome::Deleted)
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use serde_json::Value;
    use std::collections::HashMap;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    pub(crate) struct RecordedRequest {
        pub path: String,
        pub headers: HashMap<String, String>,
        pub body: Value,
    }

    pub(crate) struct MockDaemonServer {
        pub port: u16,
        pub csrf_token: String,
        stop: Arc<AtomicBool>,
        requests: Arc<Mutex<Vec<RecordedRequest>>>,
        handle: Option<JoinHandle<()>>,
    }

    impl MockDaemonServer {
        pub(crate) fn start<F>(csrf_token: &str, handler: F) -> Self
        where
            F: Fn(&RecordedRequest) -> (u16, String) + Send + Sync + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock daemon");
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();

            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);
            let requests = Arc::new(Mutex::new(Vec::new()));
            let requests_store = Arc::clone(&requests);
            let expected_csrf = csrf_token.to_string();
            let handler = Arc::new(handler);

            let handle = thread::spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                            if let Some(req) = read_http_request(&mut stream) {
                                let (status, body) = if req
                                    .headers
                                    .get("x-antigravity-csrf-token")
                                    .map(String::as_str)
                                    != Some(expected_csrf.as_str())
                                {
                                    (403, r#"{"code":"permission_denied"}"#.to_string())
                                } else {
                                    let res = handler(&req);
                                    requests_store.lock().unwrap().push(req);
                                    res
                                };
                                let reason = match status {
                                    200 => "OK",
                                    403 => "Forbidden",
                                    404 => "Not Found",
                                    _ => "Internal Server Error",
                                };
                                let response = format!(
                                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = stream.write_all(response.as_bytes());
                                let _ = stream.flush();
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });

            Self {
                port,
                csrf_token: csrf_token.to_string(),
                stop,
                requests,
                handle: Some(handle),
            }
        }

        pub(crate) fn write_hub_file(&self, app_dir: &Path) {
            let daemon_dir = app_dir.join("daemon");
            fs::create_dir_all(&daemon_dir).unwrap();
            let content = serde_json::json!({
                "pid": std::process::id(),
                "httpsPort": 0,
                "httpPort": self.port,
                "lsVersion": "2.43.1",
                "csrfToken": self.csrf_token,
                "subclientType": "hub"
            });
            fs::write(
                daemon_dir.join(format!("hub_{}.json", self.port)),
                content.to_string(),
            )
            .unwrap();
        }

        pub(crate) fn recorded_paths(&self) -> Vec<String> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.path.clone())
                .collect()
        }
    }

    impl Drop for MockDaemonServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn read_http_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };

        let header_text = std::str::from_utf8(&buf[..header_end]).ok()?;
        let mut lines = header_text.lines();
        let request_line = lines.next()?;
        let path = request_line.split_whitespace().nth(1)?.to_string();

        let mut headers = HashMap::new();
        let mut content_length = 0usize;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().to_string();
                if key == "content-length" {
                    content_length = val.parse().unwrap_or(0);
                }
                headers.insert(key, val);
            }
        }

        while buf.len() < header_end + content_length {
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }

        let body_bytes = &buf[header_end..buf.len().min(header_end + content_length)];
        let body = serde_json::from_slice(body_bytes).unwrap_or(Value::Null);

        Some(RecordedRequest {
            path,
            headers,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::MockDaemonServer;
    use super::*;
    use std::net::TcpListener;
    use tempfile::tempdir;

    #[test]
    fn discover_skips_stale_and_wrong_csrf_files_and_redacts_debug() {
        let dir = tempdir().unwrap();
        let app_dir = dir.path().join("antigravity");
        let daemon_dir = app_dir.join("daemon");
        fs::create_dir_all(&daemon_dir).unwrap();

        // Reserve and immediately release a port so nothing is listening on it.
        let dead_port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        fs::write(
            daemon_dir.join(format!("hub_{dead_port}.json")),
            json!({ "httpPort": dead_port, "csrfToken": "dead-token" }).to_string(),
        )
        .unwrap();

        let secret = "super-secret-csrf-token";
        let server = MockDaemonServer::start(secret, |req| match req.path.as_str() {
            "/product.v1.ConversationService/ListConversations" => {
                (200, json!({ "conversations": [] }).to_string())
            }
            _ => (404, "{}".to_string()),
        });
        // Wrong CSRF file pointing to the live server must be skipped.
        fs::write(
            daemon_dir.join("hub_wrong_csrf.json"),
            json!({ "httpPort": server.port, "csrfToken": "wrong-token" }).to_string(),
        )
        .unwrap();
        server.write_hub_file(&app_dir);

        let daemon = discover_daemon(&app_dir)
            .expect("discover ok")
            .expect("live daemon found");
        assert_eq!(daemon.http_port, server.port);
        let debug_str = format!("{daemon:?}");
        assert!(!debug_str.contains(secret));
        assert!(debug_str.contains("<redacted>"));
    }

    #[cfg(unix)]
    #[test]
    fn discover_ignores_symlinked_daemon_directory() {
        let dir = tempdir().unwrap();
        let external_daemon = dir.path().join("external-daemon");
        let app_dir = dir.path().join("antigravity");
        fs::create_dir_all(&app_dir).unwrap();

        let server = MockDaemonServer::start("tok-sym", |req| match req.path.as_str() {
            "/product.v1.ConversationService/ListConversations" => {
                (200, json!({ "conversations": [] }).to_string())
            }
            _ => (404, "{}".to_string()),
        });
        fs::create_dir_all(&external_daemon).unwrap();
        fs::write(
            external_daemon.join(format!("hub_{}.json", server.port)),
            json!({ "httpPort": server.port, "csrfToken": "tok-sym" }).to_string(),
        )
        .unwrap();
        std::os::unix::fs::symlink(&external_daemon, app_dir.join("daemon")).unwrap();

        assert!(discover_daemon(&app_dir).unwrap().is_none());
    }

    #[test]
    fn list_protected_paginates_and_includes_unarchived_and_non_idle() {
        let dir = tempdir().unwrap();
        let app_dir = dir.path().join("antigravity");
        let server = MockDaemonServer::start("tok-1", |req| {
            assert_eq!(
                req.path,
                "/product.v1.ConversationService/ListConversations"
            );
            assert_eq!(
                req.headers
                    .get("connect-protocol-version")
                    .map(String::as_str),
                Some("1")
            );
            if req.body.get("pageSize").and_then(Value::as_u64) == Some(1) {
                return (200, "{}".to_string());
            }
            match req.body.get("pageToken").and_then(Value::as_str) {
                None => (
                    200,
                    json!({
                        "conversations": [
                            {
                                "id": "archived-idle",
                                "annotations": { "archived": true },
                                "state": { "runState": "RUN_STATE_IDLE" }
                            },
                            {
                                "id": "unarchived-idle",
                                "annotations": { "archived": false },
                                "state": { "runState": "RUN_STATE_IDLE" }
                            },
                            {
                                "id": "archived-running",
                                "annotations": { "archived": true },
                                "state": { "runState": "RUN_STATE_RUNNING" }
                            }
                        ],
                        "nextPageToken": "page-2"
                    })
                    .to_string(),
                ),
                Some("page-2") => (
                    200,
                    json!({
                        "conversations": [
                            {
                                "id": "archived-cancelling",
                                "annotations": { "archived": true },
                                "state": { "runState": "RUN_STATE_CANCELLING" }
                            },
                            {
                                "id": "missing-annotations"
                            }
                        ]
                    })
                    .to_string(),
                ),
                _ => (500, "{}".to_string()),
            }
        });
        server.write_hub_file(&app_dir);

        let daemon = discover_daemon(&app_dir).unwrap().unwrap();
        let protected = daemon.list_protected_conversation_ids().unwrap();
        assert_eq!(
            protected,
            HashSet::from([
                "unarchived-idle".to_string(),
                "archived-running".to_string(),
                "archived-cancelling".to_string(),
                "missing-annotations".to_string(),
            ])
        );
    }

    #[test]
    fn list_protected_fails_closed_on_server_error_or_malformed_json() {
        let dir = tempdir().unwrap();
        let app_dir = dir.path().join("antigravity");
        let server = MockDaemonServer::start("tok-err", |req| {
            if req.body.get("pageSize").and_then(Value::as_u64) == Some(1) {
                return (200, json!({ "conversations": [] }).to_string());
            }
            (500, "internal error".to_string())
        });
        server.write_hub_file(&app_dir);

        let daemon = discover_daemon(&app_dir).unwrap().unwrap();
        let err = daemon.list_protected_conversation_ids().unwrap_err();
        assert!(err.contains("500"));
        assert!(!err.contains("tok-err"));
    }

    #[test]
    fn get_and_delete_conversation_handle_200_404_and_500() {
        let dir = tempdir().unwrap();
        let app_dir = dir.path().join("antigravity");
        let server = MockDaemonServer::start("tok-2", |req| match req.path.as_str() {
            "/product.v1.ConversationService/ListConversations" => {
                (200, json!({ "conversations": [] }).to_string())
            }
            "/product.v1.ConversationService/GetConversation" => {
                match req.body.get("conversationId").and_then(Value::as_str) {
                    Some("idle-1") => (
                        200,
                        json!({
                            "id": "idle-1",
                            "annotations": { "archived": true },
                            "state": { "runState": "RUN_STATE_IDLE" }
                        })
                        .to_string(),
                    ),
                    Some("unarchived-1") => (
                        200,
                        json!({
                            "id": "unarchived-1",
                            "state": { "runState": "RUN_STATE_IDLE" }
                        })
                        .to_string(),
                    ),
                    Some("run-1") => (
                        200,
                        json!({
                            "id": "run-1",
                            "annotations": { "archived": true },
                            "state": { "runState": "RUN_STATE_RUNNING" }
                        })
                        .to_string(),
                    ),
                    Some("missing-1") => (404, json!({ "code": "not_found" }).to_string()),
                    _ => (500, "boom".to_string()),
                }
            }
            "/product.v1.ConversationService/DeleteConversation" => {
                match req.body.get("conversationId").and_then(Value::as_str) {
                    Some("idle-1") => (200, "{}".to_string()),
                    Some("missing-1") => (404, json!({ "code": "not_found" }).to_string()),
                    _ => (500, "boom".to_string()),
                }
            }
            _ => (404, "{}".to_string()),
        });
        server.write_hub_file(&app_dir);

        let daemon = discover_daemon(&app_dir).unwrap().unwrap();
        assert_eq!(
            daemon.get_conversation_state("idle-1"),
            Ok(ConversationLookup::Found {
                is_idle: true,
                archived: true
            })
        );
        assert_eq!(
            daemon.get_conversation_state("unarchived-1"),
            Ok(ConversationLookup::Found {
                is_idle: true,
                archived: false
            })
        );
        assert_eq!(
            daemon.get_conversation_state("run-1"),
            Ok(ConversationLookup::Found {
                is_idle: false,
                archived: true
            })
        );
        assert_eq!(
            daemon.get_conversation_state("missing-1"),
            Ok(ConversationLookup::NotFound)
        );
        assert!(daemon.get_conversation_state("err-1").is_err());

        assert_eq!(
            daemon.delete_conversation("idle-1"),
            Ok(DeleteRpcOutcome::Deleted)
        );
        assert_eq!(
            daemon.delete_conversation("missing-1"),
            Ok(DeleteRpcOutcome::NotFound)
        );
        let err = daemon.delete_conversation("err-1").unwrap_err();
        assert!(err.contains("500"));
        assert!(!err.contains("tok-2"));
    }

    #[test]
    fn list_protected_conversations_deserializes_and_normalizes_metadata() {
        let dir = tempdir().unwrap();
        let app_dir = dir.path().join("antigravity");
        let server = MockDaemonServer::start("tok-meta", |req| {
            if req.body.get("pageSize").and_then(Value::as_u64) == Some(1) {
                return (200, json!({ "conversations": [] }).to_string());
            }
            (
                200,
                json!({
                    "conversations": [
                        {
                            "id": "with-meta",
                            "annotations": { "archived": false },
                            "state": { "runState": "RUN_STATE_IDLE" },
                            "metadata": {
                                "projectId": "  proj-123  ",
                                "environmentId": " env-456 "
                            }
                        },
                        {
                            "id": "without-meta",
                            "annotations": { "archived": false }
                        },
                        {
                            "id": "empty-meta",
                            "annotations": { "archived": true },
                            "state": { "runState": "RUN_STATE_RUNNING" },
                            "metadata": {
                                "projectId": "   ",
                                "environmentId": ""
                            }
                        },
                        {
                            "id": "archived-idle-ignored",
                            "annotations": { "archived": true },
                            "state": { "runState": "RUN_STATE_IDLE" },
                            "metadata": {
                                "projectId": "proj-ignored",
                                "environmentId": "env-ignored"
                            }
                        }
                    ]
                })
                .to_string(),
            )
        });
        server.write_hub_file(&app_dir);

        let daemon = discover_daemon(&app_dir).unwrap().unwrap();
        let protected = daemon.list_protected_conversations().unwrap();
        assert_eq!(
            protected,
            vec![
                ProtectedConversation {
                    id: "with-meta".to_string(),
                    project_id: Some("proj-123".to_string()),
                    environment_id: Some("env-456".to_string()),
                },
                ProtectedConversation {
                    id: "without-meta".to_string(),
                    project_id: None,
                    environment_id: None,
                },
                ProtectedConversation {
                    id: "empty-meta".to_string(),
                    project_id: None,
                    environment_id: None,
                },
            ]
        );
    }
}
