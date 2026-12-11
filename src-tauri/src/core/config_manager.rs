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
//!   user-rules.json        Vec<UserRule>        (camelCase JSON, 全局扩展规则)
//!   dns-config.json        DnsConfig            (camelCase JSON, `dns:` form)
//!   webdav.json            WebDavConfig         (camelCase JSON, backup target)
//!   override.yaml          String               (全局覆写 YAML, deep-merged first)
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

use crate::models::{
    AppProxyConfig, AppSettings, DnsConfig, ProfileItem, UserRule, WebDavConfig,
};

/// Stable id of the seeded built-in profile.
pub const DEFAULT_PROFILE_ID: &str = "profile-default";

/// Header line that identifies a file as *our* built-in default profile.
///
/// The upgrade path compares against it so a user's own hand-written profile can
/// never be overwritten by accident.
pub const DEFAULT_PROFILE_MARKER: &str = "# clash-app-proxy 内置默认配置";

/// The v0.2.0 built-in profile shipped this rule. It is why a fresh install
/// could fail to boot: `GEOIP` makes Mihomo fetch `Country.mmdb` from GitHub on
/// the very first run, and an offline / blocked network kills the core.
const LEGACY_DEFAULT_GEOIP_RULE: &str = "- GEOIP,CN,DIRECT";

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
  # 刻意不使用 GEOIP 规则：首次启动时它会强制内核下载 GeoIP 数据库，
  # 网络不通就会直接退出。这里改用纯 CIDR 规则，保证零网络依赖即可启动。
  - IP-CIDR,127.0.0.0/8,DIRECT,no-resolve
  - IP-CIDR,192.168.0.0/16,DIRECT,no-resolve
  - IP-CIDR,10.0.0.0/8,DIRECT,no-resolve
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

