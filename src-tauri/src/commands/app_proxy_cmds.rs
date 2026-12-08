//! Rule-mode per-app proxy commands — the flagship feature's IPC surface.
//!
//! Three of the five commands are pure pass-throughs to `AppState` (config read,
//! config write, rule preview). The other two are *local* host queries:
//!
//! * `list_discovered_apps` scans processes / registry / `.desktop` files,
//! * `pick_executable_file` opens the native file dialog.
//!
//! Both are declared **synchronous** on purpose. Tauri runs sync commands on its
//! blocking thread pool, so a 200 ms registry sweep or a modal file dialog never
//! stalls the async runtime that keeps the traffic chart and the controller
//! poller alive.
//!
//! Parameter mapping (checked against `src/services/tauriApi.ts`):
//!
//! | frontend call                             | Rust parameter |
//! |-------------------------------------------|----------------|
//! | `save_app_proxy_config({ config })`       | `config`       |
//! | `preview_injected_rules({ config })`      | `config`       |
//! | `list_discovered_apps({ runningOnly })`   | `running_only` |
//! | `pick_executable_file({})`                | —              |

use tauri::State;

use crate::core::AppState;
use crate::models::{AppProxyConfig, DiscoveredApp};

/// Read the persisted per-app proxy configuration.
#[tauri::command]
pub async fn get_app_proxy_config(state: State<'_, AppState>) -> Result<AppProxyConfig, String> {
    // Infallible in the core: an empty config is a valid config.
    Ok(state.get_app_proxy_config().await)
}

/// Persist the configuration and hot-reload the injected rules into the running
/// core. Returns the stored configuration.
#[tauri::command]
pub async fn save_app_proxy_config(
    state: State<'_, AppState>,
    config: AppProxyConfig,
) -> Result<AppProxyConfig, String> {
    state.save_app_proxy_config(config).await
}

/// Compute the `PROCESS-NAME` / `PROCESS-PATH` rule lines that *would* be
/// prepended, without touching the running config. Powers the live diff panel.
///
/// Synchronous because the core implementation is a pure function over the
/// config — no I/O, no lock on the running core.
#[tauri::command]
pub fn preview_injected_rules(
    state: State<'_, AppState>,
    config: AppProxyConfig,
) -> Result<Vec<String>, String> {
    Ok(state.preview_injected_rules(&config))
}

/// Enumerate host applications for the picker.
///
/// `running_only: true` is the cheap view (live processes only); `false` merges
/// installed applications so the user can pre-configure apps they have not
/// launched yet.
#[tauri::command]
pub fn list_discovered_apps(
    _state: State<'_, AppState>,
    running_only: bool,
) -> Result<Vec<DiscoveredApp>, String> {
    Ok(crate::apps::list_discovered_apps(running_only))
}

/// Open the native executable picker. `Ok(None)` means the user cancelled;
/// on Android/iOS the picker is unavailable and this always returns `None`.
#[tauri::command]
pub fn pick_executable_file(_state: State<'_, AppState>) -> Result<Option<DiscoveredApp>, String> {
    Ok(crate::apps::pick_executable_file())
}
