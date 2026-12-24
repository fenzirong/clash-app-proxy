//! Shared IPC data models.
//!
//! Every struct here is the Rust half of the contract defined in
//! `src/types/clash.ts`. Both sides use camelCase on the wire, so each struct
//! carries `#[serde(rename_all = "camelCase")]` and only the unavoidable
//! exceptions (`type`, `sourceIP`, `destinationIP`) get an explicit `rename`.
//!
//! Keep this file structural only: no behaviour, no I/O.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/* ------------------------------------------------------------------------- *
 * Enums — serialized lowercase to match the TypeScript string unions
 * ------------------------------------------------------------------------- */

/// Clash routing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    #[default]
    Rule,
    Global,
    Direct,
}

/// Rule-mode per-app routing strategy (the flagship feature).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AppProxyMode {
    /// 按应用覆盖 — explicit per-app action, profile rules otherwise.
    #[default]
    Override,
    /// 仅选中应用代理 — only listed apps are proxied, everything else DIRECT.
    Whitelist,
    /// 选中应用直连 — listed apps bypass the proxy, everything else follows rules.
    Blacklist,
}

/// Per-application routing action inside Rule mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AppRuleAction {
    /// Route through `target_group` (falls back to the config default group).
    Proxy,
    /// Force `DIRECT`.
    Direct,
    /// Force `REJECT`.
    Reject,
    /// Follow the profile's own rules for this application.
    #[default]
    Rule,
}

/// TUN inbound stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TunStack {
    System,
    Gvisor,
    #[default]
    Mixed,
}

/// Mihomo log verbosity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Silent,
    Error,
    Warning,
    #[default]
    Info,
    Debug,
}

/// UI colour scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

/// UI language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AppLanguage {
    #[default]
    Zh,
    En,
}

/// Application grouping used by the app-picker UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AppCategory {
    Browser,
    Dev,
    Game,
    Chat,
    System,
    #[default]
    Custom,
}

/* ------------------------------------------------------------------------- *
 * Per-app proxy (flagship)
 * ------------------------------------------------------------------------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppProxyRule {
    /// Stable id, e.g. `app-chrome`.
    pub id: String,
    /// e.g. `chrome.exe`, `firefox`, `com.android.chrome`.
    pub process_name: String,
    /// Full executable path; required when `match_by_path` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_path: Option<String>,
    /// Human readable name, e.g. `Google Chrome`.
    pub display_name: String,
    /// `proxy` | `direct` | `reject` | `rule`.
    pub action: AppRuleAction,
    /// Target proxy group when `action == Proxy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_group: Option<String>,
    pub enabled: bool,
    /// true => `PROCESS-PATH`, false => `PROCESS-NAME`.
    pub match_by_path: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<AppCategory>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppProxyConfig {
    /// Master switch for per-app routing (only meaningful in Rule mode).
    pub enabled: bool,
    pub mode: AppProxyMode,
    /// Fallback group for `action == Proxy` rules without their own target.
    pub default_proxy_group: String,
    /// Also populate `tun.include-process` / `tun.exclude-process`.
    pub apply_to_tun: bool,
    pub rules: Vec<AppProxyRule>,
}

impl Default for AppProxyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: AppProxyMode::Override,
            default_proxy_group: "PROXY".to_string(),
            apply_to_tun: true,
            rules: Vec::new(),
        }
    }
}

/// An application found on the host, either running or installed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredApp {
    pub id: String,
    pub name: String,
    pub process_name: String,
    pub executable_path: String,
    pub is_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Base64 data URL of the extracted icon, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_data_url: Option<String>,
    pub category: String,
}

/* ------------------------------------------------------------------------- *
 * Profiles
 * ------------------------------------------------------------------------- */

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileItem {
    pub id: String,
    pub name: String,
    /// Subscription URL; absent for locally imported YAML.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Absolute path of the stored profile YAML.
    pub file_path: String,
    /// ISO-8601 UTC, e.g. `2026-12-08T14:05:40.000Z`.
    pub updated_at: String,
    pub node_count: u32,
    pub rule_count: u32,
    pub active: bool,

    /* --- Subscription quota (`subscription-userinfo`) — Verge/Nyanpasu parity --- */
    /// Bytes uploaded through this subscription since it was issued.
    #[serde(default)]
    pub upload: u64,
    /// Bytes downloaded through this subscription since it was issued.
    #[serde(default)]
    pub download: u64,
    /// Quota in bytes; `0` means unlimited / unknown.
    #[serde(default)]
    pub total: u64,
    /// Unix epoch **seconds** when the subscription expires; `None` = never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expire: Option<u64>,
    /// Auto-update cadence in hours; `0` disables scheduled updates.
    #[serde(default)]
    pub update_interval_hours: u32,
    /// Provider dashboard / home page URL, when the subscription advertises one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_url: Option<String>,
}

