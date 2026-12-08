//! Persistent application data directory.
//!
//! Layout (all under one directory so a single "open data folder" action and a
//! single backup covers everything):
//!
//! ```text
//! <data dir>/
//!   settings.json          AppSettings          (camelCase JSON)
//!   app_proxy.json         AppProxyConfig       (camelCase JSON)
//!   profiles.json          Vec<ProfileItem>     (camelCase JSON, index + active flag)
//!   runtime-config.yaml    generated merge output handed to `mihomo -f`
//!   profiles/
//!     <profile id>.yaml    the raw profile YAML (subscription or imported file)
//! ```
//!
//! Directory resolution order — this is what keeps Android working even though
//! `directories` reports no project directories there:
//!
//! 1. `directories::ProjectDirs` (Windows `%APPDATA%`, Linux `$XDG_DATA_HOME`)
//! 2. `$CLASH_APP_PROXY_HOME` / `$HOME` / `$USERPROFILE` + `.clash-app-proxy`
//!    (Android sets `HOME` to the app sandbox)
//! 3. `std::env::temp_dir()/clash-app-proxy` (last resort, always writable)
//!
//! Each candidate must be creatable *and* actually writable before it is used,
//! so a read-only home directory can never brick startup.

use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_yaml::{Mapping, Value};

use crate::models::{AppProxyConfig, AppSettings, ProfileItem};

/// Stable id of the seeded built-in profile.
pub const DEFAULT_PROFILE_ID: &str = "profile-default";

/// Built-in default profile, written on first run.
///
/// It deliberately ships **no** real servers: it exists so Rule mode, the rule
/// list, App Proxy injection and TUN scoping can be exercised immediately after
/// a fresh install, before the user imports a subscription. Groups reference the
/// built-in `DIRECT` / `REJECT` outbounds, which Mihomo accepts as group members.
pub const DEFAULT_PROFILE_YAML: &str = r#"# ============================================================================
# clash-app-proxy 内置默认配置 (built-in default profile)
#
# 本配置不含任何真实节点，仅用于首次启动时立即验证：
#   * Rule 模式与规则匹配
#   * 应用分流 (App Proxy) 的 PROCESS-NAME 规则注入
#   * TUN 的 include-process / exclude-process 作用域
#
# 需要真实节点时，请在「配置」页导入订阅或粘贴自己的 YAML。
# ============================================================================
mixed-port: 7890
allow-lan: false
mode: rule
log-level: info
ipv6: false
find-process-mode: always

proxies: []

proxy-groups:
  - name: PROXY
    type: select
    proxies:
      - AUTO
      - DIRECT
  - name: AUTO
    type: url-test
    proxies:
      - DIRECT
    url: https://www.gstatic.com/generate_204
    interval: 300
  - name: 直连
    type: select
    proxies:
      - DIRECT
  - name: 拒绝
    type: select
    proxies:
      - REJECT

rules:
  - DOMAIN-SUFFIX,google.com,PROXY
  - DOMAIN-SUFFIX,github.com,PROXY
  - DOMAIN-SUFFIX,githubusercontent.com,PROXY
  - DOMAIN-SUFFIX,openai.com,PROXY
  - DOMAIN-SUFFIX,youtube.com,PROXY
  - DOMAIN-KEYWORD,telegram,PROXY
  - DOMAIN-SUFFIX,cn,DIRECT
  - GEOIP,CN,DIRECT
  - MATCH,PROXY
"#;

/* ------------------------------------------------------------------------- *
 * Directory resolution
 * ------------------------------------------------------------------------- */

fn home_fallback() -> PathBuf {
    for var in ["CLASH_APP_PROXY_HOME", "HOME", "USERPROFILE"] {
        if let Some(value) = std::env::var_os(var) {
            let base = PathBuf::from(value);
            if !base.as_os_str().is_empty() {
                return base.join(".clash-app-proxy");
            }
        }
    }
    std::env::temp_dir().join(".clash-app-proxy")
}

/// Probe writability instead of trusting `create_dir_all` alone: an existing but
/// read-only directory still succeeds at creation time.
fn is_writable(dir: &Path) -> bool {
    let probe = dir.join(".write-probe");
    match std::fs::write(&probe, b"ok") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn resolve_data_dir() -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();

    // `ProjectDirs::from` returns `None` on Android/iOS — the fallbacks matter.
    if let Some(dirs) = ProjectDirs::from("com", "clashappproxy", "clash-app-proxy") {
        candidates.push(dirs.data_dir().to_path_buf());
    }
    candidates.push(home_fallback());
    candidates.push(std::env::temp_dir().join("clash-app-proxy"));

    for candidate in candidates.iter() {
        if std::fs::create_dir_all(candidate).is_ok() && is_writable(candidate) {
            return candidate.clone();
        }
    }

    // Nothing worked: hand back the temp path anyway so later calls surface a
    // precise I/O error instead of panicking during app boot.
    std::env::temp_dir().join("clash-app-proxy")
}

