//! Clash App Proxy — Tauri v2 library entry point.
//!
//! The desktop binary (`src/main.rs`) and the mobile entry points both call
//! [`run`]. Keeping the builder here is what makes the `staticlib` / `cdylib` /
//! `rlib` crate types in `Cargo.toml` work for Android and iOS.
//!
//! # Wiring
//!
//! * `core`     — core engine: process supervision, config generation, the rule
//!   injection engine, the OS proxy shim and the Mihomo controller client. It
//!   owns `AppState`, the single piece of shared mutable state.
//! * `apps`     — host application discovery (Windows registry + processes,
//!   Linux `.desktop` + processes, Android packages).
//! * `commands` — the 57 `#[tauri::command]` wrappers registered below; this is
//!   the entire IPC surface the React app may call.
//! * `tray`     — desktop tray icon + menu. Compiled only on desktop: both the
//!   module declaration and every call site carry the same `cfg` predicate as
//!   the `tray-icon` feature in `Cargo.toml`, so mobile builds never resolve a
//!   tray symbol.
//! * `models`   — serde structs shared with `src/types/clash.ts`.

pub mod apps;
pub mod commands;
pub mod core;
pub mod models;

/// Desktop-only: the system tray. Guarded with the exact predicate the
/// `tray-icon` feature uses in `Cargo.toml`, so Android/iOS never see it.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod tray;

