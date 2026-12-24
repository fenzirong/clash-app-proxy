//! Core engine: the shared `AppState` behind every Tauri command.
//!
//! Module map (all owned by Worker A / `rust-core-engine`):
//!
//! | module             | responsibility                                          |
//! |--------------------|---------------------------------------------------------|
//! | [`app_proxy`]      | rule injection + `runtime-config.yaml` merge            |
//! | [`config_manager`] | data directory, JSON/YAML persistence, profile seeding   |
//! | [`controller`]     | Mihomo controller HTTP client                           |
//! | [`mihomo`]         | core binary discovery + child process lifecycle         |
//! | [`sysproxy`]       | OS-level proxy switch                                   |
//! | [`tools`]          | autostart, IP/connectivity probes, core update, WebDAV  |
//!
//! `AppState` exposes plain `snake_case` methods with the exact signatures the
//! IPC layer expects, so `commands/*.rs` stays a thin wrapper:
//!
//! ```text
//! get_core_status  -> AppState::get_core_status
//! start_core       -> AppState::start_core
//! ...              -> one method per command
//! ```
//!
//! Locking rules for everything below:
//!  * every field is a `std::sync::Mutex` (short critical sections, no I/O)
//!  * a guard is **never** held across an `.await` — values are cloned out first,
//!    which keeps every returned future `Send` (a hard requirement for Tauri)
//!  * poisoned mutexes are recovered instead of panicking: a failed command must
//!    never take the whole GUI down

pub mod app_proxy;
pub mod config_manager;
pub mod controller;
pub mod mihomo;
pub mod sysproxy;
pub mod tools;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::models::{
    AndroidVpnLaunchSpec, AppProxyConfig, AppProxyMode, AppRuleAction, AppSettings, BackupSummary,
    ConnectivityTargetResult, CoreReleaseInfo, CoreStatus, DnsConfig, IpInfoResult, ProfileItem,
    ProxyMode, UserRule, WebDavConfig,
};

pub use app_proxy::{
    compute_injected_rules, compute_user_rules, merge_runtime_config, merge_runtime_config_full,
    WHITELIST_TERMINAL_RULE,
};

use app_proxy::strip_missing_geo_references;

use config_manager::ConfigManager;
use controller::ControllerClient;
use mihomo::MihomoManager;

/// How long `start_core` waits for the controller to answer: 60 × 250 ms = 15 s.
///
/// The budget covers slow discs (cold antivirus scan of a 40 MB core binary) and
/// slow Android devices, while the wait loop below still gives up the instant the
/// child process dies — so a dead core costs milliseconds, not the whole budget.
const CONTROLLER_BOOT_ATTEMPTS: u32 = 60;
const CONTROLLER_BOOT_INTERVAL: Duration = Duration::from_millis(250);

/// Per-attempt subscription download budget. Panels behind slow edges need more
/// than the 10 s controller timeout, but a hung TCP connect must not hang the UI.
const SUBSCRIPTION_TIMEOUT: Duration = Duration::from_secs(25);

/// Redirect budget for a subscription download (short-link services chain 3-4).
const SUBSCRIPTION_MAX_REDIRECTS: usize = 10;

/// Clash client identities tried in order for every download route.
///
/// Panels whitelist a specific client string: Verge works almost everywhere,
/// `clash.meta` covers panels that only match the core name, and the legacy
/// `ClashforWindows` string is still the only one some old deployments accept.
const SUBSCRIPTION_UAS: [&str; 3] = [
    "clash-verge/v2.1.0",
    "clash.meta/v1.19.0",
    "ClashforWindows/0.20.39",
];

/// Statuses that mean "the panel rejected our identity", not "the link is wrong".
const UA_RETRY_STATUSES: [u16; 4] = [400, 403, 406, 502];

/// Error shown when the subscription URL answers with a web page.
const HTML_SUBSCRIPTION_ERROR: &str =
    "订阅地址返回了 HTML 网页而非 Clash 配置，请检查订阅链接或是否需要开启代理后重试";

/// Lock a mutex, recovering the value if another thread panicked while holding it.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/* ------------------------------------------------------------------------- *
 * Subscription response metadata
 * ------------------------------------------------------------------------- */

/// Quota / home-page metadata carried by subscription HTTP headers.
///
/// Clash panels advertise the quota in `subscription-userinfo` and the provider's
/// dashboard in `profile-web-page-url`; neither lives inside the YAML, so a
/// refresh has to capture them from the response itself.
#[derive(Debug, Clone, Default)]
struct SubscriptionMeta {
    upload: u64,
    download: u64,
    total: u64,
    expire: Option<u64>,
    home_url: Option<String>,
    /// Whether a `subscription-userinfo` header was actually present. Without
    /// this flag a refresh whose response omits the header would silently zero
    /// the quota the UI is already showing.
    userinfo_present: bool,
    /// Filename advertised by `content-disposition`. Panels send a human name
    /// (`My Provider.yaml`), which is far better than "本地配置" when the user
    /// imports a subscription without typing one.
    file_name: Option<String>,
}

/// Capture `subscription-userinfo` / `profile-web-page-url` from a response.
fn capture_subscription_meta(headers: &reqwest::header::HeaderMap) -> SubscriptionMeta {
    let mut meta = SubscriptionMeta::default();

    if let Some(raw) = header_value(headers, "subscription-userinfo") {
        let (upload, download, total, expire) = config_manager::parse_subscription_userinfo(&raw);
        meta.upload = upload;
        meta.download = download;
        meta.total = total;
        meta.expire = expire;
        meta.userinfo_present = true;
    }

    if let Some(raw) = header_value(headers, "profile-web-page-url") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            meta.home_url = Some(trimmed.to_string());
        }
    }

    // `content-disposition: attachment; filename="Provider.yaml"` — the only
    // place a panel tells us what the subscription is called.
    if let Some(raw) = header_value(headers, "content-disposition") {
        meta.file_name = filename_from_content_disposition(&raw);
    }

    meta
}

/// Pull the filename out of a `content-disposition` header.
///
/// Handles both the plain form (`filename="Provider.yaml"`) and RFC 5987
/// (`filename*=UTF-8''Provider.yaml`), and drops the `.yaml`/`.yml`/`.txt`
/// suffix because the result is used directly as a profile name.
fn filename_from_content_disposition(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();

    let value = if let Some(idx) = lower.find("filename*=") {
        let rest = raw[idx + "filename*=".len()..].trim();
        let rest = rest.split(';').next().unwrap_or(rest);
        // `UTF-8''name` — drop the charset/language prefix.
        let rest = rest.rsplit_once("''").map(|(_, name)| name).unwrap_or(rest);
        percent_decode(rest.trim().trim_matches('"'))
    } else if let Some(idx) = lower.find("filename=") {
        let rest = raw[idx + "filename=".len()..].trim();
        let rest = rest.split(';').next().unwrap_or(rest);
        percent_decode(rest.trim().trim_matches('"'))
    } else {
        return None;
    };

    let name = value.trim();
    if name.is_empty() {
        return None;
    }

    let stem = name
        .trim_end_matches(".yaml")
        .trim_end_matches(".yml")
        .trim_end_matches(".txt")
        .trim();
    if stem.is_empty() {
        return None;
    }

    Some(stem.to_string())
}

fn header_value(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

/* ------------------------------------------------------------------------- *
 * Subscription content: normalisation, Base64, share-link conversion
 * ------------------------------------------------------------------------- */

/// Keys that mark a YAML document as a Clash/Mihomo config. Any one of them is
/// enough: some providers ship only `proxy-providers`, some only `proxies`.
const CLASH_MARKER_KEYS: [&str; 6] = [
    "proxies",
    "proxy-groups",
    "proxy-providers",
    "rules",
    "port",
    "mixed-port",
];

/// Share-link schemes a V2Ray/SS subscription may contain instead of Clash YAML.
const SHARE_URI_SCHEMES: [&str; 6] = [
    "ss://",
    "vmess://",
    "vless://",
    "trojan://",
    "hysteria2://",
    "hy2://",
];

/// Name of the generated selector group.
const GENERATED_PROXY_GROUP: &str = "PROXY";

/// Name of the generated latency-tested group.
const GENERATED_AUTO_GROUP: &str = "AUTO";

/// Probe URL used by the generated `AUTO` group (`generate_204` answers fast and
/// costs no bandwidth).
const GENERATED_TEST_URL: &str = "http://www.gstatic.com/generate_204";

/// Turn a downloaded subscription body into a Clash YAML document.
///
/// Real-world panels serve three different things under the same URL:
///
/// 1. plain Clash YAML (optionally with a UTF-8 BOM),
/// 2. the same YAML wrapped in Base64 (all `clash.meta` "subscribe" exports),
/// 3. a Base64 blob containing `ss://` / `vmess://` / `trojan://` share links.
///
/// All three are accepted; anything else (an HTML error page, a JSON API error)
/// is rejected with an actionable Chinese message instead of being written to
/// disk and blowing up the core at startup.
fn normalize_subscription_yaml(raw: &str) -> Result<String, String> {
    let text = trim_subscription_text(raw);
    if text.is_empty() {
        return Err("订阅内容为空".to_string());
    }

    // Cloudflare challenges, 404 pages and panel login walls all land here.
    if looks_like_html(text) {
        return Err(HTML_SUBSCRIPTION_ERROR.to_string());
    }

    // 1) Already a Clash config — the overwhelmingly common case.
    if let Ok(map) = serde_yaml::from_str::<serde_yaml::Mapping>(text) {
        if is_clash_like_mapping(&map) {
            return Ok(text.to_string());
        }
    }

    // 2) Base64-wrapped payload.
    let decoded = base64_decode_candidates(text);
    for candidate in &decoded {
        if looks_like_html(candidate) {
            continue;
        }
        if let Ok(map) = serde_yaml::from_str::<serde_yaml::Mapping>(candidate) {
            if is_clash_like_mapping(&map) {
                return Ok(candidate.trim().to_string());
            }
        }
    }

    // 3) Share links, plain or Base64-wrapped → generate a Clash config.
    if contains_share_uri(text) {
        return build_clash_yaml_from_share_links(text);
    }
    for candidate in &decoded {
        if contains_share_uri(candidate) {
            return build_clash_yaml_from_share_links(candidate);
        }
    }

    // 4) Valid YAML but not a Clash document (e.g. a JSON error object).
    if serde_yaml::from_str::<serde_yaml::Value>(text).is_ok() {
        return Err(
            "订阅内容不是 Clash 配置：缺少 proxies / proxy-groups / rules 等字段".to_string(),
        );
    }

    Err("无法识别的订阅内容：既不是 Clash YAML，也不是 Base64 或节点分享链接".to_string())
}

/// Strip the UTF-8 BOM and surrounding whitespace.
///
/// Windows-native editors and some panels prepend `\u{feff}`, which makes
/// `serde_yaml` fail on the first key and looks like a corrupt subscription.
fn trim_subscription_text(raw: &str) -> &str {
    raw.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}')
}

/// Whether the body is a web page rather than a config document.
fn looks_like_html(text: &str) -> bool {
    let head: String = text.chars().take(512).collect::<String>().to_lowercase();
    let head = head.trim_start();
    ["<!doctype", "<html", "<head", "<body", "<?xml", "<!--"]
        .iter()
        .any(|needle| head.starts_with(needle))
}

fn is_clash_like_mapping(map: &serde_yaml::Mapping) -> bool {
    map.keys().any(|key| match key {
        serde_yaml::Value::String(name) => CLASH_MARKER_KEYS.contains(&name.as_str()),
        _ => false,
    })
}

/// Try every Base64 alphabet a subscription may use, de-duplicated.
///
/// Panels emit standard Base64, URL-safe Base64, with or without `=` padding,
/// and frequently wrap the blob into 76-column lines.
fn base64_decode_candidates(text: &str) -> Vec<String> {
    let cleaned: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    if cleaned.len() < 8 {
        return Vec::new();
    }
    // Cheap pre-check: anything outside the alphabet is not Base64 at all.
    if !cleaned
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '-' | '_' | '='))
    {
        return Vec::new();
    }

    let mut out: Vec<String> = Vec::new();
    for engine in [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD] {
        if let Ok(bytes) = engine.decode(cleaned.as_bytes()) {
            if let Ok(decoded) = String::from_utf8(bytes) {
                if !decoded.trim().is_empty() && !out.iter().any(|seen| seen == &decoded) {
                    out.push(decoded);
                }
            }
        }
    }

    out
}

/// First successful Base64 decoding (used for `ss://` userinfo and `vmess://`).
fn base64_decode_first(text: &str) -> Option<String> {
    base64_decode_candidates(text).into_iter().next()
}

fn contains_share_uri(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    SHARE_URI_SCHEMES
        .iter()
        .any(|scheme| lower.contains(scheme))
}

/// Convert a list of share links into a complete, dependency-free Clash config.
///
/// The generated document carries no `GEOIP`/`GEOSITE` rules on purpose: those
/// need `geoip.metadb`, and a subscription imported before the database exists
/// would otherwise fail to load.
fn build_clash_yaml_from_share_links(text: &str) -> Result<String, String> {
    let mut proxies: Vec<serde_yaml::Mapping> = Vec::new();
    let mut names: HashMap<String, u32> = HashMap::new();
    let mut seen_links = 0usize;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }

        // One link per line is the norm; tolerate space/tab separated lists.
        for token in line.split(|ch: char| ch.is_whitespace() || ch == ',') {
            let token = token.trim();
            if !contains_share_uri(token) {
                continue;
            }
            seen_links += 1;
            let Some(mut proxy) = parse_share_link(token) else {
                log::warn!("跳过无法解析的分享链接: {}", redact_link(token));
                continue;
            };

            // Names are user-visible keys inside `proxy-groups`, so they must be
            // unique even when a provider ships duplicated entries.
            let base = proxy
                .iter()
                .find_map(|(key, value)| match (key, value) {
                    (serde_yaml::Value::String(name), serde_yaml::Value::String(value))
                        if name == "name" =>
                    {
                        Some(value.clone())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| format!("node-{}", proxies.len() + 1));

            let counter = names.entry(base.clone()).or_insert(0);
            *counter += 1;
            let unique = if *counter == 1 {
                base
            } else {
                format!("{base}-{}", *counter)
            };
            put(&mut proxy, "name", unique);
            proxies.push(proxy);
        }
    }

    if proxies.is_empty() {
        return Err(if seen_links == 0 {
            "订阅内容没有可识别的节点".to_string()
        } else {
            format!("订阅中的 {seen_links} 个节点分享链接都无法解析")
        });
    }

    let proxy_names: Vec<serde_yaml::Value> = proxies
        .iter()
        .filter_map(|proxy| {
            proxy
                .iter()
                .find(|(key, _)| matches!(key, serde_yaml::Value::String(name) if name == "name"))
                .map(|(_, value)| value.clone())
        })
        .collect();

    let proxy_values: Vec<serde_yaml::Value> = proxies
        .into_iter()
        .map(serde_yaml::Value::Mapping)
        .collect();

    // `PROXY` selects between the auto group and every single node; `AUTO`
    // url-tests the whole pool so "just works" is the default behaviour.
    let mut select_group = serde_yaml::Mapping::new();
    put(&mut select_group, "name", GENERATED_PROXY_GROUP);
    put(&mut select_group, "type", "select");
    let mut select_members = vec![serde_yaml::Value::String(
        GENERATED_AUTO_GROUP.to_string(),
    )];
    select_members.extend(proxy_names.iter().cloned());
    put(
        &mut select_group,
        "proxies",
        serde_yaml::Value::Sequence(select_members),
    );

    let mut auto_group = serde_yaml::Mapping::new();
    put(&mut auto_group, "name", GENERATED_AUTO_GROUP);
    put(&mut auto_group, "type", "url-test");
    put(&mut auto_group, "url", GENERATED_TEST_URL);
    put(&mut auto_group, "interval", 300u64);
    put(&mut auto_group, "tolerance", 50u64);
    put(
        &mut auto_group,
        "proxies",
        serde_yaml::Value::Sequence(proxy_names),
    );

    let rules: Vec<serde_yaml::Value> = [
        "DOMAIN-SUFFIX,lan,DIRECT",
        "IP-CIDR,127.0.0.0/8,DIRECT,no-resolve",
        "IP-CIDR,10.0.0.0/8,DIRECT,no-resolve",
        "IP-CIDR,172.16.0.0/12,DIRECT,no-resolve",
        "IP-CIDR,192.168.0.0/16,DIRECT,no-resolve",
        "IP-CIDR6,::1/128,DIRECT,no-resolve",
        "MATCH,PROXY",
    ]
    .iter()
    .map(|rule| serde_yaml::Value::String((*rule).to_string()))
    .collect();

    let mut doc = serde_yaml::Mapping::new();
    put(&mut doc, "mixed-port", 7890u64);
    put(&mut doc, "allow-lan", false);
    put(&mut doc, "mode", "rule");
    put(&mut doc, "log-level", "info");
    put(&mut doc, "proxies", serde_yaml::Value::Sequence(proxy_values));
    put(
        &mut doc,
        "proxy-groups",
        serde_yaml::Value::Sequence(vec![
            serde_yaml::Value::Mapping(select_group),
            serde_yaml::Value::Mapping(auto_group),
        ]),
    );
    put(&mut doc, "rules", serde_yaml::Value::Sequence(rules));

    serde_yaml::to_string(&doc).map_err(|err| format!("生成 Clash 配置失败: {err}"))
}

/// Never log a credential-bearing share link in full.
fn redact_link(link: &str) -> String {
    let visible: String = link.chars().take(24).collect();
    format!("{visible}…")
}

/// Dispatch one share link to its scheme parser.
fn parse_share_link(link: &str) -> Option<serde_yaml::Mapping> {
    let lower = link.to_ascii_lowercase();
    if lower.starts_with("ss://") {
        parse_ss_link(link)
    } else if lower.starts_with("vmess://") {
        parse_vmess_link(link)
    } else if lower.starts_with("vless://") {
        parse_vless_link(link)
    } else if lower.starts_with("trojan://") {
        parse_trojan_link(link)
    } else if lower.starts_with("hy2://") {
        parse_hysteria2_link(link, "hy2://".len())
    } else if lower.starts_with("hysteria2://") {
        parse_hysteria2_link(link, "hysteria2://".len())
    } else {
        None
    }
}