/* ------------------------------------------------------------------------- *
 * Settings & core status
 * ------------------------------------------------------------------------- */

/// `#[serde(default = "default_true")]` target — used for flags that must stay
/// on when an older settings file (without the field) is loaded.
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    /// Mixed HTTP/SOCKS inbound port.
    pub mixed_port: u16,
    /// Mihomo external-controller port.
    pub controller_port: u16,
    pub controller_secret: String,
    pub allow_lan: bool,
    pub ipv6: bool,
    pub proxy_mode: ProxyMode,
    pub system_proxy: bool,
    pub tun_enabled: bool,
    pub tun_stack: TunStack,
    pub log_level: LogLevel,
    pub theme: ThemeMode,
    pub language: AppLanguage,
    /// Launch the Mihomo core together with the GUI.
    pub auto_start_core: bool,

    /* --- Window / lifecycle (Verge parity) --- */
    /// Closing the main window hides it to the tray instead of quitting.
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    /// Start hidden in the tray without showing the main window.
    #[serde(default)]
    pub silent_start: bool,
    /// Register the app for login autostart.
    #[serde(default)]
    pub auto_launch: bool,

    /* --- Delay test --- */
    /// Probe URL used by group / node delay tests.
    #[serde(default = "default_delay_test_url")]
    pub delay_test_url: String,
    /// Per-probe timeout in milliseconds.
    #[serde(default = "default_delay_test_timeout_ms")]
    pub delay_test_timeout_ms: u32,

    /* --- GeoIP / GeoSite data --- */
    /// Refresh `geoip.metadb` / `geosite.dat` automatically.
    #[serde(default)]
    pub geo_auto_update: bool,
    /// Geo data refresh cadence in hours; `0` disables it.
    #[serde(default = "default_geo_update_interval_hours")]
    pub geo_update_interval_hours: u32,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            mixed_port: 7890,
            controller_port: 9090,
            controller_secret: String::new(),
            allow_lan: false,
            ipv6: false,
            proxy_mode: ProxyMode::Rule,
            system_proxy: false,
            tun_enabled: false,
            tun_stack: TunStack::Mixed,
            log_level: LogLevel::Info,
            theme: ThemeMode::System,
            language: AppLanguage::Zh,
            auto_start_core: true,
            close_to_tray: true,
            silent_start: false,
            auto_launch: false,
            delay_test_url: default_delay_test_url(),
            delay_test_timeout_ms: 5000,
            geo_auto_update: false,
            geo_update_interval_hours: 24,
        }
    }
}

/// Clash Verge Rev's default probe URL (204 endpoint, cheapest possible reply).
fn default_delay_test_url() -> String {
    "https://www.gstatic.com/generate_204".to_string()
}

/// 5 s per probe — long enough for a slow node, short enough to keep the grid snappy.
fn default_delay_test_timeout_ms() -> u32 {
    5000
}

