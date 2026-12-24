//! Native system tray (desktop only).
//!
//! The whole module is behind `#![cfg(not(any(target_os = "android", target_os =
//! "ios")))]` — and `lib.rs` guards `mod tray;` with the same predicate — so
//! Android and iOS builds never see a single tray import. That matters because
//! the `tray-icon` feature of Tauri is declared only under the
//! `[target.'cfg(not(any(target_os = "android", target_os = "ios")))'.dependencies]`
//! table in `Cargo.toml`: on mobile `TrayIconBuilder` does not exist at all, and
//! an unguarded `use` would break the mobile build with a hard resolution error.
//!
//! # What the tray does
//!
//! * Left click on the icon → show + focus the main window (the menu opens only
//!   on right click, see `show_menu_on_left_click(false)`).
//! * Every menu entry except `show` / `quit` spawns a task on the Tauri async
//!   runtime that calls into [`AppState`]. The command layer is *not* reused: a
//!   tray click is not an IPC call, so there is no `State<'_, AppState>` handed
//!   to us — the tasks below call the same `AppState` methods the commands call.
//! * After each state change the module emits [`TRAY_STATE_EVENT`]
//!   (`"tray-state-changed"`) with a [`TrayStateEvent`] payload, so the React
//!   store can refresh instead of showing a stale mode / proxy badge.
//!
//! Errors never surface as dialogs: they are logged and shipped in the event
//! payload, which is what the UI turns into a toast.

#![cfg(not(any(target_os = "android", target_os = "ios")))]

use serde::Serialize;
use tauri::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

use crate::core::AppState;
use crate::models::{AppProxyConfig, AppProxyMode, ProxyMode};

/// Label of the main window, matching `tauri.conf.json`.
const MAIN_WINDOW: &str = "main";

/// Id of the tray icon, so `app.tray_by_id("main-tray")` can find it later.
const TRAY_ID: &str = "main-tray";

/// Tooltip shown on hover.
const TOOLTIP: &str = "Clash App Proxy";

/// Event name the React app listens on to mirror tray-driven state changes.
///
/// The payload is [`TrayStateEvent`]; the frontend reacts by refetching
/// `get_settings` / `get_app_proxy_config` rather than trusting the payload as
/// a full state snapshot.
pub const TRAY_STATE_EVENT: &str = "tray-state-changed";

/* ------------------------------------------------------------------------- *
 * Menu ids — also the `action` field of the emitted event
 * ------------------------------------------------------------------------- */

const MENU_SHOW: &str = "show";
const MENU_MODE_RULE: &str = "mode_rule";
const MENU_MODE_GLOBAL: &str = "mode_global";
const MENU_MODE_DIRECT: &str = "mode_direct";
const MENU_APP_AUTO: &str = "app_auto";
const MENU_APP_WHITELIST: &str = "app_whitelist";
const MENU_APP_BLACKLIST: &str = "app_blacklist";
const MENU_TOGGLE_SYSPROXY: &str = "toggle_sysproxy";
const MENU_RESTART_CORE: &str = "restart_core";
const MENU_QUIT: &str = "quit";

/* ------------------------------------------------------------------------- *
 * Event payload
 * ------------------------------------------------------------------------- */

/// Payload of [`TRAY_STATE_EVENT`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayStateEvent {
    /// Menu id that produced the change: `mode_rule`, `toggle_sysproxy`, …
    pub action: &'static str,
    /// Did the `AppState` call succeed?
    pub ok: bool,
    /// Error text, present only when `ok` is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl TrayStateEvent {
    /// Successful state change (also used by the boot / watchdog tasks in
    /// `lib.rs`, which live outside this module).
    pub fn ok(action: &'static str) -> Self {
        Self {
            action,
            ok: true,
            message: None,
        }
    }

    /// Failed state change (also used by the boot / watchdog tasks in `lib.rs`).
    pub fn failed(action: &'static str, message: String) -> Self {
        Self {
            action,
            ok: false,
            message: Some(message),
        }
    }

    /// Broadcast for the boot-time `auto_start_core` flow in `lib.rs`.
    ///
    /// Public because the automatic start happens in the setup hook, which lives
    /// outside this module; the frontend reacts to the same `action` string the
    /// menu handlers produce, so its existing refetch path keeps working.
    pub fn boot(ok: bool, message: Option<String>) -> Self {
        Self {
            action: "auto_start_core",
            ok,
            message,
        }
    }
}