/// `ss://` accepts two layouts: SIP002 (`ss://BASE64(method:pass)@host:port`) and
/// the legacy fully-Base64 form (`ss://BASE64(method:pass@host:port)`).
fn parse_ss_link(link: &str) -> Option<serde_yaml::Mapping> {
    let body = &link["ss://".len()..];
    let (body, name) = split_fragment(body);
    let body = body.split('?').next().unwrap_or(body);

    let (userinfo, server, port) = match body.rfind('@') {
        Some(at) => {
            let userinfo = match base64_decode_first(&body[..at]) {
                Some(decoded) if decoded.contains(':') => decoded,
                _ => percent_decode(&body[..at]),
            };
            let (server, port) = split_host_port(&body[at + 1..])?;
            (userinfo, server, port)
        }
        None => {
            // Legacy: everything is one Base64 blob.
            let decoded = base64_decode_first(body)?;
            let at = decoded.rfind('@')?;
            let (server, port) = split_host_port(&decoded[at + 1..])?;
            (decoded[..at].to_string(), server, port)
        }
    };

    let (cipher, password) = userinfo.split_once(':')?;
    let cipher = cipher.trim();
    if cipher.is_empty() {
        return None;
    }

    let mut proxy = serde_yaml::Mapping::new();
    put(&mut proxy, "name", proxy_display_name(name, "ss", &server, port));
    put(&mut proxy, "type", "ss");
    put(&mut proxy, "server", server);
    put(&mut proxy, "port", u64::from(port));
    put(&mut proxy, "cipher", cipher);
    put(&mut proxy, "password", password);
    put(&mut proxy, "udp", true);
    Some(proxy)
}

/// `vmess://BASE64(JSON)` — every field is a string, `port` may be a number.
fn parse_vmess_link(link: &str) -> Option<serde_yaml::Mapping> {
    let body = &link["vmess://".len()..];
    let body = body.split('#').next().unwrap_or(body).trim();
    let json_text = base64_decode_first(body)?;
    let value: serde_json::Value = serde_json::from_str(&json_text).ok()?;

    let server = json_text_field(&value, "add")?;
    let port = json_port_field(&value, "port")?;
    let uuid = json_text_field(&value, "id")?;

    let mut proxy = serde_yaml::Mapping::new();
    put(
        &mut proxy,
        "name",
        proxy_display_name(
            json_text_field(&value, "ps"),
            "vmess",
            &server,
            port,
        ),
    );
    put(&mut proxy, "type", "vmess");
    put(&mut proxy, "server", server);
    put(&mut proxy, "port", u64::from(port));
    put(&mut proxy, "uuid", uuid);
    put(
        &mut proxy,
        "alterId",
        json_port_field(&value, "aid").unwrap_or(0) as u64,
    );
    put(
        &mut proxy,
        "cipher",
        json_text_field(&value, "scy").unwrap_or_else(|| "auto".to_string()),
    );
    put(&mut proxy, "udp", true);

    let network = json_text_field(&value, "net")
        .unwrap_or_else(|| "tcp".to_string())
        .to_lowercase();
    if network != "tcp" {
        put(&mut proxy, "network", network.clone());
    }
    if matches!(network.as_str(), "ws" | "httpupgrade") {
        apply_ws_options(
            &mut proxy,
            json_text_field(&value, "path").as_deref(),
            json_text_field(&value, "host").as_deref(),
        );
    }

    let tls = json_text_field(&value, "tls").unwrap_or_default().to_lowercase();
    if tls == "tls" || tls == "reality" {
        put(&mut proxy, "tls", true);
        if let Some(sni) = json_text_field(&value, "sni")
            .or_else(|| json_text_field(&value, "host"))
            .filter(|value| !value.trim().is_empty())
        {
            put(&mut proxy, "servername", sni);
        }
    }

    Some(proxy)
}

fn parse_vless_link(link: &str) -> Option<serde_yaml::Mapping> {
    let (userinfo, server, port, name, query) = split_authority_link(link, "vless://".len())?;
    let uuid = percent_decode(&userinfo);
    if uuid.trim().is_empty() {
        return None;
    }

    let mut proxy = serde_yaml::Mapping::new();
    put(&mut proxy, "name", proxy_display_name(name, "vless", &server, port));
    put(&mut proxy, "type", "vless");
    put(&mut proxy, "server", server);
    put(&mut proxy, "port", u64::from(port));
    put(&mut proxy, "uuid", uuid.trim().to_string());
    put(&mut proxy, "udp", true);

    let security = query.get("security").cloned().unwrap_or_default();
    if security.eq_ignore_ascii_case("tls") || security.eq_ignore_ascii_case("reality") {
        put(&mut proxy, "tls", true);
        if let Some(sni) = query
            .get("sni")
            .or_else(|| query.get("peer"))
            .or_else(|| query.get("host"))
            .filter(|value| !value.trim().is_empty())
        {
            put(&mut proxy, "servername", sni.clone());
        }
    }
    if let Some(flow) = query.get("flow").filter(|value| !value.trim().is_empty()) {
        put(&mut proxy, "flow", flow.clone());
    }

    let network = query
        .get("type")
        .cloned()
        .unwrap_or_else(|| "tcp".to_string())
        .to_lowercase();
    if network != "tcp" {
        put(&mut proxy, "network", network.clone());
    }
    if matches!(network.as_str(), "ws" | "httpupgrade") {
        apply_ws_options(
            &mut proxy,
            query.get("path").map(String::as_str),
            query.get("host").map(String::as_str),
        );
    }

    Some(proxy)
}

fn parse_trojan_link(link: &str) -> Option<serde_yaml::Mapping> {
    let (userinfo, server, port, name, query) = split_authority_link(link, "trojan://".len())?;
    let password = percent_decode(&userinfo);
    if password.trim().is_empty() {
        return None;
    }

    let mut proxy = serde_yaml::Mapping::new();
    put(
        &mut proxy,
        "name",
        proxy_display_name(name, "trojan", &server, port),
    );
    put(&mut proxy, "type", "trojan");
    put(&mut proxy, "server", server);
    put(&mut proxy, "port", u64::from(port));
    put(&mut proxy, "password", password);
    put(&mut proxy, "udp", true);

    if let Some(sni) = query
        .get("sni")
        .or_else(|| query.get("peer"))
        .or_else(|| query.get("host"))
        .filter(|value| !value.trim().is_empty())
    {
        put(&mut proxy, "sni", sni.clone());
    }
    if query_flag(&query, "allowinsecure") || query_flag(&query, "insecure") {
        put(&mut proxy, "skip-cert-verify", true);
    }

    let network = query
        .get("type")
        .cloned()
        .unwrap_or_else(|| "tcp".to_string())
        .to_lowercase();
    if matches!(network.as_str(), "ws" | "httpupgrade") {
        put(&mut proxy, "network", network);
        apply_ws_options(
            &mut proxy,
            query.get("path").map(String::as_str),
            query.get("host").map(String::as_str),
        );
    }

    Some(proxy)
}

/// `hysteria2://password@host:port?sni=…&insecure=1#name`
fn parse_hysteria2_link(link: &str, scheme_len: usize) -> Option<serde_yaml::Mapping> {
    let (userinfo, server, port, name, query) = split_authority_link(link, scheme_len)?;
    let password = percent_decode(&userinfo);

    let mut proxy = serde_yaml::Mapping::new();
    put(
        &mut proxy,
        "name",
        proxy_display_name(name, "hysteria2", &server, port),
    );
    put(&mut proxy, "type", "hysteria2");
    put(&mut proxy, "server", server);
    put(&mut proxy, "port", u64::from(port));
    if !password.trim().is_empty() {
        put(&mut proxy, "password", password);
    }

    if let Some(sni) = query
        .get("sni")
        .or_else(|| query.get("peer"))
        .filter(|value| !value.trim().is_empty())
    {
        put(&mut proxy, "sni", sni.clone());
    }
    if query_flag(&query, "insecure") || query_flag(&query, "allowinsecure") {
        put(&mut proxy, "skip-cert-verify", true);
    }

    Some(proxy)
}

/// Split `userinfo@host:port?query#fragment` (already past the scheme).
fn split_authority_link(
    link: &str,
    scheme_len: usize,
) -> Option<(String, String, u16, Option<String>, HashMap<String, String>)> {
    let body = &link[scheme_len..];
    let (body, name) = split_fragment(body);
    let (body, query) = match body.find('?') {
        Some(idx) => (&body[..idx], parse_query(&body[idx + 1..])),
        None => (body, HashMap::new()),
    };

    let at = body.rfind('@')?;
    let userinfo = body[..at].to_string();
    let (server, port) = split_host_port(&body[at + 1..])?;

    Some((userinfo, server, port, name, query))
}

fn proxy_display_name(
    candidate: Option<String>,
    kind: &str,
    server: &str,
    port: u16,
) -> String {
    candidate
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| format!("{kind}-{server}-{port}"))
}

fn apply_ws_options(
    proxy: &mut serde_yaml::Mapping,
    path: Option<&str>,
    host: Option<&str>,
) {
    let path = path.map(str::trim).filter(|value| !value.is_empty()).unwrap_or("/");

    let mut ws = serde_yaml::Mapping::new();
    put(&mut ws, "path", path);
    if let Some(host) = host.map(str::trim).filter(|value| !value.is_empty()) {
        let mut headers = serde_yaml::Mapping::new();
        put(&mut headers, "Host", host);
        put(&mut ws, "headers", serde_yaml::Value::Mapping(headers));
    }

    put(proxy, "ws-opts", serde_yaml::Value::Mapping(ws));
}

fn put<V: Into<serde_yaml::Value>>(map: &mut serde_yaml::Mapping, key: &str, value: V) {
    map.insert(serde_yaml::Value::String(key.to_string()), value.into());
}

/// `#fragment` is the display name; everything after `#` is percent-encoded.
fn split_fragment(input: &str) -> (&str, Option<String>) {
    match input.find('#') {
        Some(idx) => (&input[..idx], Some(percent_decode(&input[idx + 1..]))),
        None => (input, None),
    }
}

/// `a=1&b=2` → lowercase-key map with percent-decoded values.
fn parse_query(query: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = match pair.find('=') {
            Some(idx) => (&pair[..idx], &pair[idx + 1..]),
            None => (pair, ""),
        };
        out.insert(percent_decode(key).to_lowercase(), percent_decode(value));
    }
    out
}

fn query_flag(query: &HashMap<String, String>, key: &str) -> bool {
    matches!(
        query.get(key).map(|value| value.trim().to_lowercase()),
        Some(value) if value == "1" || value == "true" || value == "yes"
    )
}

/// `host:port`, also handling the bracketed IPv6 form `[::1]:443`.
fn split_host_port(input: &str) -> Option<(String, u16)> {
    let input = input.trim().trim_end_matches('/');

    let (server, port_text) = if let Some(rest) = input.strip_prefix('[') {
        let end = rest.find(']')?;
        let tail = rest[end + 1..].strip_prefix(':')?;
        (&rest[..end], tail)
    } else {
        let idx = input.rfind(':')?;
        (&input[..idx], &input[idx + 1..])
    };

    let port: u16 = port_text.trim().parse().ok()?;
    if server.trim().is_empty() || port == 0 {
        return None;
    }

    Some((server.trim().to_string(), port))
}

/// Percent-decode a URI component (`%E8%8A%82` → `节`); invalid escapes are kept
/// verbatim instead of failing the whole node.
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }

    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn json_text_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|field| match field {
            serde_json::Value::String(text) => Some(text.trim().to_string()),
            serde_json::Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .filter(|text| !text.is_empty())
}

/// Vmess JSON encodes ports as either `"443"` or `443`.
fn json_port_field(value: &serde_json::Value, key: &str) -> Option<u16> {
    let field = value.get(key)?;
    match field {
        serde_json::Value::Number(number) => number.as_u64().and_then(|port| u16::try_from(port).ok()),
        serde_json::Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/* ------------------------------------------------------------------------- *
 * Subscription download: resilient multi-strategy fetcher
 * ------------------------------------------------------------------------- */

/// Network path used by one download attempt.
///
/// The three routes exist because subscription failures are almost always about
/// *reachability*, and each failure mode needs a different exit: a stale OS
/// system proxy, a panel only reachable through the tunnel we already run, or a
/// plain direct connection.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SubscriptionRoute {
    /// User-supplied temporary proxy URL from the import modal (tried first).
    CustomProxy(String),
    /// Default client behaviour, with the OS proxy URL resolved up front.
    ///
    /// The URL is carried in the variant because `reqwest` is built with
    /// `default-features = false` and therefore never reads the Windows registry
    /// by itself; without this the route is indistinguishable from `Direct`.
    SystemProxy(String),
    /// Tunnel through our own mixed inbound (`127.0.0.1:<mixed_port>`).
    LocalCore(u16),
    /// Another local proxy listening on common Clash/V2Ray ports (e.g. 7897/10809).
    DetectedLocalProxy(u16),
    /// Ignore every proxy setting.
    Direct,
    /// Direct connection pinned to an IPv4 address resolved via DoH (223.5.5.5),
    /// bypassing broken IPv6 and Fake-IP UDP/53 hijacking.
    DirectDoH {
        host: String,
        addr: std::net::SocketAddr,
    },
}

impl SubscriptionRoute {
    fn label(&self) -> String {
        match self {
            Self::CustomProxy(url) => format!("自定义代理 {url}"),
            Self::SystemProxy(url) => format!("系统代理 {url}"),
            Self::LocalCore(port) => format!("本地内核 127.0.0.1:{port}"),
            Self::DetectedLocalProxy(port) => format!("本机代理 127.0.0.1:{port}"),
            Self::Direct => "直连".to_string(),
            Self::DirectDoH { addr, .. } => format!("直连(DoH {addr})"),
        }
    }
}

/// Normalize a user-provided proxy string (e.g. `127.0.0.1:7897` -> `http://127.0.0.1:7897`).
fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        Some(trimmed.to_string())
    } else {
        Some(format!("http://{trimmed}"))
    }
}

/// Deep-link schemes behind a provider's “一键导入” button.
const CLASH_DEEP_LINK_SCHEMES: [&str; 3] = ["clash://", "clash-verge://", "mihomo://"];

/// Unwrap a `clash://install-config?url=...&name=...` deep link.
///
/// Providers' one-click buttons produce links like
///
/// ```text
/// clash://install-config?url=https%3A%2F%2Fsub.example.com%2Fapi%2Fv1%2Fclient%2Fsubscribe%3Ftoken%3Dabc&name=MySub
/// ```
///
/// which the downloader cannot use as-is: the real subscription is the
/// percent-encoded `url` parameter, and `name` becomes the profile title when the
/// user typed nothing. Anything that is not one of those schemes is returned
/// trimmed and otherwise untouched, so the caller can call this unconditionally
/// before validating the URL.
///
/// The payload is taken verbatim up to the first trailing `&name=` / `&insert=`
/// marker, which keeps *unencoded* payloads (`url=https://…?token=abc&flag=clash`)
/// intact while still separating an encoded payload from its own parameters.
fn unwrap_clash_deep_link(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim().trim_matches('"').trim();
    let lowered = trimmed.to_ascii_lowercase();

    let Some(scheme) = CLASH_DEEP_LINK_SCHEMES
        .iter()
        .find(|scheme| lowered.starts_with(**scheme))
    else {
        return (trimmed.to_string(), None);
    };

    // The schemes are pure ASCII, so both strings share the same byte offsets.
    let rest = &trimmed[scheme.len()..];
    let Some(query_start) = rest.find('?') else {
        return (trimmed.to_string(), None);
    };
    let query = &rest[query_start + 1..];

    // Locate `url=` as a whole parameter, not as the tail of another key.
    let mut url_start: Option<usize> = None;
    let mut offset = 0usize;
    for part in query.split('&') {
        if part.len() >= 4 && part[..4].eq_ignore_ascii_case("url=") {
            url_start = Some(offset + 4);
            break;
        }
        offset += part.len() + 1;
    }
    let Some(url_start) = url_start else {
        return (trimmed.to_string(), None);
    };

    let mut payload = &query[url_start..];
    for marker in ["&name=", "&NAME=", "&insert="] {
        if let Some(index) = payload.find(marker) {
            payload = &payload[..index];
        }
    }

    let decoded_url = percent_decode(payload).trim().to_string();
    if decoded_url.is_empty() {
        return (trimmed.to_string(), None);
    }

    let name = parse_query(query)
        .get("name")
        .map(|value| percent_decode(value))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    (decoded_url, name)
}

/// Quickly probe common local Clash/V2Ray proxy ports on `127.0.0.1` so users
/// running another proxy client (e.g. Clash Verge on 7897 or v2rayN on 10809)
/// can import GFW-blocked subscriptions automatically.
async fn probe_local_proxy_ports(exclude_port: Option<u16>) -> Vec<u16> {
    const COMMON_PORTS: [u16; 6] = [7897, 7890, 7891, 10809, 10808, 20171];
    let mut found = Vec::new();
    for port in COMMON_PORTS {
        if exclude_port == Some(port) {
            continue;
        }
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        if matches!(
            tokio::time::timeout(Duration::from_millis(150), tokio::net::TcpStream::connect(addr))
                .await,
            Ok(Ok(_))
        ) {
            found.push(port);
        }
    }
    found
}

/* ---------------------- native `curl` last-resort route ------------------ */

/// Name of the OS `curl` binary for this platform.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn curl_binary() -> &'static str {
    if cfg!(windows) {
        "curl.exe"
    } else {
        "curl"
    }
}