/// Build and run the Tauri application.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    if !acquire_single_instance_guard_with_retry() {
        focus_existing_window();
        return;
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        // Single shared state: the core engine holds the settings, the profile
        // store, the child process handle and the controller client.
        .manage(core::AppState::new())
        .setup(|app| {
            use tauri::Manager;

            // Tell the core engine where the bundler put `mihomo(.exe)`,
            // `Country.mmdb`, `geoip.metadb`, ... Runs on every platform and is a
            // no-op on Android, where no desktop child process exists at all.
            match app.path().resource_dir() {
                Ok(dir) => core::mihomo::register_resource_dir(dir),
                Err(err) => log::warn!("无法解析资源目录，将回退到可执行文件同级目录: {err}"),
            }

            // v0.2.0 shipped a built-in profile whose `GEOIP,CN` rule forces the
            // core to download a GeoIP database before it can start. Repair the
            // file before anything reads it so an upgrade boots like a fresh
            // install. Both calls are a few small file I/O ops: no `await` needed.
            let config = core::config_manager::ConfigManager::new();
            match config.upgrade_builtin_default_profile() {
                Ok(true) => log::info!("内置默认配置已升级（已移除 GEOIP 启动依赖）"),
                Ok(false) => {}
                Err(err) => log::warn!("检查内置默认配置失败: {err}"),
            }

            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                // A tray that cannot be created is a startup failure: without it
                // `close_to_tray` would leave a running process with no way back.
                tray::setup_tray(app)?;

                // `tauri.conf.json` keeps the main window hidden so a silent boot
                // never flashes a window. Show and focus it immediately unless
                // this launch is silent: persisted `silent_start`, or an explicit
                // `--silent` / `-s` on the command line (e.g. autostart entries).
                let silent = config.load_settings().silent_start
                    || std::env::args().any(|arg| arg == "--silent" || arg == "-s");
                if !silent {
                    match app.get_webview_window("main") {
                        Some(window) => {
                            if let Err(err) = window.show() {
                                log::warn!("显示主窗口失败: {err}");
                            }
                            if let Err(err) = window.set_focus() {
                                log::warn!("聚焦主窗口失败: {err}");
                            }
                        }
                        None => log::warn!("未找到主窗口，无法显示"),
                    }
                }

                // One ordered boot task: stale-PID cleanup → optional core
                // auto-start → crash-recovery watchdog. The setup hook cannot
                // await and must not block the event loop, so the whole sequence
                // runs on the async runtime.
                let boot_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    bootstrap_desktop(boot_handle).await;
                });
            }

            // `app` is unused when the desktop block above is compiled out.
            #[cfg(any(target_os = "android", target_os = "ios"))]
            let _ = &app;

            Ok(())
        })
        .on_window_event(|window, event| {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            handle_window_event(window, event);

            #[cfg(any(target_os = "android", target_os = "ios"))]
            let _ = (window, event);
        })
        .invoke_handler(tauri::generate_handler![
            // ---- core & settings ----------------------------------------
            commands::core_cmds::get_core_status,
            commands::core_cmds::start_core,
            commands::core_cmds::stop_core,
            commands::core_cmds::restart_core,
            commands::core_cmds::get_settings,
            commands::core_cmds::update_settings,
            commands::core_cmds::set_system_proxy,
            commands::core_cmds::set_proxy_mode,
            commands::core_cmds::prepare_android_vpn_launch,
            // ---- per-app proxy (flagship) -------------------------------
            commands::app_proxy_cmds::get_app_proxy_config,
            commands::app_proxy_cmds::save_app_proxy_config,
            commands::app_proxy_cmds::preview_injected_rules,
            commands::app_proxy_cmds::list_discovered_apps,
            commands::app_proxy_cmds::pick_executable_file,
            // ---- profiles -----------------------------------------------
            commands::profile_cmds::list_profiles,
            commands::profile_cmds::import_profile_url,
            commands::profile_cmds::import_profile_yaml,
            commands::profile_cmds::activate_profile,
            commands::profile_cmds::delete_profile,
            commands::profile_cmds::get_profile_content,
            commands::profile_cmds::save_profile_content,
            commands::profile_cmds::get_runtime_config_yaml,
            commands::profile_cmds::update_profile,
            commands::profile_cmds::update_all_profiles,
            commands::profile_cmds::get_global_override_yaml,
            commands::profile_cmds::save_global_override_yaml,
            // ---- mihomo controller (proxied to avoid WebView CORS) ------
            commands::mihomo_cmds::mihomo_get_proxies,
            commands::mihomo_cmds::mihomo_select_proxy,
            commands::mihomo_cmds::mihomo_test_delay,
            commands::mihomo_cmds::mihomo_get_rules,
            commands::mihomo_cmds::mihomo_get_connections,
            commands::mihomo_cmds::mihomo_close_connection,
            commands::mihomo_cmds::mihomo_close_all_connections,
            commands::mihomo_cmds::mihomo_get_traffic_snapshot,
            commands::mihomo_cmds::mihomo_get_proxy_providers,
            commands::mihomo_cmds::mihomo_update_proxy_provider,
            commands::mihomo_cmds::mihomo_healthcheck_proxy_provider,
            commands::mihomo_cmds::mihomo_get_rule_providers,
            commands::mihomo_cmds::mihomo_update_rule_provider,
            commands::mihomo_cmds::mihomo_flush_fake_ip,
            commands::mihomo_cmds::mihomo_update_geo,
            commands::mihomo_cmds::mihomo_get_memory,
            commands::mihomo_cmds::get_core_logs,
            // ---- toolbox: rules, DNS, diagnostics, core manager, backup --
            commands::tools_cmds::get_user_rules,
            commands::tools_cmds::save_user_rules,
            commands::tools_cmds::get_dns_config,
            commands::tools_cmds::save_dns_config,
            commands::tools_cmds::check_ip_info,
            commands::tools_cmds::check_connectivity,
            commands::tools_cmds::check_core_latest_release,
            commands::tools_cmds::download_mihomo_core,
            commands::tools_cmds::open_data_dir,
            commands::tools_cmds::run_uwp_loopback_exempt,
            commands::tools_cmds::is_elevated,
            commands::tools_cmds::relaunch_as_admin,
            commands::tools_cmds::export_backup_json,
            commands::tools_cmds::import_backup_json,
            commands::tools_cmds::get_webdav_config,
            commands::tools_cmds::save_webdav_config,
            commands::tools_cmds::webdav_backup_now,
            commands::tools_cmds::webdav_restore_now,
        ])
        // `build` + `run(callback)` instead of the one-shot `.run(context)`:
        // the callback is the only place that reliably observes
        // `RunEvent::Exit`, and that is where the backend must clean up.
        //
        // Without it, closing the app (window close, `Cmd+Q`, an OS logout, or a
        // panic-free early exit path) left an orphan `mihomo` holding the mixed
        // and controller ports *and* the WinINet/GNOME proxy pointing at it — so
        // every browser on the machine broke until the user fixed it by hand.
        // `shutdown_blocking` is sync on purpose: by the time `Exit` fires the
        // async runtime may already be winding down.
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            if let tauri::RunEvent::Exit = event {
                use tauri::Manager;

                app_handle.state::<core::AppState>().shutdown_blocking();
                release_single_instance_guard();
            }
        });
}