/* ------------------------------------------------------------------------- *
 * Setup
 * ------------------------------------------------------------------------- */

/// Build the tray icon and its menu.
///
/// Called from the `.setup()` hook in `lib.rs`. The Tauri error is propagated
/// unchanged so a broken tray aborts startup loudly instead of silently
/// producing a window with no tray icon.
pub fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    /* ---- menu items ---- */
    let show = MenuItem::with_id(
        app,
        MENU_SHOW,
        "显示主窗口 / Show Window",
        true,
        None::<&str>,
    )?;
    let sep_show = PredefinedMenuItem::separator(app)?;

    let mode_rule = MenuItem::with_id(app, MENU_MODE_RULE, "规则模式 (Rule)", true, None::<&str>)?;
    let mode_global = MenuItem::with_id(
        app,
        MENU_MODE_GLOBAL,
        "全局模式 (Global)",
        true,
        None::<&str>,
    )?;
    let mode_direct = MenuItem::with_id(
        app,
        MENU_MODE_DIRECT,
        "直连模式 (Direct)",
        true,
        None::<&str>,
    )?;
    let sep_mode = PredefinedMenuItem::separator(app)?;

    let app_auto = MenuItem::with_id(app, MENU_APP_AUTO, "应用分流: 自动", true, None::<&str>)?;
    let app_whitelist = MenuItem::with_id(
        app,
        MENU_APP_WHITELIST,
        "应用分流: 自定义通过",
        true,
        None::<&str>,
    )?;
    let app_blacklist = MenuItem::with_id(
        app,
        MENU_APP_BLACKLIST,
        "应用分流: 自定义直连",
        true,
        None::<&str>,
    )?;
    let sep_app = PredefinedMenuItem::separator(app)?;

    let toggle_sysproxy = MenuItem::with_id(
        app,
        MENU_TOGGLE_SYSPROXY,
        "切换系统代理",
        true,
        None::<&str>,
    )?;
    let restart_item = MenuItem::with_id(app, MENU_RESTART_CORE, "重启内核", true, None::<&str>)?;
    let sep_actions = PredefinedMenuItem::separator(app)?;

    let quit = MenuItem::with_id(app, MENU_QUIT, "退出 / Quit", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &show,
            &sep_show,
            &mode_rule,
            &mode_global,
            &mode_direct,
            &sep_mode,
            &app_auto,
            &app_whitelist,
            &app_blacklist,
            &sep_app,
            &toggle_sysproxy,
            &restart_item,
            &sep_actions,
            &quit,
        ],
    )?;

    /* ---- icon ---- */
    // `TrayIconBuilder` is generic over the runtime and has no default type
    // parameter, so pin it to the runtime `tauri::App` was built with.
    let builder = TrayIconBuilder::<tauri::Wry>::with_id(TRAY_ID)
        .tooltip(TOOLTIP)
        .menu(&menu)
        // Left click shows the window; the menu belongs to right click.
        .show_menu_on_left_click(false)
        .on_menu_event(handle_menu_event)
        .on_tray_icon_event(handle_tray_icon_event);

    // Reuse the window icon bundled by `tauri.conf.json`. Absent only in a
    // headless test build, in which case the platform default is used.
    let builder = match app.default_window_icon().cloned() {
        Some(icon) => builder.icon(icon),
        None => builder,
    };

    builder.build(app)?;

    Ok(())
}

/* ------------------------------------------------------------------------- *
 * Handlers
 * ------------------------------------------------------------------------- */

/// Left click → bring the main window back (also un-minimises it).
fn handle_tray_icon_event(tray: &TrayIcon, event: TrayIconEvent) {
    if let TrayIconEvent::Click {
        button: MouseButton::Left,
        button_state: MouseButtonState::Up,
        ..
    } = event
    {
        show_main_window(tray.app_handle());
    }
}