/// Last-resort download through the operating system's own `curl`.
///
/// `reqwest` here ships **bundled rustls**, which ignores the OS certificate
/// store. Panels with a private CA (or a MITM box whose root only exists in the
/// Windows/Linux trust store) therefore fail on every `reqwest` route while
/// `curl` — Schannel on Windows, OpenSSL + the OS store on Linux — succeeds. This
/// is also the only route that inherits the OS proxy PAC every other time.
///
/// Returns `None` on any failure (binary missing, non-zero exit, empty body or an
/// HTML error page) so the caller can append a diagnostic and keep the original
/// error message.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn fetch_subscription_via_system_curl(url: &str, proxy: Option<&str>) -> Option<String> {
    let mut command = tokio::process::Command::new(curl_binary());
    command
        .arg("-fsSL")
        .arg("-4")
        .arg("--max-time")
        .arg("20")
        .arg("-A")
        .arg("clash-verge/v2.1.0");
    if let Some(proxy) = proxy {
        command.arg("-x").arg(proxy);
    }
    command.arg(url);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    // Never flash a console window on Windows. `tokio::process::Command` exposes
    // `creation_flags` directly, so no `CommandExt` import is needed here.
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let output = match tokio::time::timeout(Duration::from_secs(30), command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => {
            log::debug!("系统 curl 调用失败: {err}");
            return None;
        }
        Err(_) => {
            log::debug!("系统 curl 调用超时");
            return None;
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        log::debug!(
            "系统 curl 退出码 {}: {}",
            output.status,
            stderr.lines().next().unwrap_or("").trim()
        );
        return None;
    }

    let body = String::from_utf8_lossy(&output.stdout).into_owned();
    if body.trim().is_empty() {
        log::debug!("系统 curl 返回空响应");
        return None;
    }
    if looks_like_html(&body) {
        log::debug!("系统 curl 返回了 HTML 网页，丢弃");
        return None;
    }

    Some(body)
}

/// Mobile builds have no `curl` to shell out to.
#[cfg(any(target_os = "android", target_os = "ios"))]
async fn fetch_subscription_via_system_curl(_url: &str, _proxy: Option<&str>) -> Option<String> {
    None
}

/// Result of one download attempt.
enum SubscriptionAttempt {
    /// 2xx with a body.
    Fetched {
        body: String,
        meta: SubscriptionMeta,
    },
    /// Non-2xx status, plus a short body excerpt for the diagnostics.
    Http { status: u16, excerpt: String },
    /// TLS/certificate failure — retried once with verification disabled.
    Tls(String),
    /// DNS, timeout, connection refused, …
    Transport(String),
}

fn subscription_ua_label(user_agent: &str) -> &'static str {
    match user_agent {
        "clash.meta/v1.19.0" => "clash.meta",
        "ClashforWindows/0.20.39" => "ClashforWindows",
        _ => "clash-verge",
    }
}

/// Walk `std::error::Error::source()` so reqwest's generic outer wrapper
/// ("error sending request for url (...)") yields the real underlying cause
/// (DNS failure, TLS handshake error, connection reset, proxy refused, …).
fn format_error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current: Option<&dyn std::error::Error> = error.source();
    while let Some(source) = current {
        let text = source.to_string();
        if !text.is_empty() && parts.last().map(|p| p != &text).unwrap_or(true) {
            parts.push(text);
        }
        current = source.source();
    }
    if parts.is_empty() {
        error.to_string()
    } else {
        parts.join(" -> ")
    }
}

/// Whether a transport error is a TLS/certificate problem.
///
/// Inspects the full `.source()` chain because `reqwest::Error::to_string()`
/// only prints `"error sending request for url (...)"`.
fn looks_like_tls_error(error: &reqwest::Error) -> bool {
    let text = format!("{} {}", error, format_error_chain(error)).to_lowercase();
    [
        "certificate",
        "ssl",
        "tls",
        "handshake",
        "unknown issuer",
        "invalid peer",
        "unexpected eof",
        "alert",
        "webpki",
        "rustls",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// Concise transport diagnostic for the final error message, including the real
/// underlying `.source()` chain.
fn describe_subscription_error(error: &reqwest::Error) -> String {
    let detail = format_error_chain(error);
    if error.is_timeout() {
        format!("连接超时({}s): {detail}", SUBSCRIPTION_TIMEOUT.as_secs())
    } else if error.is_connect() {
        format!("无法连接: {detail}")
    } else if error.is_redirect() {
        format!("重定向失败(超过 {SUBSCRIPTION_MAX_REDIRECTS} 次或跨域被拒绝): {detail}")
    } else if error.is_body() || error.is_decode() {
        format!("响应解码失败(可能是压缩或编码问题): {detail}")
    } else if error.is_request() {
        format!("请求失败: {detail}")
    } else {
        detail
    }
}

/// Whether an IP belongs to Clash/Mihomo's default Fake-IP ranges
/// (`198.18.0.0/15` or `2001:2::/48` / `fc00::/7`).
fn is_fake_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 198 && (octets[1] == 18 || octets[1] == 19)
        }
        std::net::IpAddr::V6(v6) => {
            let segs = v6.segments();
            (segs[0] == 0x2001 && segs[1] == 0x0002) || (segs[0] & 0xfe00) == 0xfc00
        }
    }
}

/// Extract the first A-record IPv4 from an Alibaba/Cloudflare DoH JSON payload.
fn parse_doh_ipv4_response(body: &str) -> Option<std::net::Ipv4Addr> {
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    let answers = json.get("Answer")?.as_array()?;
    for entry in answers {
        if entry.get("type").and_then(|v| v.as_u64()) == Some(1) {
            if let Some(ip_str) = entry.get("data").and_then(|v| v.as_str()) {
                if let Ok(ip) = ip_str.trim().parse::<std::net::Ipv4Addr>() {
                    if !is_fake_ip(std::net::IpAddr::V4(ip)) {
                        return Some(ip);
                    }
                }
            }
        }
    }
    None
}

/// Resolve a hostname to a real IPv4 via Alibaba Public DoH (`223.5.5.5` literal
/// IP, bypassing local UDP/53 Fake-IP hijacking).
async fn resolve_via_doh_ipv4(host: &str) -> Option<std::net::Ipv4Addr> {
    if host.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .ok()?;
    let doh_url = format!("https://223.5.5.5/resolve?name={host}&type=A");
    let resp = client.get(&doh_url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = resp.text().await.ok()?;
    parse_doh_ipv4_response(&text)
}

/// Check if OS DNS currently resolves `host` to a Fake-IP address.
async fn os_dns_returns_fake_ip(host: &str, port: u16) -> bool {
    match tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::lookup_host((host, port)),
    )
    .await
    {
        Ok(Ok(addrs)) => addrs.into_iter().any(|addr| is_fake_ip(addr.ip())),
        _ => false,
    }
}

/* ------------------------------------------------------------------------- *
 * Android VpnService launch spec
 * ------------------------------------------------------------------------- */

/// Push one package name into a list, trimming it and dropping duplicates.
///
/// Android hands the allow/disallow lists straight to `VpnService.Builder`, and
/// a duplicated package makes the platform rebuild the tun device twice.
fn collect_package(packages: &mut Vec<String>, package: &str) {
    let package = package.trim();
    if package.is_empty() || packages.iter().any(|seen| seen == package) {
        return;
    }
    packages.push(package.to_string());
}

/// Split the per-app rules into the two lists Android's `VpnService` accepts.
///
/// * `whitelist` (仅选中应用代理) — the tunnel carries exactly the listed apps, so
///   every enabled non-`direct` rule becomes an allowed package.
/// * `blacklist` (选中应用直连) — the tunnel carries everything except the listed
///   apps, so every enabled rule is skipped, whatever its stored action says.
/// * `override` (按应用覆盖) — the core already routes per app; only the explicit
///   `direct` rules need an OS-level hint, because otherwise the tunnel would
///   capture their sockets and the core would have to undo that itself.
///
/// A disabled per-app config yields two empty lists: no opinion at all.
fn android_vpn_package_lists(app_proxy: &AppProxyConfig) -> (Vec<String>, Vec<String>) {
    let mut allowed: Vec<String> = Vec::new();
    let mut disallowed: Vec<String> = Vec::new();

    if !app_proxy.enabled {
        return (allowed, disallowed);
    }

    for rule in &app_proxy.rules {
        if !rule.enabled {
            continue;
        }

        match app_proxy.mode {
            AppProxyMode::Whitelist => {
                if rule.action != AppRuleAction::Direct {
                    collect_package(&mut allowed, &rule.process_name);
                }
            }
            AppProxyMode::Blacklist => collect_package(&mut disallowed, &rule.process_name),
            AppProxyMode::Override => {
                if rule.action == AppRuleAction::Direct {
                    collect_package(&mut disallowed, &rule.process_name);
                }
            }
        }
    }

    (allowed, disallowed)
}

/* ------------------------------------------------------------------------- *
 * AppState
 * ------------------------------------------------------------------------- */

/// Shared application state, managed once by Tauri and reached through
/// `tauri::State<'_, AppState>` in every command.
pub struct AppState {
    config: ConfigManager,
    mihomo: MihomoManager,
    settings: Mutex<AppSettings>,
    app_proxy: Mutex<AppProxyConfig>,
    profiles: Mutex<Vec<ProfileItem>>,
    /// Global user rules (`全局扩展规则`), merged above the profile's rules.
    user_rules: Mutex<Vec<UserRule>>,
    /// Structured `dns:` form.
    dns: Mutex<DnsConfig>,
    /// WebDAV backup target.
    webdav: Mutex<WebDavConfig>,
    /// Global override document, deep-merged before settings/DNS/rules.
    override_yaml: Mutex<String>,
    controller: Mutex<ControllerClient>,
    runtime_yaml: Mutex<String>,
    /// Whether *we* flipped the OS proxy, so shutdown never clears a proxy the
    /// user configured by hand.
    system_proxy_active: AtomicBool,
    /// Whether the core is *supposed* to be running. Set on a successful start,
    /// cleared by an explicit stop / shutdown; the desktop crash watchdog uses
    /// it to tell "the user stopped the core" apart from "the core died".
    desired_running: AtomicBool,
    /// Serialises start / stop / restart so rapid clicks or overlapping tray + UI
    /// calls can never spawn two `mihomo` child processes at the same time.
    core_op_lock: tokio::sync::Mutex<()>,
}

impl AppState {
    /// Load everything from disk and seed a default profile on first run.
    pub fn new() -> Self {
        Self::from_config(ConfigManager::new())
    }

    /// Build the state on top of an explicit data directory.
    ///
    /// Split out from [`Self::new`] so every test case can own a private
    /// directory — tests sharing the real one raced on `settings.json`.
    fn from_config(config: ConfigManager) -> Self {
        if let Err(err) = config.ensure_dirs() {
            log::warn!("初始化数据目录失败: {err}");
        }

        let settings = config.load_settings();
        let app_proxy = config.load_app_proxy_config();
        let user_rules = config.load_user_rules();
        let dns = config.load_dns_config();
        let webdav = config.load_webdav_config();
        let override_yaml = config.read_override_yaml();

        let mut profiles = config.load_profiles();
        if profiles.is_empty() {
            match config.seed_default_profile() {
                Ok(true) => log::info!("已创建内置默认配置，可直接测试 Rule 模式与应用分流"),
                Ok(false) => {}
                Err(err) => log::warn!("创建内置默认配置失败: {err}"),
            }
            profiles = config.load_profiles();
        }

        let controller =
            ControllerClient::new(settings.controller_port, &settings.controller_secret);

        Self {
            config,
            mihomo: MihomoManager::new(),
            settings: Mutex::new(settings),
            app_proxy: Mutex::new(app_proxy),
            profiles: Mutex::new(profiles),
            user_rules: Mutex::new(user_rules),
            dns: Mutex::new(dns),
            webdav: Mutex::new(webdav),
            override_yaml: Mutex::new(override_yaml),
            controller: Mutex::new(controller),
            runtime_yaml: Mutex::new(String::new()),
            system_proxy_active: AtomicBool::new(false),
            desired_running: AtomicBool::new(false),
            core_op_lock: tokio::sync::Mutex::new(()),
        }
    }

    /* ------------------------- internal helpers ------------------------- */

    fn settings_snapshot(&self) -> AppSettings {
        lock(&self.settings).clone()
    }

    fn app_proxy_snapshot(&self) -> AppProxyConfig {
        lock(&self.app_proxy).clone()
    }

    fn user_rules_snapshot(&self) -> Vec<UserRule> {
        lock(&self.user_rules).clone()
    }

    fn dns_snapshot(&self) -> DnsConfig {
        lock(&self.dns).clone()
    }

    fn webdav_snapshot(&self) -> WebDavConfig {
        lock(&self.webdav).clone()
    }

    fn override_snapshot(&self) -> String {
        lock(&self.override_yaml).clone()
    }

    /// Counts for a [`BackupSummary`] — cheap, no I/O.
    fn backup_summary(&self) -> BackupSummary {
        BackupSummary {
            exported_at: config_manager::now_iso(),
            profile_count: lock(&self.profiles).len(),
            app_rule_count: lock(&self.app_proxy).rules.len(),
            user_rule_count: lock(&self.user_rules).len(),
        }
    }

    /// Re-read everything `import_backup_json` just wrote back to disk.
    ///
    /// A restore replaces whole files, so the in-memory mirrors must be rebuilt;
    /// the controller client is rebuilt too because the restored settings may
    /// carry a different port/secret.
    fn reload_from_disk(&self) {
        *lock(&self.settings) = self.config.load_settings();
        *lock(&self.app_proxy) = self.config.load_app_proxy_config();
        *lock(&self.profiles) = self.config.load_profiles();
        *lock(&self.user_rules) = self.config.load_user_rules();
        *lock(&self.dns) = self.config.load_dns_config();
        *lock(&self.webdav) = self.config.load_webdav_config();
        *lock(&self.override_yaml) = self.config.read_override_yaml();

        let settings = self.settings_snapshot();
        *lock(&self.controller) =
            ControllerClient::new(settings.controller_port, &settings.controller_secret);
    }

    /// Push the current state into the running core, or just regenerate when it
    /// is stopped.
    async fn apply_runtime_change(&self) -> Result<(), String> {
        if self.mihomo.is_running() {
            self.hot_reload().await
        } else {
            self.refresh_runtime_config().map(|_| ())
        }
    }

    fn controller(&self) -> ControllerClient {
        lock(&self.controller).clone()
    }

    fn controller_url(&self) -> String {
        format!(
            "http://127.0.0.1:{}",
            self.settings_snapshot().controller_port
        )
    }

    fn active_profile(&self) -> Option<ProfileItem> {
        let profiles = lock(&self.profiles).clone();
        profiles
            .iter()
            .find(|profile| profile.active)
            .or_else(|| profiles.first())
            .cloned()
    }

    fn profile_exists(&self, id: &str) -> bool {
        lock(&self.profiles).iter().any(|profile| profile.id == id)
    }

    /// Regenerate `runtime-config.yaml` from the active profile + settings +
    /// per-app config. Returns the YAML and the file it was written to.
    fn refresh_runtime_config(&self) -> Result<(String, PathBuf), String> {
        let settings = self.settings_snapshot();
        self.refresh_runtime_config_with_settings(&settings)
    }

    /// Regenerate `runtime-config.yaml` using an *effective* copy of `settings`.
    ///
    /// Used by the TUN degradation path in [`Self::start_core_locked`]: the
    /// runtime config is written with `tun_enabled = false` while the persisted
    /// user setting stays untouched.
    fn refresh_runtime_config_with_settings(
        &self,
        settings: &AppSettings,
    ) -> Result<(String, PathBuf), String> {
        let app_proxy = self.app_proxy_snapshot();
        let user_rules = self.user_rules_snapshot();
        let dns = self.dns_snapshot();
        let override_yaml = self.override_snapshot();

        let base_yaml = match self.active_profile() {
            Some(profile) => self
                .config
                .read_profile_yaml(&profile.id)
                .unwrap_or_else(|err| {
                    log::warn!("读取配置 {} 失败，回退到内置默认配置: {err}", profile.id);
                    config_manager::DEFAULT_PROFILE_YAML.to_string()
                }),
            None => config_manager::DEFAULT_PROFILE_YAML.to_string(),
        };

        let merged = merge_runtime_config_full(
            &base_yaml,
            settings,
            &app_proxy,
            &user_rules,
            &dns,
            &override_yaml,
        )?;

        // Every path that (re)writes the runtime config — profile activation,
        // hot reload, a settings change — runs these two steps, so an upgrading
        // user gets the bundled Geo databases deployed *before* the core reads
        // the file, and a still-missing `geosite.dat` degrades instead of
        // aborting the start with `can't download GeoSite.dat`.
        let data_dir = self.config.data_dir().to_path_buf();
        mihomo::seed_geo_files(&data_dir);
        let merged = strip_missing_geo_references(&merged, &data_dir);

        let path = self.config.write_runtime_config(&merged)?;
        *lock(&self.runtime_yaml) = merged.clone();

        Ok((merged, path))
    }

    /// Push the freshly generated config into a running core.
    async fn hot_reload(&self) -> Result<(), String> {
        if !self.mihomo.is_running() {
            return Ok(());
        }

        let (_, path) = self.refresh_runtime_config()?;
        let path_text = path.to_string_lossy().to_string();
        self.controller().put_configs(&path_text).await
    }

    fn apply_system_proxy_internal(&self, enabled: bool, port: u16) -> Result<(), String> {
        sysproxy::apply_system_proxy(enabled, port)?;
        self.system_proxy_active.store(enabled, Ordering::SeqCst);
        Ok(())
    }

    /* ------------------------- lifecycle helpers ------------------------ */

    /// Whether the core is supposed to be running (successful start, no explicit
    /// stop / shutdown since). The watchdog only recovers cores in this state.
    pub fn is_desired_running(&self) -> bool {
        self.desired_running.load(Ordering::SeqCst)
    }

    /// Whether the `mihomo` child process is currently alive.
    pub fn is_core_running(&self) -> bool {
        self.mihomo.is_running()
    }

    /// Clear the "should be running" intent, e.g. after recovery failed.
    pub fn mark_desired_stopped(&self) {
        self.desired_running.store(false, Ordering::SeqCst);
    }