/// ISO-8601 UTC with milliseconds, e.g. `2026-12-08T14:05:40.123Z`.
pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/* ------------------------------------------------------------------------- *
 * ConfigManager
 * ------------------------------------------------------------------------- */

/// Owns the data directory and every file inside it.
///
/// Cheap to clone (a single `PathBuf`); all I/O is `&self` and synchronous, so
/// callers are expected to run it inside short async sections rather than
/// holding locks across `.await`.
#[derive(Debug, Clone)]
pub struct ConfigManager {
    dir: PathBuf,
}

impl ConfigManager {
    /// Resolve (and create) the platform data directory.
    pub fn new() -> Self {
        Self {
            dir: resolve_data_dir(),
        }
    }

    /// Explicit directory — used by tests and by "portable" mode callers.
    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn data_dir(&self) -> &Path {
        &self.dir
    }

    pub fn profiles_dir(&self) -> PathBuf {
        self.dir.join("profiles")
    }

    pub fn settings_path(&self) -> PathBuf {
        self.dir.join("settings.json")
    }

    pub fn app_proxy_path(&self) -> PathBuf {
        self.dir.join("app_proxy.json")
    }

    pub fn profiles_index_path(&self) -> PathBuf {
        self.dir.join("profiles.json")
    }

    pub fn runtime_config_path(&self) -> PathBuf {
        self.dir.join("runtime-config.yaml")
    }

    pub fn profile_path(&self, id: &str) -> PathBuf {
        self.profiles_dir().join(format!("{}.yaml", safe_id_or(id)))
    }

