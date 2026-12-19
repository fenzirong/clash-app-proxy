//! Toolbox commands: user rules, DNS, diagnostics, core manager, backup, WebDAV.
//!
//! These are the "everything else" settings pages of the Verge-parity UI. They
//! split into three groups:
//!
//! * **Persisted config** — `*_user_rules`, `*_dns_config`, `*_webdav_config`,
//!   backup import/export. The core owns the files; the wrappers only carry JSON.
//! * **Diagnostics** — `check_ip_info`, `check_connectivity`,
//!   `check_core_latest_release`. Network I/O, always `Result` so a failure is a
//!   toast instead of a panic.
//! * **Host actions** — `open_data_dir` (reveal the data directory) and
//!   `run_uwp_loopback_exempt` (Windows UWP loopback whitelist). Both are side
//!   effects on the host, so the platform branches live in `core::tools`; the
//!   commands only translate the shape the UI expects (`open_data_dir` answers
//!   with the resolved path, `download_mihomo_core` with a plain boolean).
//!
//! # Parameter mapping (checked against `src/services/tauriApi.ts`)
//!
//! | frontend call                          | Rust parameters |
//! |----------------------------------------|-----------------|
//! | `save_user_rules({ rules })`           | `rules`         |
//! | `save_dns_config({ config })`          | `config`        |
//! | `check_ip_info({ viaProxy })`          | `via_proxy`     |
//! | `import_backup_json({ json })`         | `json`          |
//! | `save_webdav_config({ config })`       | `config`        |
//!
//! # Return-shape translations
//!
//! Two commands deliberately do not return what the core returns, because the
//! TypeScript contract is narrower:
//!
//! * `download_mihomo_core` — core yields the refreshed `CoreStatus`; the UI
//!   only asks "did a new binary land?", so the status collapses to `true` and
//!   the fresh version is logged.
//! * `open_data_dir` — core yields a `bool` ("did the file manager spawn?"); the
//!   UI wants the resolved path to print, so the command answers with
//!   `data_dir()` after the core opened it.
//!
//! # Non-`Result` reads
//!
//! `get_user_rules`, `get_dns_config` and `get_webdav_config` are infallible by
//! design — an untouched settings file means "defaults" — so they (and
//! `check_ip_info` / `check_connectivity`) return the value wrapped in `Ok`.

use tauri::{AppHandle, State};

use crate::core::AppState;
use crate::models::{
    BackupSummary, ConnectivityTargetResult, CoreReleaseInfo, DnsConfig, IpInfoResult, UserRule,
    WebDavConfig,
};

/* ------------------------------------------------------------------------- *
 * User rules (merged over the active profile)
 * ------------------------------------------------------------------------- */

/// The hand-written rules from the "全局扩展规则" editor.
///
/// Kept out of the profile on purpose: refreshing a subscription must never
/// clobber user intent.
#[tauri::command]
pub async fn get_user_rules(state: State<'_, AppState>) -> Result<Vec<UserRule>, String> {
    Ok(state.get_user_rules().await)
}

/// Persist the rule list and rebuild the runtime config. Returns the stored
/// list, with a generated `id` filled in for every row that arrived without one.
#[tauri::command]
pub async fn save_user_rules(
    state: State<'_, AppState>,
    rules: Vec<UserRule>,
) -> Result<Vec<UserRule>, String> {
    state.save_user_rules(rules).await
}

/* ------------------------------------------------------------------------- *
 * DNS
 * ------------------------------------------------------------------------- */

/// The `dns:` block of the generated config.
#[tauri::command]
pub async fn get_dns_config(state: State<'_, AppState>) -> Result<DnsConfig, String> {
    Ok(state.get_dns_config().await)
}

/// Persist the DNS block and hot-reload the core. Returns the stored config.
#[tauri::command]
pub async fn save_dns_config(
    state: State<'_, AppState>,
    config: DnsConfig,
) -> Result<DnsConfig, String> {
    state.save_dns_config(config).await
}

/* ------------------------------------------------------------------------- *
 * Diagnostics
 * ------------------------------------------------------------------------- */

/// Egress IP + geo lookup.
///
/// `via_proxy: true` asks the core's mixed inbound (so the answer is the proxy
/// egress); `false` connects directly so the user can compare the two.
#[tauri::command]
pub async fn check_ip_info(
    state: State<'_, AppState>,
    via_proxy: bool,
) -> Result<IpInfoResult, String> {
    Ok(state.check_ip_info(via_proxy).await)
}

/// Probe the connectivity matrix (Google / GitHub / …) concurrently and return
/// one row per target.
#[tauri::command]
pub async fn check_connectivity(
    state: State<'_, AppState>,
) -> Result<Vec<ConnectivityTargetResult>, String> {
    Ok(state.check_connectivity().await)
}