/// Refresh geo data once a day, matching the reference clients.
fn default_geo_update_interval_hours() -> u32 {
    24
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreStatus {
    pub running: bool,
    pub version: String,
    pub core_path: String,
    pub core_found: bool,
    /// e.g. `http://127.0.0.1:9090`.
    pub controller_url: String,
    pub uptime_seconds: u64,
    /// `windows` | `linux` | `android` | `macos`.
    pub platform: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// `true` when TUN was switched off in the runtime config because the
    /// process is not elevated (system-proxy mode is used instead). Persisted
    /// `settings.tun_enabled` is never modified by the degradation; elevating
    /// and restarting the core restores TUN.
    #[serde(default)]
    pub tun_degraded: bool,
}

impl CoreStatus {
    /// A "core not installed / not started" snapshot.
    pub fn stopped(core_path: impl Into<String>, controller_url: impl Into<String>) -> Self {
        Self {
            running: false,
            version: String::new(),
            core_path: core_path.into(),
            core_found: false,
            controller_url: controller_url.into(),
            uptime_seconds: 0,
            platform: std::env::consts::OS.to_string(),
            last_error: None,
            tun_degraded: false,
        }
    }
}

/* ------------------------------------------------------------------------- *
 * Android VPN launch spec
 * ------------------------------------------------------------------------- */

/// Everything an Android host needs to build its `VpnService` and start the
/// bundled Mihomo core as a child of it.
///
/// The desktop flow never uses this: it spawns `mihomo` directly and steers it
/// over the controller API. On Android the OS owns the tun device, so the Kotlin
/// `VpnService` has to be told — up front — where the generated config lives,
/// which ports to bind and which packages the tunnel may or may not carry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidVpnLaunchSpec {
    /// Absolute path of the freshly generated `runtime-config.yaml`.
    pub config_path: String,
    /// Absolute path of the data directory (`profiles/`, `cores/`, `logs/`, ...).
    pub data_dir: String,
    /// Mixed HTTP/SOCKS inbound port the core binds on loopback.
    pub mixed_port: u16,
    /// Mihomo external-controller port.
    pub controller_port: u16,
    /// `override` | `whitelist` | `blacklist`.
    ///
    /// Always `override` when per-app routing is switched off: the OS then has
    /// no per-app opinion and the tunnel carries every package.
    pub app_proxy_mode: String,
    /// Packages the tunnel must carry (`whitelist` mode).
    pub allowed_packages: Vec<String>,
    /// Packages the tunnel must skip (`blacklist` mode, or `direct` rules in
    /// `override` mode).
    pub disallowed_packages: Vec<String>,
}

/* ------------------------------------------------------------------------- *
 * Mihomo: proxies
 * ------------------------------------------------------------------------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelayHistoryPoint {
    /// ISO-8601 UTC timestamp of the probe.
    pub time: String,
    /// Round-trip delay in milliseconds; 0 means the probe failed.
    pub delay: u32,
}

/// A leaf proxy node.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyNode {
    pub name: String,
    /// Mihomo proxy type: Shadowsocks, Vmess, Trojan, Hysteria2, WireGuard, ...
    #[serde(rename = "type")]
    pub proxy_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alive: Option<bool>,
    /// Last measured delay in ms; 0 == timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<DelayHistoryPoint>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// A proxy group (Selector / URLTest / Fallback / ...).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyGroup {
    pub name: String,
    #[serde(rename = "type")]
    pub group_type: String,
    /// Currently selected member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<String>,
    #[serde(default)]
    pub all: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<DelayHistoryPoint>>,
}

/// Either a group (has `all`) or a leaf node.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProxyEntry {
    Group(ProxyGroup),
    Node(ProxyNode),
}

/// Shape of `GET /proxies` from the Mihomo controller.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MihomoProxiesPayload {
    pub proxies: HashMap<String, ProxyEntry>,
}

/* ------------------------------------------------------------------------- *
 * Mihomo: rules
 * ------------------------------------------------------------------------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClashRule {
    #[serde(rename = "type")]
    pub rule_type: String,
    #[serde(default)]
    pub payload: String,
    /// Target group or built-in (DIRECT / REJECT).
    pub proxy: String,
    /// Hit count, when the controller reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// 0-based position inside the rule list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
}

/* ------------------------------------------------------------------------- *
 * Mihomo: connections
 * ------------------------------------------------------------------------- */

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub connection_type: Option<String>,
    #[serde(rename = "sourceIP", default, skip_serializing_if = "Option::is_none")]
    pub source_ip: Option<String>,
    #[serde(rename = "destinationIP", default, skip_serializing_if = "Option::is_none")]
    pub destination_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_port: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_port: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_mode: Option<String>,
    /// Full executable path of the originating process (rule-mode per-app).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_path: Option<String>,
    /// Process name reported by the core, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub special_proxy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub special_rules: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_destination: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sniff_host: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClashConnection {
    pub id: String,
    /// Bytes uploaded by this connection.
    pub upload: u64,
    /// Bytes downloaded by this connection.
    pub download: u64,
    /// ISO-8601 UTC start time.
    pub start: String,
    /// Applied proxy chain, outermost last.
    #[serde(default)]
    pub chains: Vec<String>,
    #[serde(default)]
    pub rule: String,
    #[serde(default)]
    pub rule_payload: String,
    #[serde(default)]
    pub metadata: ConnectionMetadata,
}

