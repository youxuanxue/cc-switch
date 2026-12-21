//! Native fixed-egress network governance, LuLu firewall isolation audit,
//! fail-closed app launcher, Lightsail SOCKS5 tunnel control, and Clash overlay
//! merge/reload (replaces `egress-launcher`, `lightsail-socks`, and `clash-overlay`).

use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Sequence, Value as YamlValue};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const STORE_REL_PATH: &str = ".cc-switch/network-governance.json";
const STORE_VERSION: u32 = 1;
const LULU_RULES_PLIST_PATH: &str = "/Library/Objective-See/LuLu/rules.plist";
const LULU_PREFS_PLIST_PATH: &str = "/Library/Objective-See/LuLu/preferences.plist";
const DEFAULT_CLASH_OUTPUT: &str = "shadowsocks_1856687.yaml";
const DEFAULT_CLASH_FALLBACK: &str = "01856687-ed72-4162-b1a1-44c199a00d05.yaml";
const IPIFY_URL: &str = "https://api.ipify.org";

static TUNNEL_PIDS: OnceLock<Mutex<HashMap<String, u32>>> = OnceLock::new();

fn tunnel_pids() -> &'static Mutex<HashMap<String, u32>> {
    TUNNEL_PIDS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct NetworkGovernanceStore {
    version: u32,
    #[serde(default)]
    profiles: Vec<EgressProfile>,
    #[serde(default)]
    clash_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LightsailTunnelSpec {
    pub instance: String,
    pub region: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LuluComponentSpec {
    pub id: String,
    pub label: String,
    pub rule_key_prefix: String,
    pub path_contains: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EgressTargetConfig {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub binary_path: String,
    pub process_name: String,
    #[serde(default)]
    pub isolated_home: Option<String>,
    #[serde(default)]
    pub disable_quic: bool,
    #[serde(default)]
    pub strip_api_env: bool,
    #[serde(default)]
    pub lulu_components: Vec<LuluComponentSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EgressProfile {
    pub id: String,
    pub name: String,
    pub proxy_host: String,
    pub proxy_port: u16,
    pub expected_ip: String,
    #[serde(default = "default_true")]
    pub require_lulu_isolation: bool,
    #[serde(default)]
    pub lightsail: Option<LightsailTunnelSpec>,
    #[serde(default)]
    pub targets: Vec<EgressTargetConfig>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LuluComponentAudit {
    pub id: String,
    pub label: String,
    pub status: String,
    pub isolated: bool,
    pub has_proxy_allow: bool,
    pub has_wildcard_block: bool,
    pub has_non_proxy_allow: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EgressTargetStatus {
    pub config: EgressTargetConfig,
    pub binary_exists: bool,
    pub process_running: bool,
    pub lulu_isolated: bool,
    pub components: Vec<LuluComponentAudit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EgressProfileStatus {
    pub profile: EgressProfile,
    pub port_listening: bool,
    pub tunnel_pid: Option<u32>,
    pub targets: Vec<EgressTargetStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClashOverlayStatus {
    pub clash_dir: String,
    pub status: String,
    pub output_file: Option<String>,
    pub rule_count: Option<usize>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NetworkGovernanceSnapshot {
    pub lulu_installed: bool,
    pub lulu_readable: bool,
    pub profiles: Vec<EgressProfileStatus>,
    pub clash_overlay: ClashOverlayStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EgressIpCheckResult {
    pub profile_id: String,
    pub observed_ip: Option<String>,
    pub expected_ip: String,
    pub matched: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EgressLaunchResult {
    pub profile_id: String,
    pub target_id: String,
    pub observed_ip: String,
    pub pid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClashOverlayApplyResult {
    pub output_path: String,
    pub rule_count: usize,
    pub reloaded: bool,
    pub reload_message: String,
}

pub fn default_antigravity_components() -> Vec<LuluComponentSpec> {
    vec![
        LuluComponentSpec {
            id: "antigravity-app".to_owned(),
            label: "Antigravity.app".to_owned(),
            rule_key_prefix: "com.google.antigravity:".to_owned(),
            path_contains: "Antigravity.app/Contents/MacOS/Antigravity".to_owned(),
        },
        LuluComponentSpec {
            id: "antigravity-helper".to_owned(),
            label: "Antigravity Helper".to_owned(),
            rule_key_prefix: "com.google.antigravity.helper:".to_owned(),
            path_contains: "Antigravity Helper".to_owned(),
        },
        LuluComponentSpec {
            id: "antigravity-ls".to_owned(),
            label: "language_server".to_owned(),
            rule_key_prefix: "language_server:".to_owned(),
            path_contains: "Antigravity.app/Contents/Resources/bin/language_server".to_owned(),
        },
    ]
}

pub fn default_chatgpt_components() -> Vec<LuluComponentSpec> {
    vec![
        LuluComponentSpec {
            id: "chatgpt-app".to_owned(),
            label: "ChatGPT.app".to_owned(),
            rule_key_prefix: "com.openai.codex:".to_owned(),
            path_contains: "/Applications/ChatGPT.app".to_owned(),
        },
        LuluComponentSpec {
            id: "chatgpt-helper".to_owned(),
            label: "Codex Helper (Aperitif)".to_owned(),
            rule_key_prefix: "com.openai.codex.helper:".to_owned(),
            path_contains: "Codex (Aperitif)".to_owned(),
        },
        LuluComponentSpec {
            id: "chatgpt-codex-cli".to_owned(),
            label: "codex CLI".to_owned(),
            rule_key_prefix: "codex:".to_owned(),
            path_contains: "CodexCLI.app/Contents/MacOS/codex".to_owned(),
        },
        LuluComponentSpec {
            id: "chatgpt-node-repl".to_owned(),
            label: "node_repl".to_owned(),
            rule_key_prefix: "node_repl:".to_owned(),
            path_contains: "cua_node/bin/node_repl".to_owned(),
        },
        LuluComponentSpec {
            id: "chatgpt-skydive".to_owned(),
            label: "Skydive".to_owned(),
            rule_key_prefix: "com.openai.sky.dive:".to_owned(),
            path_contains: "Skydive.app/Contents/MacOS/Skydive".to_owned(),
        },
    ]
}

fn resolve_home() -> Result<PathBuf, String> {
    dirs::home_dir().ok_or_else(|| "Unable to determine user home directory".to_owned())
}

fn write_private_atomic(dst: &Path, payload: &[u8]) -> Result<(), String> {
    let parent = dst
        .parent()
        .ok_or_else(|| format!("Invalid destination path: {}", dst.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("Failed to create dir {}: {e}", parent.display()))?;
    let name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("Invalid filename: {}", dst.display()))?;
    let tmp = parent.join(format!(".{name}.cc-switch-tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);

    let mut file = create_private_file(&tmp)?;
    if let Err(e) = file.write_all(payload).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed to write {}: {e}", dst.display()));
    }
    drop(file);
    if let Err(e) = fs::rename(&tmp, dst) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed to rename {}: {e}", dst.display()));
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

fn parse_proxy_host_port(raw: &str) -> Option<(String, u16)> {
    let trimmed = raw
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .strip_prefix("socks5://")
        .or_else(|| {
            raw.trim()
                .trim_matches('"')
                .trim_matches('\'')
                .strip_prefix("socks5h://")
        })
        .unwrap_or_else(|| raw.trim().trim_matches('"').trim_matches('\''));
    let (host, port_str) = trimmed.rsplit_once(':')?;
    let port = port_str.parse::<u16>().ok()?;
    if host.is_empty() {
        return None;
    }
    Some((host.to_owned(), port))
}

fn parse_or4_script(script_text: &str) -> (Option<(String, u16)>, Option<String>, Option<String>) {
    let mut proxy = None;
    let mut expected_ip = None;
    let mut isolated_home = None;
    for line in script_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("proxy=") {
            proxy = parse_proxy_host_port(rest);
        } else if let Some(rest) = trimmed.strip_prefix("if [[ $ip !=") {
            let candidate = rest
                .trim()
                .trim_end_matches("]]; then")
                .trim_end_matches("]]")
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            if !candidate.is_empty() {
                expected_ip = Some(candidate.to_owned());
            }
        } else if let Some(rest) = trimmed.strip_prefix("desktop_home=") {
            let val = rest.trim().trim_matches('"').trim_matches('\'');
            if let Some(rel) = val.strip_prefix("$HOME/") {
                isolated_home = Some(rel.to_owned());
            } else if !val.is_empty() {
                isolated_home = Some(val.to_owned());
            }
        }
    }
    (proxy, expected_ip, isolated_home)
}

fn seed_profiles_from_home(home: &Path) -> Vec<EgressProfile> {
    let ag_path = home.join("bin/antigravity-or4");
    let cg_path = home.join("bin/chatgpt-or4");
    let ag_text = fs::read_to_string(&ag_path).ok();
    let cg_text = fs::read_to_string(&cg_path).ok();
    if ag_text.is_none() && cg_text.is_none() {
        return Vec::new();
    }

    let mut host = None;
    let mut port = None;
    let mut expected_ip = None;
    let mut chatgpt_iso_home = None;

    if let Some(txt) = &ag_text {
        let (p, ip, _) = parse_or4_script(txt);
        if let Some((h, pt)) = p {
            host = Some(h);
            port = Some(pt);
        }
        if ip.is_some() {
            expected_ip = ip;
        }
    }
    if let Some(txt) = &cg_text {
        let (p, ip, iso) = parse_or4_script(txt);
        if host.is_none() {
            if let Some((h, pt)) = p {
                host = Some(h);
                port = Some(pt);
            }
        }
        if expected_ip.is_none() {
            expected_ip = ip;
        }
        chatgpt_iso_home = iso;
    }

    let (Some(proxy_host), Some(proxy_port), Some(expected_ip)) = (host, port, expected_ip) else {
        return Vec::new();
    };

    let mut targets = Vec::new();
    if ag_text.is_some() {
        targets.push(EgressTargetConfig {
            id: "antigravity".to_owned(),
            name: "Antigravity".to_owned(),
            kind: "antigravity".to_owned(),
            binary_path: "/Applications/Antigravity.app/Contents/MacOS/Antigravity".to_owned(),
            process_name: "Antigravity".to_owned(),
            isolated_home: None,
            disable_quic: false,
            strip_api_env: false,
            lulu_components: default_antigravity_components(),
        });
    }
    if cg_text.is_some() {
        targets.push(EgressTargetConfig {
            id: "chatgpt".to_owned(),
            name: "ChatGPT".to_owned(),
            kind: "chatgpt".to_owned(),
            binary_path: "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT".to_owned(),
            process_name: "ChatGPT".to_owned(),
            isolated_home: chatgpt_iso_home,
            disable_quic: true,
            strip_api_env: true,
            lulu_components: default_chatgpt_components(),
        });
    }

    vec![EgressProfile {
        id: "or4".to_owned(),
        name: "OR4".to_owned(),
        proxy_host,
        proxy_port,
        expected_ip,
        require_lulu_isolation: true,
        lightsail: None,
        targets,
    }]
}

fn load_store_for_home(home: &Path) -> Result<NetworkGovernanceStore, String> {
    let path = home.join(STORE_REL_PATH);
    if path.is_file() {
        let raw = fs::read(&path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        let mut store: NetworkGovernanceStore =
            serde_json::from_slice(&raw).map_err(|e| format!("Invalid {}: {e}", path.display()))?;
        if store.version == 0 {
            store.version = STORE_VERSION;
        }
        return Ok(store);
    }

    let seeded = seed_profiles_from_home(home);
    let store = NetworkGovernanceStore {
        version: STORE_VERSION,
        profiles: seeded,
        clash_dir: None,
    };
    if !store.profiles.is_empty() {
        save_store_for_home(home, &store)?;
    }
    Ok(store)
}

fn save_store_for_home(home: &Path, store: &NetworkGovernanceStore) -> Result<(), String> {
    let path = home.join(STORE_REL_PATH);
    let payload = serde_json::to_vec_pretty(store)
        .map_err(|e| format!("Failed to serialize network governance store: {e}"))?;
    write_private_atomic(&path, &payload)
}

// ---------------------------------------------------------------------------
// LuLu NSKeyedArchiver decoder & strict isolation auditor
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ParsedLuluRule {
    path: String,
    action: i64,
    endpoint_addr: String,
    endpoint_port: String,
    is_disabled: bool,
}

fn resolve_plist_uid(val: &plist::Value, objects: &[plist::Value], depth: usize) -> plist::Value {
    if depth > 24 {
        return plist::Value::String("<MAX_DEPTH>".to_owned());
    }
    match val {
        plist::Value::Uid(uid) => {
            let idx = uid.get() as usize;
            if let Some(target) = objects.get(idx) {
                resolve_plist_uid(target, objects, depth + 1)
            } else {
                plist::Value::String("$null".to_owned())
            }
        }
        plist::Value::Array(arr) => plist::Value::Array(
            arr.iter()
                .map(|v| resolve_plist_uid(v, objects, depth + 1))
                .collect(),
        ),
        plist::Value::Dictionary(dict) => {
            if let (Some(plist::Value::Array(keys)), Some(plist::Value::Array(vals))) =
                (dict.get("NS.keys"), dict.get("NS.objects"))
            {
                let mut out = plist::Dictionary::new();
                for (k, v) in keys.iter().zip(vals.iter()) {
                    let rk = resolve_plist_uid(k, objects, depth + 1);
                    let rv = resolve_plist_uid(v, objects, depth + 1);
                    if let Some(ks) = rk.as_string() {
                        out.insert(ks.to_owned(), rv);
                    }
                }
                return plist::Value::Dictionary(out);
            }
            if let Some(plist::Value::Array(vals)) = dict.get("NS.objects") {
                return plist::Value::Array(
                    vals.iter()
                        .map(|v| resolve_plist_uid(v, objects, depth + 1))
                        .collect(),
                );
            }
            let mut out = plist::Dictionary::new();
            for (k, v) in dict {
                if k == "$class" {
                    continue;
                }
                out.insert(k.clone(), resolve_plist_uid(v, objects, depth + 1));
            }
            plist::Value::Dictionary(out)
        }
        other => other.clone(),
    }
}

fn decode_lulu_rules_plist(path: &Path) -> Result<BTreeMap<String, Vec<ParsedLuluRule>>, String> {
    let val = plist::Value::from_file(path)
        .map_err(|e| format!("Failed to read LuLu rules.plist: {e}"))?;
    let dict = val
        .as_dictionary()
        .ok_or_else(|| "LuLu rules.plist root is not a dictionary".to_owned())?;

    let root_val = if let (Some(plist::Value::Array(objects)), Some(top)) = (
        dict.get("$objects"),
        dict.get("$top").and_then(|v| v.as_dictionary()),
    ) {
        let root_ref = top
            .get("root")
            .ok_or_else(|| "LuLu rules.plist missing $top.root".to_owned())?;
        resolve_plist_uid(root_ref, objects, 0)
    } else {
        val.clone()
    };

    let root_dict = root_val
        .as_dictionary()
        .ok_or_else(|| "Decoded LuLu root is not a dictionary".to_owned())?;

    let mut groups: BTreeMap<String, Vec<ParsedLuluRule>> = BTreeMap::new();
    for (group_key, group_val) in root_dict {
        let Some(group_dict) = group_val.as_dictionary() else {
            continue;
        };
        let Some(rules_arr) = group_dict.get("rules").and_then(|v| v.as_array()) else {
            continue;
        };
        let mut parsed = Vec::new();
        for item in rules_arr {
            let Some(rd) = item.as_dictionary() else {
                continue;
            };
            let path_str = rd
                .get("path")
                .and_then(|v| v.as_string())
                .unwrap_or_default()
                .to_owned();
            let action = rd
                .get("action")
                .and_then(|v| v.as_signed_integer())
                .unwrap_or(-1);
            let endpoint_addr = rd
                .get("endpointAddr")
                .and_then(|v| v.as_string())
                .unwrap_or_default()
                .to_owned();
            let endpoint_port = rd
                .get("endpointPort")
                .and_then(|v| v.as_string())
                .unwrap_or_default()
                .to_owned();
            let is_disabled = match rd.get("isDisabled") {
                Some(plist::Value::Boolean(b)) => *b,
                Some(v) => v.as_signed_integer().is_some_and(|n| n != 0),
                None => false,
            };
            parsed.push(ParsedLuluRule {
                path: path_str,
                action,
                endpoint_addr,
                endpoint_port,
                is_disabled,
            });
        }
        groups.insert(group_key.clone(), parsed);
    }
    Ok(groups)
}

fn check_lulu_runtime_active(prefs_plist: &Path, require_ext_process: bool) -> Result<(), String> {
    if prefs_plist.is_file() {
        let val = plist::Value::from_file(prefs_plist)
            .map_err(|e| format!("Failed to read LuLu preferences.plist: {e}"))?;
        if let Some(dict) = val.as_dictionary() {
            let is_disabled = match dict.get("disabled") {
                Some(plist::Value::Boolean(b)) => *b,
                Some(v) => v.as_signed_integer().is_some_and(|n| n != 0),
                None => false,
            };
            if is_disabled {
                return Err("LuLu firewall is disabled in preferences.plist".to_owned());
            }
        }
    }
    if require_ext_process && std::env::consts::OS == "macos" {
        let running = Command::new("pgrep")
            .args(["-f", "com.objective-see.lulu.extension"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !running {
            return Err(
                "LuLu system extension (com.objective-see.lulu.extension) is not running"
                    .to_owned(),
            );
        }
    }
    Ok(())
}

fn audit_component(
    groups: &BTreeMap<String, Vec<ParsedLuluRule>>,
    spec: &LuluComponentSpec,
    proxy_host: &str,
    proxy_port: u16,
) -> LuluComponentAudit {
    let port_str = proxy_port.to_string();
    let mut matched_rules: Vec<&ParsedLuluRule> = Vec::new();

    for (key, rules) in groups {
        let matched = if !spec.rule_key_prefix.is_empty() {
            key.starts_with(&spec.rule_key_prefix)
        } else {
            !spec.path_contains.is_empty()
                && rules
                    .iter()
                    .any(|r| r.path == spec.path_contains || r.path.ends_with(&spec.path_contains))
        };
        if matched {
            for r in rules {
                if !r.is_disabled {
                    matched_rules.push(r);
                }
            }
        }
    }

    if matched_rules.is_empty() {
        return LuluComponentAudit {
            id: spec.id.clone(),
            label: spec.label.clone(),
            status: "rule_not_found".to_owned(),
            isolated: false,
            has_proxy_allow: false,
            has_wildcard_block: false,
            has_non_proxy_allow: false,
        };
    }

    let mut has_proxy_allow = false;
    let mut has_wildcard_block = false;
    let mut has_non_proxy_allow = false;

    for r in matched_rules {
        if r.action == 0 && r.endpoint_addr == "*" && r.endpoint_port == "*" {
            has_wildcard_block = true;
        } else if r.action == 1 {
            if r.endpoint_addr == proxy_host && r.endpoint_port == port_str {
                has_proxy_allow = true;
            } else {
                has_non_proxy_allow = true;
            }
        }
    }

    let isolated = has_wildcard_block && has_proxy_allow && !has_non_proxy_allow;
    let status = if isolated {
        "isolated"
    } else if has_non_proxy_allow {
        "leaking_allow"
    } else if !has_proxy_allow {
        "missing_proxy_allow"
    } else {
        "missing_wildcard_block"
    };

    LuluComponentAudit {
        id: spec.id.clone(),
        label: spec.label.clone(),
        status: status.to_owned(),
        isolated,
        has_proxy_allow,
        has_wildcard_block,
        has_non_proxy_allow,
    }
}

fn audit_target_lulu(
    groups: Option<&BTreeMap<String, Vec<ParsedLuluRule>>>,
    target: &EgressTargetConfig,
    proxy_host: &str,
    proxy_port: u16,
) -> (bool, Vec<LuluComponentAudit>) {
    if target.lulu_components.is_empty() {
        return (true, Vec::new());
    }
    let Some(groups) = groups else {
        let components = target
            .lulu_components
            .iter()
            .map(|c| LuluComponentAudit {
                id: c.id.clone(),
                label: c.label.clone(),
                status: "lulu_unavailable".to_owned(),
                isolated: false,
                has_proxy_allow: false,
                has_wildcard_block: false,
                has_non_proxy_allow: false,
            })
            .collect();
        return (false, components);
    };

    let components: Vec<LuluComponentAudit> = target
        .lulu_components
        .iter()
        .map(|spec| audit_component(groups, spec, proxy_host, proxy_port))
        .collect();
    let all_isolated = components.iter().all(|c| c.isolated);
    (all_isolated, components)
}

fn is_port_listening(host: &str, port: u16) -> bool {
    let Ok(addrs) = std::net::ToSocketAddrs::to_socket_addrs(&(host, port)) else {
        return false;
    };
    for addr in addrs {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok() {
            return true;
        }
    }
    if let Ok(addr) = format!("{host}:{port}").parse::<SocketAddr>() {
        return TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok();
    }
    false
}

fn is_process_running(process_name: &str) -> bool {
    if process_name.trim().is_empty() {
        return false;
    }
    Command::new("pgrep")
        .args(["-x", process_name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

// ---------------------------------------------------------------------------
// Strict Fail-Closed Exit IP Verification & App Launch
// ---------------------------------------------------------------------------

pub async fn verify_egress_ip(profile: &EgressProfile) -> EgressIpCheckResult {
    let expected = profile.expected_ip.trim().to_owned();
    if expected.is_empty() {
        return EgressIpCheckResult {
            profile_id: profile.id.clone(),
            observed_ip: None,
            expected_ip: expected,
            matched: false,
            error: Some("Expected egress IP is empty; fail-closed verification blocked".to_owned()),
        };
    }

    let proxy_url = format!("socks5h://{}:{}", profile.proxy_host, profile.proxy_port);
    let proxy = match reqwest::Proxy::all(&proxy_url) {
        Ok(p) => p,
        Err(e) => {
            return EgressIpCheckResult {
                profile_id: profile.id.clone(),
                observed_ip: None,
                expected_ip: expected,
                matched: false,
                error: Some(format!("Invalid SOCKS5 proxy {proxy_url}: {e}")),
            };
        }
    };

    // Call .no_proxy() before .proxy(...) so reqwest never falls back to system/env routes.
    let client = match reqwest::Client::builder()
        .no_proxy()
        .proxy(proxy)
        .timeout(Duration::from_secs(8))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return EgressIpCheckResult {
                profile_id: profile.id.clone(),
                observed_ip: None,
                expected_ip: expected,
                matched: false,
                error: Some(format!("Failed to build isolated HTTP client: {e}")),
            };
        }
    };

    match client.get(IPIFY_URL).send().await {
        Ok(resp) => match resp.text().await {
            Ok(body) => {
                let observed = body.trim().to_owned();
                let matched = !observed.is_empty() && observed == expected;
                EgressIpCheckResult {
                    profile_id: profile.id.clone(),
                    observed_ip: Some(observed.clone()),
                    expected_ip: expected.clone(),
                    matched,
                    error: if matched {
                        None
                    } else {
                        Some(format!(
                            "Exit IP mismatch: got {observed}, expected {expected} (no fallback allowed)"
                        ))
                    },
                }
            }
            Err(e) => EgressIpCheckResult {
                profile_id: profile.id.clone(),
                observed_ip: None,
                expected_ip: expected,
                matched: false,
                error: Some(format!("Failed to read exit IP response: {e}")),
            },
        },
        Err(e) => EgressIpCheckResult {
            profile_id: profile.id.clone(),
            observed_ip: None,
            expected_ip: expected,
            matched: false,
            error: Some(format!(
                "Egress proxy unreachable via {proxy_url} (fail-closed, no fallback): {e}"
            )),
        },
    }
}

pub async fn verify_egress_profile_ip(profile_id: &str) -> Result<EgressIpCheckResult, String> {
    let home = resolve_home()?;
    let store = load_store_for_home(&home)?;
    let profile = store
        .profiles
        .into_iter()
        .find(|p| p.id == profile_id)
        .ok_or_else(|| format!("Egress profile not found: {profile_id}"))?;
    Ok(verify_egress_ip(&profile).await)
}

fn resolve_isolated_home(home: &Path, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Isolated home path cannot be empty".to_owned());
    }
    let candidate = if Path::new(trimmed).is_absolute() {
        PathBuf::from(trimmed)
    } else {
        for comp in Path::new(trimmed).components() {
            if !matches!(comp, Component::Normal(_)) {
                return Err(format!("Unsafe isolated home path: {trimmed}"));
            }
        }
        home.join(trimmed)
    };
    let home_canon = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let cand_canon = fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
    if !cand_canon.starts_with(&home_canon) {
        return Err(format!(
            "Isolated home must stay inside $HOME: {}",
            candidate.display()
        ));
    }
    Ok(candidate)
}

struct PreparedTargetLaunch {
    command: Command,
    resolved_iso: Option<PathBuf>,
    via_launch_services: bool,
}

/// Returns the enclosing `.app` bundle for a binary path, e.g.
/// `/Applications/ChatGPT.app/Contents/MacOS/ChatGPT` -> `/Applications/ChatGPT.app`.
fn app_bundle_for_binary(binary_path: &str) -> Option<PathBuf> {
    Path::new(binary_path)
        .ancestors()
        .find(|p| p.extension().is_some_and(|ext| ext == "app"))
        .map(Path::to_path_buf)
}

fn prepare_target_launch(
    home: &Path,
    profile: &EgressProfile,
    target: &EgressTargetConfig,
    lulu_plist: &Path,
    lulu_prefs_plist: &Path,
    require_ext_process: bool,
) -> Result<PreparedTargetLaunch, String> {
    // Gate 1: LuLu firewall runtime + isolation audit across every configured component
    if profile.require_lulu_isolation && !target.lulu_components.is_empty() {
        check_lulu_runtime_active(lulu_prefs_plist, require_ext_process)?;
        let groups = decode_lulu_rules_plist(lulu_plist).map_err(|e| {
            format!("LuLu firewall isolation required but rules.plist unavailable: {e}")
        })?;
        let (isolated, components) = audit_target_lulu(
            Some(&groups),
            target,
            &profile.proxy_host,
            profile.proxy_port,
        );
        if !isolated {
            let bad: Vec<String> = components
                .into_iter()
                .filter(|c| !c.isolated)
                .map(|c| format!("{} ({})", c.label, c.status))
                .collect();
            return Err(format!(
                "LuLu firewall isolation check failed for {}: {}",
                target.name,
                bad.join(", ")
            ));
        }
    }

    // Gate 2: Process must not already be running (would bypass env/argv proxy injection)
    if is_process_running(&target.process_name) {
        return Err(format!(
            "Quit {} before launching under {} isolated egress.",
            target.process_name, profile.name
        ));
    }

    if !Path::new(&target.binary_path).is_file() {
        return Err(format!("Target binary not found: {}", target.binary_path));
    }

    let proxy_url = format!("socks5://{}:{}", profile.proxy_host, profile.proxy_port);
    let mut env_vars: Vec<(&str, String)> = vec![
        ("HTTP_PROXY", proxy_url.clone()),
        ("HTTPS_PROXY", proxy_url.clone()),
        ("ALL_PROXY", proxy_url.clone()),
        ("http_proxy", proxy_url.clone()),
        ("https_proxy", proxy_url.clone()),
        ("all_proxy", proxy_url.clone()),
        ("NO_PROXY", "localhost,127.0.0.1,::1".to_owned()),
        ("no_proxy", "localhost,127.0.0.1,::1".to_owned()),
    ];
    let mut app_args: Vec<String> = vec![format!("--proxy-server={proxy_url}")];
    if target.disable_quic {
        app_args.push("--disable-quic".to_owned());
    }

    let mut resolved_iso = None;
    if let Some(raw_iso) = &target.isolated_home {
        if !raw_iso.trim().is_empty() {
            let iso = resolve_isolated_home(home, raw_iso)?;
            if target.kind == "chatgpt" && !iso.join("config.toml").is_file() {
                return Err(format!(
                    "Isolated ChatGPT config.toml missing at {}",
                    iso.join("config.toml").display()
                ));
            }
            env_vars.push(("CODEX_HOME", iso.to_string_lossy().into_owned()));
            app_args.push(format!("--user-data-dir={}", iso.join("browser").display()));
            resolved_iso = Some(iso);
        }
    }

    // Launch `.app` bundles through LaunchServices (`open`) instead of spawning the
    // bundle binary directly. A directly spawned child inherits the launcher's TCC
    // identity ("responsible process"), so an App Management grant on ChatGPT itself
    // would not apply to its helper refresh (chmod/ditto into CODEX_HOME/skydive and
    // computer-use bundles fail with EPERM). LaunchServices gives the app its own TCC
    // identity, matching a Finder/Dock launch.
    let (command, via_launch_services) =
        if let Some(bundle) = app_bundle_for_binary(&target.binary_path) {
            let mut cmd = Command::new("/usr/bin/open");
            cmd.arg("-n").arg("-a").arg(&bundle);
            for (key, value) in &env_vars {
                cmd.arg("--env").arg(format!("{key}={value}"));
            }
            cmd.arg("--args").args(&app_args);
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            (cmd, true)
        } else {
            let mut cmd = Command::new(&target.binary_path);
            for (key, value) in &env_vars {
                cmd.env(key, value);
            }
            if target.strip_api_env {
                for key in [
                    "TOKENKEY_API_KEY",
                    "OPENAI_API_KEY",
                    "OPENAI_BASE_URL",
                    "OPENAI_API_BASE",
                    "CODEX_API_KEY",
                    "NEWAPI_API_KEY",
                    "NEW_API_KEY",
                    "ANTHROPIC_API_KEY",
                    "ANTHROPIC_BASE_URL",
                ] {
                    cmd.env_remove(key);
                }
            }
            cmd.args(&app_args);
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            (cmd, false)
        };

    Ok(PreparedTargetLaunch {
        command,
        resolved_iso,
        via_launch_services,
    })
}

/// Waits for a LaunchServices-launched process to show up and returns its pid.
fn wait_for_launched_pid(process_name: &str, timeout: Duration) -> Option<u32> {
    if process_name.trim().is_empty() {
        return None;
    }
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(output) = Command::new("pgrep").args(["-x", process_name]).output() {
            if let Some(pid) = String::from_utf8_lossy(&output.stdout)
                .split_whitespace()
                .find_map(|s| s.parse::<u32>().ok())
            {
                return Some(pid);
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub async fn launch_egress_target(
    profile_id: &str,
    target_id: &str,
) -> Result<EgressLaunchResult, String> {
    let home = resolve_home()?;
    let store = load_store_for_home(&home)?;
    let profile = store
        .profiles
        .into_iter()
        .find(|p| p.id == profile_id)
        .ok_or_else(|| format!("Egress profile not found: {profile_id}"))?;
    let target = profile
        .targets
        .iter()
        .find(|t| t.id == target_id)
        .cloned()
        .ok_or_else(|| format!("Egress target not found: {target_id}"))?;

    // Gates 1 & 2 before network probe
    let mut prepared = prepare_target_launch(
        &home,
        &profile,
        &target,
        Path::new(LULU_RULES_PLIST_PATH),
        Path::new(LULU_PREFS_PLIST_PATH),
        true,
    )?;

    // Gate 3: Strict Fail-Closed exit IP match (zero fallback)
    let check = verify_egress_ip(&profile).await;
    if !check.matched {
        return Err(check.error.unwrap_or_else(|| {
            "Egress IP verification failed; launch blocked with no fallback".to_owned()
        }));
    }
    let observed_ip = check.observed_ip.unwrap_or_default();

    // Gate 4: Isolated detached spawn
    let pid = if prepared.via_launch_services {
        let output = prepared
            .command
            .output()
            .map_err(|e| format!("Failed to launch {}: {e}", target.name))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.trim();
            return Err(if detail.is_empty() {
                format!(
                    "Failed to launch {}: open exited with {}",
                    target.name, output.status
                )
            } else {
                format!("Failed to launch {}: {detail}", target.name)
            });
        }
        wait_for_launched_pid(&target.process_name, Duration::from_secs(5)).ok_or_else(|| {
            format!(
                "Launched {} via LaunchServices but process '{}' did not appear",
                target.name, target.process_name
            )
        })?
    } else {
        prepared
            .command
            .spawn()
            .map_err(|e| format!("Failed to launch {}: {e}", target.name))?
            .id()
    };

    Ok(EgressLaunchResult {
        profile_id: profile.id,
        target_id: target.id,
        observed_ip,
        pid,
    })
}

// ---------------------------------------------------------------------------
// Profile CRUD & Lightsail SSH SOCKS5 Tunnel Control
// ---------------------------------------------------------------------------

pub fn save_profile(profile: EgressProfile) -> Result<EgressProfile, String> {
    if profile.id.trim().is_empty() || profile.name.trim().is_empty() {
        return Err("Profile id and name are required".to_owned());
    }
    if profile.proxy_host.trim().is_empty() || profile.proxy_port == 0 {
        return Err("Valid proxy host and port are required".to_owned());
    }
    if profile.expected_ip.trim().is_empty() {
        return Err("Expected egress IP is required".to_owned());
    }
    let home = resolve_home()?;
    let mut store = load_store_for_home(&home)?;
    if let Some(slot) = store.profiles.iter_mut().find(|p| p.id == profile.id) {
        *slot = profile.clone();
    } else {
        store.profiles.push(profile.clone());
    }
    save_store_for_home(&home, &store)?;
    Ok(profile)
}

pub fn delete_profile(profile_id: &str) -> Result<(), String> {
    let home = resolve_home()?;
    let mut store = load_store_for_home(&home)?;
    store.profiles.retain(|p| p.id != profile_id);
    save_store_for_home(&home, &store)
}

pub fn toggle_lightsail_tunnel(profile_id: &str, start: bool) -> Result<Option<u32>, String> {
    if !start {
        let pid_opt = {
            let mut map = tunnel_pids().lock().map_err(|_| "Tunnel mutex poisoned")?;
            map.remove(profile_id)
        };
        if let Some(pid) = pid_opt {
            let _ = Command::new("kill")
                .arg(pid.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        return Ok(None);
    }

    let home = resolve_home()?;
    let store = load_store_for_home(&home)?;
    let profile = store
        .profiles
        .into_iter()
        .find(|p| p.id == profile_id)
        .ok_or_else(|| format!("Egress profile not found: {profile_id}"))?;
    let ls = profile
        .lightsail
        .clone()
        .ok_or_else(|| "Lightsail tunnel spec is not configured on this profile".to_owned())?;
    if ls.instance.trim().is_empty() || ls.region.trim().is_empty() {
        return Err("Lightsail instance and region are required".to_owned());
    }

    if is_port_listening(&profile.proxy_host, profile.proxy_port) {
        return Err(format!(
            "Port {}:{} is already listening",
            profile.proxy_host, profile.proxy_port
        ));
    }

    let out = Command::new("aws")
        .args([
            "lightsail",
            "get-instance-access-details",
            "--region",
            &ls.region,
            "--instance-name",
            &ls.instance,
            "--protocol",
            "ssh",
            "--output",
            "json",
        ])
        .output()
        .map_err(|e| format!("Failed to execute aws CLI: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("aws lightsail failed: {}", err.trim()));
    }

    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("Invalid aws lightsail JSON: {e}"))?;
    let details = parsed
        .get("accessDetails")
        .ok_or_else(|| "Missing accessDetails in aws response".to_owned())?;
    let username = details
        .get("username")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing username in accessDetails".to_owned())?;
    let ip_addr = details
        .get("ipAddress")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing ipAddress in accessDetails".to_owned())?;
    let private_key = details
        .get("privateKey")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing privateKey in accessDetails".to_owned())?;
    let cert_key = details
        .get("certKey")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing certKey in accessDetails".to_owned())?;

    if !profile.expected_ip.trim().is_empty() && ip_addr != profile.expected_ip.trim() {
        return Err(format!(
            "Lightsail instance IP mismatch: got {ip_addr}, expected {}",
            profile.expected_ip
        ));
    }

    let tmpdir = tempfile::tempdir().map_err(|e| format!("Failed to create tempdir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(tmpdir.path(), fs::Permissions::from_mode(0o700));
    }
    let key_path = tmpdir.path().join("key");
    let cert_path = tmpdir.path().join("key-cert.pub");
    write_private_atomic(&key_path, private_key.as_bytes())?;
    write_private_atomic(&cert_path, cert_key.as_bytes())?;

    let mut child = Command::new("ssh")
        .arg("-i")
        .arg(&key_path)
        .args([
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "ExitOnForwardFailure=yes",
            "-N",
            "-D",
            &format!("{}:{}", profile.proxy_host, profile.proxy_port),
            &format!("{username}@{ip_addr}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to spawn ssh tunnel: {e}"))?;

    let pid = child.id();
    let profile_id_owned = profile.id.clone();
    for _ in 0..20 {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("SSH tunnel exited early: {status}"));
        }
        if is_port_listening(&profile.proxy_host, profile.proxy_port) {
            {
                let mut map = tunnel_pids().lock().map_err(|_| "Tunnel mutex poisoned")?;
                map.insert(profile_id_owned.clone(), pid);
            }
            std::thread::spawn(move || {
                let _ = child.wait();
                if let Ok(mut map) = tunnel_pids().lock() {
                    if map.get(&profile_id_owned).copied() == Some(pid) {
                        map.remove(&profile_id_owned);
                    }
                }
            });
            return Ok(Some(pid));
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    let _ = child.kill();
    let _ = child.wait();
    Err("Timed out waiting for SSH SOCKS5 tunnel port to listen".to_owned())
}

// ---------------------------------------------------------------------------
// Native Clash Overlay Merge & Reload
// ---------------------------------------------------------------------------

fn yaml_key(k: &str) -> YamlValue {
    YamlValue::String(k.to_owned())
}

fn normalize_rule(rule: &str) -> String {
    let mut s = rule.trim();
    if let Some(rest) = s.strip_prefix('-') {
        s = rest.trim();
    }
    s.to_owned()
}

fn parse_rule_target(rule: &str) -> Option<String> {
    let parts: Vec<&str> = rule.split(',').map(|p| p.trim()).collect();
    if parts.len() < 2 {
        return None;
    }
    if parts.last().copied() == Some("no-resolve") && parts.len() >= 3 {
        Some(parts[parts.len() - 2].to_owned())
    } else {
        Some(parts[parts.len() - 1].to_owned())
    }
}

fn set_rule_target(rule: &str, target: &str) -> String {
    let mut parts: Vec<String> = rule.split(',').map(|p| p.trim().to_owned()).collect();
    if parts.last().map(String::as_str) == Some("no-resolve") && parts.len() >= 3 {
        let idx = parts.len() - 2;
        parts[idx] = target.to_owned();
    } else if parts.len() >= 2 {
        let idx = parts.len() - 1;
        parts[idx] = target.to_owned();
    }
    parts.join(",")
}

fn rule_identity(rule: &str) -> String {
    let parts: Vec<&str> = rule.split(',').map(|p| p.trim()).collect();
    if parts.last().copied() == Some("no-resolve") && parts.len() >= 3 {
        let mut head = parts[..parts.len() - 2].to_vec();
        head.push("no-resolve");
        return head.join(",");
    }
    if parts.len() >= 2 {
        return parts[..parts.len() - 1].join(",");
    }
    rule.to_owned()
}

fn load_yaml_mapping(path: &Path) -> Result<Mapping, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read YAML {}: {e}", path.display()))?;
    let val: YamlValue = serde_yaml::from_str(&raw)
        .map_err(|e| format!("Failed to parse YAML {}: {e}", path.display()))?;
    val.as_mapping()
        .cloned()
        .ok_or_else(|| format!("Expected YAML mapping in {}", path.display()))
}

fn apply_edge_trojan_passwords(overlay: &mut Mapping, clash_dir: &Path) -> Result<(), String> {
    let secrets_path = clash_dir.join("custom/edge-trojan.local.yaml");
    if !secrets_path.is_file() {
        return Ok(());
    }
    let secrets = load_yaml_mapping(&secrets_path)?;
    let Some(passwords) = secrets
        .get(yaml_key("passwords"))
        .and_then(|v| v.as_mapping())
    else {
        return Ok(());
    };
    let Some(YamlValue::Sequence(proxies)) = overlay.get_mut(yaml_key("proxies")) else {
        return Ok(());
    };
    for proxy in proxies.iter_mut() {
        let Some(p_map) = proxy.as_mapping_mut() else {
            continue;
        };
        if p_map.get(yaml_key("type")).and_then(|v| v.as_str()) != Some("trojan") {
            continue;
        }
        let Some(name) = p_map
            .get(yaml_key("name"))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
        else {
            continue;
        };
        if let Some(pw) = passwords.get(yaml_key(&name)) {
            if pw.as_str().is_some_and(|s| !s.is_empty()) {
                p_map.insert(yaml_key("password"), pw.clone());
            }
        }
    }
    Ok(())
}

fn append_unique_strings(seq: &mut Sequence, items: &[YamlValue]) {
    let mut seen: HashSet<String> = seq
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    for item in items {
        if let Some(s) = item.as_str() {
            if seen.insert(s.to_owned()) {
                seq.push(item.clone());
            }
        }
    }
}

fn merge_clash_mappings(subscription: &Mapping, overlay: &Mapping) -> Mapping {
    let mut merged = subscription.clone();
    let custom_group_names = ["Edge-Fingerprint", "Cursor", "Airport", "GFW-Gate", "Final"];

    // 1. Proxies
    let mut proxies = merged
        .get(yaml_key("proxies"))
        .and_then(|v| v.as_sequence())
        .cloned()
        .unwrap_or_default();
    let mut existing_names: HashSet<String> = proxies
        .iter()
        .filter_map(|p| {
            p.as_mapping()
                .and_then(|m| m.get(yaml_key("name")))
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        })
        .collect();
    if let Some(extra) = overlay
        .get(yaml_key("proxies"))
        .and_then(|v| v.as_sequence())
    {
        for item in extra {
            if let Some(name) = item
                .as_mapping()
                .and_then(|m| m.get(yaml_key("name")))
                .and_then(|v| v.as_str())
            {
                if existing_names.insert(name.to_owned()) {
                    proxies.push(item.clone());
                }
            }
        }
    }
    merged.insert(yaml_key("proxies"), YamlValue::Sequence(proxies));

    // 2. Proxy groups
    let groups = merged
        .get(yaml_key("proxy-groups"))
        .and_then(|v| v.as_sequence())
        .cloned()
        .unwrap_or_default();
    let prepend = overlay
        .get(yaml_key("proxy_groups_prepend"))
        .and_then(|v| v.as_sequence())
        .cloned()
        .unwrap_or_default();
    let mut new_groups = prepend;
    for g in groups {
        let name = g
            .as_mapping()
            .and_then(|m| m.get(yaml_key("name")))
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if !custom_group_names.contains(&name) {
            new_groups.push(g);
        }
    }
    merged.insert(yaml_key("proxy-groups"), YamlValue::Sequence(new_groups));

    // 3. DNS patches
    if let Some(dns_patch) = overlay
        .get(yaml_key("dns_patch"))
        .and_then(|v| v.as_mapping())
    {
        let dns_entry = merged
            .entry(yaml_key("dns"))
            .or_insert_with(|| YamlValue::Mapping(Mapping::new()));
        if let Some(dns_map) = dns_entry.as_mapping_mut() {
            for (k, v) in dns_patch {
                if let (Some(dst_sub), Some(src_sub)) = (
                    dns_map.get_mut(k).and_then(|d| d.as_mapping_mut()),
                    v.as_mapping(),
                ) {
                    for (sk, sv) in src_sub {
                        dst_sub.insert(sk.clone(), sv.clone());
                    }
                } else {
                    dns_map.insert(k.clone(), v.clone());
                }
            }
        }
    }
    if let Some(domains) = overlay
        .get(yaml_key("dns_fallback_filter_domains_append"))
        .and_then(|v| v.as_sequence())
    {
        let dns_entry = merged
            .entry(yaml_key("dns"))
            .or_insert_with(|| YamlValue::Mapping(Mapping::new()));
        if let Some(dns_map) = dns_entry.as_mapping_mut() {
            let fb_entry = dns_map
                .entry(yaml_key("fallback-filter"))
                .or_insert_with(|| YamlValue::Mapping(Mapping::new()));
            if let Some(fb_map) = fb_entry.as_mapping_mut() {
                let dom_entry = fb_map
                    .entry(yaml_key("domain"))
                    .or_insert_with(|| YamlValue::Sequence(Sequence::new()));
                if let Some(dom_seq) = dom_entry.as_sequence_mut() {
                    append_unique_strings(dom_seq, domains);
                }
            }
        }
    }
    if let Some(fake_ips) = overlay
        .get(yaml_key("dns_fake_ip_filter_append"))
        .and_then(|v| v.as_sequence())
    {
        let dns_entry = merged
            .entry(yaml_key("dns"))
            .or_insert_with(|| YamlValue::Mapping(Mapping::new()));
        if let Some(dns_map) = dns_entry.as_mapping_mut() {
            let fip_entry = dns_map
                .entry(yaml_key("fake-ip-filter"))
                .or_insert_with(|| YamlValue::Sequence(Sequence::new()));
            if let Some(fip_seq) = fip_entry.as_sequence_mut() {
                append_unique_strings(fip_seq, fake_ips);
            }
        }
    }

    // 4. Rules
    let mut rules: Vec<String> = merged
        .get(yaml_key("rules"))
        .and_then(|v| v.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|v| v.as_str().map(normalize_rule))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let remove_set: HashSet<String> = overlay
        .get(yaml_key("rules_remove"))
        .and_then(|v| v.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|v| v.as_str().map(normalize_rule))
                .collect()
        })
        .unwrap_or_default();
    let remove_prefixes: Vec<String> = overlay
        .get(yaml_key("rules_remove_prefixes"))
        .and_then(|v| v.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|v| v.as_str().map(normalize_rule))
                .collect()
        })
        .unwrap_or_default();

    rules.retain(|r| {
        if remove_set.contains(r) {
            return false;
        }
        !remove_prefixes
            .iter()
            .any(|p| r == p || r.starts_with(&format!("{p},")))
    });

    let preserve_targets: HashSet<String> = overlay
        .get(yaml_key("preserve_rule_targets"))
        .and_then(|v| v.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let proxy_target = overlay
        .get(yaml_key("rules_proxy_target"))
        .and_then(|v| v.as_str())
        .unwrap_or("GFW-Gate");
    if overlay
        .get(yaml_key("rules_proxy_to_airport"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        for r in &mut rules {
            if let Some(target) = parse_rule_target(r) {
                if target == "Proxy" && !preserve_targets.contains(&target) {
                    *r = set_rule_target(r, proxy_target);
                }
            }
        }
    }

    let prepend_rules: Vec<String> = overlay
        .get(yaml_key("rules_prepend"))
        .and_then(|v| v.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|v| v.as_str().map(normalize_rule))
                .collect()
        })
        .unwrap_or_default();
    let prepend_ids: HashSet<String> = prepend_rules.iter().map(|r| rule_identity(r)).collect();
    rules.retain(|r| !prepend_ids.contains(&rule_identity(r)));

    let mut rule_ids: HashSet<String> = rules.iter().map(|r| rule_identity(r)).collect();
    if let Some(add_rules) = overlay
        .get(yaml_key("rules_add"))
        .and_then(|v| v.as_sequence())
    {
        for item in add_rules {
            if let Some(s) = item.as_str() {
                let norm = normalize_rule(s);
                let id = rule_identity(&norm);
                if rule_ids.insert(id) {
                    rules.push(norm);
                }
            }
        }
    }

    let insert_at = overlay
        .get(yaml_key("rules_insert_after"))
        .and_then(|v| v.as_str())
        .map(normalize_rule)
        .and_then(|anchor| rules.iter().position(|r| r == &anchor).map(|i| i + 1))
        .unwrap_or(0);
    for (idx, r) in prepend_rules.into_iter().enumerate() {
        rules.insert(insert_at + idx, r);
    }

    let match_rule = overlay
        .get(yaml_key("match_rule"))
        .and_then(|v| v.as_str())
        .map(normalize_rule)
        .unwrap_or_else(|| "MATCH,Final".to_owned());
    rules.retain(|r| !r.starts_with("MATCH,"));
    rules.push(match_rule);

    merged.insert(
        yaml_key("rules"),
        YamlValue::Sequence(rules.into_iter().map(YamlValue::String).collect()),
    );
    merged
}

fn validate_clash_output_filename(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('.')
        || trimmed.starts_with('/')
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        return Err(format!("Unsafe Clash output filename: {raw}"));
    }
    if !(trimmed.ends_with(".yaml") || trimmed.ends_with(".yml")) {
        return Err(format!("Clash output must be a .yaml or .yml file: {raw}"));
    }
    let mut comps = Path::new(trimmed).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(trimmed.to_owned()),
        _ => Err(format!("Unsafe Clash output filename: {raw}")),
    }
}

fn resolve_clash_dir_for_home(home: &Path, raw: Option<&str>) -> Result<PathBuf, String> {
    match raw {
        Some(s) if !s.trim().is_empty() => resolve_isolated_home(home, s),
        _ => Ok(home.join(".config/clash")),
    }
}

fn sha256_text(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn inspect_clash_overlay_for_dir(clash_dir: &Path) -> ClashOverlayStatus {
    let dir_str = clash_dir.to_string_lossy().into_owned();
    if !clash_dir.exists() {
        return ClashOverlayStatus {
            clash_dir: dir_str,
            status: "missing_files".to_owned(),
            output_file: None,
            rule_count: None,
            message: "Clash directory not found".to_owned(),
        };
    }

    let custom_dir = clash_dir.join("custom");
    if let Ok(meta) = fs::symlink_metadata(&custom_dir) {
        if meta.file_type().is_symlink() && !custom_dir.exists() {
            return ClashOverlayStatus {
                clash_dir: dir_str,
                status: "broken_symlink".to_owned(),
                output_file: None,
                rule_count: None,
                message: format!("Dangling symlink at {}", custom_dir.display()),
            };
        }
    }

    let overlay_path = custom_dir.join("overlay.yaml");
    if let Ok(meta) = fs::symlink_metadata(&overlay_path) {
        if meta.file_type().is_symlink() && !overlay_path.exists() {
            return ClashOverlayStatus {
                clash_dir: dir_str,
                status: "broken_symlink".to_owned(),
                output_file: None,
                rule_count: None,
                message: format!("Dangling symlink at {}", overlay_path.display()),
            };
        }
    }

    if !overlay_path.is_file() {
        return ClashOverlayStatus {
            clash_dir: dir_str,
            status: "missing_files".to_owned(),
            output_file: None,
            rule_count: None,
            message: format!("Missing {}", overlay_path.display()),
        };
    }

    let sub_path = clash_dir.join("subscription/raw.yaml");
    if !sub_path.is_file() {
        return ClashOverlayStatus {
            clash_dir: dir_str,
            status: "missing_files".to_owned(),
            output_file: None,
            rule_count: None,
            message: format!("Missing {}", sub_path.display()),
        };
    }

    let Ok(mut overlay) = load_yaml_mapping(&overlay_path) else {
        return ClashOverlayStatus {
            clash_dir: dir_str,
            status: "missing_files".to_owned(),
            output_file: None,
            rule_count: None,
            message: "Invalid overlay.yaml".to_owned(),
        };
    };
    if apply_edge_trojan_passwords(&mut overlay, clash_dir).is_err() {
        return ClashOverlayStatus {
            clash_dir: dir_str,
            status: "missing_files".to_owned(),
            output_file: None,
            rule_count: None,
            message: "Invalid edge-trojan.local.yaml".to_owned(),
        };
    }
    let Ok(subscription) = load_yaml_mapping(&sub_path) else {
        return ClashOverlayStatus {
            clash_dir: dir_str,
            status: "missing_files".to_owned(),
            output_file: None,
            rule_count: None,
            message: "Invalid subscription/raw.yaml".to_owned(),
        };
    };

    let raw_output_name = overlay
        .get(yaml_key("output"))
        .and_then(|v| v.as_str())
        .unwrap_or(DEFAULT_CLASH_OUTPUT);
    let Ok(output_name) = validate_clash_output_filename(raw_output_name) else {
        return ClashOverlayStatus {
            clash_dir: dir_str,
            status: "missing_files".to_owned(),
            output_file: None,
            rule_count: None,
            message: format!("Unsafe output filename in overlay.yaml: {raw_output_name}"),
        };
    };
    let merged = merge_clash_mappings(&subscription, &overlay);
    let rule_count = merged
        .get(yaml_key("rules"))
        .and_then(|v| v.as_sequence())
        .map(Vec::len)
        .unwrap_or(0);
    let expected_yaml = serde_yaml::to_string(&merged).unwrap_or_default();
    let out_path = clash_dir.join(&output_name);
    if fs::symlink_metadata(&out_path).is_ok_and(|m| m.file_type().is_symlink()) {
        return ClashOverlayStatus {
            clash_dir: dir_str,
            status: "broken_symlink".to_owned(),
            output_file: Some(output_name),
            rule_count: Some(rule_count),
            message: format!("Refusing symlink output target at {}", out_path.display()),
        };
    }

    let (status, message) = if !out_path.is_file() {
        (
            "drifted",
            format!("Output {output_name} has not been generated yet"),
        )
    } else if fs::read_to_string(&out_path)
        .map(|cur| sha256_text(&cur) == sha256_text(&expected_yaml))
        .unwrap_or(false)
    {
        ("synced", format!("{output_name} matches overlay merge"))
    } else {
        (
            "drifted",
            format!("{output_name} drifted from overlay merge"),
        )
    };

    ClashOverlayStatus {
        clash_dir: dir_str,
        status: status.to_owned(),
        output_file: Some(output_name),
        rule_count: Some(rule_count),
        message,
    }
}

fn defaults_read(domain: &str, key: &str) -> Option<String> {
    let out = Command::new("defaults")
        .args(["read", domain, key])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if val.is_empty() {
        None
    } else {
        Some(val)
    }
}

fn resolve_clash_api(merged: &Mapping) -> (String, String) {
    if let Some(port) = defaults_read("com.west2online.ClashX", "apiPort") {
        if port.chars().all(|c| c.is_ascii_digit()) {
            let secret = defaults_read("com.west2online.ClashX", "api-secret").unwrap_or_default();
            return (format!("127.0.0.1:{port}"), secret);
        }
    }
    let controller = merged
        .get(yaml_key("external-controller"))
        .and_then(|v| v.as_str())
        .unwrap_or("127.0.0.1:9090")
        .to_owned();
    let secret = merged
        .get(yaml_key("secret"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    (controller, secret)
}

fn apply_clash_overlay_for_dir(
    clash_dir: &Path,
    bootstrap: bool,
) -> Result<(PathBuf, usize, String, String), String> {
    let overlay_path = clash_dir.join("custom/overlay.yaml");
    if !overlay_path.is_file() {
        return Err(format!("Missing overlay file: {}", overlay_path.display()));
    }
    let sub_path = clash_dir.join("subscription/raw.yaml");
    if !sub_path.is_file() {
        let fallback = clash_dir.join(DEFAULT_CLASH_FALLBACK);
        if bootstrap && fallback.is_file() {
            if let Some(parent) = sub_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
            }
            fs::copy(&fallback, &sub_path)
                .map_err(|e| format!("Failed to bootstrap subscription: {e}"))?;
        } else {
            return Err(format!("Missing subscription file: {}", sub_path.display()));
        }
    }

    let mut overlay = load_yaml_mapping(&overlay_path)?;
    apply_edge_trojan_passwords(&mut overlay, clash_dir)?;
    let subscription = load_yaml_mapping(&sub_path)?;
    let raw_output_name = overlay
        .get(yaml_key("output"))
        .and_then(|v| v.as_str())
        .unwrap_or(DEFAULT_CLASH_OUTPUT);
    let output_name = validate_clash_output_filename(raw_output_name)?;
    let merged = merge_clash_mappings(&subscription, &overlay);
    let rule_count = merged
        .get(yaml_key("rules"))
        .and_then(|v| v.as_sequence())
        .map(Vec::len)
        .unwrap_or(0);
    let yaml_text = serde_yaml::to_string(&merged)
        .map_err(|e| format!("Failed to serialize merged YAML: {e}"))?;
    let out_path = clash_dir.join(&output_name);
    if fs::symlink_metadata(&out_path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!(
            "Refusing to overwrite symlink Clash output at {}",
            out_path.display()
        ));
    }
    write_private_atomic(&out_path, yaml_text.as_bytes())?;
    let (controller, secret) = resolve_clash_api(&merged);
    Ok((out_path, rule_count, controller, secret))
}

pub async fn apply_clash_overlay(
    bootstrap: bool,
    reload: bool,
) -> Result<ClashOverlayApplyResult, String> {
    let home = resolve_home()?;
    let store = load_store_for_home(&home)?;
    let clash_dir = resolve_clash_dir_for_home(&home, store.clash_dir.as_deref())?;
    let (out_path, rule_count, controller, secret) =
        apply_clash_overlay_for_dir(&clash_dir, bootstrap)?;

    if !reload {
        return Ok(ClashOverlayApplyResult {
            output_path: out_path.to_string_lossy().into_owned(),
            rule_count,
            reloaded: false,
            reload_message: "Merged without reload".to_owned(),
        });
    }

    let url = format!("http://{controller}/configs?force=true");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| format!("Failed to build Clash reload HTTP client: {e}"))?;
    let mut req = client
        .put(&url)
        .json(&serde_json::json!({ "path": out_path.to_string_lossy() }));
    if !secret.is_empty() {
        req = req.bearer_auth(secret);
    }

    match req.send().await {
        Ok(resp) if resp.status().is_success() => Ok(ClashOverlayApplyResult {
            output_path: out_path.to_string_lossy().into_owned(),
            rule_count,
            reloaded: true,
            reload_message: format!("HTTP {} via {controller}", resp.status().as_u16()),
        }),
        Ok(resp) => Ok(ClashOverlayApplyResult {
            output_path: out_path.to_string_lossy().into_owned(),
            rule_count,
            reloaded: false,
            reload_message: format!("Clash reload returned HTTP {}", resp.status().as_u16()),
        }),
        Err(e) => Ok(ClashOverlayApplyResult {
            output_path: out_path.to_string_lossy().into_owned(),
            rule_count,
            reloaded: false,
            reload_message: format!("Clash reload skipped ({e}) via {controller}"),
        }),
    }
}

// ---------------------------------------------------------------------------
// Snapshot
// ---------------------------------------------------------------------------

pub fn get_snapshot() -> Result<NetworkGovernanceSnapshot, String> {
    let home = resolve_home()?;
    get_snapshot_for_paths(
        &home,
        Path::new(LULU_RULES_PLIST_PATH),
        Path::new(LULU_PREFS_PLIST_PATH),
        true,
    )
}

fn get_snapshot_for_paths(
    home: &Path,
    lulu_plist: &Path,
    lulu_prefs_plist: &Path,
    require_ext_process: bool,
) -> Result<NetworkGovernanceSnapshot, String> {
    let store = load_store_for_home(home)?;
    let lulu_installed = lulu_plist.exists() || Path::new("/Applications/LuLu.app").exists();
    let decoded_lulu = decode_lulu_rules_plist(lulu_plist).ok();
    let runtime_ok = check_lulu_runtime_active(lulu_prefs_plist, require_ext_process).is_ok();
    let active_lulu = if runtime_ok {
        decoded_lulu.as_ref()
    } else {
        None
    };
    let lulu_readable = active_lulu.is_some();

    let pids = tunnel_pids().lock().map(|m| m.clone()).unwrap_or_default();

    let profiles = store
        .profiles
        .into_iter()
        .map(|profile| {
            let port_listening = is_port_listening(&profile.proxy_host, profile.proxy_port);
            let tunnel_pid = pids.get(&profile.id).copied();
            let targets = profile
                .targets
                .iter()
                .map(|target| {
                    let binary_exists = Path::new(&target.binary_path).is_file();
                    let process_running = is_process_running(&target.process_name);
                    let (lulu_isolated, components) = audit_target_lulu(
                        active_lulu,
                        target,
                        &profile.proxy_host,
                        profile.proxy_port,
                    );
                    EgressTargetStatus {
                        config: target.clone(),
                        binary_exists,
                        process_running,
                        lulu_isolated,
                        components,
                    }
                })
                .collect();
            EgressProfileStatus {
                profile,
                port_listening,
                tunnel_pid,
                targets,
            }
        })
        .collect();

    let clash_dir = resolve_clash_dir_for_home(home, store.clash_dir.as_deref())?;
    let clash_overlay = inspect_clash_overlay_for_dir(&clash_dir);

    Ok(NetworkGovernanceSnapshot {
        lulu_installed,
        lulu_readable,
        profiles,
        clash_overlay,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestLuluRule<'a> = (&'a str, i64, &'a str, &'a str, bool);

    fn build_nskeyed_lulu_plist(path: &Path, groups: Vec<(&str, Vec<TestLuluRule<'_>>)>) {
        let mut objects: Vec<plist::Value> = vec![plist::Value::String("$null".to_owned())];

        let mut group_keys = Vec::new();
        let mut group_vals = Vec::new();

        for (group_key, rules) in groups {
            let gk_uid = plist::Value::Uid(plist::Uid::new(objects.len() as u64));
            objects.push(plist::Value::String(group_key.to_owned()));
            group_keys.push(gk_uid);

            let mut rule_uids = Vec::new();
            for (bin_path, action, addr, port, disabled) in rules {
                let mut r_dict = plist::Dictionary::new();
                let p_uid = plist::Value::Uid(plist::Uid::new(objects.len() as u64));
                objects.push(plist::Value::String(bin_path.to_owned()));
                let a_uid = plist::Value::Uid(plist::Uid::new(objects.len() as u64));
                objects.push(plist::Value::String(addr.to_owned()));
                let pt_uid = plist::Value::Uid(plist::Uid::new(objects.len() as u64));
                objects.push(plist::Value::String(port.to_owned()));

                r_dict.insert("path".to_owned(), p_uid);
                r_dict.insert(
                    "action".to_owned(),
                    plist::Value::Integer(plist::Integer::from(action)),
                );
                r_dict.insert("endpointAddr".to_owned(), a_uid);
                r_dict.insert("endpointPort".to_owned(), pt_uid);
                if disabled {
                    r_dict.insert("isDisabled".to_owned(), plist::Value::Boolean(true));
                } else {
                    r_dict.insert(
                        "isDisabled".to_owned(),
                        plist::Value::String("$null".to_owned()),
                    );
                }
                let r_uid = plist::Value::Uid(plist::Uid::new(objects.len() as u64));
                objects.push(plist::Value::Dictionary(r_dict));
                rule_uids.push(r_uid);
            }

            let mut rules_arr_dict = plist::Dictionary::new();
            rules_arr_dict.insert("NS.objects".to_owned(), plist::Value::Array(rule_uids));
            let rules_arr_uid = plist::Value::Uid(plist::Uid::new(objects.len() as u64));
            objects.push(plist::Value::Dictionary(rules_arr_dict));

            let mut g_dict = plist::Dictionary::new();
            g_dict.insert("rules".to_owned(), rules_arr_uid);
            let g_uid = plist::Value::Uid(plist::Uid::new(objects.len() as u64));
            objects.push(plist::Value::Dictionary(g_dict));
            group_vals.push(g_uid);
        }

        let mut root_dict = plist::Dictionary::new();
        root_dict.insert("NS.keys".to_owned(), plist::Value::Array(group_keys));
        root_dict.insert("NS.objects".to_owned(), plist::Value::Array(group_vals));
        let root_uid = plist::Value::Uid(plist::Uid::new(objects.len() as u64));
        objects.push(plist::Value::Dictionary(root_dict));

        let mut top = plist::Dictionary::new();
        top.insert("root".to_owned(), root_uid);

        let mut plist_root = plist::Dictionary::new();
        plist_root.insert("$objects".to_owned(), plist::Value::Array(objects));
        plist_root.insert("$top".to_owned(), plist::Value::Dictionary(top));

        plist::Value::Dictionary(plist_root)
            .to_file_binary(path)
            .unwrap();
    }

    #[test]
    fn audits_all_antigravity_and_chatgpt_lulu_components_strictly() {
        let tmp = tempfile::tempdir().unwrap();
        let plist_path = tmp.path().join("rules.plist");

        fn isolated_rules(bin: &str) -> Vec<(&str, i64, &str, &str, bool)> {
            vec![
                (bin, 1, "127.0.0.1", "1171", false),
                (bin, 0, "*", "*", false),
            ]
        }

        // Build complete isolated rules for all 3 Antigravity + 5 ChatGPT components
        build_nskeyed_lulu_plist(
            &plist_path,
            vec![
                (
                    "com.google.antigravity:Team",
                    isolated_rules("/Applications/Antigravity.app/Contents/MacOS/Antigravity"),
                ),
                (
                    "com.google.antigravity.helper:Team",
                    isolated_rules(
                        "/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper",
                    ),
                ),
                (
                    "language_server:Team",
                    isolated_rules(
                        "/Applications/Antigravity.app/Contents/Resources/bin/language_server",
                    ),
                ),
                (
                    "com.openai.codex:Team",
                    isolated_rules("/Applications/ChatGPT.app"),
                ),
                (
                    "com.openai.codex.helper:Team",
                    isolated_rules(
                        "/Applications/ChatGPT.app/Contents/Frameworks/Codex Framework.framework/Helpers/Codex (Aperitif).app",
                    ),
                ),
                (
                    "codex:Team",
                    isolated_rules(
                        "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
                    ),
                ),
                (
                    "node_repl:Team",
                    isolated_rules(
                        "/Applications/ChatGPT.app/Contents/Resources/cua_node/bin/node_repl",
                    ),
                ),
                (
                    "com.openai.sky.dive:Team",
                    isolated_rules("/tmp/codex/skydive/Skydive.app/Contents/MacOS/Skydive"),
                ),
            ],
        );

        let groups = decode_lulu_rules_plist(&plist_path).unwrap();
        let ag_target = EgressTargetConfig {
            id: "antigravity".to_owned(),
            name: "Antigravity".to_owned(),
            kind: "antigravity".to_owned(),
            binary_path: "/bin/sh".to_owned(),
            process_name: "nonexistent-proc".to_owned(),
            isolated_home: None,
            disable_quic: false,
            strip_api_env: false,
            lulu_components: default_antigravity_components(),
        };
        let cg_target = EgressTargetConfig {
            id: "chatgpt".to_owned(),
            name: "ChatGPT".to_owned(),
            kind: "chatgpt".to_owned(),
            binary_path: "/bin/sh".to_owned(),
            process_name: "nonexistent-proc".to_owned(),
            isolated_home: None,
            disable_quic: true,
            strip_api_env: true,
            lulu_components: default_chatgpt_components(),
        };

        let (ag_ok, ag_audits) = audit_target_lulu(Some(&groups), &ag_target, "127.0.0.1", 1171);
        assert!(ag_ok);
        assert_eq!(ag_audits.len(), 3);
        assert!(ag_audits.iter().all(|c| c.status == "isolated"));

        let (cg_ok, cg_audits) = audit_target_lulu(Some(&groups), &cg_target, "127.0.0.1", 1171);
        assert!(cg_ok);
        assert_eq!(cg_audits.len(), 5);
        assert!(cg_audits.iter().all(|c| c.status == "isolated"));

        // Now leak language_server (*:* allow) & miss Skydive wildcard block -> both must FAIL
        build_nskeyed_lulu_plist(
            &plist_path,
            vec![
                (
                    "com.google.antigravity:Team",
                    isolated_rules("/Applications/Antigravity.app/Contents/MacOS/Antigravity"),
                ),
                (
                    "com.google.antigravity.helper:Team",
                    isolated_rules("Antigravity Helper"),
                ),
                (
                    "language_server:Team",
                    vec![
                        (
                            "/Applications/Antigravity.app/Contents/Resources/bin/language_server",
                            1,
                            "*",
                            "*",
                            false,
                        ),
                        (
                            "/Applications/Antigravity.app/Contents/Resources/bin/language_server",
                            0,
                            "*",
                            "*",
                            false,
                        ),
                    ],
                ),
                (
                    "com.openai.sky.dive:Team",
                    vec![(
                        "/tmp/Skydive.app/Contents/MacOS/Skydive",
                        1,
                        "127.0.0.1",
                        "1171",
                        false,
                    )],
                ),
            ],
        );
        let bad_groups = decode_lulu_rules_plist(&plist_path).unwrap();
        let (ag_ok2, ag_audits2) =
            audit_target_lulu(Some(&bad_groups), &ag_target, "127.0.0.1", 1171);
        assert!(!ag_ok2);
        assert_eq!(ag_audits2[2].status, "leaking_allow");

        let (cg_ok2, cg_audits2) =
            audit_target_lulu(Some(&bad_groups), &cg_target, "127.0.0.1", 1171);
        assert!(!cg_ok2);
        assert_eq!(cg_audits2[4].status, "missing_wildcard_block");

        // Fail-closed launcher must reject unisolated target
        let home = tempfile::tempdir().unwrap();
        let profile = EgressProfile {
            id: "or4".to_owned(),
            name: "OR4".to_owned(),
            proxy_host: "127.0.0.1".to_owned(),
            proxy_port: 1171,
            expected_ip: "198.51.100.10".to_owned(),
            require_lulu_isolation: true,
            lightsail: None,
            targets: vec![ag_target.clone()],
        };
        let err = prepare_target_launch(
            home.path(),
            &profile,
            &ag_target,
            &plist_path,
            &tmp.path().join("missing-prefs.plist"),
            false,
        )
        .err()
        .unwrap();
        assert!(err.contains("language_server"));
    }

    #[test]
    fn rejects_cross_component_false_positive_disabled_lulu_and_unsafe_clash_output() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let plist_path = tmp.path().join("rules.plist");
        let prefs_path = tmp.path().join("preferences.plist");

        // 1. Sub-CLI codex rule exists under /Applications/ChatGPT.app/..., but main ChatGPT.app rule
        // (com.openai.codex:) is missing -> chatgpt-app MUST fail with rule_not_found (no false positive).
        build_nskeyed_lulu_plist(
            &plist_path,
            vec![(
                "codex:Team",
                vec![
                    (
                        "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
                        1,
                        "127.0.0.1",
                        "1171",
                        false,
                    ),
                    (
                        "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
                        0,
                        "*",
                        "*",
                        false,
                    ),
                ],
            )],
        );
        let groups = decode_lulu_rules_plist(&plist_path).unwrap();
        let cg_target = EgressTargetConfig {
            id: "chatgpt".to_owned(),
            name: "ChatGPT".to_owned(),
            kind: "chatgpt".to_owned(),
            binary_path: "/bin/sh".to_owned(),
            process_name: "nonexistent-proc".to_owned(),
            isolated_home: None,
            disable_quic: true,
            strip_api_env: true,
            lulu_components: default_chatgpt_components(),
        };
        let (cg_ok, cg_audits) = audit_target_lulu(Some(&groups), &cg_target, "127.0.0.1", 1171);
        assert!(!cg_ok);
        assert_eq!(cg_audits[0].id, "chatgpt-app");
        assert_eq!(cg_audits[0].status, "rule_not_found");
        assert_eq!(cg_audits[2].id, "chatgpt-codex-cli");
        assert_eq!(cg_audits[2].status, "isolated");

        // 2. LuLu preferences.plist with disabled = true must fail launch & mark snapshot unreadable
        let mut prefs = plist::Dictionary::new();
        prefs.insert("disabled".to_owned(), plist::Value::Boolean(true));
        plist::Value::Dictionary(prefs)
            .to_file_binary(&prefs_path)
            .unwrap();

        let profile = EgressProfile {
            id: "or4".to_owned(),
            name: "OR4".to_owned(),
            proxy_host: "127.0.0.1".to_owned(),
            proxy_port: 1171,
            expected_ip: "198.51.100.10".to_owned(),
            require_lulu_isolation: true,
            lightsail: None,
            targets: vec![cg_target.clone()],
        };
        save_store_for_home(
            home.path(),
            &NetworkGovernanceStore {
                version: STORE_VERSION,
                profiles: vec![profile.clone()],
                clash_dir: None,
            },
        )
        .unwrap();

        let launch_err = prepare_target_launch(
            home.path(),
            &profile,
            &cg_target,
            &plist_path,
            &prefs_path,
            false,
        )
        .err()
        .unwrap();
        assert!(launch_err.contains("disabled"));

        let snap = get_snapshot_for_paths(home.path(), &plist_path, &prefs_path, false).unwrap();
        assert!(!snap.lulu_readable);
        assert!(!snap.profiles[0].targets[0].lulu_isolated);

        // 3. Unsafe Clash overlay output path traversal must be rejected
        let clash_dir = home.path().join(".config/clash");
        fs::create_dir_all(clash_dir.join("subscription")).unwrap();
        fs::create_dir_all(clash_dir.join("custom")).unwrap();
        fs::write(
            clash_dir.join("subscription/raw.yaml"),
            "rules:\n  - MATCH,Proxy\n",
        )
        .unwrap();
        fs::write(
            clash_dir.join("custom/overlay.yaml"),
            "output: ../../.zshrc\n",
        )
        .unwrap();
        let clash_err = apply_clash_overlay_for_dir(&clash_dir, false)
            .err()
            .unwrap();
        assert!(clash_err.contains("Unsafe Clash output filename"));
    }

    #[test]
    fn launches_app_bundles_via_launch_services_with_env_and_args() {
        let home = tempfile::tempdir().unwrap();
        let iso = home.path().join("iso");
        fs::create_dir_all(&iso).unwrap();
        fs::write(iso.join("config.toml"), "").unwrap();
        let bundle = home.path().join("Fake.app");
        let bin = bundle.join("Contents/MacOS/Fake");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, b"#!/bin/sh\n").unwrap();

        let target = EgressTargetConfig {
            id: "chatgpt".to_owned(),
            name: "ChatGPT".to_owned(),
            kind: "chatgpt".to_owned(),
            binary_path: bin.to_string_lossy().into_owned(),
            process_name: "nonexistent-proc".to_owned(),
            isolated_home: Some("iso".to_owned()),
            disable_quic: true,
            strip_api_env: true,
            lulu_components: Vec::new(),
        };
        let profile = EgressProfile {
            id: "or4".to_owned(),
            name: "OR4".to_owned(),
            proxy_host: "127.0.0.1".to_owned(),
            proxy_port: 1171,
            expected_ip: "198.51.100.10".to_owned(),
            require_lulu_isolation: false,
            lightsail: None,
            targets: vec![target.clone()],
        };

        let prepared = prepare_target_launch(
            home.path(),
            &profile,
            &target,
            Path::new("/nonexistent/rules.plist"),
            Path::new("/nonexistent/prefs.plist"),
            false,
        )
        .unwrap();
        assert!(prepared.via_launch_services);
        assert_eq!(prepared.resolved_iso.as_deref(), Some(iso.as_path()));
        assert_eq!(prepared.command.get_program(), "/usr/bin/open");

        let args: Vec<String> = prepared
            .command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(&args[0..3], ["-n", "-a", bundle.to_string_lossy().as_ref()]);
        let has_env = |kv: &str| args.windows(2).any(|w| w[0] == "--env" && w[1] == kv);
        assert!(has_env("HTTP_PROXY=socks5://127.0.0.1:1171"));
        assert!(has_env("NO_PROXY=localhost,127.0.0.1,::1"));
        assert!(has_env(&format!("CODEX_HOME={}", iso.display())));

        let args_pos = args.iter().position(|a| a == "--args").unwrap();
        let app_args = &args[args_pos + 1..];
        assert!(app_args.contains(&"--proxy-server=socks5://127.0.0.1:1171".to_owned()));
        assert!(app_args.contains(&"--disable-quic".to_owned()));
        assert!(app_args.contains(&format!(
            "--user-data-dir={}",
            iso.join("browser").display()
        )));
    }

    #[test]
    fn non_bundle_binaries_still_spawn_directly() {
        assert_eq!(app_bundle_for_binary("/bin/sh"), None);
        assert_eq!(
            app_bundle_for_binary("/Applications/ChatGPT.app/Contents/MacOS/ChatGPT"),
            Some(PathBuf::from("/Applications/ChatGPT.app"))
        );
    }

    #[test]
    fn auto_seeds_from_local_or4_scripts_without_hardcoding_ips() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("bin")).unwrap();
        fs::write(
            home.path().join("bin/antigravity-or4"),
            "#!/bin/zsh\nproxy=socks5://127.0.0.1:1171\nif [[ $ip != 198.51.100.10 ]]; then\n  exit 1\nfi\n",
        )
        .unwrap();
        fs::write(
            home.path().join("bin/chatgpt-or4"),
            "#!/bin/zsh\nproxy=socks5://127.0.0.1:1171\ndesktop_home=\"$HOME/.config/chatgpt0/codex\"\n",
        )
        .unwrap();

        let store = load_store_for_home(home.path()).unwrap();
        assert_eq!(store.profiles.len(), 1);
        let p = &store.profiles[0];
        assert_eq!(p.id, "or4");
        assert_eq!(p.proxy_host, "127.0.0.1");
        assert_eq!(p.proxy_port, 1171);
        assert_eq!(p.expected_ip, "198.51.100.10");
        assert_eq!(p.targets.len(), 2);
        assert_eq!(p.targets[0].lulu_components.len(), 3);
        assert_eq!(p.targets[1].lulu_components.len(), 5);
        assert_eq!(
            p.targets[1].isolated_home.as_deref(),
            Some(".config/chatgpt0/codex")
        );
        assert!(home.path().join(STORE_REL_PATH).is_file());
    }

    #[test]
    fn clash_overlay_merges_detects_drift_and_broken_symlinks() {
        let home = tempfile::tempdir().unwrap();
        let clash_dir = home.path().join(".config/clash");
        fs::create_dir_all(clash_dir.join("subscription")).unwrap();
        fs::create_dir_all(clash_dir.join("custom")).unwrap();

        fs::write(
            clash_dir.join("subscription/raw.yaml"),
            "proxies:\n  - name: NodeA\n    type: ss\nproxy-groups:\n  - name: Proxy\n    type: select\n    proxies:\n      - NodeA\nrules:\n  - DOMAIN-SUFFIX,example.com,Proxy\n  - MATCH,Proxy\n",
        )
        .unwrap();
        fs::write(
            clash_dir.join("custom/overlay.yaml"),
            "output: merged.yaml\nrules_proxy_to_airport: true\nrules_proxy_target: GFW-Gate\nrules_add:\n  - DOMAIN-SUFFIX,openai.com,Cursor\nmatch_rule: MATCH,Final\n",
        )
        .unwrap();

        let status1 = inspect_clash_overlay_for_dir(&clash_dir);
        assert_eq!(status1.status, "drifted");
        assert_eq!(status1.output_file.as_deref(), Some("merged.yaml"));

        let (out_path, rule_count, _, _) = apply_clash_overlay_for_dir(&clash_dir, false).unwrap();
        assert_eq!(rule_count, 3);
        let merged_text = fs::read_to_string(&out_path).unwrap();
        assert!(merged_text.contains("GFW-Gate"));
        assert!(merged_text.contains("MATCH,Final"));

        let status2 = inspect_clash_overlay_for_dir(&clash_dir);
        assert_eq!(status2.status, "synced");

        #[cfg(unix)]
        {
            fs::remove_dir_all(clash_dir.join("custom")).unwrap();
            std::os::unix::fs::symlink("/nonexistent/custom", clash_dir.join("custom")).unwrap();
            let status3 = inspect_clash_overlay_for_dir(&clash_dir);
            assert_eq!(status3.status, "broken_symlink");
        }
    }
}