fn handle_menu_event(app: &AppHandle, event: MenuEvent) {
    match event.id().as_ref() {
        MENU_SHOW => show_main_window(app),
        MENU_MODE_RULE => apply_proxy_mode(app, ProxyMode::Rule, MENU_MODE_RULE),
        MENU_MODE_GLOBAL => apply_proxy_mode(app, ProxyMode::Global, MENU_MODE_GLOBAL),
        MENU_MODE_DIRECT => apply_proxy_mode(app, ProxyMode::Direct, MENU_MODE_DIRECT),
        MENU_APP_AUTO => apply_app_proxy_mode(app, AppProxyMode::Override, MENU_APP_AUTO),
        MENU_APP_WHITELIST => {
            apply_app_proxy_mode(app, AppProxyMode::Whitelist, MENU_APP_WHITELIST)
        }
        MENU_APP_BLACKLIST => {
            apply_app_proxy_mode(app, AppProxyMode::Blacklist, MENU_APP_BLACKLIST)
        }
        MENU_TOGGLE_SYSPROXY => toggle_system_proxy(app),
        MENU_RESTART_CORE => restart_core(app),
        MENU_QUIT => quit(app),
        other => log::debug!("未处理的托盘菜单项: {other}"),
    }
}

/// Quit: tear the backend down synchronously, then exit.
///
/// `app.exit(0)` tears the process down without giving `AppState` a chance to
/// run, which used to leave two things behind:
///
/// * an orphan `mihomo` child, still holding the mixed port and the controller
///   port — the next launch could not bind either;
/// * the WinINet/GNOME proxy pointing at that now-dead port, which makes every
///   browser on the machine fail until the user clears it by hand.
///
/// [`AppState::shutdown_blocking`] is sync and cheap (one `kill` + one registry /
/// `gsettings` write); it must run *before* `exit`, because after `exit` the async
/// runtime may already be shutting down.
fn quit(app: &AppHandle) {
    app.state::<AppState>().shutdown_blocking();
    log::info!("托盘退出：内核与系统代理已清理");
    app.exit(0);
}

/// Show, un-minimise and focus the main window.
fn show_main_window(app: &AppHandle) {
    match app.get_webview_window(MAIN_WINDOW) {
        Some(window) => {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
        None => log::warn!("托盘事件找不到主窗口 {MAIN_WINDOW}"),
    }
}

/* ------------------------------------------------------------------------- *
 * State tasks
 * ------------------------------------------------------------------------- *
 *
 * Each task owns a cloned `AppHandle` (the closures must be `'static + Send`),
 * resolves `AppState` inside the task, awaits one `AppState` call and finally
 * broadcasts the outcome. */

fn apply_proxy_mode(app: &AppHandle, mode: ProxyMode, action: &'static str) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        match state.set_proxy_mode(mode).await {
            Ok(_) => broadcast(&app, TrayStateEvent::ok(action)),
            Err(err) => broadcast(&app, TrayStateEvent::failed(action, err)),
        }
    });
}

fn apply_app_proxy_mode(app: &AppHandle, mode: AppProxyMode, action: &'static str) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        // 自动 / 自定义通过 / 自定义直连 are the three `AppProxyMode` values; the
        // tray only flips the strategy, the per-app rule list is untouched.
        let mut config: AppProxyConfig = state.get_app_proxy_config().await;
        config.mode = mode;
        config.enabled = true;
        match state.save_app_proxy_config(config).await {
            Ok(_) => broadcast(&app, TrayStateEvent::ok(action)),
            Err(err) => broadcast(&app, TrayStateEvent::failed(action, err)),
        }
    });
}

fn toggle_system_proxy(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let settings = state.get_settings().await;
        let target = !settings.system_proxy;
        match state.set_system_proxy(target).await {
            Ok(_) => broadcast(&app, TrayStateEvent::ok(MENU_TOGGLE_SYSPROXY)),
            Err(err) => broadcast(&app, TrayStateEvent::failed(MENU_TOGGLE_SYSPROXY, err)),
        }
    });
}

fn restart_core(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        match state.restart_core().await {
            Ok(_) => broadcast(&app, TrayStateEvent::ok(MENU_RESTART_CORE)),
            Err(err) => broadcast(&app, TrayStateEvent::failed(MENU_RESTART_CORE, err)),
        }
    });
}

/// Emit [`TRAY_STATE_EVENT`]; a closed webview is the only way this fails and it
/// is not worth surfacing as an error.
fn broadcast(app: &AppHandle, event: TrayStateEvent) {
    if !event.ok {
        log::warn!(
            "托盘操作失败 [{}]: {}",
            event.action,
            event.message.as_deref().unwrap_or("未知错误")
        );
    }
    if let Err(err) = app.emit(TRAY_STATE_EVENT, event) {
        log::debug!("广播托盘状态事件失败: {err}");
    }
}
