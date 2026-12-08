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
//! * `commands` — the 29 `#[tauri::command]` wrappers registered below; this is
//!   the entire IPC surface the React app may call.
//! * `models`   — serde structs shared with `src/types/clash.ts`.

pub mod apps;
pub mod commands;
pub mod core;
pub mod models;

/// Build and run the Tauri application.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        // Single shared state: the core engine holds the settings, the profile
        // store, the child process handle and the controller client.
        .manage(core::AppState::new())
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
            // ---- mihomo controller (proxied to avoid WebView CORS) ------
            commands::mihomo_cmds::mihomo_get_proxies,
            commands::mihomo_cmds::mihomo_select_proxy,
            commands::mihomo_cmds::mihomo_test_delay,
            commands::mihomo_cmds::mihomo_get_rules,
            commands::mihomo_cmds::mihomo_get_connections,
            commands::mihomo_cmds::mihomo_close_connection,
            commands::mihomo_cmds::mihomo_close_all_connections,
            commands::mihomo_cmds::mihomo_get_traffic_snapshot,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
