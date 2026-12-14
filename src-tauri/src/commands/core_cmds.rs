//! Core lifecycle, settings and proxy-mode commands.
//!
//! Every wrapper is intentionally one line: the state machine, the process
//! supervision and the persistence all live in `crate::core`. This module only
//! adds the Tauri command attributes (name + parameter mapping) on top.
//!
//! JS -> Rust parameter mapping (Tauri v2 rewrites camelCase keys to
//! snake_case identifiers):
//!
//! | frontend call                     | Rust parameter |
//! |-----------------------------------|----------------|
//! | `update_settings({ settings })`   | `settings`     |
//! | `set_system_proxy({ enabled })`   | `enabled`      |
//! | `set_proxy_mode({ mode })`        | `mode`         |

use tauri::State;

use crate::core::AppState;
use crate::models::{AndroidVpnLaunchSpec, AppSettings, CoreStatus, ProxyMode};

/// Current Mihomo core snapshot: running flag, version, binary path, controller
/// URL and uptime. Never fails on a stopped core — it reports `running: false`.
#[tauri::command]
pub async fn get_core_status(state: State<'_, AppState>) -> Result<CoreStatus, String> {
    // Infallible in the core: a stopped core is just `running: false`.
    Ok(state.get_core_status().await)
}

/// Spawn the core with the generated runtime config and wait until its
/// controller answers.
#[tauri::command]
pub async fn start_core(state: State<'_, AppState>) -> Result<CoreStatus, String> {
    state.start_core().await
}

/// Terminate the core process and restore the system proxy state.
#[tauri::command]
pub async fn stop_core(state: State<'_, AppState>) -> Result<CoreStatus, String> {
    state.stop_core().await
}

/// `stop_core` followed by `start_core` so a new runtime config takes effect.
#[tauri::command]
pub async fn restart_core(state: State<'_, AppState>) -> Result<CoreStatus, String> {
    state.restart_core().await
}

/// Read the persisted settings (ports, proxy mode, TUN, theme, language, …).
#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> Result<AppSettings, String> {
    // Settings always have a value (defaults are seeded on first launch).
    Ok(state.get_settings().await)
}

/// Persist the full settings object and return the stored version.
///
/// Applying side effects (system proxy toggle, core restart) is the core's job;
/// the command stays a straight write-through.
#[tauri::command]
pub async fn update_settings(
    state: State<'_, AppState>,
    settings: AppSettings,
) -> Result<AppSettings, String> {
    state.update_settings(settings).await
}

/// Enable/disable the OS-level system proxy and report the resulting state.
#[tauri::command]
pub async fn set_system_proxy(state: State<'_, AppState>, enabled: bool) -> Result<bool, String> {
    state.set_system_proxy(enabled).await
}

/// Switch between `rule` / `global` / `direct` and return the applied mode.
#[tauri::command]
pub async fn set_proxy_mode(
    state: State<'_, AppState>,
    mode: ProxyMode,
) -> Result<ProxyMode, String> {
    state.set_proxy_mode(mode).await
}

/// Build the launch spec an Android `VpnService` needs to start the core.
///
/// Regenerates `runtime-config.yaml` first, so the returned `configPath` always
/// points at a file carrying the current settings, DNS block, user rules and
/// per-app rules. Desktop callers simply have nothing to do with the result.
#[tauri::command]
pub async fn prepare_android_vpn_launch(
    state: State<'_, AppState>,
) -> Result<AndroidVpnLaunchSpec, String> {
    state.prepare_android_vpn_launch().await
}