/// Shape of `GET /connections`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionsPayload {
    pub download_total: u64,
    pub upload_total: u64,
    #[serde(default)]
    pub connections: Vec<ClashConnection>,
}

/* ------------------------------------------------------------------------- *
 * Traffic & logs
 * ------------------------------------------------------------------------- */

/// One traffic sample returned by `mihomo_get_traffic_snapshot`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrafficSnapshot {
    /// Bytes/second up.
    pub up: u64,
    /// Bytes/second down.
    pub down: u64,
    /// Cumulative bytes up since core start.
    pub up_total: u64,
    /// Cumulative bytes down since core start.
    pub down_total: u64,
}

/// Time-series point for the dashboard traffic chart.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrafficPoint {
    /// Unix epoch milliseconds.
    pub time: i64,
    pub up: u64,
    pub down: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    /// Monotonic client-side id, e.g. `log-42`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// ISO-8601 UTC timestamp.
    pub time: String,
    /// `silent` | `error` | `warning` | `info` | `debug`.
    pub level: String,
    pub message: String,
    /// `mihomo` | `app` | `controller`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/* ------------------------------------------------------------------------- *
 * User rules (overrides merged on top of the active profile)
 * ------------------------------------------------------------------------- */

/// One hand-written rule from the "全局扩展规则" editor. Kept separate from the
/// profile so subscription updates never clobber user intent.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserRule {
    /// Stable id, e.g. `rule-1a2b`.
    pub id: String,
    /// Clash rule type: `DOMAIN`, `DOMAIN-SUFFIX`, `DOMAIN-KEYWORD`, `IP-CIDR`,
    /// `GEOIP`, `PROCESS-NAME`, `RULE-SET`, `MATCH`, ...
    pub rule_type: String,
    /// The match value (`google.com`, `10.0.0.0/8`, ...); empty for `MATCH`.
    pub payload: String,
    /// Target group or built-in (`PROXY` / `DIRECT` / `REJECT`).
    pub target: String,
    pub enabled: bool,
    /// Free-form note shown in the editor UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/* ------------------------------------------------------------------------- *
 * DNS configuration
 * ------------------------------------------------------------------------- */

/// Mihomo `dns:` block, modelled field-for-field so the settings page can be a
/// pure form over this struct. Defaults follow Clash Verge Rev.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DnsConfig {
    /// Master switch for the core's internal DNS server.
    pub enable: bool,
    /// `fake-ip` | `redir-host`.
    pub enhanced_mode: String,
    /// CIDR pool handed out for fake-IP answers.
    pub fake_ip_range: String,
    /// Domains that must resolve to real IPs even in fake-IP mode.
    pub fake_ip_filter: Vec<String>,
    /// Nameservers used for plain A/AAAA lookups.
    pub default_nameserver: Vec<String>,
    /// Resolvers for proxied / non-CN domain lookups.
    pub nameserver: Vec<String>,
    /// Resolvers used when `nameserver` answers are polluted.
    pub fallback: Vec<String>,
    /// Route DNS lookups through the rule engine (so rules can pick a resolver).
    ///
    /// Mihomo ≥ v1.19 refuses to boot when this is `true` while
    /// `proxy-server-nameserver` is empty, so the default stays `false` and
    /// `app_proxy::apply_dns_block` repairs the pair whenever it is enabled.
    pub respect_rules: bool,
    /// Resolvers used to look up the **destination of a proxy** (the `server:`
    /// of every node). Only meaningful together with `respect-rules`: Mihomo
    /// rejects `respect-rules: true` when this list is empty.
    #[serde(default = "default_proxy_server_nameserver")]
    pub proxy_server_nameserver: Vec<String>,
    /// Prefer HTTP/3 (QUIC) for DoH resolvers.
    pub prefer_h3: bool,
}

/// Default resolvers for `proxy-server-nameserver`.
///
/// Deliberately DoH at the two mainstream CN providers: this list only resolves
/// the *proxy endpoints* themselves, so it has to work before any rule or tunnel
/// exists.
fn default_proxy_server_nameserver() -> Vec<String> {
    vec![
        "https://223.5.5.5/dns-query".to_string(),
        "https://doh.pub/dns-query".to_string(),
    ]
}