    /// Create the data dir and `profiles/`.
    pub fn ensure_dirs(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|err| format!("创建数据目录失败({}): {err}", self.dir.display()))?;
        std::fs::create_dir_all(self.profiles_dir()).map_err(|err| {
            format!(
                "创建 profiles 目录失败({}): {err}",
                self.profiles_dir().display()
            )
        })
    }

    /* ------------------------------ settings ------------------------------ */

    pub fn load_settings(&self) -> AppSettings {
        read_json::<AppSettings>(&self.settings_path()).unwrap_or_default()
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<(), String> {
        write_json(&self.settings_path(), settings)
    }

    /* ----------------------------- app proxy ----------------------------- */

    pub fn load_app_proxy_config(&self) -> AppProxyConfig {
        read_json::<AppProxyConfig>(&self.app_proxy_path()).unwrap_or_default()
    }

    pub fn save_app_proxy_config(&self, config: &AppProxyConfig) -> Result<(), String> {
        write_json(&self.app_proxy_path(), config)
    }

    /* ------------------------------ profiles ----------------------------- */

    /// Load the profile index, normalising the "exactly one active" invariant.
    pub fn load_profiles(&self) -> Vec<ProfileItem> {
        let mut items: Vec<ProfileItem> =
            read_json::<Vec<ProfileItem>>(&self.profiles_index_path()).unwrap_or_default();

        if items.is_empty() {
            return items;
        }

        let mut seen_active = false;
        for item in items.iter_mut() {
            if item.active {
                if seen_active {
                    item.active = false;
                } else {
                    seen_active = true;
                }
            }
        }
        if !seen_active {
            if let Some(first) = items.first_mut() {
                first.active = true;
            }
        }

        items
    }

    pub fn save_profiles(&self, items: &[ProfileItem]) -> Result<(), String> {
        write_json(&self.profiles_index_path(), &items.to_vec())
    }

    /// Seed the built-in profile when the user has none, so the very first
    /// launch can already show a working rule list and test App Proxy.
    ///
    /// Returns `true` when a profile was created.
    pub fn seed_default_profile(&self) -> Result<bool, String> {
        if !self.load_profiles().is_empty() {
            return Ok(false);
        }
        if self
            .profiles_dir()
            .join(format!("{DEFAULT_PROFILE_ID}.yaml"))
            .exists()
        {
            // File survived but the index was lost: just re-index it.
            return self.reindex_existing_profile(DEFAULT_PROFILE_ID);
        }

        self.write_profile_yaml(DEFAULT_PROFILE_ID, DEFAULT_PROFILE_YAML)?;
        let (node_count, rule_count) = Self::analyze_profile_yaml(DEFAULT_PROFILE_YAML);
        let item = ProfileItem {
            id: DEFAULT_PROFILE_ID.to_string(),
            name: "内置默认配置".to_string(),
            url: None,
            file_path: self.profile_path(DEFAULT_PROFILE_ID).display().to_string(),
            updated_at: now_iso(),
            node_count,
            rule_count,
            active: true,
        };
        self.save_profiles(&[item])?;
        Ok(true)
    }

    fn reindex_existing_profile(&self, id: &str) -> Result<bool, String> {
        let content = self.read_profile_yaml(id)?;
        let (node_count, rule_count) = Self::analyze_profile_yaml(&content);
        let item = ProfileItem {
            id: id.to_string(),
            name: "内置默认配置".to_string(),
            url: None,
            file_path: self.profile_path(id).display().to_string(),
            updated_at: now_iso(),
            node_count,
            rule_count,
            active: true,
        };
        self.save_profiles(&[item])?;
        Ok(true)
    }

    /* --------------------------- profile files --------------------------- */

    pub fn read_profile_yaml(&self, id: &str) -> Result<String, String> {
        let path = self.profile_path(id);
        std::fs::read_to_string(&path)
            .map_err(|err| format!("读取配置失败({}): {err}", path.display()))
    }

    pub fn write_profile_yaml(&self, id: &str, content: &str) -> Result<(), String> {
        self.ensure_dirs()?;
        let path = self.profile_path(id);
        std::fs::write(&path, content)
            .map_err(|err| format!("写入配置失败({}): {err}", path.display()))
    }

    /// Remove the YAML for `id`. A missing file is not an error (the index entry
    /// is what the user actually asked to delete).
    pub fn remove_profile_file(&self, id: &str) -> Result<(), String> {
        let path = self.profile_path(id);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("删除配置失败({}): {err}", path.display())),
        }
    }

    /* -------------------------- runtime config --------------------------- */

    pub fn write_runtime_config(&self, yaml: &str) -> Result<PathBuf, String> {
        self.ensure_dirs()?;
        let path = self.runtime_config_path();
        std::fs::write(&path, yaml)
            .map_err(|err| format!("写入运行时配置失败({}): {err}", path.display()))?;
        Ok(path)
    }

    pub fn read_runtime_config(&self) -> Result<String, String> {
        let path = self.runtime_config_path();
        std::fs::read_to_string(&path)
            .map_err(|err| format!("读取运行时配置失败({}): {err}", path.display()))
    }

    /* ----------------------------- analysis ------------------------------ */

    /// `(node_count, rule_count)` for a profile YAML.
    ///
    /// Falls back to `(0, 0)` when the document is not parseable (e.g. mid-edit),
    /// so the UI never shows a hard failure just for a count.
    pub fn analyze_profile_yaml(yaml: &str) -> (u32, u32) {
        let parsed = serde_yaml::from_str::<Value>(yaml).ok();
        if let Some(map) = parsed.as_ref().and_then(|value| value.as_mapping()) {
            let nodes = seq_len(map, "proxies");
            let provider_nodes: usize = map
                .iter()
                .filter(|(key, _)| key.as_str() == Some("proxy-providers"))
                .filter_map(|(_, value)| value.as_mapping())
                .map(|providers| providers.len())
                .sum();
            let rules = seq_len(map, "rules");
            return (clamp_u32(nodes + provider_nodes), clamp_u32(rules));
        }

        (0, 0)
    }
}

impl Default for ConfigManager {
    fn default() -> Self {
        Self::new()
    }
}

/* ------------------------------------------------------------------------- *
 * Helpers
 * ------------------------------------------------------------------------- */

fn clamp_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn seq_len(map: &Mapping, key: &str) -> usize {
    map.iter()
        .find(|(candidate, _)| candidate.as_str() == Some(key))
        .and_then(|(_, value)| value.as_sequence())
        .map(|seq| seq.len())
        .unwrap_or(0)
}

/// Reject ids that could escape `profiles/` (`..`, separators).
fn safe_id_or(id: &str) -> String {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return "invalid-profile-id".to_string();
    }
    trimmed.to_string()
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("创建目录失败({}): {err}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| format!("序列化 JSON 失败({}): {err}", path.display()))?;
    std::fs::write(path, text).map_err(|err| format!("写入失败({}): {err}", path.display()))
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<T>(&text) {
        Ok(value) => Some(value),
        Err(err) => {
            log::warn!("解析 {} 失败，回退到默认值: {err}", path.display());
            None
        }
    }
}