    /// Best-effort OS proxy disable used by the crash watchdog, so an unexpected
    /// core crash can never leave the machine pointing at a dead local port.
    ///
    /// Failures are logged, never propagated: the watchdog must keep running and
    /// the user must not lose the rest of the recovery flow because a registry
    /// write failed.
    pub fn disable_system_proxy_best_effort(&self) {
        let settings = self.settings_snapshot();
        if self.system_proxy_active.load(Ordering::SeqCst) || settings.system_proxy {
            if let Err(err) = self.apply_system_proxy_internal(false, settings.mixed_port) {
                log::warn!("崩溃看门狗停用系统代理失败: {err}");
            }
        }
    }

    /// Data directory, exposed for "open folder" style commands.
    pub fn data_dir(&self) -> PathBuf {
        self.config.data_dir().to_path_buf()
    }

    /* ------------------------------ shutdown ---------------------------- */

    /// Synchronous teardown for a process that is about to exit.
    ///
    /// Called from three places that must not `await`: the tray `quit` item, the
    /// Tauri `RunEvent::Exit` handler and the `Drop` safety net. Both effects are
    /// deliberately unstructured:
    ///
    /// * the child is always stopped — an orphan `mihomo` keeps the mixed and
    ///   controller ports bound, which breaks the *next* launch;
    /// * the OS proxy is cleared whenever *we* may have set it. The in-memory
    ///   [`Self::system_proxy_active`] flag does not survive a crash, so the
    ///   persisted `settings.system_proxy` intent is checked as well: after a
    ///   crash plus restart the registry can still point at a port nothing is
    ///   listening on, and every HTTP client on the machine would fail to connect.
    pub fn shutdown_blocking(&self) {
        self.desired_running.store(false, Ordering::SeqCst);

        if let Err(err) = self.mihomo.stop() {
            log::warn!("退出时停止内核失败: {err}");
        }

        let settings = self.settings_snapshot();
        if self.system_proxy_active.load(Ordering::SeqCst) || settings.system_proxy {
            match sysproxy::apply_system_proxy(false, settings.mixed_port) {
                Ok(()) => self.system_proxy_active.store(false, Ordering::SeqCst),
                Err(err) => log::warn!("退出时停用系统代理失败: {err}"),
            }
        }
    }

    /* ------------------------------- core ------------------------------- */

    pub async fn get_core_status(&self) -> CoreStatus {
        self.mihomo.status(&self.controller_url())
    }

    /// The core's own recent stdout/stderr lines, oldest first.
    ///
    /// Exposed so the diagnostics panel shows the real `mihomo` output instead of
    /// a synthesised "核心未运行" placeholder.
    pub fn get_core_logs(&self) -> Vec<String> {
        self.mihomo.recent_output_lines()
    }

    pub async fn start_core(&self) -> Result<CoreStatus, String> {
        let _guard = self.core_op_lock.lock().await;
        self.start_core_locked().await
    }

    async fn start_core_locked(&self) -> Result<CoreStatus, String> {
        let settings = self.settings_snapshot();
        let controller_url = format!("http://127.0.0.1:{}", settings.controller_port);

        if self.mihomo.is_running() {
            self.desired_running.store(true, Ordering::SeqCst);
            return Ok(self.mihomo.status(&controller_url));
        }

        // Always regenerate before spawning so the core reads the current
        // settings, the active profile and the injected per-app rules.
        //
        // Desktop: TUN creates a virtual adapter and rewrites the routing table,
        // which needs elevation. Without it the core would fail to start with a
        // fatal tun error, so degrade the *effective* config to `tun_enabled =
        // false` for this run only (the persisted setting is left untouched so
        // the user's choice survives an elevation round-trip) and flag the
        // degraded status in CoreStatus for the UI.
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let (_, runtime_path) = if settings.tun_enabled && !tools::is_elevated() {
            let mut effective = settings.clone();
            effective.tun_enabled = false;
            self.mihomo.set_tun_degraded(true);
            log::warn!(
                "TUN 模式需要管理员/root 权限，本次已降级为普通代理模式启动（设置中的 TUN 开关保持不变）"
            );
            self.refresh_runtime_config_with_settings(&effective)?
        } else {
            self.mihomo.set_tun_degraded(false);
            self.refresh_runtime_config()?
        };
        #[cfg(any(target_os = "android", target_os = "ios"))]
        let (_, runtime_path) = {
            self.mihomo.set_tun_degraded(false);
            self.refresh_runtime_config()?
        };

        // Desktop: fail fast when something else already owns the controller
        // port. Without this pre-check the boot loop below burns the full
        // controller budget waiting for a port that can never answer.
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        match std::net::TcpListener::bind(("127.0.0.1", settings.controller_port)) {
            Ok(listener) => drop(listener),
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
                let message = format!(
                    "控制端口 127.0.0.1:{} 已被其他程序占用，无法启动内核。请关闭占用该端口的程序，或在设置中修改控制端口后重试",
                    settings.controller_port
                );
                self.mihomo.set_last_error(message.clone());
                log::error!("内核启动失败: {message}");
                return Err(message);
            }
            Err(err) => {
                log::debug!(
                    "控制端口 {} 预检查未能绑定（交由内核启动阶段处理）: {err}",
                    settings.controller_port
                );
            }
        }
        let data_dir = self.config.data_dir().to_path_buf();

        self.mihomo
            .start(&runtime_path, &data_dir, &controller_url)
            .await?;

        // Mobile hosts return a non-running status here (the VpnService owns the
        // core); report it instead of pretending the desktop flow ran.
        if !self.mihomo.is_running() {
            self.desired_running.store(true, Ordering::SeqCst);
            return Ok(self.mihomo.status(&controller_url));
        }

        let client = self.controller();
        let mut ready = false;
        let mut exited_early = false;

        for _ in 0..CONTROLLER_BOOT_ATTEMPTS {
            if client.get_version().await.is_ok() {
                ready = true;
                break;
            }

            // A core that died (bad config, occupied port, missing geo data) must
            // fail fast: waiting out the full budget would end in a misleading
            // "timeout" message while the real error is already recorded.
            if !self.mihomo.is_running() {
                exited_early = true;
                break;
            }

            tokio::time::sleep(CONTROLLER_BOOT_INTERVAL).await;
        }

        if ready {
            if let Err(err) = client.patch_mode(settings.proxy_mode).await {
                log::warn!("内核启动后同步代理模式失败: {err}");
            }
            if settings.system_proxy {
                if let Err(err) = self.apply_system_proxy_internal(true, settings.mixed_port) {
                    log::warn!("启用系统代理失败: {err}");
                }
            }
            self.desired_running.store(true, Ordering::SeqCst);
            return Ok(self.mihomo.status(&controller_url));
        }

        let waited_seconds = u64::from(CONTROLLER_BOOT_ATTEMPTS)
            * CONTROLLER_BOOT_INTERVAL.as_millis() as u64
            / 1_000;

        let message = if exited_early {
            self.mihomo
                .last_error()
                .unwrap_or_else(|| "Mihomo 内核启动后意外退出".to_string())
        } else {
            format!(
                "内核已启动，但控制端口 {} 在 {} 秒内未就绪（可能被防火墙拦截或端口被占用）",
                settings.controller_port, waited_seconds
            )
        };