impl Default for DnsConfig {
    fn default() -> Self {
        Self {
            enable: true,
            enhanced_mode: "fake-ip".to_string(),
            fake_ip_range: "198.18.0.1/16".to_string(),
            fake_ip_filter: vec![
                "*.lan".to_string(),
                "*.local".to_string(),
                "*.localdomain".to_string(),
                "*.home.arpa".to_string(),
                "localhost.ptlogin2.qq.com".to_string(),
                "time.*.com".to_string(),
                "stun.*.*".to_string(),
            ],
            default_nameserver: vec![
                "223.5.5.5".to_string(),
                "119.29.29.29".to_string(),
                "8.8.8.8".to_string(),
            ],
            nameserver: vec![
                "https://doh.pub/dns-query".to_string(),
                "https://dns.alidns.com/dns-query".to_string(),
            ],
            fallback: vec![
                "https://1.1.1.1/dns-query".to_string(),
                "https://dns.google/dns-query".to_string(),
            ],
            // Mihomo v1.19+ aborts the start when `respect-rules` is on without
            // `proxy-server-nameserver`, so the safe default is off.
            respect_rules: false,
            proxy_server_nameserver: default_proxy_server_nameserver(),
            prefer_h3: false,
        }
    }
}

/* ------------------------------------------------------------------------- *
 * WebDAV backup
 * ------------------------------------------------------------------------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WebDavConfig {
    pub enabled: bool,
    /// Base collection URL, e.g. `https://dav.example.com/remote.php/dav/files/me`.
    pub url: String,
    pub username: String,
    /// Sent as HTTP Basic Auth; stays local, never logged.
    pub password: String,
    /// File name inside `url`.
    pub remote_path: String,
}

impl Default for WebDavConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            username: String::new(),
            password: String::new(),
            remote_path: "clash-app-proxy-backup.json".to_string(),
        }
    }
}

/* ------------------------------------------------------------------------- *
 * Toolbox: IP info / connectivity / core manager / backup summary
 * ------------------------------------------------------------------------- */

/// Result of an outbound IP lookup, either direct or through the proxy.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IpInfoResult {
    pub ip: String,
    pub country: String,
    pub region: String,
    pub city: String,
    pub isp: String,
    /// Round-trip of the lookup request itself, in milliseconds.
    pub latency_ms: u32,
    /// true => the request went through the mixed inbound port.
    pub via_proxy: bool,
    /// Populated instead of the geo fields when the lookup failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One entry of the connectivity test matrix (Google / GitHub / ...).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConnectivityTargetResult {
    pub name: String,
    pub url: String,
    pub ok: bool,
    /// HTTP status; `0` when the request never completed.
    pub status_code: u16,
    pub latency_ms: u32,
    /// Human readable outcome (`204 No Content`, `timeout`, `dns error`, ...).
    pub detail: String,
}

/// Latest published Mihomo release vs. the bundled binary.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CoreReleaseInfo {
    pub current_version: String,
    pub latest_version: String,
    /// Browser-download URL of the platform asset.
    pub download_url: String,
    /// Asset file name, e.g. `mihomo-windows-amd64.exe`.
    pub asset_name: String,
    /// ISO-8601 UTC release timestamp.
    pub published_at: String,
    pub has_update: bool,
}

/// Header of a local backup export, so the UI can confirm what it captured.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BackupSummary {
    /// ISO-8601 UTC export timestamp.
    pub exported_at: String,
    pub profile_count: usize,
    pub app_rule_count: usize,
    pub user_rule_count: usize,
}

/* ------------------------------------------------------------------------- *
 * Mihomo providers & memory
 * ------------------------------------------------------------------------- */

/// `subscription-userinfo` attached to an HTTP proxy provider.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProxyProviderSubscriptionInfo {
    pub upload: u64,
    pub download: u64,
    pub total: u64,
    /// Unix epoch seconds; `0` = never expires.
    pub expire: u64,
}

/// One `proxy-provider` as reported by `GET /providers/proxies`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProxyProvider {
    pub name: String,
    /// Always `Proxy` for proxy providers.
    #[serde(rename = "type")]
    pub provider_type: String,
    /// `HTTP` | `File` | `Inline`.
    pub vehicle_type: String,
    /// Members currently loaded from the provider.
    pub proxies: Vec<ProxyNode>,
    /// ISO-8601 UTC timestamp of the last successful fetch.
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_info: Option<ProxyProviderSubscriptionInfo>,
}