/* ------------------------------------------------------------------------- *
 * Tests
 * ------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AppProxyMode, ProxyMode};

    fn temp_manager(tag: &str) -> ConfigManager {
        let dir = std::env::temp_dir()
            .join("clash-app-proxy-tests")
            .join(format!("{tag}-{}", uuid::Uuid::new_v4().simple()));
        let _ = std::fs::remove_dir_all(&dir);
        ConfigManager::with_dir(dir)
    }

    #[test]
    fn paths_live_under_one_directory() {
        let manager = temp_manager("paths");
        assert_eq!(manager.settings_path().parent(), Some(manager.data_dir()));
        assert_eq!(manager.app_proxy_path().parent(), Some(manager.data_dir()));
        assert_eq!(
            manager.profiles_index_path().parent(),
            Some(manager.data_dir())
        );
        assert_eq!(
            manager.runtime_config_path().parent(),
            Some(manager.data_dir())
        );
        let profiles_dir = manager.profiles_dir();
        assert_eq!(
            manager.profile_path("profile-a").parent(),
            Some(profiles_dir.as_path())
        );
        assert!(manager
            .profile_path("profile-a")
            .to_string_lossy()
            .ends_with("profile-a.yaml"));
    }

    #[test]
    fn unsafe_profile_ids_cannot_escape_the_profiles_dir() {
        let manager = temp_manager("escape");
        for id in ["../etc/passwd", "a/b", "a\\b", "  "] {
            let path = manager.profile_path(id);
            assert!(
                path.starts_with(manager.profiles_dir()),
                "{id} escaped to {}",
                path.display()
            );
        }
    }

    #[test]
    fn settings_roundtrip() {
        let manager = temp_manager("settings");
        manager.ensure_dirs().expect("ensure_dirs");

        let settings = AppSettings {
            mixed_port: 7899,
            controller_secret: "PLACEHOLDER-SECRET".to_string(),
            proxy_mode: ProxyMode::Global,
            ..AppSettings::default()
        };
        manager.save_settings(&settings).expect("save settings");

        let loaded = manager.load_settings();
        assert_eq!(loaded.mixed_port, 7899);
        assert_eq!(loaded.controller_secret, "PLACEHOLDER-SECRET");
        assert_eq!(loaded.proxy_mode, ProxyMode::Global);

        // Wire format must stay camelCase.
        let raw = std::fs::read_to_string(manager.settings_path()).expect("read settings");
        assert!(raw.contains("\"mixedPort\""));
    }

    #[test]
    fn missing_settings_file_falls_back_to_defaults() {
        let manager = temp_manager("missing-settings");
        let loaded = manager.load_settings();
        assert_eq!(loaded.mixed_port, AppSettings::default().mixed_port);
    }

    #[test]
    fn corrupted_settings_file_falls_back_to_defaults() {
        let manager = temp_manager("corrupt-settings");
        manager.ensure_dirs().expect("ensure_dirs");
        std::fs::write(manager.settings_path(), "{not json").expect("write corrupt");
        assert_eq!(
            manager.load_settings().controller_port,
            AppSettings::default().controller_port
        );
    }

    #[test]
    fn app_proxy_roundtrip() {
        let manager = temp_manager("app-proxy");
        manager.ensure_dirs().expect("ensure_dirs");

        let config = AppProxyConfig {
            enabled: true,
            mode: AppProxyMode::Whitelist,
            default_proxy_group: "节点选择".to_string(),
            ..AppProxyConfig::default()
        };
        manager.save_app_proxy_config(&config).expect("save");

        let loaded = manager.load_app_proxy_config();
        assert!(loaded.enabled);
        assert_eq!(loaded.mode, AppProxyMode::Whitelist);
        assert_eq!(loaded.default_proxy_group, "节点选择");
    }

    #[test]
    fn seeding_creates_one_active_profile() {
        let manager = temp_manager("seed");
        assert!(manager.seed_default_profile().expect("seed"));

        let profiles = manager.load_profiles();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, DEFAULT_PROFILE_ID);
        assert!(profiles[0].active);
        assert!(
            profiles[0].rule_count > 0,
            "default profile must ship rules"
        );
        assert!(profiles[0].file_path.ends_with("profile-default.yaml"));
        assert!(manager.profile_path(DEFAULT_PROFILE_ID).exists());

        // Calling it twice must not duplicate the profile.
        assert!(!manager.seed_default_profile().expect("seed again"));
        assert_eq!(manager.load_profiles().len(), 1);
    }

    #[test]
    fn seeding_is_skipped_when_profiles_exist() {
        let manager = temp_manager("no-seed");
        manager.ensure_dirs().expect("ensure_dirs");
        manager
            .save_profiles(&[ProfileItem {
                id: "profile-user".to_string(),
                name: "My sub".to_string(),
                url: Some("https://example.com/sub?token=PLACEHOLDER".to_string()),
                file_path: manager.profile_path("profile-user").display().to_string(),
                updated_at: now_iso(),
                node_count: 3,
                rule_count: 5,
                active: true,
            }])
            .expect("save index");

        assert!(!manager.seed_default_profile().expect("seed"));
        assert_eq!(manager.load_profiles()[0].id, "profile-user");
    }

    #[test]
    fn load_profiles_keeps_a_single_active_entry() {
        let manager = temp_manager("active");
        manager.ensure_dirs().expect("ensure_dirs");
        let mk = |id: &str, active: bool| ProfileItem {
            id: id.to_string(),
            name: id.to_string(),
            url: None,
            file_path: manager.profile_path(id).display().to_string(),
            updated_at: now_iso(),
            node_count: 0,
            rule_count: 0,
            active,
        };
        manager
            .save_profiles(&[mk("a", true), mk("b", true), mk("c", false)])
            .expect("save");

        let profiles = manager.load_profiles();
        assert_eq!(profiles.iter().filter(|item| item.active).count(), 1);
        assert!(profiles[0].active);

        manager
            .save_profiles(&[mk("a", false), mk("b", false)])
            .expect("save");
        let profiles = manager.load_profiles();
        assert!(
            profiles[0].active,
            "a profile index must always have an active entry"
        );
    }

    #[test]
    fn profile_yaml_roundtrip_and_removal() {
        let manager = temp_manager("yaml");
        manager
            .write_profile_yaml("profile-x", "rules:\n  - MATCH,DIRECT\n")
            .expect("write");
        assert_eq!(
            manager.read_profile_yaml("profile-x").expect("read"),
            "rules:\n  - MATCH,DIRECT\n"
        );
        assert!(manager.read_profile_yaml("nope").is_err());

        manager.remove_profile_file("profile-x").expect("remove");
        assert!(!manager.profile_path("profile-x").exists());
        // Removing twice is a no-op, not an error.
        manager
            .remove_profile_file("profile-x")
            .expect("remove again");
    }

    #[test]
    fn runtime_config_roundtrip() {
        let manager = temp_manager("runtime");
        let path = manager
            .write_runtime_config("mixed-port: 7890\n")
            .expect("write runtime");
        assert_eq!(path, manager.runtime_config_path());
        assert_eq!(
            manager.read_runtime_config().expect("read runtime"),
            "mixed-port: 7890\n"
        );
    }

    #[test]
    fn analyze_counts_nodes_and_rules() {
        let (nodes, rules) = ConfigManager::analyze_profile_yaml(DEFAULT_PROFILE_YAML);
        assert_eq!(nodes, 0, "builtin profile ships no real nodes");
        assert_eq!(rules, 9);

        let yaml = r#"
proxies:
  - { name: "HK 01", type: ss, server: hk01.example.net, port: 8443 }
  - { name: "JP 01", type: vmess, server: jp01.example.net, port: 443 }
proxy-groups:
  - { name: PROXY, type: select, proxies: ["HK 01", "JP 01"] }
rules:
  - DOMAIN-SUFFIX,google.com,PROXY
  - GEOIP,CN,DIRECT
  - MATCH,PROXY
"#;
        assert_eq!(ConfigManager::analyze_profile_yaml(yaml), (2, 3));
    }

    #[test]
    fn analyze_is_tolerant_of_broken_yaml() {
        assert_eq!(
            ConfigManager::analyze_profile_yaml("rules: [unclosed"),
            (0, 0)
        );
        assert_eq!(ConfigManager::analyze_profile_yaml(""), (0, 0));
    }

    #[test]
    fn now_iso_is_utc_rfc3339_with_millis() {
        let stamp = now_iso();
        assert!(stamp.ends_with('Z'), "expected UTC marker: {stamp}");
        assert_eq!(stamp.len(), 24, "expected millisecond precision: {stamp}");
        assert!(chrono::DateTime::parse_from_rfc3339(&stamp).is_ok());
    }
}
