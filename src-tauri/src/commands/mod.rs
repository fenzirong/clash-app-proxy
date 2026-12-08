//! Tauri command surface — the only bridge between the React app and `AppState`.
//!
//! Four modules, one per UI domain, plus this file which re-exports them so
//! `lib.rs` can register `commands::core_cmds::get_core_status` and friends.
//!
//! # Naming contract
//!
//! Command *names* are `snake_case` (`get_core_status`, `list_discovered_apps`)
//! and the frontend invokes exactly those strings. Command *parameters* are
//! declared `snake_case` in Rust and passed `camelCase` from JS — Tauri v2
//! rewrites `runningOnly` -> `running_only`, `yamlContent` -> `yaml_content`,
//! `timeoutMs` -> `timeout_ms` automatically. Every parameter below was checked
//! against `src/services/tauriApi.ts`, which is the source of truth for the JS
//! side of each call.
//!
//! # `AppState` contract assumed by these wrappers
//!
//! `crate::core::AppState` (owned by the core engine) is expected to expose the
//! methods below. Keeping the command layer this thin means the core can change
//! its internals freely as long as these signatures hold:
//!
//! ```text
//! AppState::new() -> AppState                                   // sync ctor
//!
//! async fn get_core_status(&self)                         -> Result<CoreStatus, String>
//! async fn start_core(&self)                              -> Result<CoreStatus, String>
//! async fn stop_core(&self)                               -> Result<CoreStatus, String>
//! async fn restart_core(&self)                            -> Result<CoreStatus, String>
//! async fn get_settings(&self)                            -> Result<AppSettings, String>
//! async fn update_settings(&self, AppSettings)            -> Result<AppSettings, String>
//! async fn set_system_proxy(&self, bool)                  -> Result<bool, String>
//! async fn set_proxy_mode(&self, ProxyMode)               -> Result<ProxyMode, String>
//!
//! async fn get_app_proxy_config(&self)                    -> Result<AppProxyConfig, String>
//! async fn save_app_proxy_config(&self, AppProxyConfig)   -> Result<AppProxyConfig, String>
//! async fn preview_injected_rules(&self, AppProxyConfig)  -> Result<Vec<String>, String>
//!
//! async fn list_profiles(&self)                           -> Result<Vec<ProfileItem>, String>
//! async fn import_profile_url(&self, String, String)      -> Result<ProfileItem, String>
//! async fn import_profile_yaml(&self, String, String)     -> Result<ProfileItem, String>
//! async fn activate_profile(&self, String)                -> Result<ProfileItem, String>
//! async fn delete_profile(&self, String)                  -> Result<bool, String>
//! async fn get_profile_content(&self, String)             -> Result<String, String>
//! async fn save_profile_content(&self, String, String)    -> Result<bool, String>
//! async fn get_runtime_config_yaml(&self)                 -> Result<String, String>
//!
//! async fn mihomo_get_proxies(&self)                      -> Result<MihomoProxiesPayload, String>
//! async fn mihomo_select_proxy(&self, String, String)     -> Result<bool, String>
//! async fn mihomo_test_delay(&self, String, Option<String>, Option<u32>)
//!                                                         -> Result<u32, String>
//! async fn mihomo_get_rules(&self)                        -> Result<Vec<ClashRule>, String>
//! async fn mihomo_get_connections(&self)                  -> Result<ConnectionsPayload, String>
//! async fn mihomo_close_connection(&self, String)         -> Result<bool, String>
//! async fn mihomo_close_all_connections(&self)            -> Result<bool, String>
//! async fn mihomo_get_traffic_snapshot(&self)             -> Result<TrafficSnapshot, String>
//! ```
//!
//! Errors cross the IPC boundary as plain `String` because that is what the
//! WebView surfaces in `invoke()`'s `catch` block; no command panics on user
//! input.

pub mod app_proxy_cmds;
pub mod core_cmds;
pub mod mihomo_cmds;
pub mod profile_cmds;

pub use app_proxy_cmds::*;
pub use core_cmds::*;
pub use mihomo_cmds::*;
pub use profile_cmds::*;
