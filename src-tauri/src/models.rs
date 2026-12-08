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

#[derive(Debug, Clone, Serialize, Deserialize)]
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
}

/* ------------------------------------------------------------------------- *
 * Settings & core status
 * ------------------------------------------------------------------------- */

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
        }
    }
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
        }
    }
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
}