/// Desktop boot sequence, run once as a single ordered async task.
///
/// 1. Reap an orphan `mihomo` left behind by a previous crashed run, so the
///    stale child cannot keep holding the controller/mixed ports.
/// 2. Honour `auto_start_core` and report the result via the tray-state event.
/// 3. Watch for unexpected core exits (`desired && !running`) and recover up to
///    twice; the OS proxy is cleared immediately so a crash never leaves the
///    machine without internet, and two failed recoveries flip the app's state
///    to "stopped" and notify the UI.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn bootstrap_desktop(handle: tauri::AppHandle) {
    use std::time::Duration;
    use tauri::{Emitter, Manager};

    let state = handle.state::<core::AppState>();

    // 1) Stale PID cleanup.
    let config = core::config_manager::ConfigManager::new();
    core::mihomo::cleanup_stale_pid(config.data_dir());

    // 2) Optional auto-start.
    if state.get_settings().await.auto_start_core {
        match state.start_core().await {
            Ok(status) if status.running => {
                log::info!("开机自启动内核成功");
                let _ = handle.emit(
                    tray::TRAY_STATE_EVENT,
                    tray::TrayStateEvent::boot(true, None),
                );
            }
            Ok(status) => {
                // A dead child already recorded the reason in `last_error`; the
                // UI reads it from there.
                log::warn!(
                    "开机自启动内核未运行: {}",
                    status.last_error.unwrap_or_else(|| "未知原因".to_string())
                );
                let _ = handle.emit(
                    tray::TRAY_STATE_EVENT,
                    tray::TrayStateEvent::boot(false, None),
                );
            }
            Err(err) => {
                log::warn!("开机自启动内核失败: {err}");
                let _ = handle.emit(
                    tray::TRAY_STATE_EVENT,
                    tray::TrayStateEvent::boot(false, Some(err)),
                );
            }
        }
    }

    // 3) Crash-recovery watchdog.
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;

        if !(state.is_desired_running() && !state.is_core_running()) {
            continue;
        }

        // First, never leave the OS proxying into a dead local port.
        state.disable_system_proxy_best_effort();

        let mut recovered = false;
        let mut last_err = String::from("内核恢复失败");

        for delay in [Duration::from_secs(1), Duration::from_secs(3)] {
            tokio::time::sleep(delay).await;

            // The user may have pressed "stop" while we were sleeping; that is
            // not a crash, so quietly stop trying and go back to watching.
            if !state.is_desired_running() {
                break;
            }

            match state.start_core().await {
                Ok(status) if status.running => {
                    recovered = true;
                    break;
                }
                Ok(status) => {
                    last_err = status
                        .last_error
                        .unwrap_or_else(|| "内核恢复后未运行".to_string());
                }
                Err(err) => last_err = err,
            }
        }

        if recovered {
            log::info!("内核崩溃后已自动恢复");
            let _ = handle.emit(
                tray::TRAY_STATE_EVENT,
                tray::TrayStateEvent::ok("core_recovered"),
            );
        } else if state.is_desired_running() {
            log::error!("内核崩溃后自动恢复失败: {last_err}");
            state.mark_desired_stopped();
            let _ = handle.emit(
                tray::TRAY_STATE_EVENT,
                tray::TrayStateEvent::failed("core_crashed", last_err),
            );
        }
    }
}