/// Compare the bundled Mihomo binary against the latest GitHub release.
#[tauri::command]
pub async fn check_core_latest_release(
    state: State<'_, AppState>,
) -> Result<CoreReleaseInfo, String> {
    state.check_core_latest_release().await
}

/// Download and install the latest Mihomo core for this platform.
///
/// The core answers with the refreshed `CoreStatus`; the UI only renders "有新版本
/// 已安装", so the command collapses it to `true` and logs the new version.
#[tauri::command]
pub async fn download_mihomo_core(state: State<'_, AppState>) -> Result<bool, String> {
    let status = state.download_mihomo_core().await?;
    log::info!("内核已下载并安装: {}", status.version);
    Ok(true)
}

/* ------------------------------------------------------------------------- *
 * Host actions
 * ------------------------------------------------------------------------- */

/// Reveal `profiles/` + `cores/` + `logs/` in the OS file manager and return the
/// resolved absolute path so the UI can print it.
///
/// The core opens the directory (and creates it if a wiped profile removed it);
/// the path comes from `data_dir()` so both stay in sync.
#[tauri::command]
pub async fn open_data_dir(state: State<'_, AppState>) -> Result<String, String> {
    state.open_data_dir().await?;
    Ok(state.data_dir().to_string_lossy().into_owned())
}

/// Windows only: exempt every installed UWP package from the loopback
/// restriction, so Store apps can reach `127.0.0.1:<mixed_port>` through TUN.
///
/// Returns the human-readable `CheckNetIsolation` log. On other platforms the
/// core answers with an explanatory message instead of failing.
#[tauri::command]
pub async fn run_uwp_loopback_exempt(state: State<'_, AppState>) -> Result<String, String> {
    state.run_uwp_loopback_exempt().await
}

/// Is this process elevated enough for TUN on the current OS?
///
/// Windows needs an Administrator token to create the adapter, Linux needs root,
/// and Android always answers `true` because `VpnService` is granted by the OS.
/// The UI uses this to decide whether "TUN on" can work at all, and to show the
/// one-click relaunch banner when it cannot.
#[tauri::command]
pub fn is_elevated(state: State<'_, AppState>) -> bool {
    state.is_elevated()
}

/// Relaunch through the native Windows UAC prompt.
///
/// Stops the current core first, releases the single-instance guard so the new
/// elevated process can take over immediately, and exits this instance once the
/// elevated copy has been spawned so two copies never run side by side.
/// The consent dialog is never bypassed — declining surfaces as an `Err`.
#[tauri::command]
pub async fn relaunch_as_admin(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    if let Err(err) = state.stop_core().await {
        log::warn!("提权重启前停止当前内核失败: {err}");
    }

    crate::release_single_instance_guard();

    match state.relaunch_as_admin().await {
        Ok(true) => {
            let exit_app = app.clone();
            tauri::async_runtime::spawn(async move {
                // Give the IPC response a brief moment to reach the frontend before exiting.
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                exit_app.exit(0);
            });
            Ok(true)
        }
        other => {
            // Re-acquire the guard when elevation was declined or failed so this
            // still-running instance remains protected against duplicates.
            let _ = crate::acquire_single_instance_guard();
            other
        }
    }
}

/* ------------------------------------------------------------------------- *
 * Backup (local JSON)
 * ------------------------------------------------------------------------- */

/// Serialise settings + app rules + user rules + DNS into one JSON document.
///
/// The WebDAV password is deliberately not part of the export.
#[tauri::command]
pub async fn export_backup_json(state: State<'_, AppState>) -> Result<String, String> {
    state.export_backup_json().await
}

/// Restore a backup produced by [`export_backup_json`] and return its summary.
#[tauri::command]
pub async fn import_backup_json(
    state: State<'_, AppState>,
    json: String,
) -> Result<BackupSummary, String> {
    state.import_backup_json(json).await
}

/* ------------------------------------------------------------------------- *
 * Backup (WebDAV)
 * ------------------------------------------------------------------------- */

/// The stored WebDAV endpoint. `password` is included because the settings page
/// is a password field that must round-trip; it never leaves the machine.
#[tauri::command]
pub async fn get_webdav_config(state: State<'_, AppState>) -> Result<WebDavConfig, String> {
    Ok(state.get_webdav_config().await)
}

/// Persist the WebDAV endpoint and return the stored version.
#[tauri::command]
pub async fn save_webdav_config(
    state: State<'_, AppState>,
    config: WebDavConfig,
) -> Result<WebDavConfig, String> {
    state.save_webdav_config(config).await
}

/// `PUT` the backup document to the configured WebDAV collection.
#[tauri::command]
pub async fn webdav_backup_now(state: State<'_, AppState>) -> Result<BackupSummary, String> {
    state.webdav_backup_now().await
}

/// `GET` the remote backup document and apply it.
#[tauri::command]
pub async fn webdav_restore_now(state: State<'_, AppState>) -> Result<BackupSummary, String> {
    state.webdav_restore_now().await
}