/// One numeric value out of a subscription header.
///
/// Tolerates surrounding quotes/whitespace and the occasional float form
/// (`1.5e10`, `1234.0`) that some panels emit.
fn parse_header_number(value: &str) -> Option<u64> {
    let trimmed = value.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = trimmed.parse::<u64>() {
        return Some(parsed);
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(|value| value as u64)
}

/// Parse a `subscription-userinfo` HTTP header.
///
/// Wire format (Clash for Windows / Verge convention):
///
/// ```text
/// upload=1234; download=5678; total=9999; expire=1830297600
/// ```
///
/// Returns `(upload, download, total, expire)`. Parsing is deliberately tolerant:
/// keys match case-insensitively, whitespace around keys/values is ignored,
/// unknown keys are skipped, and one malformed field only loses itself instead of
/// failing the whole header.
///
/// `expire` is `None` when the field is absent, `0`, or unparsable — `0` means
/// "never expires" in the protocol, and `None` is how the model spells that.
pub fn parse_subscription_userinfo(header: &str) -> (u64, u64, u64, Option<u64>) {
    let mut upload = 0u64;
    let mut download = 0u64;
    let mut total = 0u64;
    let mut expire: Option<u64> = None;

    for pair in header.split(';') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };

        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }

        match key.as_str() {
            "upload" => {
                if let Some(parsed) = parse_header_number(value) {
                    upload = parsed;
                }
            }
            "download" => {
                if let Some(parsed) = parse_header_number(value) {
                    download = parsed;
                }
            }
            "total" => {
                if let Some(parsed) = parse_header_number(value) {
                    total = parsed;
                }
            }
            "expire" => {
                if let Some(parsed) = parse_header_number(value) {
                    if parsed > 0 {
                        expire = Some(parsed);
                    }
                }
            }
            _ => {}
        }
    }

    (upload, download, total, expire)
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

    /// Global user rules (`全局扩展规则`), merged above the profile's own rules.
    pub fn user_rules_path(&self) -> PathBuf {
        self.dir.join("user-rules.json")
    }

    /// Structured `dns:` form.
    pub fn dns_config_path(&self) -> PathBuf {
        self.dir.join("dns-config.json")
    }

    /// WebDAV backup target.
    pub fn webdav_path(&self) -> PathBuf {
        self.dir.join("webdav.json")
    }

    /// Global override document, deep-merged into the profile before the app's
    /// own settings are applied.
    pub fn override_path(&self) -> PathBuf {
        self.dir.join("override.yaml")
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

    /* ---------------------------- user rules ---------------------------- */

    /// Load the global user rules. A missing/corrupt file means "no rules".
    pub fn load_user_rules(&self) -> Vec<UserRule> {
        read_json::<Vec<UserRule>>(&self.user_rules_path()).unwrap_or_default()
    }

    pub fn save_user_rules(&self, rules: &[UserRule]) -> Result<(), String> {
        write_json(&self.user_rules_path(), &rules.to_vec())
    }

    /* ------------------------------- DNS -------------------------------- */

    pub fn load_dns_config(&self) -> DnsConfig {
        read_json::<DnsConfig>(&self.dns_config_path()).unwrap_or_default()
    }

    pub fn save_dns_config(&self, config: &DnsConfig) -> Result<(), String> {
        write_json(&self.dns_config_path(), config)
    }

    /* ----------------------------- WebDAV ------------------------------- */

    pub fn load_webdav_config(&self) -> WebDavConfig {
        read_json::<WebDavConfig>(&self.webdav_path()).unwrap_or_default()
    }

    pub fn save_webdav_config(&self, config: &WebDavConfig) -> Result<(), String> {
        write_json(&self.webdav_path(), config)
    }

    /* --------------------------- global override ------------------------ */

    /// Read the global override document; empty when the user never wrote one.
    pub fn read_override_yaml(&self) -> String {
        std::fs::read_to_string(self.override_path()).unwrap_or_default()
    }

    /// Persist the override document verbatim (empty content clears it).
    pub fn write_override_yaml(&self, content: &str) -> Result<(), String> {
        self.ensure_dirs()?;
        std::fs::write(self.override_path(), content)
            .map_err(|err| format!("写入全局覆写失败({}): {err}", self.override_path().display()))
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
        // An install upgraded from v0.2.0 keeps its profile file, so the broken
        // `GEOIP,CN` rule would survive forever without this repair pass.
        if let Err(err) = self.upgrade_builtin_default_profile() {
            log::warn!("升级内置默认配置失败: {err}");
        }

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
            // Bundled profile carries no subscription quota metadata.
            ..Default::default()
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
            ..Default::default()
        };
        self.save_profiles(&[item])?;
        Ok(true)
    }

    /* ------------------------ built-in profile upgrade ------------------- */

    /// Replace a *pristine* v0.2.0 built-in profile with the current one.
    ///
    /// v0.2.0 shipped `- GEOIP,CN,DIRECT` inside `DEFAULT_PROFILE_YAML`. That
    /// single rule makes Mihomo download `Country.mmdb` from GitHub before the
    /// controller comes up, so a fresh install on an offline or blocked network
    /// died with "内核已启动，但控制端口未就绪". Users who already have the file on
    /// disk never re-run the seeder, hence this explicit repair pass.
    ///
    /// Only a file that (a) carries [`DEFAULT_PROFILE_MARKER`] and (b) still has
    /// the legacy rule is touched: as soon as the user edits the profile the
    /// marker/rule pair stops matching and their content is left alone.
    ///
    /// Returns `true` when the file was rewritten.
    pub fn upgrade_builtin_default_profile(&self) -> Result<bool, String> {
        let path = self.profile_path(DEFAULT_PROFILE_ID);
        if !path.is_file() {
            return Ok(false);
        }

        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) => {
                log::warn!("读取内置默认配置失败({}): {err}", path.display());
                return Ok(false);
            }
        };

        if !content.contains(DEFAULT_PROFILE_MARKER) || !content.contains(LEGACY_DEFAULT_GEOIP_RULE)
        {
            return Ok(false);
        }

        self.write_profile_yaml(DEFAULT_PROFILE_ID, DEFAULT_PROFILE_YAML)?;
        log::info!("已将内置默认配置升级到无 GEOIP 依赖的版本");

        // Keep the index counts honest; a failure here is cosmetic, not fatal.
        let (node_count, rule_count) = Self::analyze_profile_yaml(DEFAULT_PROFILE_YAML);
        let mut profiles = self.load_profiles();
        let mut touched = false;
        for item in profiles.iter_mut() {
            if item.id == DEFAULT_PROFILE_ID {
                item.node_count = node_count;
                item.rule_count = rule_count;
                item.updated_at = now_iso();
                touched = true;
            }
        }
        if touched {
            if let Err(err) = self.save_profiles(&profiles) {
                log::warn!("更新内置默认配置索引失败: {err}");
            }
        }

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

    /* ------------------- built-in profile self-healing ------------------- */

    #[test]
    fn upgrade_repairs_a_v020_default_profile() {
        let manager = temp_manager("upgrade-default");
        manager.ensure_dirs().expect("ensure_dirs");

        // Exactly what v0.2.0 left on disk.
        let legacy = DEFAULT_PROFILE_YAML.replace(
            "  - IP-CIDR,127.0.0.0/8,DIRECT,no-resolve\n  - IP-CIDR,192.168.0.0/16,DIRECT,no-resolve\n  - IP-CIDR,10.0.0.0/8,DIRECT,no-resolve\n",
            "  - GEOIP,CN,DIRECT\n",
        );
        let legacy = legacy
            .lines()
            .filter(|line| !line.trim_start().starts_with("# 刻意不使用"))
            .filter(|line| !line.trim_start().starts_with("# 网络不通就会直接退出"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(legacy.contains(DEFAULT_PROFILE_MARKER));
        assert!(legacy.contains(LEGACY_DEFAULT_GEOIP_RULE));
        manager
            .write_profile_yaml(DEFAULT_PROFILE_ID, &legacy)
            .expect("write legacy profile");

        assert!(manager.upgrade_builtin_default_profile().expect("upgrade"));

        let upgraded = manager
            .read_profile_yaml(DEFAULT_PROFILE_ID)
            .expect("read upgraded");
        assert!(
            !upgraded.contains(LEGACY_DEFAULT_GEOIP_RULE),
            "the GEOIP rule must be gone: {upgraded}"
        );
        assert!(upgraded.contains("- IP-CIDR,127.0.0.0/8,DIRECT,no-resolve"));
        assert_eq!(
            ConfigManager::analyze_profile_yaml(&upgraded).1,
            ConfigManager::analyze_profile_yaml(DEFAULT_PROFILE_YAML).1
        );

        // Second run is a no-op, and so is a user-owned profile.
        assert!(!manager.upgrade_builtin_default_profile().expect("no-op"));
        manager
            .write_profile_yaml("profile-mine", "rules:\n  - GEOIP,CN,DIRECT\n")
            .expect("write user profile");
        assert!(!manager.upgrade_builtin_default_profile().expect("no-op"));
        assert_eq!(
            manager.read_profile_yaml("profile-mine").expect("read"),
            "rules:\n  - GEOIP,CN,DIRECT\n"
        );
    }

    #[test]
    fn upgrade_is_a_no_op_without_the_built_in_profile() {
        let manager = temp_manager("upgrade-missing");
        assert!(!manager.upgrade_builtin_default_profile().expect("no-op"));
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
    fn seeding_is_skipped_when_profiles_exist() {        let manager = temp_manager("no-seed");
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
                ..Default::default()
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
            ..Default::default()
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
        assert_eq!(rules, 11);
        assert!(
            !DEFAULT_PROFILE_YAML.contains("GEOIP,CN"),
            "the built-in profile must boot without downloading GeoIP"
        );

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

    /* -------------------- Verge-parity persistence -------------------- */

    #[test]
    fn verge_parity_paths_live_under_the_data_dir() {
        let manager = temp_manager("parity-paths");
        for path in [
            manager.user_rules_path(),
            manager.dns_config_path(),
            manager.webdav_path(),
            manager.override_path(),
        ] {
            assert_eq!(path.parent(), Some(manager.data_dir()));
        }
        assert!(manager.user_rules_path().to_string_lossy().ends_with("user-rules.json"));
        assert!(manager.dns_config_path().to_string_lossy().ends_with("dns-config.json"));
        assert!(manager.webdav_path().to_string_lossy().ends_with("webdav.json"));
        assert!(manager.override_path().to_string_lossy().ends_with("override.yaml"));
    }

    #[test]
    fn user_rules_roundtrip_is_camel_case() {
        let manager = temp_manager("user-rules");
        assert!(manager.load_user_rules().is_empty());

        let rules = vec![UserRule {
            id: "rule-1a2b".to_string(),
            rule_type: "DOMAIN-SUFFIX".to_string(),
            payload: "example.com".to_string(),
            target: "PROXY".to_string(),
            enabled: true,
            comment: Some("测试".to_string()),
        }];
        manager.save_user_rules(&rules).expect("save rules");

        let loaded = manager.load_user_rules();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].rule_type, "DOMAIN-SUFFIX");
        assert_eq!(loaded[0].target, "PROXY");
        assert!(loaded[0].enabled);

        let raw = std::fs::read_to_string(manager.user_rules_path()).expect("read rules");
        // `write_json` pretty-prints, so the separator is `": "`.
        assert!(raw.contains("\"ruleType\": \"DOMAIN-SUFFIX\""), "got {raw}");
        assert!(raw.contains("\"payload\": \"example.com\""));
    }

    #[test]
    fn dns_config_roundtrip_keeps_strings_and_flags() {
        let manager = temp_manager("dns-config");
        // Missing file -> documented defaults.
        assert_eq!(manager.load_dns_config().enhanced_mode, "fake-ip");
        assert!(manager.load_dns_config().enable);

        let dns = DnsConfig {
            enable: false,
            enhanced_mode: "redir-host".to_string(),
            prefer_h3: true,
            nameserver: vec!["https://doh.pub/dns-query".to_string()],
            ..DnsConfig::default()
        };
        manager.save_dns_config(&dns).expect("save dns");

        let loaded = manager.load_dns_config();
        assert!(!loaded.enable);
        assert_eq!(loaded.enhanced_mode, "redir-host");
        assert!(loaded.prefer_h3);
        assert_eq!(loaded.nameserver.len(), 1);

        let raw = std::fs::read_to_string(manager.dns_config_path()).expect("read dns");
        assert!(raw.contains("\"enhancedMode\": \"redir-host\""), "got {raw}");
    }

    #[test]
    fn webdav_config_roundtrip() {
        let manager = temp_manager("webdav");
        assert!(!manager.load_webdav_config().enabled);

        let cfg = WebDavConfig {
            enabled: true,
            url: "https://dav.example.com/remote.php/dav/files/me".to_string(),
            username: "user".to_string(),
            password: "PLACEHOLDER-PASSWORD".to_string(),
            remote_path: "clash-app-proxy-backup.json".to_string(),
        };
        manager.save_webdav_config(&cfg).expect("save webdav");

        let loaded = manager.load_webdav_config();
        assert!(loaded.enabled);
        assert_eq!(loaded.url, cfg.url);
        assert_eq!(loaded.username, "user");
        assert_eq!(loaded.remote_path, "clash-app-proxy-backup.json");
    }

    #[test]
    fn override_yaml_roundtrip_and_defaults_to_empty() {
        let manager = temp_manager("override");
        assert_eq!(manager.read_override_yaml(), "");

        manager
            .write_override_yaml("custom-key:\n  a: 1\n")
            .expect("write override");
        assert_eq!(manager.read_override_yaml(), "custom-key:\n  a: 1\n");

        // Empty content clears the document instead of removing the file.
        manager.write_override_yaml("").expect("clear override");
        assert_eq!(manager.read_override_yaml(), "");
    }

    /* ------------------ subscription-userinfo parsing ------------------ */

    #[test]
    fn subscription_userinfo_parses_the_canonical_header() {
        assert_eq!(
            parse_subscription_userinfo(
                "upload=1024; download=2048; total=107374182400; expire=1830297600"
            ),
            (1024, 2048, 107_374_182_400, Some(1_830_297_600))
        );
    }

    #[test]
    fn subscription_userinfo_is_case_and_whitespace_tolerant() {
        assert_eq!(
            parse_subscription_userinfo(" Upload = 10 ; DOWNLOAD=20 ;  Total =30;  Expire= 40 "),
            (10, 20, 30, Some(40))
        );
    }

    #[test]
    fn subscription_userinfo_tolerates_partial_and_dirty_values() {
        // Unknown keys, a missing `=` and a non-numeric value are all survivable.
        assert_eq!(
            parse_subscription_userinfo("upload=1; bogus; download=abc; total=99"),
            (1, 0, 99, None)
        );
        // Quoted values (some proxies quote them).
        assert_eq!(
            parse_subscription_userinfo("upload=\"7\"; download='8'; total=9.0"),
            (7, 8, 9, None)
        );
        // `expire=0` means "never", which the model spells `None`.
        assert_eq!(
            parse_subscription_userinfo("upload=0; download=0; total=0; expire=0"),
            (0, 0, 0, None)
        );
        // Empty header.
        assert_eq!(parse_subscription_userinfo(""), (0, 0, 0, None));
    }
}
