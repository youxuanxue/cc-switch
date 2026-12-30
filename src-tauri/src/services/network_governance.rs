//! Native fixed-egress network governance, LuLu firewall isolation audit,
//! fail-closed app launcher, Lightsail SOCKS5 tunnel control, and Clash overlay
//! merge/reload (replaces `egress-launcher`, `lightsail-socks`, and `clash-overlay`).

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Sequence, Value as YamlValue};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const STORE_REL_PATH: &str = ".cc-switch/network-governance.json";
const STORE_VERSION: u32 = 1;
const LULU_RULES_PLIST_PATH: &str = "/Library/Objective-See/LuLu/rules.plist";
const LULU_PREFS_PLIST_PATH: &str = "/Library/Objective-See/LuLu/preferences.plist";
const CHROME_MANAGED_PLIST_PATH: &str = "/Library/Managed Preferences/com.google.Chrome.plist";
const CHROME_BINARY_PATH: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const CHROME_PROCESS_NAME: &str = "Google Chrome";
const PAC_DATA_URL_PREFIX: &str = "data:application/x-ns-proxy-autoconfig;base64,";
const DEFAULT_FALLBACK_PROXY: &str = "PROXY 127.0.0.1:7890; DIRECT";
const DEFAULT_CLASH_OUTPUT: &str = "shadowsocks_2001286-merged.yaml";
const DEFAULT_CLASH_SUBSCRIPTION: &str = "shadowsocks_2001286.yaml";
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
    #[serde(default)]
    browser_split_routing: Option<BrowserSplitRoutingConfig>,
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
pub struct BrowserSplitRoutingConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub egress_profile_id: String,
    #[serde(default = "default_egress_pac_directive")]
    pub egress_pac_directive: String,
    #[serde(default = "default_fallback_proxy")]
    pub fallback_proxy: String,
    #[serde(default = "default_true")]
    pub bypass_local: bool,
    #[serde(default = "default_google_split_domains")]
    pub domains: Vec<String>,
    #[serde(default)]
    pub sync_to_clash_overlay: bool,
    #[serde(default)]
    pub clash_policy_group: Option<String>,
}

impl Default for BrowserSplitRoutingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            egress_profile_id: String::new(),
            egress_pac_directive: default_egress_pac_directive(),
            fallback_proxy: default_fallback_proxy(),
            bypass_local: true,
            domains: default_google_split_domains(),
            sync_to_clash_overlay: false,
            clash_policy_group: None,
        }
    }
}

fn default_egress_pac_directive() -> String {
    "PROXY".to_owned()
}

fn default_fallback_proxy() -> String {
    DEFAULT_FALLBACK_PROXY.to_owned()
}