        // Record *and* return: the frontend shows the returned text as a toast and
        // the status banner reads `last_error`, so both must carry the same reason.
        self.mihomo.set_last_error(message.clone());
        log::error!("内核启动失败: {message}");
        Err(message)
    }

    pub async fn stop_core(&self) -> Result<CoreStatus, String> {
        // Record the user's intent *before* waiting on the operation lock, so a
        // watchdog tick that is already in flight sees the stop and does not
        // mistake it for a crash.
        self.desired_running.store(false, Ordering::SeqCst);
        let _guard = self.core_op_lock.lock().await;
        self.stop_core_locked().await
    }

    async fn stop_core_locked(&self) -> Result<CoreStatus, String> {
        self.desired_running.store(false, Ordering::SeqCst);
        self.mihomo.stop()?;

        // Same reasoning as `set_system_proxy(false)`: the atomic flag is
        // process memory, so "stop" must also honour the persisted intent,
        // otherwise a crash (flag lost, `system_proxy: true` on disk) leaves the
        // OS proxying into a port the freshly stopped core no longer listens on.
        if self.system_proxy_active.load(Ordering::SeqCst) || self.settings_snapshot().system_proxy {
            let settings = self.settings_snapshot();
            if let Err(err) = self.apply_system_proxy_internal(false, settings.mixed_port) {
                log::warn!("停用系统代理失败: {err}");
            }
        }

        Ok(self.mihomo.status(&self.controller_url()))
    }

    pub async fn restart_core(&self) -> Result<CoreStatus, String> {
        let _guard = self.core_op_lock.lock().await;
        // A failed stop must not block the restart: the spawn below reports the
        // real problem if the port is still held.
        if let Err(err) = self.stop_core_locked().await {
            log::warn!("重启前停止内核失败，继续尝试启动: {err}");
        }
        // Brief grace period for Windows sockets / Wintun handles to finish releasing.
        tokio::time::sleep(Duration::from_millis(150)).await;
        self.start_core_locked().await
    }

    /* ----------------------------- settings ----------------------------- */

    pub async fn get_settings(&self) -> AppSettings {
        self.settings_snapshot()
    }

    pub async fn update_settings(&self, settings: AppSettings) -> Result<AppSettings, String> {
        let previous = self.settings_snapshot();

        self.config.save_settings(&settings)?;
        *lock(&self.settings) = settings.clone();
        *lock(&self.controller) =
            ControllerClient::new(settings.controller_port, &settings.controller_secret);

        // Login autostart is an OS-side effect: only touch it when the user really
        // flipped the switch, and never let a registry/XDG hiccup block the save.
        if settings.auto_launch != previous.auto_launch {
            if let Err(err) = tools::apply_auto_launch(settings.auto_launch) {
                log::warn!("设置开机自启失败: {err}");
            }
        }

        if self.mihomo.is_running() {
            self.hot_reload().await?;
            if let Err(err) = self.controller().patch_mode(settings.proxy_mode).await {
                log::warn!("同步代理模式失败: {err}");
            }
        } else {
            self.refresh_runtime_config()?;
        }

        if settings.system_proxy {
            let port_changed = settings.mixed_port != previous.mixed_port;
            if port_changed || !self.system_proxy_active.load(Ordering::SeqCst) {
                self.apply_system_proxy_internal(true, settings.mixed_port)?;
            }
        } else if self.system_proxy_active.load(Ordering::SeqCst) {
            self.apply_system_proxy_internal(false, previous.mixed_port)?;
        }

        Ok(settings)
    }

    pub async fn set_system_proxy(&self, enabled: bool) -> Result<bool, String> {
        let mut settings = self.settings_snapshot();

        // Always write the OS state, including on disable.
        //
        // The old code skipped the call when `system_proxy_active` was false,
        // which is precisely the post-crash situation: the flag lives in memory
        // only, so a crash left the registry pointing at a dead port while this
        // process believed it had never touched it — and "关闭系统代理" did
        // nothing. Writing `ProxyEnable=0` unconditionally is cheap and is the
        // only way to guarantee the machine is not left proxying into a closed
        // socket.
        self.apply_system_proxy_internal(enabled, settings.mixed_port)?;

        if settings.system_proxy != enabled {
            settings.system_proxy = enabled;
            self.config.save_settings(&settings)?;
            *lock(&self.settings) = settings;
        }

        Ok(enabled)
    }

    pub async fn set_proxy_mode(&self, mode: ProxyMode) -> Result<ProxyMode, String> {
        let mut settings = self.settings_snapshot();

        if settings.proxy_mode != mode {
            settings.proxy_mode = mode;
            self.config.save_settings(&settings)?;
            *lock(&self.settings) = settings;
        }

        if self.mihomo.is_running() {
            self.controller().patch_mode(mode).await?;
        }

        Ok(mode)
    }

    /* ------------------------- per-app (flagship) ----------------------- */

    pub async fn get_app_proxy_config(&self) -> AppProxyConfig {
        self.app_proxy_snapshot()
    }

    pub async fn save_app_proxy_config(
        &self,
        config: AppProxyConfig,
    ) -> Result<AppProxyConfig, String> {
        self.config.save_app_proxy_config(&config)?;
        *lock(&self.app_proxy) = config.clone();

        // Hot reload immediately: the flagship feature is expected to take effect
        // without a manual core restart.
        if self.mihomo.is_running() {
            self.hot_reload().await?;
        } else {
            self.refresh_runtime_config()?;
        }

        Ok(config)
    }

    /// Pure function, no I/O — powers the live rule preview in the UI.
    pub fn preview_injected_rules(&self, config: &AppProxyConfig) -> Vec<String> {
        compute_injected_rules(config)
    }

    /* --------------------------- android (VpnService) ------------------- */

    /// Build the launch spec the Android host hands to its `VpnService`.
    ///
    /// Android cannot use the desktop spawn path: the platform owns the tun
    /// device, so a Kotlin `VpnService` starts the bundled core as its own child
    /// and needs the file path plus the per-app allow/deny lists up front.
    ///
    /// The runtime config is regenerated first — the host reads the file, not our
    /// in-memory mirrors — so every setting, DNS block, user rule and injected
    /// per-app rule is already merged before the tunnel comes up.
    pub async fn prepare_android_vpn_launch(&self) -> Result<AndroidVpnLaunchSpec, String> {
        let (_, config_path) = self.refresh_runtime_config()?;

        let settings = self.settings_snapshot();
        let app_proxy = self.app_proxy_snapshot();
        let (allowed_packages, disallowed_packages) = android_vpn_package_lists(&app_proxy);

        // Per-app routing off means "no per-app opinion": the tunnel takes
        // everything and the wire value stays in the override vocabulary.
        let app_proxy_mode = if app_proxy.enabled {
            match app_proxy.mode {
                AppProxyMode::Whitelist => "whitelist",
                AppProxyMode::Blacklist => "blacklist",
                AppProxyMode::Override => "override",
            }
        } else {
            "override"
        };

        Ok(AndroidVpnLaunchSpec {
            config_path: config_path.to_string_lossy().to_string(),
            data_dir: self.config.data_dir().to_string_lossy().to_string(),
            mixed_port: settings.mixed_port,
            controller_port: settings.controller_port,
            app_proxy_mode: app_proxy_mode.to_string(),
            allowed_packages,
            disallowed_packages,
        })
    }

    /* ------------------------------ profiles ---------------------------- */

    pub async fn list_profiles(&self) -> Vec<ProfileItem> {
        lock(&self.profiles).clone()
    }

    /// Download a subscription body with the full retry ladder.
    ///
    /// Strategy order (first usable 2xx wins):
    ///
    /// 1. system proxy — only when one is actually configured, because `reqwest`
    ///    here is built with `default-features = false` and would otherwise go
    ///    direct anyway (a silent duplicate of step 3);
    /// 2. our own mixed inbound (`127.0.0.1:<mixed_port>`) when the core runs;
    /// 3. a `no_proxy()` direct client — the escape hatch for a **broken or stale
    ///    system proxy**, which is the single most common cause of "订阅下载失败";
    /// 4. per route, up to three Clash identities (Verge → clash.meta → CFW);
    ///    a new UA is tried on 400/403/406/502 and when the panel answers HTML;
    /// 5. once per route, transport/TLS failures are retried with `http1_only()`
    ///    and `danger_accept_invalid_certs(true)` (self-signed panel certs, MITM
    ///    boxes and HTTP/2-incompatible edges).
    ///
    /// Every attempt contributes one line of diagnostics, so an exhausted ladder
    /// returns a message that names the actual cause instead of "下载失败".
    async fn fetch_subscription_text(
        &self,
        url: &str,
        custom_proxy: Option<&str>,
    ) -> Result<(String, SubscriptionMeta), String> {
        let target = url.trim().trim_matches('"').trim();
        if target.is_empty() {
            return Err("订阅地址不能为空".to_string());
        }

        let scheme = target.to_ascii_lowercase();
        if !(scheme.starts_with("http://") || scheme.starts_with("https://")) {
            return Err(format!(
                "订阅地址必须以 http:// 或 https:// 开头，当前填写的是「{target}」"
            ));
        }

        let mut routes: Vec<SubscriptionRoute> = Vec::new();
        // Remembered for the native-`curl` last resort: whichever proxy we already
        // know about is the best candidate to hand to a child process.
        let mut fallback_proxy: Option<String> = None;

        if let Some(proxy_url) = custom_proxy.and_then(normalize_proxy_url) {
            fallback_proxy = Some(proxy_url.clone());
            routes.push(SubscriptionRoute::CustomProxy(proxy_url));
        }

        // The OS proxy has to be read here: without it this route would behave
        // exactly like `Direct` and only waste one of the three UA slots.
        match sysproxy::read_system_proxy() {
            Some(proxy_url) => {
                log::debug!("订阅下载使用系统代理: {proxy_url}");
                if fallback_proxy.is_none() {
                    fallback_proxy = Some(proxy_url.clone());
                }
                routes.push(SubscriptionRoute::SystemProxy(proxy_url));
            }
            None => log::debug!("未检测到系统代理，跳过该系统代理路线"),
        }

        let mut own_port: Option<u16> = None;
        if self.mihomo.is_running() {
            let mixed_port = self.settings_snapshot().mixed_port;
            own_port = Some(mixed_port);
            routes.push(SubscriptionRoute::LocalCore(mixed_port));
        }

        // Auto-detect other local proxy clients (e.g. Clash Verge on 7897) so
        // GFW-blocked subscriptions work even before our own profile is active.
        for port in probe_local_proxy_ports(own_port).await {
            routes.push(SubscriptionRoute::DetectedLocalProxy(port));
        }

        // Direct is always tried: it is the only route that survives a stale
        // proxy left behind by a crashed session.
        routes.push(SubscriptionRoute::Direct);

        // Parse host/port once for DoH bypass & Fake-IP diagnostics.
        let parsed_host_port: Option<(String, u16)> = reqwest::Url::parse(target)
            .ok()
            .and_then(|u| {
                let host = u.host_str()?.to_string();
                let port = u.port_or_known_default().unwrap_or(443);
                Some((host, port))
            });

        let mut diagnostics: Vec<String> = Vec::new();
        let mut attempts = 0u32;
        let mut tried_doh = false;

        let mut route_idx = 0usize;
        while route_idx < routes.len() {
            let route = routes[route_idx].clone();
            route_idx += 1;

            // Bound the ladder: the HTTP/1.1 + no-cert-check retry runs once per
            // route, not once per UA.
            let mut relaxed_tried = false;

            'ua: for user_agent in SUBSCRIPTION_UAS {
                let mut relaxed = false;

                loop {
                    attempts += 1;

                    let mut variant = format!(
                        "{} + UA {}",
                        route.label(),
                        subscription_ua_label(user_agent)
                    );
                    if relaxed {
                        variant.push_str(" + HTTP/1.1 + 跳过证书校验");
                    }

                    match self
                        .subscription_attempt(target, &route, user_agent, relaxed)
                        .await
                    {
                        SubscriptionAttempt::Fetched { body, meta } => {
                            if body.trim().is_empty() {
                                diagnostics.push(format!("{variant}: 响应为空"));
                                break 'ua;
                            }
                            if looks_like_html(&body) {
                                // A web page means the panel/edge rejected us:
                                // another identity may get the YAML.
                                diagnostics.push(format!("{variant}: 返回了 HTML 网页"));
                                break;
                            }
                            log::info!(
                                "订阅下载成功（{}，{} 字节，UA {}）",
                                route.label(),
                                body.len(),
                                subscription_ua_label(user_agent)
                            );
                            return Ok((body, meta));
                        }
                        SubscriptionAttempt::Http { status, excerpt } => {
                            if excerpt.is_empty() {
                                diagnostics.push(format!("{variant}: HTTP {status}"));
                            } else {
                                diagnostics.push(format!("{variant}: HTTP {status} — {excerpt}"));
                            }

                            // Only an identity rejection is worth another UA.
                            if !UA_RETRY_STATUSES.contains(&status) {
                                break 'ua;
                            }
                            break;
                        }
                        SubscriptionAttempt::Tls(message) => {
                            diagnostics.push(format!("{variant}: 证书/TLS 失败 — {message}"));
                            if !relaxed && !relaxed_tried {
                                relaxed = true;
                                relaxed_tried = true;
                                continue;
                            }
                            // TLS/transport failure will not be fixed by changing UA.
                            break 'ua;
                        }
                        SubscriptionAttempt::Transport(message) => {
                            diagnostics.push(format!("{variant}: {message}"));
                            if !relaxed && !relaxed_tried {
                                relaxed = true;
                                relaxed_tried = true;
                                continue;
                            }
                            // Dead TCP/DNS/proxy route will not be fixed by changing UA.
                            break 'ua;
                        }
                    }
                }
            }

            // If we just exhausted Direct without success, try resolving the real
            // IPv4 via Alibaba DoH (223.5.5.5) to bypass Fake-IP / broken IPv6.
            if !tried_doh && matches!(route, SubscriptionRoute::Direct) {
                tried_doh = true;
                if let Some((ref host, port)) = parsed_host_port {
                    if let Some(ipv4) = resolve_via_doh_ipv4(host).await {
                        routes.push(SubscriptionRoute::DirectDoH {
                            host: host.clone(),
                            addr: std::net::SocketAddr::new(std::net::IpAddr::V4(ipv4), port),
                        });
                    }
                }
            }
        }

        // One final rung before giving up: the OS `curl`, which uses the platform
        // TLS stack (Schannel on Windows) instead of our bundled rustls. Panels
        // with a private CA, MITM boxes and OS-only trust anchors only answer this
        // route, and it costs one short child process.
        if let Some(body) = fetch_subscription_via_system_curl(target, fallback_proxy.as_deref()).await
        {
            log::info!("订阅下载成功（系统 curl 兜底，{} 字节）", body.len());
            return Ok((body, SubscriptionMeta::default()));
        }
        diagnostics.push("系统 curl 兜底: 未取得配置".to_string());

        let mut detail = if diagnostics.is_empty() {
            "没有可用的下载方式".to_string()
        } else {
            diagnostics.join("；")
        };

        let lower_detail = detail.to_lowercase();
        if lower_detail.contains("10054")
            || lower_detail.contains("connection reset")
            || lower_detail.contains("tls handshake eof")
        {
            detail.push_str(
                "。\n提示：订阅域名可能被网络阻断（SNI/TCP RST），请在上方「下载代理（可选）」填写可用代理地址（如 http://127.0.0.1:7897），或使用「粘贴 YAML」直接导入",
            );
        }

        if let Some((ref host, port)) = parsed_host_port {
            if os_dns_returns_fake_ip(host, port).await {
                detail.push_str(
                    "。\n提示：检测到域名被解析为 Fake-IP（其他代理软件的 TUN 模式正在接管流量），请先关闭其他代理软件的 TUN 模式，或在「从 YAML 导入」中粘贴配置内容",
                );
            }
        }

        Err(format!("下载订阅失败（共尝试 {attempts} 次）：{detail}"))
    }

    /// One attempt: build the client for `route` and perform the GET.
    ///
    /// `relaxed` downgrades the attempt to HTTP/1.1 and drops certificate
    /// verification — the last rung for self-signed panels and edges that break
    /// on HTTP/2.
    async fn subscription_attempt(
        &self,
        url: &str,
        route: &SubscriptionRoute,
        user_agent: &str,
        relaxed: bool,
    ) -> SubscriptionAttempt {
        let mut builder = reqwest::Client::builder()
            .timeout(SUBSCRIPTION_TIMEOUT)
            .redirect(reqwest::redirect::Policy::limited(SUBSCRIPTION_MAX_REDIRECTS));

        if relaxed {
            builder = builder.danger_accept_invalid_certs(true).http1_only();
        }

        builder = match route {
            SubscriptionRoute::CustomProxy(proxy_url) => match reqwest::Proxy::all(proxy_url) {
                Ok(proxy) => builder.proxy(proxy),
                Err(err) => {
                    return SubscriptionAttempt::Transport(format!(
                        "构建自定义代理失败({proxy_url}): {err}"
                    ))
                }
            },
            // Explicit, because a `default-features = false` reqwest ignores the
            // Windows registry proxy entirely.
            SubscriptionRoute::SystemProxy(proxy_url) => {
                match reqwest::Proxy::all(proxy_url) {
                    Ok(proxy) => builder.proxy(proxy),
                    Err(err) => {
                        return SubscriptionAttempt::Transport(format!(
                            "构建系统代理失败({proxy_url}): {err}"
                        ))
                    }
                }
            }
            SubscriptionRoute::LocalCore(port) | SubscriptionRoute::DetectedLocalProxy(port) => {
                match reqwest::Proxy::all(format!("http://127.0.0.1:{port}")) {
                    Ok(proxy) => builder.proxy(proxy),
                    Err(err) => {
                        return SubscriptionAttempt::Transport(format!(
                            "构建本地代理失败(127.0.0.1:{port}): {err}"
                        ))
                    }
                }
            }
            SubscriptionRoute::Direct => builder.no_proxy(),
            SubscriptionRoute::DirectDoH { host, addr } => {
                builder.no_proxy().resolve(host, *addr)
            }
        };

        let client = match builder.build() {
            Ok(client) => client,
            Err(err) => {
                return SubscriptionAttempt::Transport(format!("构建 HTTP 客户端失败: {err}"))
            }
        };

        let response = match client
            .get(url)
            .header(reqwest::header::USER_AGENT, user_agent)
            .header(reqwest::header::ACCEPT, "*/*")
            .send()
            .await
        {
            Ok(response) => response,
            Err(err) => {
                if looks_like_tls_error(&err) {
                    return SubscriptionAttempt::Tls(format_error_chain(&err));
                }
                return SubscriptionAttempt::Transport(describe_subscription_error(&err));
            }
        };

        let status = response.status();
        // Headers must be read before the body is consumed.
        let meta = capture_subscription_meta(response.headers());

        let body = match response.text().await {
            Ok(body) => body,
            Err(err) => {
                return SubscriptionAttempt::Transport(format!("读取响应内容失败: {err}"))
            }
        };

        if !status.is_success() {
            let excerpt: String = body.chars().take(160).collect();
            return SubscriptionAttempt::Http {
                status: status.as_u16(),
                excerpt: excerpt.split_whitespace().collect::<Vec<_>>().join(" "),
            };
        }

        SubscriptionAttempt::Fetched { body, meta }
    }

    pub async fn import_profile_url(
        &self,
        name: String,
        url: String,
        proxy_url: Option<String>,
    ) -> Result<ProfileItem, String> {
        // "一键导入" buttons hand the browser a `clash://install-config?url=…`
        // deep link; unwrap it first so pasting the raw link just works. A deep
        // link's own `name` is only used when the user typed no name.
        let (target_url, deep_link_name) = unwrap_clash_deep_link(&url);

        let (body, meta) = self
            .fetch_subscription_text(&target_url, proxy_url.as_deref())
            .await?;
        let yaml = normalize_subscription_yaml(&body)?;

        // A panel-provided filename beats "本地配置" when the user typed nothing.
        let display_name = if name.trim().is_empty() {
            deep_link_name
                .or_else(|| meta.file_name.clone())
                .unwrap_or_default()
        } else {
            name
        };

        self.import_profile_yaml_inner(
            display_name,
            yaml,
            Some(target_url),
            meta,
        )
    }

    pub async fn import_profile_yaml(
        &self,
        name: String,
        yaml_content: String,
    ) -> Result<ProfileItem, String> {
        self.import_profile_yaml_inner(name, yaml_content, None, SubscriptionMeta::default())
    }

    fn import_profile_yaml_inner(
        &self,
        name: String,
        yaml_content: String,
        url: Option<String>,
        meta: SubscriptionMeta,
    ) -> Result<ProfileItem, String> {
        let yaml = yaml_content.trim();
        if yaml.is_empty() {
            return Err("YAML 内容为空".to_string());
        }
        if serde_yaml::from_str::<serde_yaml::Value>(yaml).is_err() {
            return Err("不是合法的 YAML 配置".to_string());
        }

        let id = format!("profile-{}", uuid::Uuid::new_v4().simple());
        self.config.write_profile_yaml(&id, yaml)?;

        let (node_count, rule_count) = ConfigManager::analyze_profile_yaml(yaml);
        let display_name = {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                "本地配置".to_string()
            } else {
                trimmed.to_string()
            }
        };

        let mut profiles = lock(&self.profiles).clone();
        let first_profile = profiles.is_empty();

        let item = ProfileItem {
            id: id.clone(),
            name: display_name,
            url,
            file_path: self.config.profile_path(&id).display().to_string(),
            updated_at: config_manager::now_iso(),
            node_count,
            rule_count,
            active: first_profile,
            // Locally imported YAML has no subscription quota / auto-update
            // metadata; a subscription URL fills these from its response headers.
            upload: meta.upload,
            download: meta.download,
            total: meta.total,
            expire: meta.expire,
            update_interval_hours: 0,
            home_url: meta.home_url,
        };

        profiles.push(item.clone());
        self.config.save_profiles(&profiles)?;
        *lock(&self.profiles) = profiles;

        if first_profile {
            self.refresh_runtime_config()?;
        }

        Ok(item)
    }

    /// Re-download one subscription and refresh its YAML + quota metadata.
    ///
    /// A profile without a `url` is a locally imported / hand-pasted YAML: there
    /// is nothing to fetch, so the call reports that instead of silently
    /// "succeeding". A response that omits `subscription-userinfo` keeps the
    /// previously stored quota rather than zeroing it.
    pub async fn update_profile(&self, id: String) -> Result<ProfileItem, String> {
        let profile = lock(&self.profiles)
            .iter()
            .find(|item| item.id == id)
            .cloned()
            .ok_or_else(|| format!("配置 {id} 不存在"))?;

        let url = profile
            .url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("配置「{}」是本地 YAML，没有可更新的订阅地址", profile.name))?;

        let (body, meta) = self
            .fetch_subscription_text(&url, None)
            .await
            .map_err(|err| format!("更新订阅失败({}): {err}", profile.name))?;

        // Same normalisation as a first-time import, so a provider that switched
        // to Base64 or share links keeps refreshing instead of erroring out.
        let yaml = normalize_subscription_yaml(&body)
            .map_err(|err| format!("更新订阅失败({}): {err}", profile.name))?;

        self.config.write_profile_yaml(&id, &yaml)?;
        let (node_count, rule_count) = ConfigManager::analyze_profile_yaml(&yaml);

        let mut profiles = lock(&self.profiles).clone();
        let mut updated: Option<ProfileItem> = None;
        let mut was_active = false;

        for item in profiles.iter_mut() {
            if item.id != id {
                continue;
            }

            item.updated_at = config_manager::now_iso();
            item.node_count = node_count;
            item.rule_count = rule_count;
            if meta.userinfo_present {
                item.upload = meta.upload;
                item.download = meta.download;
                item.total = meta.total;
                item.expire = meta.expire;
            }
            if let Some(home_url) = meta.home_url.clone() {
                item.home_url = Some(home_url);
            }

            was_active = item.active;
            updated = Some(item.clone());
        }

        self.config.save_profiles(&profiles)?;
        *lock(&self.profiles) = profiles;

        // A refreshed active profile must reach the running core immediately.
        if was_active {
            self.apply_runtime_change().await?;
        }

        updated.ok_or_else(|| format!("配置 {id} 不存在"))
    }

    /// Refresh every subscription-backed profile once.
    ///
    /// Individual failures are collected instead of aborting the batch (one dead
    /// subscription must not block the others); the error is only surfaced when
    /// nothing could be updated at all.
    pub async fn update_all_profiles(&self) -> Result<Vec<ProfileItem>, String> {
        let ids: Vec<String> = lock(&self.profiles)
            .iter()
            .filter(|item| {
                item.url
                    .as_deref()
                    .map(str::trim)
                    .map(|value| !value.is_empty())
                    .unwrap_or(false)
            })
            .map(|item| item.id.clone())
            .collect();

        let mut updated: Vec<ProfileItem> = Vec::new();
        let mut errors: Vec<String> = Vec::new();

        for id in ids {
            match self.update_profile(id).await {
                Ok(item) => updated.push(item),
                Err(err) => {
                    log::warn!("更新订阅失败: {err}");
                    errors.push(err);
                }
            }
        }

        if updated.is_empty() {
            if let Some(first) = errors.into_iter().next() {
                return Err(first);
            }
        }

        Ok(updated)
    }

    pub async fn activate_profile(&self, id: String) -> Result<ProfileItem, String> {
        let mut profiles = lock(&self.profiles).clone();

        if !profiles.iter().any(|profile| profile.id == id) {
            return Err(format!("配置 {id} 不存在"));
        }

        for profile in profiles.iter_mut() {
            profile.active = profile.id == id;
        }

        self.config.save_profiles(&profiles)?;
        *lock(&self.profiles) = profiles.clone();

        if self.mihomo.is_running() {
            self.hot_reload().await?;
        } else {
            self.refresh_runtime_config()?;
        }

        profiles
            .into_iter()
            .find(|profile| profile.id == id)
            .ok_or_else(|| format!("配置 {id} 不存在"))
    }

    pub async fn delete_profile(&self, id: String) -> Result<bool, String> {
        let mut profiles = lock(&self.profiles).clone();
        let before = profiles.len();
        let was_active = profiles
            .iter()
            .any(|profile| profile.id == id && profile.active);

        profiles.retain(|profile| profile.id != id);
        if profiles.len() == before {
            return Ok(false);
        }

        if was_active {
            if let Some(first) = profiles.first_mut() {
                first.active = true;
            }
        }

        self.config.save_profiles(&profiles)?;
        self.config.remove_profile_file(&id)?;
        *lock(&self.profiles) = profiles;

        if self.mihomo.is_running() {
            self.hot_reload().await?;
        } else {
            self.refresh_runtime_config()?;
        }

        Ok(true)
    }

    pub async fn get_profile_content(&self, id: String) -> Result<String, String> {
        if !self.profile_exists(&id) {
            return Err(format!("配置 {id} 不存在"));
        }
        self.config.read_profile_yaml(&id)
    }

    pub async fn save_profile_content(&self, id: String, content: String) -> Result<bool, String> {
        if !self.profile_exists(&id) {
            return Err(format!("配置 {id} 不存在"));
        }

        let trimmed = content.trim();
        if serde_yaml::from_str::<serde_yaml::Value>(trimmed).is_err() {
            return Err("YAML 解析失败，未保存".to_string());
        }

        self.config.write_profile_yaml(&id, trimmed)?;
        let (node_count, rule_count) = ConfigManager::analyze_profile_yaml(trimmed);

        let mut profiles = lock(&self.profiles).clone();
        for profile in profiles.iter_mut() {
            if profile.id == id {
                profile.updated_at = config_manager::now_iso();
                profile.node_count = node_count;
                profile.rule_count = rule_count;
            }
        }
        self.config.save_profiles(&profiles)?;
        *lock(&self.profiles) = profiles;

        // Editing the active profile must reach a running core right away.
        let is_active = lock(&self.profiles)
            .iter()
            .any(|profile| profile.id == id && profile.active);
        if is_active {
            if self.mihomo.is_running() {
                self.hot_reload().await?;
            } else {
                self.refresh_runtime_config()?;
            }
        }

        Ok(true)
    }

    pub async fn get_runtime_config_yaml(&self) -> Result<String, String> {
        // Regenerate on read: the file on disk is a build artifact, the truth is
        // profile + settings + app proxy.
        let (yaml, _path) = self.refresh_runtime_config()?;
        Ok(yaml)
    }

    /* ----------------------------- controller --------------------------- */

    pub async fn mihomo_get_proxies(&self) -> Result<serde_json::Value, String> {
        self.controller().get_proxies().await
    }

    pub async fn mihomo_select_proxy(&self, group: String, name: String) -> Result<bool, String> {
        self.controller().select_proxy(&group, &name).await?;
        Ok(true)
    }

    pub async fn mihomo_test_delay(
        &self,
        name: String,
        url: Option<String>,
        timeout_ms: Option<u32>,
    ) -> Result<u32, String> {
        self.controller()
            .test_delay(&name, url.as_deref(), timeout_ms)
            .await
    }

    pub async fn mihomo_get_rules(&self) -> Result<serde_json::Value, String> {
        self.controller().get_rules().await
    }

    pub async fn mihomo_get_connections(&self) -> Result<serde_json::Value, String> {
        self.controller().get_connections().await
    }

    pub async fn mihomo_close_connection(&self, id: String) -> Result<bool, String> {
        self.controller().close_connection(&id).await?;
        Ok(true)
    }

    pub async fn mihomo_close_all_connections(&self) -> Result<bool, String> {
        self.controller().close_all_connections().await?;
        Ok(true)
    }

    pub async fn mihomo_get_traffic_snapshot(&self) -> Result<serde_json::Value, String> {
        let snapshot = self.controller().get_traffic_snapshot().await?;
        serde_json::to_value(snapshot).map_err(|err| format!("序列化流量快照失败: {err}"))
    }

    /* ----------------------- global override (全局覆写) ----------------- */

    pub async fn get_global_override_yaml(&self) -> String {
        self.override_snapshot()
    }

    /// Persist the global override document.
    ///
    /// Validated here rather than only at merge time: the editor must learn that
    /// its document is broken *now*, instead of the core silently starting with a
    /// half-merged profile later.
    pub async fn save_global_override_yaml(&self, content: String) -> Result<bool, String> {
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            match serde_yaml::from_str::<serde_yaml::Value>(trimmed) {
                // A mapping (or an empty document) is the only valid shape.
                Ok(serde_yaml::Value::Mapping(_)) | Ok(serde_yaml::Value::Null) => {}
                Ok(other) => {
                    return Err(format!(
                        "全局覆写的根节点必须是映射(map)，实际是 {}",
                        yaml_kind_label(&other)
                    ))
                }
                Err(err) => return Err(format!("YAML 解析失败，未保存: {err}")),
            }
        }

        self.config.write_override_yaml(&content)?;
        *lock(&self.override_yaml) = content;
        self.apply_runtime_change().await?;

        Ok(true)
    }

    /* ------------------------ user rules (全局扩展规则) ---------------- */

    pub async fn get_user_rules(&self) -> Vec<UserRule> {
        self.user_rules_snapshot()
    }

    /// Persist the user rules, giving every entry a stable id when the editor did
    /// not supply one (a fresh row arrives with `id: ""`).
    pub async fn save_user_rules(&self, rules: Vec<UserRule>) -> Result<Vec<UserRule>, String> {
        let normalized: Vec<UserRule> = rules
            .into_iter()
            .map(|mut rule| {
                if rule.id.trim().is_empty() {
                    rule.id = format!("rule-{}", uuid::Uuid::new_v4().simple());
                }
                rule
            })
            .collect();

        self.config.save_user_rules(&normalized)?;
        *lock(&self.user_rules) = normalized.clone();
        self.apply_runtime_change().await?;

        Ok(normalized)
    }

    /* --------------------------------- DNS ---------------------------- */

    pub async fn get_dns_config(&self) -> DnsConfig {
        self.dns_snapshot()
    }

    pub async fn save_dns_config(&self, config: DnsConfig) -> Result<DnsConfig, String> {
        self.config.save_dns_config(&config)?;
        *lock(&self.dns) = config.clone();
        self.apply_runtime_change().await?;

        Ok(config)
    }

    /* ----------------- Mihomo providers & core maintenance ------------ */

    pub async fn mihomo_get_proxy_providers(&self) -> Result<serde_json::Value, String> {
        self.controller().get_proxy_providers().await
    }

    pub async fn mihomo_update_proxy_provider(&self, name: String) -> Result<bool, String> {
        self.controller().update_proxy_provider(&name).await?;
        Ok(true)
    }

    pub async fn mihomo_healthcheck_proxy_provider(
        &self,
        name: String,
    ) -> Result<bool, String> {
        self.controller().healthcheck_proxy_provider(&name).await?;
        Ok(true)
    }

    pub async fn mihomo_get_rule_providers(&self) -> Result<serde_json::Value, String> {
        self.controller().get_rule_providers().await
    }

    pub async fn mihomo_update_rule_provider(&self, name: String) -> Result<bool, String> {
        self.controller().update_rule_provider(&name).await?;
        Ok(true)
    }

    pub async fn mihomo_flush_fake_ip(&self) -> Result<bool, String> {
        self.controller().flush_fake_ip().await?;
        Ok(true)
    }

    pub async fn mihomo_update_geo(&self) -> Result<bool, String> {
        self.controller().update_geo().await?;
        Ok(true)
    }

    pub async fn mihomo_get_memory(&self) -> Result<serde_json::Value, String> {
        self.controller().get_memory().await
    }

    /* ------------------------------ toolbox --------------------------- */

    pub async fn check_ip_info(&self, via_proxy: bool) -> IpInfoResult {
        let mixed_port = self.settings_snapshot().mixed_port;
        tools::check_ip_info(via_proxy, mixed_port).await
    }

    pub async fn check_connectivity(&self) -> Vec<ConnectivityTargetResult> {
        let mixed_port = self.settings_snapshot().mixed_port;
        tools::check_connectivity(mixed_port).await
    }

    /// The proxy the core updater should try first.
    ///
    /// Preference order:
    /// 1. our own running core (`http://127.0.0.1:<mixed_port>`) — the only route
    ///    guaranteed to reach GitHub from a censored network, and free because the
    ///    download happens before the child is stopped;
    /// 2. the OS system proxy (WinINet on Windows, env vars elsewhere);
    /// 3. `None` → direct.
    ///
    /// `tools::*` always retries direct when the preferred route fails, so a stale
    /// proxy can never make "更新内核" fail outright.
    fn core_update_proxy(&self) -> Option<String> {
        if self.mihomo.is_running() {
            let mixed_port = self.settings_snapshot().mixed_port;
            return Some(format!("http://127.0.0.1:{mixed_port}"));
        }
        sysproxy::read_system_proxy().and_then(|raw| normalize_proxy_url(&raw))
    }

    pub async fn check_core_latest_release(&self) -> Result<CoreReleaseInfo, String> {
        let current = self.mihomo.status(&self.controller_url()).version;
        let proxy_url = self.core_update_proxy();
        tools::check_core_latest_release(&current, proxy_url.as_deref()).await
    }

    /// Download + install the newest core into the data directory.
    ///
    /// Returns the refreshed [`CoreStatus`] so the UI can immediately show the new
    /// binary path; the cached path is dropped first, otherwise discovery would
    /// keep reporting the previous (possibly missing) location.
    ///
    /// Ordering is deliberate:
    ///
    /// 1. resolve the proxy endpoint and **download the whole archive while the
    ///    core is still running** — the slow, network-bound half must not cost the
    ///    user their connectivity;
    /// 2. only then stop the child, because Windows holds an exclusive handle on a
    ///    running `mihomo.exe` and the replacement cannot be written until it is
    ///    gone (this also avoids swapping a live binary on every other platform);
    /// 3. unpack over `<data_dir>/mihomo[.exe]`, invalidate the cached path;
    /// 4. if the core was running, start it again — including when step 3 failed,
    ///    so a failed upgrade never leaves the user offline.
    pub async fn download_mihomo_core(&self) -> Result<CoreStatus, String> {
        let data_dir = self.config.data_dir().to_path_buf();
        let was_running = self.mihomo.is_running();

        // 1) Fetch first: the core keeps serving traffic during the download.
        let proxy_url = self.core_update_proxy();
        let archive = tools::download_core_bytes(proxy_url.as_deref()).await?;

        // 2) Now the binary may be released: a running core locks its own file.
        if was_running {
            if let Err(err) = self.mihomo.stop() {
                log::warn!("更新内核前停止内核失败: {err}");
            }
        }

        // 3) Replace the binary. The cached path is dropped either way: the old
        //    file may already be gone, and re-discovery is cheap.
        let installed = tools::install_core_bytes(&data_dir, &archive.asset_name, &archive.bytes);
        self.mihomo.invalidate_core_path();

        let path = match installed {
            Ok(path) => path,
            Err(err) => {
                // Bring the proxy back before reporting: an upgrade failure must
                // not also mean "no internet".
                if was_running {
                    if let Err(restart_err) = self.start_core().await {
                        log::warn!("内核更新失败后恢复内核失败: {restart_err}");
                    }
                }
                return Err(err);
            }
        };
        log::info!("内核已更新到 {}", path.display());

        // 4) Restore the previous running state.
        if was_running {
            if let Err(err) = self.start_core().await {
                log::warn!("内核更新后自动重启失败: {err}");
            }
        }

        Ok(self.mihomo.status(&self.controller_url()))
    }

    pub async fn open_data_dir(&self) -> Result<bool, String> {
        let data_dir = self.config.data_dir().to_path_buf();
        tools::open_data_dir(&data_dir)
    }

    pub async fn run_uwp_loopback_exempt(&self) -> Result<String, String> {
        tools::run_uwp_loopback_exempt()
    }

    /* ---------------------------- elevation --------------------------- */

    /// Is this process running with the privileges TUN needs? See
    /// [`tools::is_elevated`] for the per-platform probe.
    ///
    /// Deliberately synchronous: the UI reads it while rendering and it is the
    /// gate in front of "TUN on" on Windows.
    pub fn is_elevated(&self) -> bool {
        tools::is_elevated()
    }

    /// Relaunch through the native Windows UAC prompt
    /// (`Start-Process -Verb RunAs`). See [`tools::relaunch_as_admin`].
    pub async fn relaunch_as_admin(&self) -> Result<bool, String> {
        tools::relaunch_as_admin()
    }

    /* -------------------------- backup & WebDAV ----------------------- */

    /// Serialise the whole user state into one JSON document.
    ///
    /// Profile YAML is inlined (`profileContents`) so a restore is complete: the
    /// index alone would point at files a fresh install does not have.
    pub async fn export_backup_json(&self) -> Result<String, String> {
        let profiles = lock(&self.profiles).clone();
        let mut profile_contents: HashMap<String, String> = HashMap::new();

        for profile in &profiles {
            match self.config.read_profile_yaml(&profile.id) {
                Ok(yaml) => {
                    profile_contents.insert(profile.id.clone(), yaml);
                }
                Err(err) => log::warn!("备份时读取配置 {} 失败，已跳过: {err}", profile.id),
            }
        }

        let payload = BackupPayload {
            app: "clash-app-proxy".to_string(),
            version: BACKUP_FORMAT_VERSION,
            exported_at: config_manager::now_iso(),
            settings: Some(self.settings_snapshot()),
            app_proxy: Some(self.app_proxy_snapshot()),
            profiles,
            profile_contents,
            user_rules: Some(self.user_rules_snapshot()),
            dns: Some(self.dns_snapshot()),
            webdav: Some(self.webdav_snapshot()),
            override_yaml: Some(self.override_snapshot()),
        };

        serde_json::to_string_pretty(&payload).map_err(|err| format!("序列化备份失败: {err}"))
    }

    /// Restore a backup written by [`Self::export_backup_json`].
    ///
    /// Every section is optional: a document that omits `userRules` (or DNS, or
    /// the override) leaves the current value untouched instead of wiping it.
    pub async fn import_backup_json(&self, json: String) -> Result<BackupSummary, String> {
        let payload: BackupPayload = serde_json::from_str(&json)
            .map_err(|err| format!("解析备份文件失败: {err}"))?;

        let has_content = payload.settings.is_some()
            || payload.app_proxy.is_some()
            || !payload.profiles.is_empty()
            || payload.user_rules.is_some()
            || payload.dns.is_some()
            || payload.override_yaml.is_some();
        if !has_content {
            return Err("备份文件为空或不包含任何可恢复的数据".to_string());
        }

        self.config.ensure_dirs()?;

        let previous_auto_launch = self.settings_snapshot().auto_launch;

        if let Some(settings) = payload.settings.as_ref() {
            self.config.save_settings(settings)?;
        }
        if let Some(app_proxy) = payload.app_proxy.as_ref() {
            self.config.save_app_proxy_config(app_proxy)?;
        }
        if let Some(user_rules) = payload.user_rules.as_ref() {
            self.config.save_user_rules(user_rules)?;
        }
        if let Some(dns) = payload.dns.as_ref() {
            self.config.save_dns_config(dns)?;
        }
        if let Some(override_yaml) = payload.override_yaml.as_ref() {
            self.config.write_override_yaml(override_yaml)?;
        }

        // YAML first, then the index, so a profile can never be indexed without
        // its content.
        for (id, yaml) in payload.profile_contents.iter() {
            self.config.write_profile_yaml(id, yaml)?;
        }
        if !payload.profiles.is_empty() {
            self.config.save_profiles(&payload.profiles)?;
        }

        self.reload_from_disk();
        let summary = self.backup_summary();

        // The restored settings may flip the autostart switch; the OS side has to
        // follow, exactly like `update_settings` does.
        let restored_auto_launch = self.settings_snapshot().auto_launch;
        if restored_auto_launch != previous_auto_launch {
            if let Err(err) = tools::apply_auto_launch(restored_auto_launch) {
                log::warn!("恢复备份后设置开机自启失败: {err}");
            }
        }

        self.apply_runtime_change().await?;

        Ok(summary)
    }

    pub async fn get_webdav_config(&self) -> WebDavConfig {
        self.webdav_snapshot()
    }

    pub async fn save_webdav_config(&self, config: WebDavConfig) -> Result<WebDavConfig, String> {
        self.config.save_webdav_config(&config)?;
        *lock(&self.webdav) = config.clone();
        Ok(config)
    }

    pub async fn webdav_backup_now(&self) -> Result<BackupSummary, String> {
        let config = self.webdav_snapshot();
        if !config.enabled {
            return Err("WebDAV 备份未启用，请先在设置中开启".to_string());
        }

        let json = self.export_backup_json().await?;
        tools::webdav_put(&config, &json).await?;

        Ok(self.backup_summary())
    }

    pub async fn webdav_restore_now(&self) -> Result<BackupSummary, String> {
        let config = self.webdav_snapshot();
        if !config.enabled {
            return Err("WebDAV 备份未启用，请先在设置中开启".to_string());
        }

        let json = tools::webdav_get(&config).await?;
        self.import_backup_json(json).await
    }
}