/* ------------------------------------------------------------------------- *
 * Window lifecycle
 * ------------------------------------------------------------------------- */

/// Closing the main window hides it to the tray when `close_to_tray` is on; the
/// app keeps proxying in the background and the tray icon is the way back.
///
/// `close_to_tray` is read from `AppState` on the spot rather than cached: the
/// flag is user-editable in Settings, and reading it here means a toggle takes
/// effect on the very next close. `block_on` is safe because the future only
/// clones a mutex value — no I/O, no callback into the event loop.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    use tauri::Manager;

    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        let handle = window.app_handle().clone();
        let close_to_tray = tauri::async_runtime::block_on(async move {
            handle
                .state::<core::AppState>()
                .get_settings()
                .await
                .close_to_tray
        });

        if close_to_tray {
            api.prevent_close();
            if let Err(err) = window.hide() {
                log::warn!("最小化到托盘失败: {err}");
            }
        }
    }
}

/* ------------------------------------------------------------------------- *
 * Single-instance guard (Windows native named mutex, zero extra crates)
 * ------------------------------------------------------------------------- */

#[cfg(target_os = "windows")]
mod single_instance {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const ERROR_ALREADY_EXISTS: u32 = 183;
    const SW_RESTORE: i32 = 9;

    static MUTEX_HANDLE: AtomicUsize = AtomicUsize::new(0);

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            lp_mutex_attributes: *const c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn GetLastError() -> u32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> *mut c_void;
        fn ShowWindow(h_wnd: *mut c_void, n_cmd_show: i32) -> i32;
        fn SetForegroundWindow(h_wnd: *mut c_void) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn acquire() -> bool {
        if MUTEX_HANDLE.load(Ordering::SeqCst) != 0 {
            return true;
        }
        let name = wide("Local\\ClashAppProxy.SingleInstance");
        // SAFETY: `name` is a valid NUL-terminated UTF-16 buffer for the duration of the call.
        let handle = unsafe { CreateMutexW(ptr::null(), 1, name.as_ptr()) };
        if handle.is_null() {
            // Do not block startup if Windows refuses mutex creation for any reason.
            return true;
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(handle);
            }
            return false;
        }
        MUTEX_HANDLE.store(handle as usize, Ordering::SeqCst);
        true
    }

    pub fn acquire_with_retry() -> bool {
        // Retry briefly so an elevated relaunch can take over smoothly while the
        // previous instance finishes exiting.
        for attempt in 0..15 {
            if acquire() {
                return true;
            }
            if attempt + 1 < 15 {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        false
    }

    pub fn release() {
        let raw = MUTEX_HANDLE.swap(0, Ordering::SeqCst);
        if raw != 0 {
            // SAFETY: `raw` was returned by `CreateMutexW` and swapped out atomically once.
            unsafe {
                CloseHandle(raw as *mut c_void);
            }
        }
    }

    pub fn focus_existing_window() {
        let title = wide("Clash App Proxy");
        // SAFETY: `title` is a valid NUL-terminated UTF-16 string.
        unsafe {
            let hwnd = FindWindowW(ptr::null(), title.as_ptr());
            if !hwnd.is_null() {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
        }
    }
}

/// Acquire the process-wide single-instance guard (returns `false` if another
/// instance is already active on Windows).
pub(crate) fn acquire_single_instance_guard() -> bool {
    #[cfg(target_os = "windows")]
    {
        single_instance::acquire()
    }
    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

fn acquire_single_instance_guard_with_retry() -> bool {
    #[cfg(target_os = "windows")]
    {
        single_instance::acquire_with_retry()
    }
    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

/// Release the single-instance guard before exiting or handing off to an
/// elevated relaunch.
pub(crate) fn release_single_instance_guard() {
    #[cfg(target_os = "windows")]
    {
        single_instance::release();
    }
}

fn focus_existing_window() {
    #[cfg(target_os = "windows")]
    {
        single_instance::focus_existing_window();
    }
}