pub fn default_google_split_domains() -> Vec<String> {
    [
        "google.com",
        "googleapis.com",
        "gstatic.com",
        "googleusercontent.com",
        "googlevideo.com",
        "ggpht.com",
        "gvt1.com",
        "gvt2.com",
        "g.co",
        "goo.gl",
        "youtu.be",
        "youtube.com",
        "ytimg.com",
        "gmail.com",
        "googlemail.com",
        "recaptcha.net",
        "withgoogle.com",
        "deepmind.com",
        "deepmind.google",
        "ai.google.dev",
        "google.dev",
        "pki.goog",
        "goog",
        "google",
        "chromium.org",
        "android.com",
        "firebaseapp.com",
        "appspot.com",
        "gcr.io",
        "pkg.dev",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSplitRoutingStatus {
    pub config: BrowserSplitRoutingConfig,
    pub default_domains: Vec<String>,
    pub status: String,
    pub managed_plist_path: String,
    pub expected_pac_sha256: Option<String>,
    pub applied_pac_sha256: Option<String>,
    pub domain_count: usize,
    pub chrome_running: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSplitRoutingApplyResult {
    pub status: BrowserSplitRoutingStatus,
    pub domain_count: usize,
    pub pac_sha256: String,
    pub chrome_running: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSplitRoutingLaunchResult {
    pub pid: u32,
    pub observed_ip: String,
    pub domain_count: usize,
    pub pac_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSplitRoutingVerifyResult {
    pub status: BrowserSplitRoutingStatus,
    pub egress_ip: Option<String>,
    pub egress_expected_ip: Option<String>,
    pub egress_matched: bool,
    pub fallback_reachable: Option<bool>,
    pub policy_matches_expected: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NetworkGovernanceSnapshot {
    pub lulu_installed: bool,
    pub lulu_readable: bool,
    pub profiles: Vec<EgressProfileStatus>,
    pub clash_overlay: ClashOverlayStatus,
    pub browser_split_routing: BrowserSplitRoutingStatus,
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
        // Skydive is launched via macOS LaunchServices without inherited proxy env and uses WebRTC (443/3478);
        // route its traffic via process-based proxy / TUN routing instead of LuLu wildcard blocking (which causes SIGPIPE).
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
        browser_split_routing: None,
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

fn resolve_egress_probe_proxy_url(
    directive: &str,
    host: &str,
    port: u16,
) -> Result<(&'static str, String), String> {
    let normalized = validate_egress_pac_directive(directive)?;
    let (scheme, label) = match normalized.as_str() {
        "PROXY" => ("http", "HTTP CONNECT (PROXY)"),
        "SOCKS5" => ("socks5h", "SOCKS5"),
        _ => unreachable!("validated above"),
    };
    Ok((label, format!("{scheme}://{host}:{port}")))
}

async fn verify_egress_ip_for_directive_with_url(
    profile: &EgressProfile,
    directive: &str,
    probe_url: &str,
) -> EgressIpCheckResult {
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

    let (protocol_label, proxy_url) =
        match resolve_egress_probe_proxy_url(directive, &profile.proxy_host, profile.proxy_port) {
            Ok(v) => v,
            Err(e) => {
                return EgressIpCheckResult {
                    profile_id: profile.id.clone(),
                    observed_ip: None,
                    expected_ip: expected,
                    matched: false,
                    error: Some(e),
                };
            }
        };

    let proxy = match reqwest::Proxy::all(&proxy_url) {
        Ok(p) => p,
        Err(e) => {
            return EgressIpCheckResult {
                profile_id: profile.id.clone(),
                observed_ip: None,
                expected_ip: expected,
                matched: false,
                error: Some(format!("Invalid {protocol_label} proxy {proxy_url}: {e}")),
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

    match client.get(probe_url).send().await {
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
                            "Exit IP mismatch via {protocol_label} ({proxy_url}): got {observed}, expected {expected} (no fallback allowed)"
                        ))
                    },
                }
            }
            Err(e) => EgressIpCheckResult {
                profile_id: profile.id.clone(),
                observed_ip: None,
                expected_ip: expected,
                matched: false,
                error: Some(format!(
                    "Failed to read exit IP response via {protocol_label} ({proxy_url}): {e}"
                )),
            },
        },
        Err(e) => EgressIpCheckResult {
            profile_id: profile.id.clone(),
            observed_ip: None,
            expected_ip: expected,
            matched: false,
            error: Some(format!(
                "Egress {protocol_label} proxy unreachable via {proxy_url} (fail-closed, no fallback): {e}"
            )),
        },
    }
}

async fn verify_egress_ip_for_directive(
    profile: &EgressProfile,
    directive: &str,
) -> EgressIpCheckResult {
    verify_egress_ip_for_directive_with_url(profile, directive, IPIFY_URL).await
}

pub async fn verify_egress_ip(profile: &EgressProfile) -> EgressIpCheckResult {
    verify_egress_ip_for_directive(profile, "SOCKS5").await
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

async fn probe_http_proxy_matches_expected_ip(profile: &EgressProfile) -> bool {
    let expected = profile.expected_ip.trim();
    if expected.is_empty() {
        return false;
    }
    let proxy_url = format!("http://{}:{}", profile.proxy_host, profile.proxy_port);
    let Ok(proxy) = reqwest::Proxy::all(&proxy_url) else {
        return false;
    };
    // Call .no_proxy() before .proxy(...) so reqwest never falls back to system/env routes.
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .proxy(proxy)
        .timeout(Duration::from_secs(4))
        .build()
    else {
        return false;
    };
    let Ok(resp) = client.get(IPIFY_URL).send().await else {
        return false;
    };
    let Ok(body) = resp.text().await else {
        return false;
    };
    let observed = body.trim();
    !observed.is_empty() && observed == expected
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

fn resolve_launch_proxy_urls(
    target: &EgressTargetConfig,
    host: &str,
    port: u16,
    http_proxy_supported: bool,
) -> (String, String, String) {
    let chromium_arg_url = format!("socks5://{host}:{port}");
    // Go's language_server resolves DNS remotely on socks5:// and older Go rejects socks5h://.
    // Other clients (e.g., Codex/WebSocket) need socks5h:// to avoid local DNS poisoning.
    let socks_env_scheme = if target.kind == "antigravity" {
        "socks5"
    } else {
        "socks5h"
    };
    let all_env_url = format!("{socks_env_scheme}://{host}:{port}");
    let http_env_url = if http_proxy_supported {
        format!("http://{host}:{port}")
    } else {
        all_env_url.clone()
    };
    (http_env_url, all_env_url, chromium_arg_url)
}

fn apply_launch_proxy_env(
    cmd: &mut Command,
    target: &EgressTargetConfig,
    host: &str,
    port: u16,
    http_proxy_supported: bool,
) {
    let (http_env_url, all_env_url, _) =
        resolve_launch_proxy_urls(target, host, port, http_proxy_supported);
    cmd.env("HTTP_PROXY", &http_env_url)
        .env("HTTPS_PROXY", &http_env_url)
        .env("ALL_PROXY", &all_env_url)
        .env("http_proxy", &http_env_url)
        .env("https_proxy", &http_env_url)
        .env("all_proxy", &all_env_url)
        .env("NO_PROXY", "localhost,127.0.0.1,::1")
        .env("no_proxy", "localhost,127.0.0.1,::1");
}

fn prepare_target_launch(
    home: &Path,
    profile: &EgressProfile,
    target: &EgressTargetConfig,
    lulu_plist: &Path,
    lulu_prefs_plist: &Path,
    require_ext_process: bool,
    http_proxy_supported: bool,
) -> Result<(Command, Option<PathBuf>), String> {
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

    let (_, _, chromium_arg_url) = resolve_launch_proxy_urls(
        target,
        &profile.proxy_host,
        profile.proxy_port,
        http_proxy_supported,
    );
    let mut cmd = Command::new(&target.binary_path);
    apply_launch_proxy_env(
        &mut cmd,
        target,
        &profile.proxy_host,
        profile.proxy_port,
        http_proxy_supported,
    );
    cmd.arg(format!("--proxy-server={chromium_arg_url}"));

    if target.disable_quic {
        cmd.arg("--disable-quic");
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
            cmd.env("CODEX_HOME", &iso);
            cmd.arg(format!("--user-data-dir={}", iso.join("browser").display()));
            resolved_iso = Some(iso);
        }
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    Ok((cmd, resolved_iso))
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
    let (mut cmd, _) = prepare_target_launch(
        &home,
        &profile,
        &target,
        Path::new(LULU_RULES_PLIST_PATH),
        Path::new(LULU_PREFS_PLIST_PATH),
        true,
        false,
    )?;

    // Gate 3: Strict Fail-Closed exit IP match (zero fallback)
    let check = verify_egress_ip(&profile).await;
    if !check.matched {
        return Err(check.error.unwrap_or_else(|| {
            "Egress IP verification failed; launch blocked with no fallback".to_owned()
        }));
    }
    let observed_ip = check.observed_ip.unwrap_or_default();

    if probe_http_proxy_matches_expected_ip(&profile).await {
        apply_launch_proxy_env(
            &mut cmd,
            &target,
            &profile.proxy_host,
            profile.proxy_port,
            true,
        );
    }

    // Gate 4: Isolated detached spawn
    let child = cmd
        .spawn()
        .map_err(|e| format!("Failed to launch {}: {e}", target.name))?;

    Ok(EgressLaunchResult {
        profile_id: profile.id,
        target_id: target.id,
        observed_ip,
        pid: child.id(),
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

fn merge_clash_mappings(
    subscription: &Mapping,
    overlay: &Mapping,
    extra_prepend_rules: &[String],
) -> Mapping {
    let mut merged = subscription.clone();

    // Keep explicitly managed listener settings in the generated config. This
    // is required for LAN clients such as FlClash on a phone. Other top-level
    // subscription settings remain untouched unless handled below.
    for key in ["allow-lan", "bind-address"] {
        if let Some(value) = overlay.get(yaml_key(key)) {
            merged.insert(yaml_key(key), value.clone());
        }
    }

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
        new_groups.push(g);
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

    let mut prepend_rules: Vec<String> = overlay
        .get(yaml_key("rules_prepend"))
        .and_then(|v| v.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|v| v.as_str().map(normalize_rule))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut prepend_ids: HashSet<String> = prepend_rules.iter().map(|r| rule_identity(r)).collect();
    for extra in extra_prepend_rules {
        let norm = normalize_rule(extra);
        if norm.is_empty() {
            continue;
        }
        let id = rule_identity(&norm);
        if prepend_ids.insert(id) {
            prepend_rules.push(norm);
        }
    }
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

    if let Some(match_rule) = overlay
        .get(yaml_key("match_rule"))
        .and_then(|v| v.as_str())
        .map(normalize_rule)
    {
        rules.retain(|r| !r.starts_with("MATCH,"));
        rules.push(match_rule);
    }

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

fn inspect_clash_overlay_for_dir(
    clash_dir: &Path,
    extra_prepend_rules: &[String],
) -> ClashOverlayStatus {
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

    let preferred_sub_path = clash_dir.join(DEFAULT_CLASH_SUBSCRIPTION);
    let raw_sub_path = clash_dir.join("subscription/raw.yaml");
    let sub_path = if preferred_sub_path.is_file() {
        preferred_sub_path.clone()
    } else {
        raw_sub_path.clone()
    };
    if !sub_path.is_file() {
        return ClashOverlayStatus {
            clash_dir: dir_str,
            status: "missing_files".to_owned(),
            output_file: None,
            rule_count: None,
            message: format!(
                "Missing {} or {}",
                preferred_sub_path.display(),
                raw_sub_path.display()
            ),
        };
    }

    let Ok(overlay) = load_yaml_mapping(&overlay_path) else {
        return ClashOverlayStatus {
            clash_dir: dir_str,
            status: "missing_files".to_owned(),
            output_file: None,
            rule_count: None,
            message: "Invalid overlay.yaml".to_owned(),
        };
    };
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
    let merged = merge_clash_mappings(&subscription, &overlay, extra_prepend_rules);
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
    extra_prepend_rules: &[String],
) -> Result<(PathBuf, usize, String, String), String> {
    let overlay_path = clash_dir.join("custom/overlay.yaml");
    if !overlay_path.is_file() {
        return Err(format!("Missing overlay file: {}", overlay_path.display()));
    }
    // Prefer the current provider export. `raw.yaml` remains a compatibility
    // fallback for machines that have not received the new bundle yet.
    let preferred_sub_path = clash_dir.join(DEFAULT_CLASH_SUBSCRIPTION);
    let raw_sub_path = clash_dir.join("subscription/raw.yaml");
    let sub_path = if preferred_sub_path.is_file() {
        preferred_sub_path.clone()
    } else {
        raw_sub_path.clone()
    };
    if !sub_path.is_file() {
        let fallback = clash_dir.join(DEFAULT_CLASH_FALLBACK);
        if bootstrap && fallback.is_file() {
            if let Some(parent) = raw_sub_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
            }
            fs::copy(&fallback, &raw_sub_path)
                .map_err(|e| format!("Failed to bootstrap subscription: {e}"))?;
        } else {
            return Err(format!(
                "Missing subscription file: {} or {}",
                preferred_sub_path.display(),
                raw_sub_path.display()
            ));
        }
    }

    let overlay = load_yaml_mapping(&overlay_path)?;
    let subscription = load_yaml_mapping(&sub_path)?;
    let raw_output_name = overlay
        .get(yaml_key("output"))
        .and_then(|v| v.as_str())
        .unwrap_or(DEFAULT_CLASH_OUTPUT);
    let output_name = validate_clash_output_filename(raw_output_name)?;
    let merged = merge_clash_mappings(&subscription, &overlay, extra_prepend_rules);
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
    let extra_rules = synthesize_clash_ssot_rules(store.browser_split_routing.as_ref());
    let (out_path, rule_count, controller, secret) =
        apply_clash_overlay_for_dir(&clash_dir, bootstrap, &extra_rules)?;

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
// Chrome Native Split Routing (PAC) & Managed Policy
// ---------------------------------------------------------------------------

fn validate_domain_label_host(host: &str) -> Result<String, String> {
    let normalized = host.trim().to_ascii_lowercase();
    if normalized.is_empty() || normalized.len() > 253 {
        return Err(format!(
            "Invalid domain '{host}': must be 1..=253 characters"
        ));
    }
    if normalized.starts_with('.') || normalized.ends_with('.') || normalized.contains("..") {
        return Err(format!("Invalid domain '{host}': malformed dots"));
    }
    for label in normalized.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(format!(
                "Invalid domain '{host}': label length out of range"
            ));
        }
        let bytes = label.as_bytes();
        if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
            return Err(format!(
                "Invalid domain '{host}': label must start and end with ASCII alphanumeric"
            ));
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        {
            return Err(format!(
                "Invalid domain '{host}': only ASCII [a-z0-9.-] characters are allowed"
            ));
        }
    }
    Ok(normalized)
}

fn validate_proxy_host(host: &str) -> Result<String, String> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err("Proxy host cannot be empty".to_owned());
    }
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        let inner = &trimmed[1..trimmed.len() - 1];
        if inner.parse::<IpAddr>().is_ok() {
            return Ok(trimmed.to_owned());
        }
        return Err(format!("Invalid bracketed IP address: '{host}'"));
    }
    if trimmed.parse::<IpAddr>().is_ok() {
        return Ok(trimmed.to_owned());
    }
    validate_domain_label_host(trimmed)
}

fn parse_host_port_token(raw: &str) -> Result<(String, u16), String> {
    let trimmed = raw.trim();
    let (host_raw, port_raw) = trimmed
        .rsplit_once(':')
        .ok_or_else(|| format!("Invalid proxy endpoint '{raw}': expected host:port"))?;
    let port: u16 = port_raw
        .parse()
        .map_err(|_| format!("Invalid proxy port in '{raw}'"))?;
    if port == 0 {
        return Err(format!("Proxy port must be non-zero in '{raw}'"));
    }
    let host = validate_proxy_host(host_raw)?;
    Ok((host, port))
}

fn validate_and_normalize_domains(domains: &[String]) -> Result<Vec<String>, String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in domains {
        if raw.contains('\n') || raw.contains('\r') {
            return Err(format!("Invalid domain '{raw}': newlines are not allowed"));
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = validate_domain_label_host(trimmed)?;
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    if out.is_empty() {
        return Err("At least one valid split-routing domain is required".to_owned());
    }
    Ok(out)
}

fn validate_egress_pac_directive(raw: &str) -> Result<String, String> {
    let upper = raw.trim().to_ascii_uppercase();
    match upper.as_str() {
        "PROXY" | "SOCKS5" => Ok(upper),
        _ => Err(format!(
            "Invalid egressPacDirective '{raw}': must be PROXY or SOCKS5"
        )),
    }
}

fn validate_and_normalize_fallback_proxy(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("fallbackProxy cannot be empty (use DIRECT for direct fallback)".to_owned());
    }
    let mut normalized_parts = Vec::new();
    for segment in trimmed.split(';') {
        let seg = segment.trim();
        if seg.is_empty() {
            return Err(format!(
                "Invalid fallbackProxy '{raw}': empty segment between semicolons"
            ));
        }
        let tokens: Vec<&str> = seg.split_whitespace().collect();
        match tokens.as_slice() {
            [directive] if directive.eq_ignore_ascii_case("DIRECT") => {
                normalized_parts.push("DIRECT".to_owned());
            }
            [directive, endpoint]
                if directive.eq_ignore_ascii_case("PROXY")
                    || directive.eq_ignore_ascii_case("SOCKS5") =>
            {
                let (host, port) = parse_host_port_token(endpoint)?;
                normalized_parts.push(format!("{} {host}:{port}", directive.to_ascii_uppercase()));
            }
            _ => {
                return Err(format!(
                    "Invalid fallbackProxy token '{seg}': expected DIRECT, PROXY host:port, or SOCKS5 host:port"
                ));
            }
        }
    }
    if normalized_parts.is_empty() {
        return Err("fallbackProxy must contain at least one directive".to_owned());
    }
    Ok(normalized_parts.join("; "))
}

fn extract_fallback_proxy_endpoint(fallback_proxy: &str) -> Option<(String, u16)> {
    for segment in fallback_proxy.split(';') {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        if let [directive, endpoint] = tokens.as_slice() {
            if directive.eq_ignore_ascii_case("PROXY") || directive.eq_ignore_ascii_case("SOCKS5") {
                if let Ok((host, port)) = parse_host_port_token(endpoint) {
                    let clean_host = host
                        .strip_prefix('[')
                        .and_then(|s| s.strip_suffix(']'))
                        .unwrap_or(&host)
                        .to_owned();
                    return Some((clean_host, port));
                }
            }
        }
    }
    None
}

fn validate_and_normalize_browser_split_config(
    config: BrowserSplitRoutingConfig,
    profiles: &[EgressProfile],
) -> Result<BrowserSplitRoutingConfig, String> {
    let egress_profile_id = config.egress_profile_id.trim().to_owned();
    if egress_profile_id.is_empty() {
        return Err("egressProfileId is required".to_owned());
    }
    if !profiles.iter().any(|p| p.id == egress_profile_id) {
        return Err(format!("Egress profile not found: {egress_profile_id}"));
    }

    let egress_pac_directive = validate_egress_pac_directive(&config.egress_pac_directive)?;
    let fallback_proxy = validate_and_normalize_fallback_proxy(&config.fallback_proxy)?;
    let domains = validate_and_normalize_domains(&config.domains)?;

    let clash_policy_group = config
        .clash_policy_group
        .map(|g| g.trim().to_owned())
        .filter(|g| !g.is_empty());

    if let Some(group) = &clash_policy_group {
        if group.contains(',') || group.contains('\n') || group.contains('\r') {
            return Err("clashPolicyGroup cannot contain commas or newlines".to_owned());
        }
    }
    if config.sync_to_clash_overlay && clash_policy_group.is_none() {
        return Err("clashPolicyGroup is required when syncToClashOverlay is enabled".to_owned());
    }

    Ok(BrowserSplitRoutingConfig {
        enabled: config.enabled,
        egress_profile_id,
        egress_pac_directive,
        fallback_proxy,
        bypass_local: config.bypass_local,
        domains,
        sync_to_clash_overlay: config.sync_to_clash_overlay,
        clash_policy_group,
    })
}

fn generate_pac_script(
    config: &BrowserSplitRoutingConfig,
    profile: &EgressProfile,
) -> Result<String, String> {
    let directive = validate_egress_pac_directive(&config.egress_pac_directive)?;
    let host = validate_proxy_host(&profile.proxy_host)?;
    if profile.proxy_port == 0 {
        return Err("Egress profile proxy_port must be non-zero".to_owned());
    }
    let fallback = validate_and_normalize_fallback_proxy(&config.fallback_proxy)?;
    let domains = validate_and_normalize_domains(&config.domains)?;

    let egress_return = format!("{directive} {host}:{}", profile.proxy_port);

    let mut script = String::new();
    script.push_str("function FindProxyForURL(url, host) {\n");
    script.push_str("  var h = (host || \"\").toLowerCase();\n");
    script.push_str("  if (h.endsWith(\".\")) {\n");
    script.push_str("    h = h.slice(0, -1);\n");
    script.push_str("  }\n");
    if config.bypass_local {
        script.push_str(
            "  if (isPlainHostName(h) || h === \"localhost\" || h === \"127.0.0.1\" || h === \"::1\" || h === \"[::1]\" || h.endsWith(\".local\")) {\n",
        );
        script.push_str("    return \"DIRECT\";\n");
        script.push_str("  }\n");
    }
    script.push_str("  var domains = [\n");
    for (idx, d) in domains.iter().enumerate() {
        let comma = if idx + 1 < domains.len() { "," } else { "" };
        script.push_str(&format!("    \"{d}\"{comma}\n"));
    }
    script.push_str("  ];\n");
    script.push_str("  for (var i = 0; i < domains.length; i++) {\n");
    script.push_str("    var d = domains[i];\n");
    script.push_str("    if (h === d || h.endsWith(\".\" + d)) {\n");
    script.push_str(&format!("      return \"{egress_return}\";\n"));
    script.push_str("    }\n");
    script.push_str("  }\n");
    script.push_str(&format!("  return \"{fallback}\";\n"));
    script.push_str("}\n");
    Ok(script)
}

fn pac_script_to_data_url(pac_script: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(pac_script.as_bytes());
    format!("{PAC_DATA_URL_PREFIX}{encoded}")
}

fn decode_pac_data_url(url: &str) -> Option<String> {
    let b64 = url.trim().strip_prefix(PAC_DATA_URL_PREFIX)?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    String::from_utf8(bytes).ok()
}

fn synthesize_clash_ssot_rules(config: Option<&BrowserSplitRoutingConfig>) -> Vec<String> {
    let Some(cfg) = config else {
        return Vec::new();
    };
    if !cfg.sync_to_clash_overlay {
        return Vec::new();
    }
    let Some(group) = cfg
        .clash_policy_group
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty() && !g.contains(',') && !g.contains('\n') && !g.contains('\r'))
    else {
        return Vec::new();
    };
    let Ok(domains) = validate_and_normalize_domains(&cfg.domains) else {
        return Vec::new();
    };
    domains
        .into_iter()
        .map(|d| format!("DOMAIN-SUFFIX,{d},{group}"))
        .collect()
}

fn read_managed_chrome_policy(plist_path: &Path) -> Option<(Option<String>, Option<String>)> {
    if !plist_path.is_file() {
        return None;
    }
    let val = plist::Value::from_file(plist_path).ok()?;
    let dict = val.as_dictionary()?;
    let mode = dict
        .get("ProxyMode")
        .and_then(|v| v.as_string())
        .map(str::to_owned);
    let pac_url = dict
        .get("ProxyPacUrl")
        .and_then(|v| v.as_string())
        .map(str::to_owned);
    Some((mode, pac_url))
}

fn build_updated_chrome_plist_bytes(
    existing_plist_path: &Path,
    proxy_mode: Option<&str>,
    proxy_pac_url: Option<&str>,
) -> Result<(bool, Option<Vec<u8>>), String> {
    let mut dict = if existing_plist_path.is_file() {
        let val = plist::Value::from_file(existing_plist_path).map_err(|e| {
            format!(
                "Failed to read existing Chrome managed plist {}: {e}",
                existing_plist_path.display()
            )
        })?;
        val.as_dictionary().cloned().ok_or_else(|| {
            format!(
                "Existing Chrome managed plist {} is not a dictionary",
                existing_plist_path.display()
            )
        })?
    } else {
        plist::Dictionary::new()
    };

    match (proxy_mode, proxy_pac_url) {
        (Some(mode), Some(url)) => {
            dict.insert(
                "ProxyMode".to_owned(),
                plist::Value::String(mode.to_owned()),
            );
            dict.insert(
                "ProxyPacUrl".to_owned(),
                plist::Value::String(url.to_owned()),
            );
        }
        _ => {
            let removed_mode = dict.remove("ProxyMode").is_some();
            let removed_pac = dict.remove("ProxyPacUrl").is_some();
            if !removed_mode && !removed_pac {
                return Ok((false, None));
            }
            if dict.is_empty() {
                return Ok((true, None));
            }
        }
    }

    let mut buf = Vec::new();
    plist::Value::Dictionary(dict)
        .to_writer_xml(&mut buf)
        .map_err(|e| format!("Failed to serialize Chrome managed plist: {e}"))?;
    Ok((true, Some(buf)))
}

#[cfg(target_os = "macos")]
fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

#[cfg(target_os = "macos")]
fn applescript_double_quote(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

#[cfg(target_os = "macos")]
fn install_managed_chrome_plist_macos(
    plist_path: &Path,
    payload: Option<&[u8]>,
) -> Result<(), String> {
    let dst_str = plist_path
        .to_str()
        .ok_or_else(|| format!("Invalid managed plist path: {}", plist_path.display()))?;
    let parent_str = plist_path
        .parent()
        .and_then(|p| p.to_str())
        .ok_or_else(|| format!("Invalid managed plist parent: {}", plist_path.display()))?;

    let _tmpdir;
    let shell_cmd = if let Some(bytes) = payload {
        let dir = tempfile::tempdir().map_err(|e| format!("Failed to create tempdir: {e}"))?;
        let tmp_plist = dir.path().join("com.google.Chrome.plist");
        fs::write(&tmp_plist, bytes)
            .map_err(|e| format!("Failed to write temp plist {}: {e}", tmp_plist.display()))?;

        // Validate syntax locally before requesting admin privileges.
        let lint = Command::new("plutil")
            .args(["-lint"])
            .arg(&tmp_plist)
            .output()
            .map_err(|e| format!("Failed to execute plutil -lint: {e}"))?;
        if !lint.status.success() {
            let err = String::from_utf8_lossy(&lint.stderr);
            let out = String::from_utf8_lossy(&lint.stdout);
            return Err(format!(
                "Generated Chrome plist failed plutil -lint: {} {}",
                out.trim(),
                err.trim()
            ));
        }

        let tmp_str = tmp_plist
            .to_str()
            .ok_or_else(|| "Invalid temp plist path".to_owned())?;
        let tmp_dst = format!("{dst_str}.cc-switch-tmp");
        let cmd = format!(
            "mkdir -p {parent} && plutil -lint {src} && cp {src} {tmp_dst} && chown root:wheel {tmp_dst} && chmod 644 {tmp_dst} && mv -f {tmp_dst} {dst}",
            parent = shell_single_quote(parent_str),
            src = shell_single_quote(tmp_str),
            tmp_dst = shell_single_quote(&tmp_dst),
            dst = shell_single_quote(dst_str),
        );
        _tmpdir = Some(dir);
        cmd
    } else {
        if !plist_path.exists() {
            return Ok(());
        }
        _tmpdir = None;
        format!("rm -f {}", shell_single_quote(dst_str))
    };

    let script = format!(
        "do shell script {} with administrator privileges",
        applescript_double_quote(&shell_cmd)
    );
    let out = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .map_err(|e| format!("Failed to execute osascript: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "Administrator authorization failed or was cancelled".to_owned()
        } else {
            format!("Failed to update Chrome managed policy: {stderr}")
        });
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn install_managed_chrome_plist_macos(
    _plist_path: &Path,
    _payload: Option<&[u8]>,
) -> Result<(), String> {
    Err("Chrome managed policy is only supported on macOS".to_owned())
}

fn effective_browser_split_config(store: &NetworkGovernanceStore) -> BrowserSplitRoutingConfig {
    if let Some(cfg) = &store.browser_split_routing {
        cfg.clone()
    } else {
        let mut cfg = BrowserSplitRoutingConfig::default();
        if let Some(first) = store.profiles.first() {
            cfg.egress_profile_id = first.id.clone();
        }
        cfg
    }
}

fn inspect_browser_split_routing_for_paths(
    store: &NetworkGovernanceStore,
    plist_path: &Path,
    is_macos: bool,
    chrome_running: bool,
) -> BrowserSplitRoutingStatus {
    let config = effective_browser_split_config(store);
    let default_domains = default_google_split_domains();
    let domain_count = config.domains.len();
    let managed_plist_path = plist_path.to_string_lossy().into_owned();

    if !is_macos {
        return BrowserSplitRoutingStatus {
            config,
            default_domains,
            status: "unsupported_os".to_owned(),
            managed_plist_path,
            expected_pac_sha256: None,
            applied_pac_sha256: None,
            domain_count,
            chrome_running: false,
            message: "Chrome native split routing is only supported on macOS".to_owned(),
        };
    }

    let applied_pac_sha256 = read_managed_chrome_policy(plist_path).and_then(|(mode, pac_url)| {
        if mode.as_deref() != Some("pac_script") {
            return None;
        }
        let url = pac_url?;
        if let Some(decoded) = decode_pac_data_url(&url) {
            Some(sha256_text(&decoded))
        } else {
            Some(sha256_text(&url))
        }
    });

    if !config.enabled {
        let message = if applied_pac_sha256.is_some() {
            "Disabled in cc-switch, but a Chrome managed PAC policy is still present".to_owned()
        } else {
            "Browser split routing is disabled".to_owned()
        };
        return BrowserSplitRoutingStatus {
            config,
            default_domains,
            status: "disabled".to_owned(),
            managed_plist_path,
            expected_pac_sha256: None,
            applied_pac_sha256,
            domain_count,
            chrome_running,
            message,
        };
    }

    let Some(profile) = store
        .profiles
        .iter()
        .find(|p| p.id == config.egress_profile_id)
    else {
        return BrowserSplitRoutingStatus {
            config: config.clone(),
            default_domains,
            status: "profile_missing".to_owned(),
            managed_plist_path,
            expected_pac_sha256: None,
            applied_pac_sha256,
            domain_count,
            chrome_running,
            message: format!("Egress profile '{}' not found", config.egress_profile_id),
        };
    };

    let expected_pac_sha256 = match generate_pac_script(&config, profile) {
        Ok(script) => Some(sha256_text(&script)),
        Err(err) => {
            return BrowserSplitRoutingStatus {
                config,
                default_domains,
                status: "drifted".to_owned(),
                managed_plist_path,
                expected_pac_sha256: None,
                applied_pac_sha256,
                domain_count,
                chrome_running,
                message: format!("Invalid split routing configuration: {err}"),
            };
        }
    };

    let (status, message) = if applied_pac_sha256.is_some()
        && applied_pac_sha256 == expected_pac_sha256
    {
        (
            "applied",
            "Chrome managed PAC policy matches expected split routing".to_owned(),
        )
    } else if applied_pac_sha256.is_none() {
        (
            "drifted",
            "Chrome managed PAC policy is not applied yet".to_owned(),
        )
    } else {
        (
            "drifted",
            "Chrome managed PAC policy differs from current split routing configuration".to_owned(),
        )
    };

    BrowserSplitRoutingStatus {
        config,
        default_domains,
        status: status.to_owned(),
        managed_plist_path,
        expected_pac_sha256,
        applied_pac_sha256,
        domain_count,
        chrome_running,
        message,
    }
}

fn save_browser_split_routing_for_paths(
    home: &Path,
    plist_path: &Path,
    config: BrowserSplitRoutingConfig,
    is_macos: bool,
    chrome_running: bool,
) -> Result<BrowserSplitRoutingStatus, String> {
    let mut store = load_store_for_home(home)?;
    let normalized = validate_and_normalize_browser_split_config(config, &store.profiles)?;
    store.browser_split_routing = Some(normalized);
    save_store_for_home(home, &store)?;
    Ok(inspect_browser_split_routing_for_paths(
        &store,
        plist_path,
        is_macos,
        chrome_running,
    ))
}

pub fn save_browser_split_routing(
    config: BrowserSplitRoutingConfig,
) -> Result<BrowserSplitRoutingStatus, String> {
    let home = resolve_home()?;
    let is_macos = std::env::consts::OS == "macos";
    let chrome_running = is_macos && is_process_running(CHROME_PROCESS_NAME);
    save_browser_split_routing_for_paths(
        &home,
        Path::new(CHROME_MANAGED_PLIST_PATH),
        config,
        is_macos,
        chrome_running,
    )
}

fn apply_browser_split_routing_with<F>(
    home: &Path,
    plist_path: &Path,
    is_macos: bool,
    chrome_running: bool,
    installer: F,
) -> Result<BrowserSplitRoutingApplyResult, String>
where
    F: FnOnce(&Path, Option<&[u8]>) -> Result<(), String>,
{
    if !is_macos {
        return Err("Chrome managed policy is only supported on macOS".to_owned());
    }
    let mut store = load_store_for_home(home)?;
    let raw_cfg = store
        .browser_split_routing
        .clone()
        .unwrap_or_else(|| effective_browser_split_config(&store));
    let mut cfg = validate_and_normalize_browser_split_config(raw_cfg, &store.profiles)?;
    let profile = store
        .profiles
        .iter()
        .find(|p| p.id == cfg.egress_profile_id)
        .cloned()
        .ok_or_else(|| format!("Egress profile not found: {}", cfg.egress_profile_id))?;

    let pac_script = generate_pac_script(&cfg, &profile)?;
    let pac_sha256 = sha256_text(&pac_script);
    let data_url = pac_script_to_data_url(&pac_script);
    let domain_count = cfg.domains.len();

    let (_, plist_bytes) =
        build_updated_chrome_plist_bytes(plist_path, Some("pac_script"), Some(&data_url))?;
    installer(plist_path, plist_bytes.as_deref())?;

    cfg.enabled = true;
    store.browser_split_routing = Some(cfg);
    save_store_for_home(home, &store)?;

    let status = inspect_browser_split_routing_for_paths(&store, plist_path, true, chrome_running);
    Ok(BrowserSplitRoutingApplyResult {
        status,
        domain_count,
        pac_sha256,
        chrome_running,
    })
}

pub fn apply_browser_split_routing() -> Result<BrowserSplitRoutingApplyResult, String> {
    let home = resolve_home()?;
    let is_macos = std::env::consts::OS == "macos";
    let chrome_running = is_macos && is_process_running(CHROME_PROCESS_NAME);
    apply_browser_split_routing_with(
        &home,
        Path::new(CHROME_MANAGED_PLIST_PATH),
        is_macos,
        chrome_running,
        install_managed_chrome_plist_macos,
    )
}

fn clear_browser_split_routing_with<F>(
    home: &Path,
    plist_path: &Path,
    is_macos: bool,
    chrome_running: bool,
    installer: F,
) -> Result<BrowserSplitRoutingStatus, String>
where
    F: FnOnce(&Path, Option<&[u8]>) -> Result<(), String>,
{
    if !is_macos {
        return Err("Chrome managed policy is only supported on macOS".to_owned());
    }
    let mut store = load_store_for_home(home)?;
    if plist_path.is_file() {
        let (changed, plist_bytes) = build_updated_chrome_plist_bytes(plist_path, None, None)?;
        if changed {
            installer(plist_path, plist_bytes.as_deref())?;
        }
    }
    if let Some(cfg) = store.browser_split_routing.as_mut() {
        cfg.enabled = false;
        save_store_for_home(home, &store)?;
    }
    Ok(inspect_browser_split_routing_for_paths(
        &store,
        plist_path,
        true,
        chrome_running,
    ))
}

pub fn clear_browser_split_routing() -> Result<BrowserSplitRoutingStatus, String> {
    let home = resolve_home()?;
    let is_macos = std::env::consts::OS == "macos";
    let chrome_running = is_macos && is_process_running(CHROME_PROCESS_NAME);
    clear_browser_split_routing_with(
        &home,
        Path::new(CHROME_MANAGED_PLIST_PATH),
        is_macos,
        chrome_running,
        install_managed_chrome_plist_macos,
    )
}

fn prepare_chrome_split_pac_launch(
    store: &NetworkGovernanceStore,
    chrome_binary: &Path,
    is_macos: bool,
    chrome_running: bool,
) -> Result<(Command, EgressProfile, String, usize, String), String> {
    if !is_macos {
        return Err("Launching Chrome with split PAC is only supported on macOS".to_owned());
    }
    let raw_cfg = store
        .browser_split_routing
        .clone()
        .unwrap_or_else(|| effective_browser_split_config(store));
    let cfg = validate_and_normalize_browser_split_config(raw_cfg, &store.profiles)?;
    let profile = store
        .profiles
        .iter()
        .find(|p| p.id == cfg.egress_profile_id)
        .cloned()
        .ok_or_else(|| format!("Egress profile not found: {}", cfg.egress_profile_id))?;

    if chrome_running {
        return Err(
            "Google Chrome is already running; quit Chrome first because existing instances ignore --proxy-pac-url"
                .to_owned(),
        );
    }
    if !chrome_binary.is_file() {
        return Err(format!(
            "Google Chrome binary not found at {}",
            chrome_binary.display()
        ));
    }

    let pac_script = generate_pac_script(&cfg, &profile)?;
    let pac_sha256 = sha256_text(&pac_script);
    let data_url = pac_script_to_data_url(&pac_script);
    let domain_count = cfg.domains.len();

    let mut cmd = Command::new(chrome_binary);
    cmd.arg(format!("--proxy-pac-url={data_url}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    Ok((
        cmd,
        profile,
        cfg.egress_pac_directive,
        domain_count,
        pac_sha256,
    ))
}

pub async fn launch_chrome_with_split_pac() -> Result<BrowserSplitRoutingLaunchResult, String> {
    let home = resolve_home()?;
    let store = load_store_for_home(&home)?;
    let is_macos = std::env::consts::OS == "macos";
    let chrome_running = is_macos && is_process_running(CHROME_PROCESS_NAME);

    let (mut cmd, profile, egress_pac_directive, domain_count, pac_sha256) =
        prepare_chrome_split_pac_launch(
            &store,
            Path::new(CHROME_BINARY_PATH),
            is_macos,
            chrome_running,
        )?;

    // Fail-closed: verify egress IP using the protocol matching egressPacDirective before launching Chrome.
    let check = verify_egress_ip_for_directive(&profile, &egress_pac_directive).await;
    if !check.matched {
        return Err(check.error.unwrap_or_else(|| {
            "Egress IP verification failed; Chrome launch blocked with no fallback".to_owned()
        }));
    }
    let observed_ip = check.observed_ip.unwrap_or_default();

    let child = cmd
        .spawn()
        .map_err(|e| format!("Failed to launch Google Chrome: {e}"))?;

    Ok(BrowserSplitRoutingLaunchResult {
        pid: child.id(),
        observed_ip,
        domain_count,
        pac_sha256,
    })
}

pub async fn verify_browser_split_routing() -> Result<BrowserSplitRoutingVerifyResult, String> {
    let home = resolve_home()?;
    let store = load_store_for_home(&home)?;
    let is_macos = std::env::consts::OS == "macos";
    let chrome_running = is_macos && is_process_running(CHROME_PROCESS_NAME);
    let status = inspect_browser_split_routing_for_paths(
        &store,
        Path::new(CHROME_MANAGED_PLIST_PATH),
        is_macos,
        chrome_running,
    );

    let profile = store
        .profiles
        .iter()
        .find(|p| p.id == status.config.egress_profile_id)
        .cloned();

    let (egress_ip, egress_expected_ip, egress_matched, egress_error) = match profile {
        Some(p) => {
            let check =
                verify_egress_ip_for_directive(&p, &status.config.egress_pac_directive).await;
            (
                check.observed_ip,
                Some(check.expected_ip),
                check.matched,
                check.error,
            )
        }
        None => (
            None,
            None,
            false,
            Some(format!(
                "Egress profile '{}' not found",
                status.config.egress_profile_id
            )),
        ),
    };

    let fallback_reachable = extract_fallback_proxy_endpoint(&status.config.fallback_proxy)
        .map(|(host, port)| is_port_listening(&host, port));

    let policy_matches_expected = status.expected_pac_sha256.is_some()
        && status.expected_pac_sha256 == status.applied_pac_sha256;

    let mut notes = Vec::new();
    if policy_matches_expected {
        notes.push("Chrome managed PAC matches expected hash".to_owned());
    } else {
        notes.push(status.message.clone());
    }
    if egress_matched {
        if let Some(ip) = &egress_ip {
            notes.push(format!("Egress IP verified ({ip})"));
        }
    } else if let Some(err) = egress_error {
        notes.push(err);
    }
    if let Some(reachable) = fallback_reachable {
        notes.push(if reachable {
            "Fallback proxy reachable".to_owned()
        } else {
            "Fallback proxy port not listening".to_owned()
        });
    }

    Ok(BrowserSplitRoutingVerifyResult {
        status,
        egress_ip,
        egress_expected_ip,
        egress_matched,
        fallback_reachable,
        policy_matches_expected,
        message: notes.join("; "),
    })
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
        Path::new(CHROME_MANAGED_PLIST_PATH),
        true,
    )
}

fn get_snapshot_for_paths(
    home: &Path,
    lulu_plist: &Path,
    lulu_prefs_plist: &Path,
    chrome_managed_plist: &Path,
    require_ext_process: bool,
) -> Result<NetworkGovernanceSnapshot, String> {
    let store = load_store_for_home(home)?;
    let is_macos = std::env::consts::OS == "macos";
    let chrome_running = is_macos && require_ext_process && is_process_running(CHROME_PROCESS_NAME);
    let browser_split_routing = inspect_browser_split_routing_for_paths(
        &store,
        chrome_managed_plist,
        is_macos,
        chrome_running,
    );
    let extra_clash_rules = synthesize_clash_ssot_rules(store.browser_split_routing.as_ref());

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
    let clash_overlay = inspect_clash_overlay_for_dir(&clash_dir, &extra_clash_rules);

    Ok(NetworkGovernanceSnapshot {
        lulu_installed,
        lulu_readable,
        profiles,
        clash_overlay,
        browser_split_routing,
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
        assert_eq!(cg_audits.len(), 4);
        assert!(cg_audits.iter().all(|c| c.status == "isolated"));

        // Now leak language_server (*:* allow) & miss node_repl wildcard block -> both must FAIL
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
                    "node_repl:Team",
                    vec![(
                        "/Applications/ChatGPT.app/Contents/Resources/cua_node/bin/node_repl",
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
        assert_eq!(cg_audits2[3].status, "missing_wildcard_block");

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
                browser_split_routing: None,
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
            false,
        )
        .err()
        .unwrap();
        assert!(launch_err.contains("disabled"));

        let snap = get_snapshot_for_paths(
            home.path(),
            &plist_path,
            &prefs_path,
            &tmp.path().join("chrome-managed.plist"),
            false,
        )
        .unwrap();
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
        let clash_err = apply_clash_overlay_for_dir(&clash_dir, false, &[])
            .err()
            .unwrap();
        assert!(clash_err.contains("Unsafe Clash output filename"));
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
        assert_eq!(p.targets[1].lulu_components.len(), 4);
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
            "output: merged.yaml\nallow-lan: true\nbind-address: 0.0.0.0\nrules_add:\n  - DOMAIN-SUFFIX,openai.com,Cursor\nmatch_rule: MATCH,Final\n",
        )
        .unwrap();

        let status1 = inspect_clash_overlay_for_dir(&clash_dir, &[]);
        assert_eq!(status1.status, "drifted");
        assert_eq!(status1.output_file.as_deref(), Some("merged.yaml"));

        let (out_path, rule_count, _, _) =
            apply_clash_overlay_for_dir(&clash_dir, false, &[]).unwrap();
        assert_eq!(rule_count, 3);
        let merged_text = fs::read_to_string(&out_path).unwrap();
        assert!(merged_text.contains("DOMAIN-SUFFIX,example.com,Proxy"));
        assert!(merged_text.contains("allow-lan: true"));
        assert!(merged_text.contains("bind-address: 0.0.0.0"));
        assert!(merged_text.contains("MATCH,Final"));

        let status2 = inspect_clash_overlay_for_dir(&clash_dir, &[]);
        assert_eq!(status2.status, "synced");

        #[cfg(unix)]
        {
            fs::remove_dir_all(clash_dir.join("custom")).unwrap();
            std::os::unix::fs::symlink("/nonexistent/custom", clash_dir.join("custom")).unwrap();
            let status3 = inspect_clash_overlay_for_dir(&clash_dir, &[]);
            assert_eq!(status3.status, "broken_symlink");
        }
    }

    #[test]
    fn resolves_launch_proxy_env_for_mixed_and_socks_only_profiles() {
        let chatgpt_target = EgressTargetConfig {
            id: "chatgpt".to_owned(),
            name: "ChatGPT".to_owned(),
            kind: "chatgpt".to_owned(),
            binary_path: "/bin/sh".to_owned(),
            process_name: "nonexistent-proc".to_owned(),
            isolated_home: None,
            disable_quic: true,
            strip_api_env: true,
            lulu_components: Vec::new(),
        };
        let ag_target = EgressTargetConfig {
            id: "antigravity".to_owned(),
            name: "Antigravity".to_owned(),
            kind: "antigravity".to_owned(),
            binary_path: "/bin/sh".to_owned(),
            process_name: "nonexistent-proc".to_owned(),
            isolated_home: None,
            disable_quic: false,
            strip_api_env: false,
            lulu_components: Vec::new(),
        };

        assert_eq!(
            resolve_launch_proxy_urls(&chatgpt_target, "127.0.0.1", 1171, true),
            (
                "http://127.0.0.1:1171".to_owned(),
                "socks5h://127.0.0.1:1171".to_owned(),
                "socks5://127.0.0.1:1171".to_owned(),
            )
        );
        assert_eq!(
            resolve_launch_proxy_urls(&chatgpt_target, "127.0.0.1", 1171, false),
            (
                "socks5h://127.0.0.1:1171".to_owned(),
                "socks5h://127.0.0.1:1171".to_owned(),
                "socks5://127.0.0.1:1171".to_owned(),
            )
        );
        assert_eq!(
            resolve_launch_proxy_urls(&ag_target, "127.0.0.1", 1171, true),
            (
                "http://127.0.0.1:1171".to_owned(),
                "socks5://127.0.0.1:1171".to_owned(),
                "socks5://127.0.0.1:1171".to_owned(),
            )
        );
        assert_eq!(
            resolve_launch_proxy_urls(&ag_target, "127.0.0.1", 1171, false),
            (
                "socks5://127.0.0.1:1171".to_owned(),
                "socks5://127.0.0.1:1171".to_owned(),
                "socks5://127.0.0.1:1171".to_owned(),
            )
        );

        let home = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let profile = EgressProfile {
            id: "or4".to_owned(),
            name: "OR4".to_owned(),
            proxy_host: "127.0.0.1".to_owned(),
            proxy_port: 1171,
            expected_ip: "198.51.100.10".to_owned(),
            require_lulu_isolation: false,
            lightsail: None,
            targets: vec![chatgpt_target.clone()],
        };
        let (mut cmd, _) = prepare_target_launch(
            home.path(),
            &profile,
            &chatgpt_target,
            &tmp.path().join("rules.plist"),
            &tmp.path().join("prefs.plist"),
            false,
            false,
        )
        .unwrap();

        let envs_before: HashMap<String, String> = cmd
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_str()?.to_owned(),
                    v.and_then(|val| val.to_str())?.to_owned(),
                ))
            })
            .collect();
        assert_eq!(
            envs_before.get("HTTPS_PROXY").map(String::as_str),
            Some("socks5h://127.0.0.1:1171")
        );
        assert_eq!(
            envs_before.get("ALL_PROXY").map(String::as_str),
            Some("socks5h://127.0.0.1:1171")
        );

        apply_launch_proxy_env(&mut cmd, &chatgpt_target, "127.0.0.1", 1171, true);
        let envs_after: HashMap<String, String> = cmd
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_str()?.to_owned(),
                    v.and_then(|val| val.to_str())?.to_owned(),
                ))
            })
            .collect();
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            assert_eq!(
                envs_after.get(key).map(String::as_str),
                Some("http://127.0.0.1:1171")
            );
        }
        for key in ["ALL_PROXY", "all_proxy"] {
            assert_eq!(
                envs_after.get(key).map(String::as_str),
                Some("socks5h://127.0.0.1:1171")
            );
        }

        let proxy_args: Vec<String> = cmd
            .get_args()
            .filter_map(|a| a.to_str().map(str::to_owned))
            .filter(|a| a.starts_with("--proxy-server="))
            .collect();
        assert_eq!(proxy_args, vec!["--proxy-server=socks5://127.0.0.1:1171"]);
    }

    fn sample_egress_profile() -> EgressProfile {
        EgressProfile {
            id: "or4".to_owned(),
            name: "OR4".to_owned(),
            proxy_host: "127.0.0.1".to_owned(),
            proxy_port: 1171,
            expected_ip: "198.51.100.10".to_owned(),
            require_lulu_isolation: false,
            lightsail: None,
            targets: Vec::new(),
        }
    }

    #[test]
    fn legacy_network_governance_json_loads_without_browser_split_routing() {
        let home = tempfile::tempdir().unwrap();
        let store_path = home.path().join(STORE_REL_PATH);
        fs::create_dir_all(store_path.parent().unwrap()).unwrap();
        fs::write(
            &store_path,
            r#"{
  "version": 1,
  "profiles": [
    {
      "id": "or4",
      "name": "OR4",
      "proxyHost": "127.0.0.1",
      "proxyPort": 1171,
      "expectedIp": "198.51.100.10"
    }
  ],
  "clashDir": null
}"#,
        )
        .unwrap();

        let store = load_store_for_home(home.path()).unwrap();
        assert_eq!(store.version, 1);
        assert_eq!(store.profiles.len(), 1);
        assert!(store.browser_split_routing.is_none());

        let tmp = tempfile::tempdir().unwrap();
        let status = inspect_browser_split_routing_for_paths(
            &store,
            &tmp.path().join("com.google.Chrome.plist"),
            true,
            false,
        );
        assert_eq!(status.status, "disabled");
        assert!(!status.config.enabled);
        assert_eq!(status.config.egress_profile_id, "or4");
        assert_eq!(status.config.egress_pac_directive, "PROXY");
        assert_eq!(status.config.fallback_proxy, DEFAULT_FALLBACK_PROXY);
        assert_eq!(status.domain_count, default_google_split_domains().len());
    }

    #[test]
    fn generates_deterministic_fail_closed_pac_and_evaluates_correctly() {
        let profile = sample_egress_profile();
        let cfg = BrowserSplitRoutingConfig {
            enabled: true,
            egress_profile_id: "or4".to_owned(),
            egress_pac_directive: "PROXY".to_owned(),
            fallback_proxy: "PROXY 127.0.0.1:7890; DIRECT".to_owned(),
            bypass_local: true,
            domains: vec!["google.com".to_owned(), "googleapis.com".to_owned()],
            sync_to_clash_overlay: false,
            clash_policy_group: None,
        };

        let pac1 = generate_pac_script(&cfg, &profile).unwrap();
        let pac2 = generate_pac_script(&cfg, &profile).unwrap();
        assert_eq!(pac1, pac2);
        assert!(!pac1.contains("dnsResolve"));
        assert!(pac1.contains("return \"PROXY 127.0.0.1:1171\";"));
        assert!(!pac1.contains("PROXY 127.0.0.1:1171; DIRECT"));

        let data_url = pac_script_to_data_url(&pac1);
        assert!(data_url.starts_with(PAC_DATA_URL_PREFIX));
        assert_eq!(
            decode_pac_data_url(&data_url).as_deref(),
            Some(pac1.as_str())
        );

        // Execute the generated PAC in QuickJS to verify exact routing decisions.
        let rt = rquickjs::Runtime::new().unwrap();
        let ctx = rquickjs::Context::full(&rt).unwrap();
        ctx.with(|ctx| {
            let harness = format!(
                "function isPlainHostName(h) {{ return h.indexOf('.') === -1 && h.indexOf(':') === -1; }}\n{pac1}"
            );
            ctx.eval::<(), _>(harness).unwrap();

            let eval_host = |host: &str| -> String {
                ctx.eval::<String, _>(format!(
                    "FindProxyForURL('https://{host}/', '{host}')"
                ))
                .unwrap()
            };

            assert_eq!(eval_host("google.com"), "PROXY 127.0.0.1:1171");
            assert_eq!(eval_host("gemini.google.com"), "PROXY 127.0.0.1:1171");
            assert_eq!(eval_host("GEMINI.GOOGLE.COM."), "PROXY 127.0.0.1:1171");
            assert_eq!(eval_host("clients4.googleapis.com"), "PROXY 127.0.0.1:1171");
            // Suffix boundary: evilgoogle.com must NOT match google.com
            assert_eq!(
                eval_host("evilgoogle.com"),
                "PROXY 127.0.0.1:7890; DIRECT"
            );
            assert_eq!(eval_host("example.com"), "PROXY 127.0.0.1:7890; DIRECT");
            // Local bypass
            assert_eq!(eval_host("localhost"), "DIRECT");
            assert_eq!(eval_host("127.0.0.1"), "DIRECT");
            assert_eq!(eval_host("::1"), "DIRECT");
            assert_eq!(eval_host("intranet"), "DIRECT");
            assert_eq!(eval_host("printer.local"), "DIRECT");
        });

        // SOCKS5 directive + bypass_local: false
        let socks_cfg = BrowserSplitRoutingConfig {
            egress_pac_directive: "SOCKS5".to_owned(),
            bypass_local: false,
            fallback_proxy: "DIRECT".to_owned(),
            ..cfg
        };
        let socks_pac = generate_pac_script(&socks_cfg, &profile).unwrap();
        assert!(socks_pac.contains("return \"SOCKS5 127.0.0.1:1171\";"));
        assert!(!socks_pac.contains("isPlainHostName"));
        assert!(socks_pac.contains("return \"DIRECT\";"));
    }

    #[test]
    fn rejects_pac_injection_and_invalid_browser_split_configs() {
        let profiles = vec![sample_egress_profile()];
        let base = BrowserSplitRoutingConfig {
            enabled: true,
            egress_profile_id: "or4".to_owned(),
            egress_pac_directive: "PROXY".to_owned(),
            fallback_proxy: "PROXY 127.0.0.1:7890; DIRECT".to_owned(),
            bypass_local: true,
            domains: vec!["google.com".to_owned()],
            sync_to_clash_overlay: false,
            clash_policy_group: None,
        };

        // Domain injection attempts
        for bad_domain in [
            "google.com\"; alert(1); //",
            ".google.com",
            "google..com",
            "-google.com",
            "google.com/path",
            "google com",
            "google.com\n",
        ] {
            let mut cfg = base.clone();
            cfg.domains = vec![bad_domain.to_owned()];
            assert!(
                validate_and_normalize_browser_split_config(cfg, &profiles).is_err(),
                "expected invalid domain '{bad_domain}' to be rejected"
            );
        }

        // Fallback proxy injection / malformed attempts
        for bad_fallback in [
            "",
            "PROXY 127.0.0.1:7890\"; return \"DIRECT",
            "HTTP 127.0.0.1:7890",
            "PROXY 127.0.0.1:0",
            "PROXY 127.0.0.1",
            "DIRECT; ; DIRECT",
        ] {
            let mut cfg = base.clone();
            cfg.fallback_proxy = bad_fallback.to_owned();
            assert!(
                validate_and_normalize_browser_split_config(cfg, &profiles).is_err(),
                "expected invalid fallback '{bad_fallback}' to be rejected"
            );
        }

        // Invalid directive
        let mut bad_dir = base.clone();
        bad_dir.egress_pac_directive = "HTTPS".to_owned();
        assert!(validate_and_normalize_browser_split_config(bad_dir, &profiles).is_err());

        // Missing profile
        let mut bad_prof = base.clone();
        bad_prof.egress_profile_id = "nonexistent".to_owned();
        assert!(validate_and_normalize_browser_split_config(bad_prof, &profiles).is_err());

        // Clash sync enabled without policy group
        let mut bad_sync = base.clone();
        bad_sync.sync_to_clash_overlay = true;
        bad_sync.clash_policy_group = None;
        assert!(validate_and_normalize_browser_split_config(bad_sync, &profiles).is_err());

        // Clash policy group with comma
        let mut bad_group = base;
        bad_group.sync_to_clash_overlay = true;
        bad_group.clash_policy_group = Some("Group,DIRECT".to_owned());
        assert!(validate_and_normalize_browser_split_config(bad_group, &profiles).is_err());
    }

    #[test]
    fn managed_plist_apply_preserves_unrelated_keys_detects_drift_and_clears_cleanly() {
        let home = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let plist_path = tmp.path().join("com.google.Chrome.plist");

        save_store_for_home(
            home.path(),
            &NetworkGovernanceStore {
                version: STORE_VERSION,
                profiles: vec![sample_egress_profile()],
                clash_dir: None,
                browser_split_routing: None,
            },
        )
        .unwrap();

        // Pre-populate plist with an unrelated managed Chrome key.
        let mut existing = plist::Dictionary::new();
        existing.insert(
            "HomepageLocation".to_owned(),
            plist::Value::String("https://example.com".to_owned()),
        );
        plist::Value::Dictionary(existing)
            .to_file_xml(&plist_path)
            .unwrap();

        let mock_installer = |path: &Path, payload: Option<&[u8]>| -> Result<(), String> {
            match payload {
                Some(bytes) => fs::write(path, bytes).map_err(|e| e.to_string()),
                None => {
                    if path.exists() {
                        fs::remove_file(path).map_err(|e| e.to_string())?;
                    }
                    Ok(())
                }
            }
        };

        // Save config (enabled=true) -> drifted before apply
        let saved = save_browser_split_routing_for_paths(
            home.path(),
            &plist_path,
            BrowserSplitRoutingConfig {
                enabled: true,
                egress_profile_id: "or4".to_owned(),
                egress_pac_directive: "proxy".to_owned(),
                fallback_proxy: "proxy 127.0.0.1:7890; direct".to_owned(),
                bypass_local: true,
                domains: vec![
                    "GOOGLE.COM".to_owned(),
                    "google.com".to_owned(),
                    "googleapis.com".to_owned(),
                ],
                sync_to_clash_overlay: false,
                clash_policy_group: None,
            },
            true,
            true,
        )
        .unwrap();
        assert_eq!(saved.status, "drifted");
        assert_eq!(saved.config.egress_pac_directive, "PROXY");
        assert_eq!(saved.config.fallback_proxy, "PROXY 127.0.0.1:7890; DIRECT");
        assert_eq!(saved.config.domains, vec!["google.com", "googleapis.com"]);
        assert!(saved.chrome_running);

        // Apply -> applied, and unrelated key preserved
        let applied =
            apply_browser_split_routing_with(home.path(), &plist_path, true, true, mock_installer)
                .unwrap();
        assert_eq!(applied.status.status, "applied");
        assert_eq!(applied.domain_count, 2);
        assert_eq!(
            applied.status.expected_pac_sha256.as_deref(),
            Some(applied.pac_sha256.as_str())
        );
        assert_eq!(
            applied.status.applied_pac_sha256.as_deref(),
            Some(applied.pac_sha256.as_str())
        );

        let on_disk = plist::Value::from_file(&plist_path).unwrap();
        let dict = on_disk.as_dictionary().unwrap();
        assert_eq!(
            dict.get("HomepageLocation").and_then(|v| v.as_string()),
            Some("https://example.com")
        );
        assert_eq!(
            dict.get("ProxyMode").and_then(|v| v.as_string()),
            Some("pac_script")
        );
        assert!(dict
            .get("ProxyPacUrl")
            .and_then(|v| v.as_string())
            .is_some_and(|u| u.starts_with(PAC_DATA_URL_PREFIX)));

        // Mutate domains -> inspect detects drift
        let drifted = save_browser_split_routing_for_paths(
            home.path(),
            &plist_path,
            BrowserSplitRoutingConfig {
                enabled: true,
                egress_profile_id: "or4".to_owned(),
                egress_pac_directive: "PROXY".to_owned(),
                fallback_proxy: "PROXY 127.0.0.1:7890; DIRECT".to_owned(),
                bypass_local: true,
                domains: vec!["google.com".to_owned()],
                sync_to_clash_overlay: false,
                clash_policy_group: None,
            },
            true,
            false,
        )
        .unwrap();
        assert_eq!(drifted.status, "drifted");
        assert_ne!(drifted.expected_pac_sha256, drifted.applied_pac_sha256);

        // Clear -> removes ProxyMode & ProxyPacUrl, keeps HomepageLocation, sets enabled=false
        let cleared =
            clear_browser_split_routing_with(home.path(), &plist_path, true, false, mock_installer)
                .unwrap();
        assert_eq!(cleared.status, "disabled");
        assert!(!cleared.config.enabled);
        assert!(cleared.applied_pac_sha256.is_none());

        let after_clear = plist::Value::from_file(&plist_path).unwrap();
        let after_dict = after_clear.as_dictionary().unwrap();
        assert_eq!(
            after_dict
                .get("HomepageLocation")
                .and_then(|v| v.as_string()),
            Some("https://example.com")
        );
        assert!(after_dict.get("ProxyMode").is_none());
        assert!(after_dict.get("ProxyPacUrl").is_none());

        // When plist has ONLY proxy keys, clear deletes the plist file cleanly
        let clean_plist = tmp.path().join("clean.plist");
        apply_browser_split_routing_with(home.path(), &clean_plist, true, false, mock_installer)
            .unwrap();
        assert!(clean_plist.is_file());
        clear_browser_split_routing_with(home.path(), &clean_plist, true, false, mock_installer)
            .unwrap();
        assert!(!clean_plist.exists());

        // First-time Apply when browser_split_routing is None uses effective default config
        let fresh_home = tempfile::tempdir().unwrap();
        save_store_for_home(
            fresh_home.path(),
            &NetworkGovernanceStore {
                version: STORE_VERSION,
                profiles: vec![sample_egress_profile()],
                clash_dir: None,
                browser_split_routing: None,
            },
        )
        .unwrap();
        let fresh_plist = tmp.path().join("fresh.plist");
        let fresh_applied = apply_browser_split_routing_with(
            fresh_home.path(),
            &fresh_plist,
            true,
            false,
            mock_installer,
        )
        .unwrap();
        assert_eq!(fresh_applied.status.status, "applied");
        assert_eq!(fresh_applied.status.config.egress_profile_id, "or4");
        assert_eq!(
            fresh_applied.domain_count,
            default_google_split_domains().len()
        );

        // First-time Launch when browser_split_routing is None also uses effective default config
        let fresh_store_none = NetworkGovernanceStore {
            version: STORE_VERSION,
            profiles: vec![sample_egress_profile()],
            clash_dir: None,
            browser_split_routing: None,
        };
        let (_, launch_prof, launch_directive, launch_domains, _) =
            prepare_chrome_split_pac_launch(&fresh_store_none, Path::new("/bin/sh"), true, false)
                .unwrap();
        assert_eq!(launch_prof.id, "or4");
        assert_eq!(launch_directive, "PROXY");
        assert_eq!(launch_domains, default_google_split_domains().len());

        // Non-macOS reports unsupported_os and still exposes SSOT default_domains
        let store = load_store_for_home(home.path()).unwrap();
        let non_mac = inspect_browser_split_routing_for_paths(&store, &plist_path, false, false);
        assert_eq!(non_mac.status, "unsupported_os");
        assert_eq!(non_mac.default_domains, default_google_split_domains());
    }

    #[test]
    fn cli_fallback_launch_checks_running_chrome_and_builds_pac_arg() {
        let store = NetworkGovernanceStore {
            version: STORE_VERSION,
            profiles: vec![sample_egress_profile()],
            clash_dir: None,
            browser_split_routing: Some(BrowserSplitRoutingConfig {
                enabled: false,
                egress_profile_id: "or4".to_owned(),
                egress_pac_directive: "PROXY".to_owned(),
                fallback_proxy: "PROXY 127.0.0.1:7890; DIRECT".to_owned(),
                bypass_local: true,
                domains: vec!["google.com".to_owned()],
                sync_to_clash_overlay: false,
                clash_policy_group: None,
            }),
        };

        // Non-macOS blocked
        let err_os = prepare_chrome_split_pac_launch(&store, Path::new("/bin/sh"), false, false)
            .err()
            .unwrap();
        assert!(err_os.contains("macOS"));

        // Running Chrome blocked
        let err_running = prepare_chrome_split_pac_launch(&store, Path::new("/bin/sh"), true, true)
            .err()
            .unwrap();
        assert!(err_running.contains("already running"));

        // Missing binary blocked
        let err_bin = prepare_chrome_split_pac_launch(
            &store,
            Path::new("/nonexistent/Google Chrome"),
            true,
            false,
        )
        .err()
        .unwrap();
        assert!(err_bin.contains("not found"));

        // Valid launch builds exact --proxy-pac-url=<data_url>
        let (cmd, profile, directive, domain_count, pac_sha256) =
            prepare_chrome_split_pac_launch(&store, Path::new("/bin/sh"), true, false).unwrap();
        assert_eq!(profile.id, "or4");
        assert_eq!(directive, "PROXY");
        assert_eq!(domain_count, 1);
        let args: Vec<String> = cmd
            .get_args()
            .filter_map(|a| a.to_str().map(str::to_owned))
            .collect();
        assert_eq!(args.len(), 1);
        let pac_url = args[0].strip_prefix("--proxy-pac-url=").unwrap();
        let decoded = decode_pac_data_url(pac_url).unwrap();
        assert_eq!(sha256_text(&decoded), pac_sha256);
    }

    #[test]
    fn clash_ssot_sync_synthesizes_rules_without_mutating_overlay() {
        let home = tempfile::tempdir().unwrap();
        let clash_dir = home.path().join(".config/clash");
        fs::create_dir_all(clash_dir.join("subscription")).unwrap();
        fs::create_dir_all(clash_dir.join("custom")).unwrap();

        fs::write(
            clash_dir.join("subscription/raw.yaml"),
            "proxies:\n  - name: NodeA\n    type: ss\nproxy-groups:\n  - name: Proxy\n    type: select\n    proxies:\n      - NodeA\nrules:\n  - DOMAIN-SUFFIX,google.com,Proxy\n  - MATCH,Proxy\n",
        )
        .unwrap();
        let overlay_original =
            "output: merged.yaml\nrules_prepend:\n  - DOMAIN-SUFFIX,openai.com,FixedGroup\n";
        let overlay_path = clash_dir.join("custom/overlay.yaml");
        fs::write(&overlay_path, overlay_original).unwrap();

        let cfg = BrowserSplitRoutingConfig {
            enabled: true,
            egress_profile_id: "or4".to_owned(),
            egress_pac_directive: "PROXY".to_owned(),
            fallback_proxy: "PROXY 127.0.0.1:7890; DIRECT".to_owned(),
            bypass_local: true,
            domains: vec!["google.com".to_owned(), "googleapis.com".to_owned()],
            sync_to_clash_overlay: true,
            clash_policy_group: Some("FixedGroup".to_owned()),
        };

        let extra_rules = synthesize_clash_ssot_rules(Some(&cfg));
        assert_eq!(
            extra_rules,
            vec![
                "DOMAIN-SUFFIX,google.com,FixedGroup",
                "DOMAIN-SUFFIX,googleapis.com,FixedGroup",
            ]
        );

        let status_before = inspect_clash_overlay_for_dir(&clash_dir, &extra_rules);
        assert_eq!(status_before.status, "drifted");

        let (out_path, rule_count, _, _) =
            apply_clash_overlay_for_dir(&clash_dir, false, &extra_rules).unwrap();
        // openai.com + google.com (replaces subscription's Proxy rule) + googleapis.com + MATCH,Proxy = 4
        assert_eq!(rule_count, 4);
        let merged = fs::read_to_string(&out_path).unwrap();
        assert!(merged.contains("DOMAIN-SUFFIX,google.com,FixedGroup"));
        assert!(merged.contains("DOMAIN-SUFFIX,googleapis.com,FixedGroup"));
        assert!(!merged.contains("DOMAIN-SUFFIX,google.com,Proxy"));

        // overlay.yaml must remain untouched
        assert_eq!(fs::read_to_string(&overlay_path).unwrap(), overlay_original);

        // Synced right after apply
        let status_synced = inspect_clash_overlay_for_dir(&clash_dir, &extra_rules);
        assert_eq!(status_synced.status, "synced");

        // Adding a domain to SSOT triggers Clash overlay drift detection
        let mut cfg2 = cfg;
        cfg2.domains.push("gstatic.com".to_owned());
        let extra_rules2 = synthesize_clash_ssot_rules(Some(&cfg2));
        let status_drifted = inspect_clash_overlay_for_dir(&clash_dir, &extra_rules2);
        assert_eq!(status_drifted.status, "drifted");
    }

    #[test]
    fn clear_skips_installer_when_plist_has_only_unrelated_mdm_keys() {
        let home = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let plist_path = tmp.path().join("com.google.Chrome.plist");

        save_store_for_home(
            home.path(),
            &NetworkGovernanceStore {
                version: STORE_VERSION,
                profiles: vec![sample_egress_profile()],
                clash_dir: None,
                browser_split_routing: Some(BrowserSplitRoutingConfig {
                    enabled: true,
                    egress_profile_id: "or4".to_owned(),
                    ..BrowserSplitRoutingConfig::default()
                }),
            },
        )
        .unwrap();

        let mut existing = plist::Dictionary::new();
        existing.insert(
            "HomepageLocation".to_owned(),
            plist::Value::String("https://corp.example.com".to_owned()),
        );
        plist::Value::Dictionary(existing)
            .to_file_xml(&plist_path)
            .unwrap();

        let mut installer_called = false;
        let cleared = clear_browser_split_routing_with(
            home.path(),
            &plist_path,
            true,
            false,
            |_, _| -> Result<(), String> {
                installer_called = true;
                Ok(())
            },
        )
        .unwrap();

        assert!(
            !installer_called,
            "installer must not be invoked when ProxyMode/ProxyPacUrl are absent"
        );
        assert_eq!(cleared.status, "disabled");
        assert!(!cleared.config.enabled);
        assert_eq!(cleared.default_domains, default_google_split_domains());
        let on_disk = plist::Value::from_file(&plist_path).unwrap();
        assert_eq!(
            on_disk
                .as_dictionary()
                .and_then(|d| d.get("HomepageLocation"))
                .and_then(|v| v.as_string()),
            Some("https://corp.example.com")
        );
    }

    #[test]
    fn browser_split_status_exposes_ssot_default_domains_across_states() {
        let tmp = tempfile::tempdir().unwrap();
        let plist_path = tmp.path().join("com.google.Chrome.plist");
        let expected = default_google_split_domains();

        // profile_missing state
        let missing_store = NetworkGovernanceStore {
            version: STORE_VERSION,
            profiles: Vec::new(),
            clash_dir: None,
            browser_split_routing: Some(BrowserSplitRoutingConfig {
                enabled: true,
                egress_profile_id: "missing".to_owned(),
                ..BrowserSplitRoutingConfig::default()
            }),
        };
        let missing =
            inspect_browser_split_routing_for_paths(&missing_store, &plist_path, true, false);
        assert_eq!(missing.status, "profile_missing");
        assert_eq!(missing.default_domains, expected);

        // unsupported_os state
        let unsupported =
            inspect_browser_split_routing_for_paths(&missing_store, &plist_path, false, false);
        assert_eq!(unsupported.status, "unsupported_os");
        assert_eq!(unsupported.default_domains, expected);

        // Serializes as camelCase `defaultDomains`
        let json = serde_json::to_value(&missing).unwrap();
        assert_eq!(
            json.get("defaultDomains")
                .and_then(|v| v.as_array())
                .map(Vec::len),
            Some(expected.len())
        );
    }

    #[test]
    fn resolve_egress_probe_proxy_url_matches_directive_protocol() {
        let (http_label, http_url) =
            resolve_egress_probe_proxy_url("PROXY", "127.0.0.1", 1171).unwrap();
        assert!(http_label.contains("PROXY"));
        assert_eq!(http_url, "http://127.0.0.1:1171");

        let (http_lower_label, http_lower_url) =
            resolve_egress_probe_proxy_url("proxy", "127.0.0.1", 1171).unwrap();
        assert!(http_lower_label.contains("PROXY"));
        assert_eq!(http_lower_url, "http://127.0.0.1:1171");

        let (socks_label, socks_url) =
            resolve_egress_probe_proxy_url("SOCKS5", "127.0.0.1", 1171).unwrap();
        assert!(socks_label.contains("SOCKS5"));
        assert_eq!(socks_url, "socks5h://127.0.0.1:1171");

        assert!(resolve_egress_probe_proxy_url("HTTPS", "127.0.0.1", 1171).is_err());
    }

    #[tokio::test]
    async fn verify_egress_ip_for_directive_probes_matching_protocol_and_rejects_mismatch() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        // Spawn a mock HTTP-only proxy: responds 200 with expected IP to HTTP GET requests,
        // and immediately closes non-HTTP (e.g. SOCKS5 0x05) connections.
        let http_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let http_port = http_listener.local_addr().unwrap().port();
        let http_server = std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = http_listener.accept() else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 512];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n > 0 && buf[..n].starts_with(b"GET ") {
                    let body = "198.51.100.10";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                // Non-HTTP (SOCKS5 greeting 0x05...) is dropped without response.
            }
        });

        let mut profile = sample_egress_profile();
        profile.proxy_port = http_port;

        // PROXY directive succeeds against HTTP-only proxy.
        let ok_http =
            verify_egress_ip_for_directive_with_url(&profile, "PROXY", "http://example.invalid/ip")
                .await;
        assert!(
            ok_http.matched,
            "expected HTTP proxy probe to match: {ok_http:?}"
        );
        assert_eq!(ok_http.observed_ip.as_deref(), Some("198.51.100.10"));
        assert!(ok_http.error.is_none());

        // SOCKS5 directive fails against HTTP-only proxy with protocol-specific error.
        let bad_socks = verify_egress_ip_for_directive_with_url(
            &profile,
            "SOCKS5",
            "http://example.invalid/ip",
        )
        .await;
        assert!(!bad_socks.matched);
        let err = bad_socks.error.unwrap_or_default();
        assert!(
            err.contains("SOCKS5") && err.contains("socks5h://"),
            "expected SOCKS5-specific error, got: {err}"
        );
        let _ = http_server.join();

        // Spawn a mock SOCKS5-only listener: drops HTTP requests immediately.
        let socks_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let socks_port = socks_listener.local_addr().unwrap().port();
        let socks_server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = socks_listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 64];
                let _ = stream.read(&mut buf);
                // Not a valid HTTP response -> close connection to simulate SOCKS5-only tunnel.
            }
        });
        profile.proxy_port = socks_port;

        let bad_http =
            verify_egress_ip_for_directive_with_url(&profile, "PROXY", "http://example.invalid/ip")
                .await;
        assert!(!bad_http.matched);
        let err_http = bad_http.error.unwrap_or_default();
        assert!(
            err_http.contains("HTTP CONNECT (PROXY)") && err_http.contains("http://"),
            "expected HTTP CONNECT (PROXY)-specific error, got: {err_http}"
        );
        let _ = socks_server.join();

        // Invalid directive fails closed without network call.
        let invalid =
            verify_egress_ip_for_directive_with_url(&profile, "HTTPS", "http://example.invalid/ip")
                .await;
        assert!(!invalid.matched);
        assert!(invalid
            .error
            .as_deref()
            .is_some_and(|e| e.contains("Invalid egressPacDirective")));
    }
}