/* ------------------------------------------------------------------------- *
 * Backup document
 * ------------------------------------------------------------------------- */

/// Version of the backup JSON layout written by [`AppState::export_backup_json`].
const BACKUP_FORMAT_VERSION: u32 = 1;

/// On-disk shape of a full backup.
///
/// Every section is optional on read so a backup produced by an older/newer build
/// still restores the parts it understands; `skip_serializing_if` keeps the file
/// readable when something is genuinely absent.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupPayload {
    /// Marker so an unrelated JSON file is rejected with a clear message.
    #[serde(default)]
    app: String,
    #[serde(default)]
    version: u32,
    /// ISO-8601 UTC with milliseconds.
    #[serde(default)]
    exported_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings: Option<AppSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app_proxy: Option<AppProxyConfig>,
    #[serde(default)]
    profiles: Vec<ProfileItem>,
    /// `<profile id>` -> raw profile YAML.
    #[serde(default)]
    profile_contents: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_rules: Option<Vec<UserRule>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dns: Option<DnsConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    webdav: Option<WebDavConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    override_yaml: Option<String>,
}

/// Human label for a YAML node kind (error messages only).
fn yaml_kind_label(value: &serde_yaml::Value) -> &'static str {
    match value {
        serde_yaml::Value::Null => "null",
        serde_yaml::Value::Bool(_) => "bool",
        serde_yaml::Value::Number(_) => "number",
        serde_yaml::Value::String(_) => "string",
        serde_yaml::Value::Sequence(_) => "list",
        serde_yaml::Value::Mapping(_) => "map",
        serde_yaml::Value::Tagged(_) => "tagged",
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

/* ------------------------------------------------------------------------- *
 * Tests
 * ------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::models::{AppProxyMode, AppProxyRule, AppRuleAction, LogLevel, ThemeMode};

    /// A throwaway data directory owned by exactly one test.
    ///
    /// Two properties matter:
    ///
    /// * **Isolation** — the path carries a v4 UUID, so no two tests (parallel
    ///   threads in one process, or a second `cargo test` started concurrently)
    ///   can ever touch the same `settings.json`.
    /// * **Never the real config dir** — it is always rooted at `temp_dir()`, so a
    ///   buggy test cannot clobber the user's `%APPDATA%\clash-app-proxy`.
    ///
    /// It deletes itself on drop, which keeps repeated runs from littering
    /// `%TEMP%` with one directory per test.
    struct TempDataDir {
        path: PathBuf,
    }

    impl TempDataDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir()
                .join("clash-app-proxy-state-tests")
                .join(format!("{tag}-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&path).expect("create isolated test data dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDataDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    /// `AppState` plus the temp dir backing it. Derefs to `AppState`, so test
    /// bodies read exactly as before while the directory stays alive for the whole
    /// test and is removed afterwards.
    struct IsolatedState {
        state: AppState,
        _dir: TempDataDir,
    }

    impl std::ops::Deref for IsolatedState {
        type Target = AppState;

        fn deref(&self) -> &Self::Target {
            &self.state
        }
    }

    /// Every test gets its own data directory. Sharing one made concurrent tests
    /// race on `settings.json` — a real defect the first run of this suite caught.
    fn state() -> IsolatedState {
        isolated_state("state")
    }

    fn isolated_state(tag: &str) -> IsolatedState {
        let dir = TempDataDir::new(tag);
        let state = AppState::from_config(ConfigManager::with_dir(dir.path()));
        IsolatedState { state, _dir: dir }
    }

    /// A loopback port with no listener: bind ephemeral, read the port, drop the
    /// socket. Retried until a connect is actually refused, so "no core running"
    /// assertions stay deterministic even on a machine that runs a real mihomo on
    /// the default controller port (9090).
    fn closed_controller_port() -> u16 {
        for _ in 0..32 {
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral");
            let port = listener.local_addr().expect("local addr").port();
            drop(listener);
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
                return port;
            }
        }
        panic!("no closed loopback port available");
    }

    /// Isolated state whose external controller points at a dead port, so
    /// controller calls must fail regardless of what the host machine runs.
    fn state_without_core(tag: &str) -> IsolatedState {
        let state = isolated_state(tag);
        let port = closed_controller_port();
        lock(&state.settings).controller_port = port;
        *lock(&state.controller) = ControllerClient::new(port, "");
        state
    }

    fn sample_config() -> AppProxyConfig {
        AppProxyConfig {
            enabled: true,
            mode: AppProxyMode::Whitelist,
            default_proxy_group: "PROXY".to_string(),
            apply_to_tun: true,
            rules: vec![AppProxyRule {
                id: "app-chrome".to_string(),
                process_name: "chrome.exe".to_string(),
                process_path: None,
                display_name: "Google Chrome".to_string(),
                action: AppRuleAction::Proxy,
                target_group: Some("PROXY".to_string()),
                enabled: true,
                match_by_path: false,
                category: None,
            }],
        }
    }

    #[test]
    fn new_state_has_settings_and_a_profile() {
        let state = state();
        let settings = lock(&state.settings).clone();
        assert!(settings.mixed_port > 0);
        assert!(settings.controller_port > 0);
        assert!(
            !lock(&state.profiles).is_empty(),
            "a fresh install must be seeded with a profile"
        );
    }

    #[test]
    fn controller_url_follows_the_configured_port() {
        let state = state();
        let url = state.controller_url();
        let port = lock(&state.settings).controller_port.to_string();
        assert!(url.starts_with("http://127.0.0.1:"));
        assert!(url.ends_with(&port));
    }

    #[test]
    fn refresh_writes_a_runtime_config_containing_the_injected_rules() {
        let state = state();
        *lock(&state.app_proxy) = sample_config();

        let (yaml, path) = state.refresh_runtime_config().expect("refresh");
        assert!(path.exists(), "runtime config must be written to disk");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read runtime"),
            yaml,
            "returned yaml and file content must match"
        );
        assert!(yaml.contains("PROCESS-NAME,chrome.exe,PROXY"));
        assert!(yaml.contains(WHITELIST_TERMINAL_RULE));
        assert!(yaml.contains("find-process-mode: always"));
        assert!(yaml.contains(&format!(
            "127.0.0.1:{}",
            lock(&state.settings).controller_port
        )));
        assert_eq!(*lock(&state.runtime_yaml), yaml);
    }

    #[test]
    fn preview_injected_rules_matches_the_engine() {
        let state = state();
        let config = sample_config();
        assert_eq!(
            state.preview_injected_rules(&config),
            compute_injected_rules(&config)
        );
        assert_eq!(
            state.preview_injected_rules(&AppProxyConfig::default()),
            Vec::<String>::new(),
            "a disabled config previews nothing"
        );
    }

    /* --- Android VpnService launch spec --- */

    /// One Android package rule (`com.android.chrome`, ...).
    fn android_rule(package: &str, action: AppRuleAction, enabled: bool) -> AppProxyRule {
        AppProxyRule {
            id: format!("app-{package}"),
            process_name: package.to_string(),
            process_path: None,
            display_name: package.to_string(),
            action,
            target_group: None,
            enabled,
            match_by_path: false,
            category: None,
        }
    }

    fn android_config(mode: AppProxyMode, rules: Vec<AppProxyRule>) -> AppProxyConfig {
        AppProxyConfig {
            enabled: true,
            mode,
            default_proxy_group: "PROXY".to_string(),
            apply_to_tun: true,
            rules,
        }
    }

    #[tokio::test]
    async fn prepare_android_vpn_launch_whitelists_proxied_packages() {
        let state = isolated_state("android-launch-whitelist");
        *lock(&state.app_proxy) = android_config(
            AppProxyMode::Whitelist,
            vec![
                android_rule("com.android.chrome", AppRuleAction::Proxy, true),
                // `rule` follows the profile, so the package still rides the tunnel.
                android_rule("org.telegram.messenger", AppRuleAction::Rule, true),
                // Forced DIRECT — the core sends it direct, so it must not be allowed.
                android_rule("com.tencent.mm", AppRuleAction::Direct, true),
                // Disabled rules never reach the OS list.
                android_rule("com.example.disabled", AppRuleAction::Proxy, false),
            ],
        );

        let spec = state
            .prepare_android_vpn_launch()
            .await
            .expect("prepare launch spec");

        assert_eq!(spec.app_proxy_mode, "whitelist");
        assert_eq!(
            spec.allowed_packages,
            vec![
                "com.android.chrome".to_string(),
                "org.telegram.messenger".to_string()
            ],
            "every enabled non-direct rule must be tunneled"
        );
        assert!(
            spec.disallowed_packages.is_empty(),
            "whitelist mode only speaks about allowed packages"
        );

        // The spec must describe reality: the config is on disk and the ports and
        // data dir match the live settings.
        let settings = state.settings_snapshot();
        assert_eq!(spec.mixed_port, settings.mixed_port);
        assert_eq!(spec.controller_port, settings.controller_port);
        assert_eq!(spec.data_dir, state.config.data_dir().to_string_lossy().to_string());
        assert!(
            Path::new(&spec.config_path).is_file(),
            "runtime config must already be written: {}",
            spec.config_path
        );
        let yaml = std::fs::read_to_string(&spec.config_path).expect("read runtime config");
        assert!(
            yaml.contains("PROCESS-NAME,com.android.chrome,PROXY"),
            "the Android host reads the injected per-app rules from this file"
        );
    }

    #[tokio::test]
    async fn prepare_android_vpn_launch_blacklists_every_enabled_package() {
        let state = isolated_state("android-launch-blacklist");
        *lock(&state.app_proxy) = android_config(
            AppProxyMode::Blacklist,
            vec![
                // In blacklist mode the stored action is irrelevant: the selected
                // apps bypass the proxy even when they are marked `proxy`.
                android_rule("com.tencent.mm", AppRuleAction::Proxy, true),
                android_rule("com.xingin.xhs", AppRuleAction::Rule, true),
                android_rule("com.example.disabled", AppRuleAction::Direct, false),
            ],
        );

        let spec = state
            .prepare_android_vpn_launch()
            .await
            .expect("prepare launch spec");

        assert_eq!(spec.app_proxy_mode, "blacklist");
        assert_eq!(
            spec.disallowed_packages,
            vec!["com.tencent.mm".to_string(), "com.xingin.xhs".to_string()],
            "every enabled rule is skipped by the tunnel"
        );
        assert!(
            spec.allowed_packages.is_empty(),
            "blacklist mode only speaks about disallowed packages"
        );
        assert!(Path::new(&spec.config_path).is_file());
    }

    #[tokio::test]
    async fn prepare_android_vpn_launch_override_only_disallows_direct_rules() {
        let state = isolated_state("android-launch-override");
        *lock(&state.app_proxy) = android_config(
            AppProxyMode::Override,
            vec![
                android_rule("com.android.chrome", AppRuleAction::Proxy, true),
                android_rule("com.tencent.mm", AppRuleAction::Direct, true),
            ],
        );

        let spec = state
            .prepare_android_vpn_launch()
            .await
            .expect("prepare launch spec");
        assert_eq!(spec.app_proxy_mode, "override");
        assert!(spec.allowed_packages.is_empty());
        assert_eq!(spec.disallowed_packages, vec!["com.tencent.mm".to_string()]);

        // A disabled per-app config carries no OS-level opinion at all.
        let mut disabled = android_config(AppProxyMode::Whitelist, vec![android_rule(
            "com.android.chrome",
            AppRuleAction::Proxy,
            true,
        )]);
        disabled.enabled = false;
        *lock(&state.app_proxy) = disabled;

        let spec = state
            .prepare_android_vpn_launch()
            .await
            .expect("prepare launch spec");
        assert_eq!(
            spec.app_proxy_mode, "override",
            "a disabled per-app config reports the neutral mode"
        );
        assert!(spec.allowed_packages.is_empty());
        assert!(spec.disallowed_packages.is_empty());
    }

    #[test]
    fn active_profile_prefers_the_flagged_entry() {
        let state = state();
        let active = state.active_profile().expect("active profile");
        assert!(active.active);
        assert_eq!(
            active.id,
            lock(&state.profiles)
                .iter()
                .find(|profile| profile.active)
                .map(|profile| profile.id.clone())
                .expect("flagged profile")
        );
    }

    #[tokio::test]
    async fn settings_roundtrip_persists_to_disk() {
        let state = isolated_state("settings-roundtrip");

        // Isolation guard, asserted rather than assumed: this test writes
        // `settings.json`, so it must land in its own temp dir and never in the
        // user's real config directory (that race broke this suite once).
        let data_dir = state.config.data_dir().to_path_buf();
        assert!(
            data_dir.starts_with(std::env::temp_dir()),
            "test data dir must live under temp_dir(), got {data_dir:?}"
        );
        assert_ne!(
            data_dir,
            ConfigManager::new().data_dir(),
            "test data dir must never be the real config directory"
        );

        let original = state.get_settings().await;
        assert_eq!(original.theme, state.config.load_settings().theme);

        let updated = AppSettings {
            log_level: LogLevel::Debug,
            theme: ThemeMode::Dark,
            ..original.clone()
        };

        let saved = state
            .update_settings(updated)
            .await
            .expect("update settings");
        assert_eq!(saved.log_level, LogLevel::Debug);
        assert_eq!(state.config.load_settings().theme, ThemeMode::Dark);

        // The write really reached disk: a fresh manager over the same directory
        // reads it back, and the file exists on the expected path.
        let settings_path = state.config.settings_path().to_path_buf();
        assert_eq!(settings_path.parent(), Some(data_dir.as_path()));
        assert!(settings_path.is_file(), "settings.json must be written");
        let reread = ConfigManager::with_dir(&data_dir).load_settings();
        assert_eq!(reread.theme, ThemeMode::Dark);
        assert_eq!(reread.log_level, LogLevel::Debug);

        // Parallel runs are unaffected because the directory is per-test: a
        // second isolated state starts from pristine defaults, not from the value
        // written above.
        let other = isolated_state("settings-roundtrip-neighbour");
        assert_ne!(other.config.data_dir(), data_dir);
        assert_eq!(
            other.config.load_settings().theme,
            AppSettings::default().theme,
            "a neighbouring test must not observe this test's write"
        );
    }

    #[tokio::test]
    async fn set_proxy_mode_persists_without_a_running_core() {
        let state = state();
        let original = state.get_settings().await.proxy_mode;

        if state.mihomo.is_running() {
            // Never reach into a live core from a test.
            return;
        }

        assert_eq!(
            state
                .set_proxy_mode(ProxyMode::Direct)
                .await
                .expect("set mode"),
            ProxyMode::Direct
        );
        assert_eq!(state.get_settings().await.proxy_mode, ProxyMode::Direct);

        let _ = state.set_proxy_mode(original).await;
    }

    #[tokio::test]
    async fn app_proxy_config_roundtrip() {
        let state = state();
        let original = state.get_app_proxy_config().await;

        if state.mihomo.is_running() {
            return;
        }

        let saved = state
            .save_app_proxy_config(sample_config())
            .await
            .expect("save app proxy");
        assert!(saved.enabled);
        assert_eq!(
            state.get_app_proxy_config().await.mode,
            AppProxyMode::Whitelist
        );
        assert_eq!(
            state.config.load_app_proxy_config().mode,
            AppProxyMode::Whitelist
        );

        let _ = state.save_app_proxy_config(original).await;
    }

    #[tokio::test]
    async fn get_runtime_config_yaml_reflects_settings() {
        let state = state();
        let yaml = state.get_runtime_config_yaml().await.expect("runtime yaml");
        assert!(yaml.contains("mixed-port:"));
        assert!(yaml.contains("rules:"));
    }

    #[tokio::test]
    async fn profile_crud_is_consistent() {
        let state = state();
        let before = state.list_profiles().await.len();

        let created = state
            .import_profile_yaml(
                "test-profile".to_string(),
                "mixed-port: 7890\nrules:\n  - MATCH,DIRECT\n".to_string(),
            )
            .await
            .expect("import");

        assert_eq!(created.name, "test-profile");
        assert_eq!(created.rule_count, 1);
        assert!(
            !created.active,
            "an imported profile must not steal the active flag"
        );
        assert_eq!(state.list_profiles().await.len(), before + 1);

        let content = state
            .get_profile_content(created.id.clone())
            .await
            .expect("content");
        assert!(content.contains("MATCH,DIRECT"));

        assert!(state
            .save_profile_content(created.id.clone(), "rules:\n  - MATCH,DIRECT\n".to_string())
            .await
            .expect("save content"));

        // Invalid YAML must be rejected instead of corrupting the profile.
        assert!(state
            .save_profile_content(created.id.clone(), "rules: [unclosed".to_string())
            .await
            .is_err());

        assert!(state
            .delete_profile(created.id.clone())
            .await
            .expect("delete"));
        assert!(!state
            .delete_profile(created.id.clone())
            .await
            .expect("delete twice"));
        assert!(!state.profile_exists(&created.id));
    }

    #[tokio::test]
    async fn import_rejects_empty_and_invalid_input() {
        let state = state();
        assert!(state
            .import_profile_yaml("x".to_string(), "   ".to_string())
            .await
            .is_err());
        assert!(state
            .import_profile_yaml("x".to_string(), "rules: [unclosed".to_string())
            .await
            .is_err());
        assert!(state
            .import_profile_url("x".to_string(), "  ".to_string(), None)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn unknown_profile_ids_are_rejected() {
        let state = state();
        assert!(state
            .get_profile_content("does-not-exist".to_string())
            .await
            .is_err());
        assert!(state
            .save_profile_content("does-not-exist".to_string(), "a: 1".to_string())
            .await
            .is_err());
        assert!(state
            .activate_profile("does-not-exist".to_string())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn controller_calls_fail_cleanly_without_a_core() {
        let state = state_without_core("no-core-controller");
        if state.mihomo.is_running() {
            return;
        }
        // Nothing listens on the configured port in CI, so these must surface an
        // Err rather than panicking or hanging forever.
        assert!(state.mihomo_get_proxies().await.is_err());
        assert!(state.mihomo_close_all_connections().await.is_err());
        assert!(state.mihomo_get_traffic_snapshot().await.is_err());
    }

    /* ================================================================= *
     * Verge-parity extension
     * ================================================================= */

    #[tokio::test]
    async fn user_rules_and_dns_reach_the_runtime_config() {
        let state = isolated_state("parity-rules-dns");

        let saved = state
            .save_user_rules(vec![UserRule {
                // A brand-new editor row arrives without an id.
                id: String::new(),
                rule_type: "DOMAIN-SUFFIX".to_string(),
                payload: "example.com".to_string(),
                target: "DIRECT".to_string(),
                enabled: true,
                comment: None,
            }])
            .await
            .expect("save user rules");

        assert_eq!(saved.len(), 1);
        assert!(!saved[0].id.trim().is_empty(), "an id must be generated");
        assert_eq!(state.get_user_rules().await.len(), 1);
        assert_eq!(state.config.load_user_rules().len(), 1);

        let yaml = state.get_runtime_config_yaml().await.expect("runtime yaml");
        assert!(
            yaml.contains("DOMAIN-SUFFIX,example.com,DIRECT"),
            "user rule missing from runtime config: {yaml}"
        );
        // The default DNS form is enabled, so the block is always present.
        assert!(yaml.contains("enhanced-mode: fake-ip"), "got {yaml}");
        // `respect-rules` defaults to off, and the resolver list Mihomo v1.19+
        // demands is written either way, so the pair can never be invalid.
        assert!(yaml.contains("respect-rules: false"), "got {yaml}");
        assert!(yaml.contains("proxy-server-nameserver:"), "got {yaml}");
    }

    #[tokio::test]
    async fn dns_config_roundtrip_changes_the_runtime_block() {
        let state = isolated_state("parity-dns");

        let dns = DnsConfig {
            enable: true,
            enhanced_mode: "redir-host".to_string(),
            prefer_h3: true,
            ..DnsConfig::default()
        };
        let saved = state.save_dns_config(dns).await.expect("save dns");
        assert_eq!(saved.enhanced_mode, "redir-host");
        assert_eq!(state.get_dns_config().await.enhanced_mode, "redir-host");

        let yaml = state.get_runtime_config_yaml().await.expect("runtime yaml");
        assert!(yaml.contains("enhanced-mode: redir-host"), "got {yaml}");
        assert!(yaml.contains("prefer-h3: true"));

        // Switching it off must remove the block again (the built-in profile has
        // none of its own).
        let off = DnsConfig {
            enable: false,
            ..DnsConfig::default()
        };
        state.save_dns_config(off).await.expect("disable dns");
        let yaml = state.get_runtime_config_yaml().await.expect("runtime yaml");
        assert!(
            !yaml.contains("enhanced-mode:"),
            "a disabled dns config must not emit the block: {yaml}"
        );
    }

    #[tokio::test]
    async fn override_yaml_roundtrip_and_validation() {
        let state = isolated_state("parity-override");
        assert_eq!(state.get_global_override_yaml().await, "");

        assert!(state
            .save_global_override_yaml("custom-key:\n  nested: 1\n".to_string())
            .await
            .expect("save override"));
        assert!(state.get_global_override_yaml().await.contains("custom-key"));
        assert!(state
            .get_runtime_config_yaml()
            .await
            .expect("runtime yaml")
            .contains("custom-key"));

        // A list root and broken YAML are both rejected...
        assert!(state
            .save_global_override_yaml("- not\n- a\n- map\n".to_string())
            .await
            .is_err());
        assert!(state
            .save_global_override_yaml("a: [unclosed".to_string())
            .await
            .is_err());
        // ...and the rejected writes must not have replaced the stored document.
        assert!(state.get_global_override_yaml().await.contains("custom-key"));

        // Whitespace clears it.
        assert!(state
            .save_global_override_yaml("   ".to_string())
            .await
            .expect("clear override"));
        assert!(!state
            .get_runtime_config_yaml()
            .await
            .expect("runtime yaml")
            .contains("custom-key"));
    }

    #[tokio::test]
    async fn webdav_config_roundtrip_and_disabled_guard() {
        let state = isolated_state("parity-webdav");
        assert!(!state.get_webdav_config().await.enabled);

        let config = WebDavConfig {
            enabled: true,
            url: "https://dav.example.com/remote.php/dav/files/me".to_string(),
            username: "me".to_string(),
            password: "PLACEHOLDER-PASSWORD".to_string(),
            remote_path: "clash-app-proxy-backup.json".to_string(),
        };
        let saved = state.save_webdav_config(config).await.expect("save");
        assert!(saved.enabled);
        assert_eq!(state.get_webdav_config().await.username, "me");
        assert!(state.config.load_webdav_config().enabled);

        // Disabled => an actionable error, never a network call.
        let mut disabled = state.get_webdav_config().await;
        disabled.enabled = false;
        state
            .save_webdav_config(disabled)
            .await
            .expect("save disabled");
        assert!(state.webdav_backup_now().await.is_err());
        assert!(state.webdav_restore_now().await.is_err());
    }

    #[tokio::test]
    async fn backup_export_import_roundtrip() {
        let state = isolated_state("parity-backup");

        state
            .save_user_rules(vec![UserRule {
                id: "rule-1".to_string(),
                rule_type: "DOMAIN".to_string(),
                payload: "ads.example".to_string(),
                target: "REJECT".to_string(),
                enabled: true,
                comment: None,
            }])
            .await
            .expect("save rules");

        let created = state
            .import_profile_yaml(
                "backup-profile".to_string(),
                "rules:\n  - MATCH,DIRECT\n".to_string(),
            )
            .await
            .expect("import profile");

        let json = state.export_backup_json().await.expect("export backup");
        assert!(json.contains("\"exportedAt\""), "got {json}");
        assert!(json.contains("\"backup-profile\""));
        assert!(json.contains("\"userRules\""));

        let summary = state.import_backup_json(json.clone()).await.expect("import");
        assert_eq!(summary.user_rule_count, 1);
        assert!(summary.profile_count >= 1);
        assert_eq!(state.list_profiles().await.len(), summary.profile_count);
        assert!(state
            .get_profile_content(created.id.clone())
            .await
            .expect("restored content")
            .contains("MATCH,DIRECT"));

        // Re-importing the same document is a no-op, not a duplicate.
        let again = state.import_backup_json(json).await.expect("import again");
        assert_eq!(again.profile_count, summary.profile_count);

        // Usable errors for junk input.
        assert!(state.import_backup_json("{}".to_string()).await.is_err());
        assert!(state.import_backup_json("not json".to_string()).await.is_err());
    }

    #[test]
    fn subscription_meta_reads_both_headers() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "subscription-userinfo",
            reqwest::header::HeaderValue::from_static(
                "upload=1024; download=2048; total=4096; expire=1830297600",
            ),
        );
        headers.insert(
            "profile-web-page-url",
            reqwest::header::HeaderValue::from_static("https://panel.example.com/user"),
        );

        let meta = capture_subscription_meta(&headers);
        assert!(meta.userinfo_present);
        assert_eq!(meta.upload, 1024);
        assert_eq!(meta.download, 2048);
        assert_eq!(meta.total, 4096);
        assert_eq!(meta.expire, Some(1_830_297_600));
        assert_eq!(
            meta.home_url.as_deref(),
            Some("https://panel.example.com/user")
        );

        // No headers at all: nothing is overwritten.
        let empty = capture_subscription_meta(&reqwest::header::HeaderMap::new());
        assert!(!empty.userinfo_present);
        assert_eq!(empty.total, 0);
        assert!(empty.home_url.is_none());
    }

    #[tokio::test]
    async fn new_mihomo_calls_fail_cleanly_without_a_core() {
        let state = state_without_core("parity-mihomo");
        if state.mihomo.is_running() {
            return;
        }

        assert!(state.mihomo_get_proxy_providers().await.is_err());
        assert!(state.mihomo_update_proxy_provider("mock".to_string()).await.is_err());
        assert!(state
            .mihomo_healthcheck_proxy_provider("mock".to_string())
            .await
            .is_err());
        assert!(state.mihomo_get_rule_providers().await.is_err());
        assert!(state.mihomo_update_rule_provider("mock".to_string()).await.is_err());
        assert!(state.mihomo_flush_fake_ip().await.is_err());
        assert!(state.mihomo_update_geo().await.is_err());
        // `/memory` has a zeroed fallback, but a dead controller is still an Err.
        assert!(state.mihomo_get_memory().await.is_err());
    }

    #[tokio::test]
    async fn update_profile_rejects_local_yaml_profiles() {
        let state = isolated_state("parity-update-local");
        let local = state
            .import_profile_yaml("local".to_string(), "rules:\n  - MATCH,DIRECT\n".to_string())
            .await
            .expect("import local");

        // No subscription URL => a precise error instead of a bogus refresh.
        let err = state
            .update_profile(local.id.clone())
            .await
            .expect_err("local profile cannot be updated");
        assert!(err.contains("订阅地址"), "unexpected error: {err}");

        assert!(state.update_profile("does-not-exist".to_string()).await.is_err());
        // No subscription-backed profile exists, so the batch is a no-op.
        assert!(state
            .update_all_profiles()
            .await
            .expect("batch update")
            .is_empty());
    }

    /* -------------------- subscription normalisation -------------------- */

    /// A minimal but complete Clash document (no GEOIP, so it loads anywhere).
    const SAMPLE_CLASH_YAML: &str = "proxies:\n  - {name: n1, type: ss, server: a.example, port: 443, cipher: aes-128-gcm, password: p}\nproxy-groups:\n  - {name: PROXY, type: select, proxies: [n1]}\nrules:\n  - MATCH,PROXY\n";

    /// Key lookup on a `serde_yaml::Mapping` (avoids depending on `Index`).
    fn yaml_field<'a>(
        map: &'a serde_yaml::Mapping,
        key: &str,
    ) -> Option<&'a serde_yaml::Value> {
        map.iter()
            .find(|(candidate, _)| {
                matches!(candidate, serde_yaml::Value::String(name) if name == key)
            })
            .map(|(_, value)| value)
    }

    fn yaml_str(value: &serde_yaml::Value) -> Option<&str> {
        match value {
            serde_yaml::Value::String(text) => Some(text.as_str()),
            _ => None,
        }
    }

    fn yaml_mapping(value: &serde_yaml::Value) -> &serde_yaml::Mapping {
        match value {
            serde_yaml::Value::Mapping(map) => map,
            other => panic!("expected a mapping, got {other:?}"),
        }
    }

    fn yaml_sequence(value: &serde_yaml::Value) -> &Vec<serde_yaml::Value> {
        match value {
            serde_yaml::Value::Sequence(items) => items,
            other => panic!("expected a sequence, got {other:?}"),
        }
    }

    /// Names of every node in a generated config.
    fn proxy_names(doc: &serde_yaml::Mapping) -> Vec<String> {
        yaml_field(doc, "proxies")
            .map(yaml_sequence)
            .expect("proxies list")
            .iter()
            .map(|proxy| {
                yaml_field(yaml_mapping(proxy), "name")
                    .and_then(yaml_str)
                    .expect("every node has a name")
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn normalize_accepts_direct_clash_yaml_with_bom() {
        let raw = format!("\u{feff}{SAMPLE_CLASH_YAML}");
        let normalized = normalize_subscription_yaml(&raw).expect("BOM-prefixed Clash YAML");

        assert!(
            !normalized.contains('\u{feff}'),
            "the BOM must be stripped, not written to disk"
        );
        let doc: serde_yaml::Mapping = serde_yaml::from_str(&normalized).expect("valid YAML");
        assert!(yaml_field(&doc, "proxies").is_some());
        assert!(yaml_field(&doc, "proxy-groups").is_some());
        assert!(normalized.contains("MATCH,PROXY"));

        // Leading newlines/spaces around the BOM are tolerated too.
        let padded = format!("\n  \u{feff}{SAMPLE_CLASH_YAML}\n\n");
        assert!(normalize_subscription_yaml(&padded).is_ok());
    }

    #[test]
    fn normalize_decodes_base64_wrapped_clash_yaml() {
        // Base64 with 76-column wrapping, the way panels emit it.
        let encoded = STANDARD.encode(SAMPLE_CLASH_YAML.as_bytes());
        let wrapped = encoded
            .as_bytes()
            .chunks(76)
            .map(|chunk| String::from_utf8_lossy(chunk).to_string())
            .collect::<Vec<_>>()
            .join("\n");

        let normalized = normalize_subscription_yaml(&wrapped).expect("Base64 Clash YAML");
        let doc: serde_yaml::Mapping = serde_yaml::from_str(&normalized).expect("valid YAML");
        assert_eq!(proxy_names(&doc), vec!["n1".to_string()]);
        assert!(yaml_field(&doc, "rules").is_some());

        // Unpadded / URL-safe alphabets must decode as well.
        let unpadded = STANDARD_NO_PAD
            .encode(SAMPLE_CLASH_YAML.as_bytes())
            .replace('+', "-")
            .replace('/', "_");
        assert!(normalize_subscription_yaml(&unpadded).is_ok());
    }

    #[test]
    fn normalize_converts_base64_share_links_into_a_clash_config() {
        let ss = format!(
            "ss://{}@ss.example.com:8388#SS%20Node",
            STANDARD.encode("aes-128-gcm:s3cret")
        );
        let trojan =
            "trojan://s3cret@tj.example.com:443?sni=tj.example.com&allowInsecure=1#Trojan".to_string();
        let vmess_json = serde_json::json!({
            "v": "2",
            "ps": "VM Node",
            "add": "vm.example.com",
            "port": "443",
            "id": "b831381d-6324-4d53-ad4f-8cda48b30811",
            "aid": "0",
            "net": "ws",
            "path": "/ws",
            "host": "vm.example.com",
            "tls": "tls"
        });
        let vmess = format!("vmess://{}", STANDARD.encode(vmess_json.to_string()));

        let joined = [ss, trojan, vmess].join("\n");
        let wrapped = STANDARD.encode(joined.as_bytes());

        // Both a plain link list and its Base64 form must produce a config.
        for input in [joined, wrapped] {
            let yaml = normalize_subscription_yaml(&input).expect("share links");
            let doc: serde_yaml::Mapping =
                serde_yaml::from_str(&yaml).expect("generated config parses");

            let proxies = yaml_field(&doc, "proxies")
                .map(yaml_sequence)
                .expect("proxies list");
            assert_eq!(proxies.len(), 3, "all three links must be converted");

            let kinds: Vec<&str> = proxies
                .iter()
                .filter_map(|proxy| yaml_field(yaml_mapping(proxy), "type").and_then(yaml_str))
                .collect();
            assert!(kinds.contains(&"ss"));
            assert!(kinds.contains(&"trojan"));
            assert!(kinds.contains(&"vmess"));

            let names = proxy_names(&doc);
            assert!(names.contains(&"SS Node".to_string()), "percent-decoded name: {names:?}");
            assert!(names.contains(&"Trojan".to_string()), "fragment name: {names:?}");
            assert!(names.contains(&"VM Node".to_string()), "vmess `ps` name: {names:?}");

            // PROXY (select) must exist and offer AUTO first.
            let groups = yaml_field(&doc, "proxy-groups")
                .map(yaml_sequence)
                .expect("proxy-groups list");
            let proxy_group = yaml_mapping(&groups[0]);
            assert_eq!(
                yaml_field(proxy_group, "name").and_then(yaml_str),
                Some("PROXY")
            );
            assert_eq!(
                yaml_field(proxy_group, "type").and_then(yaml_str),
                Some("select")
            );
            let members = yaml_field(proxy_group, "proxies")
                .map(yaml_sequence)
                .expect("PROXY members");
            assert_eq!(members.first().and_then(yaml_str), Some("AUTO"));

            let auto_group = yaml_mapping(&groups[1]);
            assert_eq!(
                yaml_field(auto_group, "type").and_then(yaml_str),
                Some("url-test")
            );
            assert_eq!(
                yaml_field(auto_group, "name").and_then(yaml_str),
                Some("AUTO")
            );

            // Rules must not depend on geoip.metadb / geosite.dat.
            let rules: Vec<&str> = yaml_field(&doc, "rules")
                .map(yaml_sequence)
                .expect("rules list")
                .iter()
                .filter_map(yaml_str)
                .collect();
            assert!(rules.iter().any(|rule| *rule == "MATCH,PROXY"));
            assert!(
                !rules
                    .iter()
                    .any(|rule| rule.starts_with("GEOIP") || rule.starts_with("GEOSITE")),
                "generated rules must stay dependency free: {rules:?}"
            );
        }
    }

    #[test]
    fn normalize_rejects_html_error_pages() {
        let html = "<!DOCTYPE html>\n<html><head><title>Just a moment...</title></head>\
                    <body>Cloudflare</body></html>";
        let err = normalize_subscription_yaml(html).expect_err("HTML must be rejected");
        assert_eq!(
            err, HTML_SUBSCRIPTION_ERROR,
            "the message must tell the user what to do"
        );

        // A page without a doctype is still a page.
        let bare = "<html><body>404 Not Found</body></html>";
        assert!(normalize_subscription_yaml(bare).is_err());
    }

    #[test]
    fn normalize_rejects_junk_and_empty_bodies() {
        assert!(normalize_subscription_yaml("").is_err());
        assert!(normalize_subscription_yaml("  \n\t ").is_err());

        // Valid YAML, but not a Clash document.
        let err = normalize_subscription_yaml("error: invalid token\ncode: 401")
            .expect_err("non-Clash YAML must be rejected");
        assert!(err.contains("Clash"), "unexpected error: {err}");
    }

    #[test]
    fn content_disposition_filename_names_the_profile() {
        assert_eq!(
            filename_from_content_disposition("attachment; filename=\"Provider.yaml\"").as_deref(),
            Some("Provider")
        );
        assert_eq!(
            filename_from_content_disposition("attachment; filename=plain.yml").as_deref(),
            Some("plain")
        );
        assert_eq!(
            filename_from_content_disposition("attachment; filename*=UTF-8''%E8%8A%82%E7%82%B9.yaml")
                .as_deref(),
            Some("节点"),
            "RFC 5987 filenames are percent-decoded"
        );
        assert_eq!(
            filename_from_content_disposition("attachment").as_deref(),
            None
        );
    }

    #[test]
    fn subscription_meta_keeps_the_content_disposition_name() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "content-disposition",
            reqwest::header::HeaderValue::from_static("attachment; filename=\"Airport.yaml\""),
        );

        let meta = capture_subscription_meta(&headers);
        assert_eq!(meta.file_name.as_deref(), Some("Airport"));
        assert!(!meta.userinfo_present);
    }

    #[tokio::test]
    async fn fetch_subscription_text_validates_the_url_before_any_request() {
        let state = isolated_state("parity-subscribe-url");

        let err = state
            .fetch_subscription_text("   ", None)
            .await
            .expect_err("blank URL");
        assert!(err.contains("不能为空"), "unexpected error: {err}");

        // An `ss://` share link is a node, not a subscription endpoint.
        let err = state
            .fetch_subscription_text("  ss://abc@host:443#node  ", None)
            .await
            .expect_err("non-HTTP scheme");
        assert!(err.contains("http://") && err.contains("https://"), "unexpected error: {err}");
    }

    #[test]
    fn normalizes_user_supplied_proxy_url() {
        assert_eq!(normalize_proxy_url("  "), None);
        assert_eq!(
            normalize_proxy_url("127.0.0.1:7897").as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(
            normalize_proxy_url("socks5://127.0.0.1:10808").as_deref(),
            Some("socks5://127.0.0.1:10808")
        );
    }

    #[test]
    fn detects_clash_fake_ip_ranges() {
        assert!(is_fake_ip("198.18.0.26".parse().unwrap()));
        assert!(is_fake_ip("198.19.255.1".parse().unwrap()));
        assert!(is_fake_ip("2001:2::1a".parse().unwrap()));
        assert!(!is_fake_ip("104.21.46.141".parse().unwrap()));
        assert!(!is_fake_ip("172.67.139.53".parse().unwrap()));
    }

    #[test]
    fn unwraps_clash_install_config_deep_links() {
        let (url, name) = unwrap_clash_deep_link(
            "clash://install-config?url=https%3A%2F%2Fsub.example.com%2Fapi%2Fv1%2Fclient%2Fsubscribe%3Ftoken%3Dabc&name=MySub",
        );
        assert_eq!(
            url,
            "https://sub.example.com/api/v1/client/subscribe?token=abc"
        );
        assert_eq!(name.as_deref(), Some("MySub"));

        // Scheme matching is case-insensitive and a name is optional.
        let (url, name) =
            unwrap_clash_deep_link("Clash-Verge://install-config?url=https%3A%2F%2Fsub.example.com%2Fsub");
        assert_eq!(url, "https://sub.example.com/sub");
        assert_eq!(name, None);

        // A percent-decoded UTF-8 name survives.
        let (_, name) = unwrap_clash_deep_link(
            "mihomo://install-config?url=https%3A%2F%2Fa.example%2Fb&name=%E6%88%91%E7%9A%84%E8%AE%A2%E9%98%85",
        );
        assert_eq!(name.as_deref(), Some("我的订阅"));

        // An unencoded payload keeps the panel's own query parameters.
        let (url, _) = unwrap_clash_deep_link(
            "clash://install-config?url=https://a.example/sub?token=abc&flag=clash&insert=true",
        );
        assert_eq!(url, "https://a.example/sub?token=abc&flag=clash");
    }

    #[test]
    fn plain_urls_pass_through_the_deep_link_unwrapper() {
        let (url, name) = unwrap_clash_deep_link("  https://sub.example.com/link?token=1  ");
        assert_eq!(url, "https://sub.example.com/link?token=1");
        assert_eq!(name, None);

        // A deep link without a usable `url` stays untouched, so the caller still
        // reports the original input in its validation error.
        let raw = "clash://install-config?name=NoUrl";
        let (url, name) = unwrap_clash_deep_link(raw);
        assert_eq!(url, raw);
        assert_eq!(name, None);
    }

    #[test]
    fn parses_doh_ipv4_answer_and_skips_fake_ip() {
        let payload = r#"{"Status":0,"Answer":[{"name":"sub.example.","type":1,"data":"198.18.0.26"},{"name":"sub.example.","type":1,"data":"104.21.46.141"}]}"#;
        assert_eq!(
            parse_doh_ipv4_response(payload),
            Some("104.21.46.141".parse().unwrap())
        );
    }
}