/// Shape of `GET /providers/proxies`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProxyProvidersPayload {
    pub providers: HashMap<String, ProxyProvider>,
}

/// One `rule-provider` as reported by `GET /providers/rules`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RuleProvider {
    pub name: String,
    /// Always `Rule` for rule providers.
    #[serde(rename = "type")]
    pub provider_type: String,
    /// `HTTP` | `File` | `Inline`.
    pub vehicle_type: String,
    /// `domain` | `ipcidr` | `classical`.
    pub behavior: String,
    pub rule_count: u64,
    /// ISO-8601 UTC timestamp of the last successful fetch.
    pub updated_at: String,
}

/// Shape of `GET /providers/rules`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RuleProvidersPayload {
    pub providers: HashMap<String, RuleProvider>,
}

/// Shape of `GET /memory` — the core's Go runtime memory picture, in bytes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MemorySnapshot {
    /// Bytes currently in use by the core.
    pub inuse: u64,
    /// OS limit in bytes; `0` when unlimited.
    pub oslimit: u64,
    /// Goroutine count, when the controller reports it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goroutines: Option<u64>,
}

/* ------------------------------------------------------------------------- *
 * Sanity tests — guard the camelCase wire contract
 * ------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_settings_serializes_camel_case() {
        let json = serde_json::to_string(&AppSettings::default()).expect("serialize settings");
        assert!(json.contains("\"mixedPort\":7890"), "missing mixedPort: {json}");
        assert!(json.contains("\"controllerPort\":9090"));
        assert!(json.contains("\"proxyMode\":\"rule\""));
        assert!(json.contains("\"tunStack\":\"mixed\""));
        assert!(json.contains("\"autoStartCore\":true"));
    }

    #[test]
    fn fresh_settings_auto_start_the_core() {
        // Out of the box (no settings.json yet) the core starts with the app,
        // matching Clash Verge Rev. A saved settings.json still wins because it
        // is deserialized over these defaults.
        assert!(AppSettings::default().auto_start_core);
    }

    #[test]
    fn core_status_tun_degraded_is_camel_case_and_defaults_to_false() {
        let status = CoreStatus::stopped("/tmp/mihomo", "http://127.0.0.1:9090");
        assert!(!status.tun_degraded);
        let json = serde_json::to_string(&status).expect("serialize status");
        assert!(
            json.contains("\"tunDegraded\":false"),
            "missing tunDegraded: {json}"
        );

        let degraded = CoreStatus {
            tun_degraded: true,
            ..CoreStatus::stopped("/tmp/mihomo", "http://127.0.0.1:9090")
        };
        let json = serde_json::to_string(&degraded).expect("serialize degraded status");
        assert!(
            json.contains("\"tunDegraded\":true"),
            "missing tunDegraded: {json}"
        );

        // A status JSON written by an older build has no `tunDegraded` key.
        let legacy = r#"{
            "running": false,
            "version": "",
            "corePath": "",
            "coreFound": false,
            "controllerUrl": "http://127.0.0.1:9090",
            "uptimeSeconds": 0,
            "platform": "windows"
        }"#;
        let parsed: CoreStatus = serde_json::from_str(legacy).expect("legacy status");
        assert!(!parsed.tun_degraded);
    }

    #[test]
    fn app_rule_action_is_lowercase() {
        let json = serde_json::to_string(&AppRuleAction::Direct).expect("serialize action");
        assert_eq!(json, "\"direct\"");
    }

    #[test]
    fn app_proxy_config_defaults() {
        let config = AppProxyConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.mode, AppProxyMode::Override);
        assert_eq!(config.default_proxy_group, "PROXY");
        assert!(config.apply_to_tun);
        assert!(config.rules.is_empty());
    }

    #[test]
    fn connection_metadata_uses_ip_suffix_casing() {
        let meta = ConnectionMetadata {
            source_ip: Some("127.0.0.1".to_string()),
            ..Default::default()
        };
        let json = serde_json::to_string(&meta).expect("serialize metadata");
        assert!(json.contains("\"sourceIP\""), "unexpected casing: {json}");
    }

    /* --- backward compatibility of the Verge-parity extension --- */

    #[test]
    fn legacy_settings_json_keeps_new_defaults() {
        // A settings file written before the window/tray/delay/geo fields existed.
        let legacy = r#"{
            "mixedPort": 7891,
            "controllerPort": 9091,
            "controllerSecret": "",
            "allowLan": false,
            "ipv6": false,
            "proxyMode": "rule",
            "systemProxy": true,
            "tunEnabled": false,
            "tunStack": "mixed",
            "logLevel": "info",
            "theme": "system",
            "language": "zh",
            "autoStartCore": true
        }"#;
        let settings: AppSettings = serde_json::from_str(legacy).expect("legacy settings");
        assert_eq!(settings.mixed_port, 7891);
        assert!(settings.system_proxy);
        assert!(settings.close_to_tray, "closeToTray must default to true");
        assert!(!settings.silent_start);
        assert!(!settings.auto_launch);
        assert_eq!(settings.delay_test_url, "https://www.gstatic.com/generate_204");
        assert_eq!(settings.delay_test_timeout_ms, 5000);
        assert!(!settings.geo_auto_update);
        assert_eq!(settings.geo_update_interval_hours, 24);
    }

    #[test]
    fn settings_extension_is_camel_case() {
        let json = serde_json::to_string(&AppSettings::default()).expect("serialize settings");
        for key in [
            "\"closeToTray\":true",
            "\"silentStart\":false",
            "\"autoLaunch\":false",
            "\"delayTestUrl\":\"https://www.gstatic.com/generate_204\"",
            "\"delayTestTimeoutMs\":5000",
            "\"geoAutoUpdate\":false",
            "\"geoUpdateIntervalHours\":24",
        ] {
            assert!(json.contains(key), "missing {key} in {json}");
        }
    }

    #[test]
    fn legacy_profile_json_keeps_quota_defaults() {
        let legacy = r#"{
            "id": "profile-default",
            "name": "默认订阅",
            "filePath": "/tmp/profiles/profile-default.yaml",
            "updatedAt": "2026-12-08T14:05:40.000Z",
            "nodeCount": 42,
            "ruleCount": 891,
            "active": true
        }"#;
        let item: ProfileItem = serde_json::from_str(legacy).expect("legacy profile");
        assert_eq!(item.node_count, 42);
        assert_eq!(item.upload, 0);
        assert_eq!(item.download, 0);
        assert_eq!(item.total, 0);
        assert_eq!(item.expire, None);
        assert_eq!(item.update_interval_hours, 0);
        assert_eq!(item.home_url, None);
    }

    #[test]
    fn dns_config_matches_verge_defaults() {
        let dns = DnsConfig::default();
        assert!(dns.enable);
        assert_eq!(dns.enhanced_mode, "fake-ip");
        assert_eq!(dns.fake_ip_range, "198.18.0.1/16");
        assert!(!dns.respect_rules, "respect-rules must default to off");
        assert!(!dns.prefer_h3);
        assert!(!dns.default_nameserver.is_empty());
        assert_eq!(
            dns.proxy_server_nameserver,
            vec![
                "https://223.5.5.5/dns-query".to_string(),
                "https://doh.pub/dns-query".to_string()
            ],
            "proxy-server-nameserver must default to usable DoH resolvers"
        );
        assert!(dns
            .nameserver
            .iter()
            .any(|ns| ns.starts_with("https://doh")));

        let json = serde_json::to_string(&dns).expect("serialize dns");
        assert!(json.contains("\"enhancedMode\":\"fake-ip\""));
        assert!(json.contains("\"fakeIpRange\""));
        assert!(json.contains("\"proxyServerNameserver\""));
    }

    #[test]
    fn legacy_dns_json_without_proxy_server_nameserver_uses_the_default() {
        // A `dns-config.json` written by v0.2.2 has no `proxyServerNameserver`:
        // it must still load, with a non-empty resolver list.
        let legacy = r#"{
            "enable": true,
            "enhancedMode": "fake-ip",
            "fakeIpRange": "198.18.0.1/16",
            "respectRules": true,
            "preferH3": false
        }"#;
        let dns: DnsConfig = serde_json::from_str(legacy).expect("legacy dns config");
        assert!(dns.respect_rules);
        assert_eq!(
            dns.proxy_server_nameserver,
            vec![
                "https://223.5.5.5/dns-query".to_string(),
                "https://doh.pub/dns-query".to_string()
            ]
        );
    }

    #[test]
    fn webdav_config_defaults_to_verge_file_name() {
        let config = WebDavConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.remote_path, "clash-app-proxy-backup.json");
        let json = serde_json::to_string(&config).expect("serialize webdav");
        assert!(json.contains("\"remotePath\":\"clash-app-proxy-backup.json\""));
    }

    #[test]
    fn new_structs_deserialize_from_empty_object() {
        // Container-level `#[serde(default)]` keeps future fields optional.
        let rule: UserRule = serde_json::from_str("{}").expect("user rule");
        assert!(rule.id.is_empty() && !rule.enabled);
        let info: IpInfoResult = serde_json::from_str("{}").expect("ip info");
        assert!(!info.via_proxy);
        let target: ConnectivityTargetResult = serde_json::from_str("{}").expect("target");
        assert_eq!(target.status_code, 0);
        let release: CoreReleaseInfo = serde_json::from_str("{}").expect("release");
        assert!(!release.has_update);
        let backup: BackupSummary = serde_json::from_str("{}").expect("backup");
        assert_eq!(backup.profile_count, 0);
    }

    #[test]
    fn provider_payloads_serialize_camel_case() {
        let provider = ProxyProvider {
            name: "mock-provider".to_string(),
            provider_type: "Proxy".to_string(),
            vehicle_type: "HTTP".to_string(),
            updated_at: "2026-12-08T02:11:30.000Z".to_string(),
            subscription_info: Some(ProxyProviderSubscriptionInfo {
                upload: 1024,
                download: 2048,
                total: 4096,
                expire: 1_830_297_600,
            }),
            ..Default::default()
        };
        let json = serde_json::to_string(&provider).expect("serialize provider");
        assert!(json.contains("\"vehicleType\":\"HTTP\""), "got {json}");
        assert!(json.contains("\"updatedAt\":\"2026-12-08T02:11:30.000Z\""));
        assert!(json.contains("\"subscriptionInfo\""));
        assert!(json.contains("\"type\":\"Proxy\""));

        let rule_provider = RuleProvider {
            name: "ads".to_string(),
            provider_type: "Rule".to_string(),
            vehicle_type: "HTTP".to_string(),
            behavior: "domain".to_string(),
            rule_count: 32_187,
            updated_at: "2026-12-08T02:11:32.000Z".to_string(),
        };
        let json = serde_json::to_string(&rule_provider).expect("serialize rule provider");
        assert!(json.contains("\"ruleCount\":32187"), "got {json}");
        assert!(json.contains("\"behavior\":\"domain\""));
    }

    #[test]
    fn android_vpn_launch_spec_serializes_camel_case() {
        let spec = AndroidVpnLaunchSpec {
            config_path: "/data/user/0/app/files/runtime-config.yaml".to_string(),
            data_dir: "/data/user/0/app/files".to_string(),
            mixed_port: 7890,
            controller_port: 9090,
            app_proxy_mode: "whitelist".to_string(),
            allowed_packages: vec!["com.android.chrome".to_string()],
            disallowed_packages: vec!["com.tencent.mm".to_string()],
        };
        let json = serde_json::to_string(&spec).expect("serialize launch spec");
        for key in [
            "\"configPath\":",
            "\"dataDir\":",
            "\"mixedPort\":7890",
            "\"controllerPort\":9090",
            "\"appProxyMode\":\"whitelist\"",
            "\"allowedPackages\":[\"com.android.chrome\"]",
            "\"disallowedPackages\":[\"com.tencent.mm\"]",
        ] {
            assert!(json.contains(key), "missing {key} in {json}");
        }

        // The Kotlin bridge parses this document, so it must round-trip.
        let parsed: AndroidVpnLaunchSpec = serde_json::from_str(&json).expect("round trip");
        assert_eq!(parsed.allowed_packages, spec.allowed_packages);
        assert_eq!(parsed.app_proxy_mode, "whitelist");
        assert!(AndroidVpnLaunchSpec::default().config_path.is_empty());
    }

    #[test]
    fn memory_snapshot_defaults_to_zero() {
        let memory = MemorySnapshot::default();
        assert_eq!(memory.inuse, 0);
        assert_eq!(memory.oslimit, 0);
        assert_eq!(memory.goroutines, None);
        let json = serde_json::to_string(&memory).expect("serialize memory");
        // `goroutines` is skipped while unknown, so the UI never renders "null".
        assert_eq!(json, "{\"inuse\":0,\"oslimit\":0}");
    }
}
