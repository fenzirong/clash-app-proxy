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

use serde::{Deserialize, Serialize};

use crate::models::{
    AppProxyConfig, AppSettings, BackupSummary, ConnectivityTargetResult, CoreReleaseInfo,
    CoreStatus, DnsConfig, IpInfoResult, ProfileItem, ProxyMode, UserRule, WebDavConfig,
};

pub use app_proxy::{
    compute_injected_rules, compute_user_rules, merge_runtime_config, merge_runtime_config_full,
    WHITELIST_TERMINAL_RULE,
};

use config_manager::ConfigManager;
use controller::ControllerClient;
use mihomo::MihomoManager;

/// How long `start_core` waits for the controller to answer: 40 × 250 ms = 10 s.
const CONTROLLER_BOOT_ATTEMPTS: u32 = 40;
const CONTROLLER_BOOT_INTERVAL: Duration = Duration::from_millis(250);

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

    meta
}

fn header_value(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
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
            &settings,
            &app_proxy,
            &user_rules,
            &dns,
            &override_yaml,
        )?;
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

    /// Data directory, exposed for "open folder" style commands.
    pub fn data_dir(&self) -> PathBuf {
        self.config.data_dir().to_path_buf()
    }

    /* ------------------------------- core ------------------------------- */

    pub async fn get_core_status(&self) -> CoreStatus {
        self.mihomo.status(&self.controller_url())
    }

    pub async fn start_core(&self) -> Result<CoreStatus, String> {
        let settings = self.settings_snapshot();
        let controller_url = format!("http://127.0.0.1:{}", settings.controller_port);

        if self.mihomo.is_running() {
            return Ok(self.mihomo.status(&controller_url));
        }

        // Always regenerate before spawning so the core reads the current
        // settings, the active profile and the injected per-app rules.
        let (_, runtime_path) = self.refresh_runtime_config()?;
        let data_dir = self.config.data_dir().to_path_buf();

        self.mihomo
            .start(&runtime_path, &data_dir, &controller_url)
            .await?;

        // Mobile hosts return a non-running status here (the VpnService owns the
        // core); report it instead of pretending the desktop flow ran.
        if !self.mihomo.is_running() {
            return Ok(self.mihomo.status(&controller_url));
        }

        let client = self.controller();
        let mut ready = false;
        for _ in 0..CONTROLLER_BOOT_ATTEMPTS {
            if client.get_version().await.is_ok() {
                ready = true;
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
        } else {
            let waited_seconds = u64::from(CONTROLLER_BOOT_ATTEMPTS)
                * CONTROLLER_BOOT_INTERVAL.as_millis() as u64
                / 1_000;
            self.mihomo.set_last_error(format!(
                "内核已启动，但控制端口 {} 在 {} 秒内未就绪",
                settings.controller_port, waited_seconds
            ));
        }

        Ok(self.mihomo.status(&controller_url))
    }

    pub async fn stop_core(&self) -> Result<CoreStatus, String> {
        self.mihomo.stop()?;

        if self.system_proxy_active.load(Ordering::SeqCst) {
            let settings = self.settings_snapshot();
            if let Err(err) = self.apply_system_proxy_internal(false, settings.mixed_port) {
                log::warn!("停用系统代理失败: {err}");
            }
        }

        Ok(self.mihomo.status(&self.controller_url()))
    }

    pub async fn restart_core(&self) -> Result<CoreStatus, String> {
        // A failed stop must not block the restart: the spawn below reports the
        // real problem if the port is still held.
        if let Err(err) = self.stop_core().await {
            log::warn!("重启前停止内核失败，继续尝试启动: {err}");
        }
        self.start_core().await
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

        if !enabled && !self.system_proxy_active.load(Ordering::SeqCst) {
            // Nothing was applied by us: just persist the user's intent.
            if settings.system_proxy {
                settings.system_proxy = false;
                self.config.save_settings(&settings)?;
                *lock(&self.settings) = settings;
            }
            return Ok(false);
        }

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

    /* ------------------------------ profiles ---------------------------- */

    pub async fn list_profiles(&self) -> Vec<ProfileItem> {
        lock(&self.profiles).clone()
    }

    pub async fn import_profile_url(
        &self,
        name: String,
        url: String,
    ) -> Result<ProfileItem, String> {
        let target = url.trim();
        if target.is_empty() {
            return Err("订阅地址不能为空".to_string());
        }

        // Fetch direct: the core may not be running yet, and routing a
        // subscription download through the core would be circular.
        let response = controller::shared_client()
            .get(target)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|err| format!("下载订阅失败: {err}"))?;

        let status = response.status();
        if !status.is_success() {
            return Err(format!("下载订阅失败: HTTP {status}"));
        }

        // Verge/Nyanpasu parity: the quota lives in a response header, not in the
        // YAML, so it has to be captured before the body is consumed.
        let meta = capture_subscription_meta(response.headers());

        let body = response
            .text()
            .await
            .map_err(|err| format!("读取订阅内容失败: {err}"))?;

        if body.trim().is_empty() {
            return Err("订阅内容为空".to_string());
        }

        self.import_profile_yaml_inner(name, body, Some(target.to_string()), meta)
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

        let response = controller::shared_client()
            .get(&url)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|err| format!("更新订阅失败({}): {err}", profile.name))?;

        let status = response.status();
        if !status.is_success() {
            return Err(format!("更新订阅失败({}): HTTP {status}", profile.name));
        }

        let meta = capture_subscription_meta(response.headers());

        let body = response
            .text()
            .await
            .map_err(|err| format!("读取订阅内容失败({}): {err}", profile.name))?;

        let yaml = body.trim();
        if yaml.is_empty() {
            return Err(format!("订阅内容为空({})", profile.name));
        }
        serde_yaml::from_str::<serde_yaml::Value>(yaml)
            .map_err(|err| format!("订阅内容不是合法 YAML({}): {err}", profile.name))?;

        self.config.write_profile_yaml(&id, yaml)?;
        let (node_count, rule_count) = ConfigManager::analyze_profile_yaml(yaml);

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

    pub async fn check_core_latest_release(&self) -> Result<CoreReleaseInfo, String> {
        let current = self.mihomo.status(&self.controller_url()).version;
        tools::check_core_latest_release(&current).await
    }

    /// Download + install the newest core into the data directory.
    ///
    /// Returns the refreshed [`CoreStatus`] so the UI can immediately show the new
    /// binary path; the cached path is dropped first, otherwise discovery would
    /// keep reporting the previous (possibly missing) location.
    pub async fn download_mihomo_core(&self) -> Result<CoreStatus, String> {
        let data_dir = self.config.data_dir().to_path_buf();
        let path = tools::download_mihomo_core(&data_dir).await?;

        self.mihomo.invalidate_core_path();
        log::info!("内核已更新到 {}", path.display());

        Ok(self.mihomo.status(&self.controller_url()))
    }

    pub async fn open_data_dir(&self) -> Result<bool, String> {
        let data_dir = self.config.data_dir().to_path_buf();
        tools::open_data_dir(&data_dir)
    }

    pub async fn run_uwp_loopback_exempt(&self) -> Result<String, String> {
        tools::run_uwp_loopback_exempt()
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
            .import_profile_url("x".to_string(), "  ".to_string())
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
        let state = state();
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
        assert!(yaml.contains("respect-rules: true"));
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
        let state = isolated_state("parity-mihomo");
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
}
