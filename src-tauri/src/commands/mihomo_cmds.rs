//! Mihomo external-controller commands.
//!
//! The controller at `http://127.0.0.1:<controller_port>` refuses cross-origin
//! requests, and on Android the WebView origin is `tauri://localhost` — so the
//! frontend cannot call it directly. Every controller read/write therefore goes
//! through Rust, which also lets us inject the `secret` header without exposing
//! it to JavaScript.
//!
//! Shapes marked `any` in the architecture contract are returned as
//! [`serde_json::Value`]: the controller's own JSON is forwarded verbatim so the
//! UI keeps working when Mihomo adds fields. `mihomo_get_traffic_snapshot` is
//! also a `Value` because the core already serialises its typed
//! `models::TrafficSnapshot` (`{ up, down, upTotal, downTotal }`) — re-parsing it
//! here would only add a failure mode.
//!
//! Parameter mapping (checked against `src/services/tauriApi.ts`):
//!
//! | frontend call                                        | Rust parameters             |
//! |------------------------------------------------------|-----------------------------|
//! | `mihomo_select_proxy({ group, name })`               | `group`, `name`             |
//! | `mihomo_test_delay({ name, url, timeoutMs })`        | `name`, `url`, `timeout_ms` |
//! | `mihomo_close_connection({ id })`                    | `id`                        |
//! | `mihomo_update_proxy_provider({ name })`             | `name`                      |
//! | `mihomo_healthcheck_proxy_provider({ name })`        | `name`                      |
//! | `mihomo_update_rule_provider({ name })`              | `name`                      |
//!
//! The provider / memory reads serialize with `serde_json::to_value` on
//! purpose: the controller payload goes straight to the WebView, exactly like
//! `mihomo_get_proxies`. Going through `to_value` keeps the wire shape identical
//! for a typed `models::*Payload` and for a raw `Value`, so this layer never
//! pins the core to one representation.

use tauri::State;

use crate::core::AppState;

/// `GET /proxies` — every proxy group and node, keyed by name.
#[tauri::command]
pub async fn mihomo_get_proxies(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    state.mihomo_get_proxies().await
}

/// `PUT /proxies/{group}` — switch a Selector group to `name`.
#[tauri::command]
pub async fn mihomo_select_proxy(
    state: State<'_, AppState>,
    group: String,
    name: String,
) -> Result<bool, String> {
    state.mihomo_select_proxy(group, name).await
}

/// `GET /proxies/{name}/delay?url=…&timeout=…` — one latency probe.
///
/// Returns the delay in milliseconds; `0` means the probe failed or timed out
/// (which the UI renders as a timeout badge rather than an error banner).
#[tauri::command]
pub async fn mihomo_test_delay(
    state: State<'_, AppState>,
    name: String,
    url: Option<String>,
    timeout_ms: Option<u32>,
) -> Result<u32, String> {
    state.mihomo_test_delay(name, url, timeout_ms).await
}

/// `GET /rules` — the rule list in evaluation order, including the injected
/// per-app `PROCESS-NAME` block at the top.
#[tauri::command]
pub async fn mihomo_get_rules(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    state.mihomo_get_rules().await
}

/// `GET /connections` — live connections with totals.
#[tauri::command]
pub async fn mihomo_get_connections(
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    state.mihomo_get_connections().await
}

/// `DELETE /connections/{id}` — close one connection.
#[tauri::command]
pub async fn mihomo_close_connection(
    state: State<'_, AppState>,
    id: String,
) -> Result<bool, String> {
    state.mihomo_close_connection(id).await
}

/// `DELETE /connections` — close everything.
#[tauri::command]
pub async fn mihomo_close_all_connections(state: State<'_, AppState>) -> Result<bool, String> {
    state.mihomo_close_all_connections().await
}

/// Traffic sample computed from the controller's byte counters, expressed as
/// bytes/second plus lifetime totals: `{ up, down, upTotal, downTotal }`.
#[tauri::command]
pub async fn mihomo_get_traffic_snapshot(
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    state.mihomo_get_traffic_snapshot().await
}

/* ------------------------------------------------------------------------- *
 * Providers, fake-IP cache, geo data, memory
 * ------------------------------------------------------------------------- */

/// `GET /providers/proxies` — every `proxy-provider` with its loaded members.
///
/// Forwarded verbatim as `{ providers: { [name]: ProxyProvider } }`.
#[tauri::command]
pub async fn mihomo_get_proxy_providers(
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    let payload = state.mihomo_get_proxy_providers().await?;
    serde_json::to_value(payload).map_err(|err| format!("序列化代理提供者失败: {err}"))
}

/// `PUT /providers/proxies/{name}` — re-fetch the provider's subscription.
#[tauri::command]
pub async fn mihomo_update_proxy_provider(
    state: State<'_, AppState>,
    name: String,
) -> Result<bool, String> {
    state.mihomo_update_proxy_provider(name).await
}

/// `GET /providers/proxies/{name}/healthcheck` — re-probe every member.
#[tauri::command]
pub async fn mihomo_healthcheck_proxy_provider(
    state: State<'_, AppState>,
    name: String,
) -> Result<bool, String> {
    state.mihomo_healthcheck_proxy_provider(name).await
}

/// `GET /providers/rules` — every `rule-provider` with its behavior + rule count.
#[tauri::command]
pub async fn mihomo_get_rule_providers(
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    let payload = state.mihomo_get_rule_providers().await?;
    serde_json::to_value(payload).map_err(|err| format!("序列化规则提供者失败: {err}"))
}

/// `PUT /providers/rules/{name}` — re-fetch one rule set.
#[tauri::command]
pub async fn mihomo_update_rule_provider(
    state: State<'_, AppState>,
    name: String,
) -> Result<bool, String> {
    state.mihomo_update_rule_provider(name).await
}

/// `POST /cache/fakeip/flush` — drop every cached fake-IP binding.
#[tauri::command]
pub async fn mihomo_flush_fake_ip(state: State<'_, AppState>) -> Result<bool, String> {
    state.mihomo_flush_fake_ip().await
}

/// `POST /configs/geo` — refresh `geoip.metadb` / `geosite.dat`.
#[tauri::command]
pub async fn mihomo_update_geo(state: State<'_, AppState>) -> Result<bool, String> {
    state.mihomo_update_geo().await
}

/// `GET /memory` — the core's Go runtime memory picture: `{ inuse, oslimit }`
/// plus `goroutines` when the controller reports it.
#[tauri::command]
pub async fn mihomo_get_memory(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let payload = state.mihomo_get_memory().await?;
    serde_json::to_value(payload).map_err(|err| format!("序列化内存快照失败: {err}"))
}

/* ------------------------------------------------------------------------- *
 * Core logs
 * ------------------------------------------------------------------------- */

/// The core's own recent stdout/stderr lines, oldest first.
///
/// Sourced from the in-memory ring buffer that the child's output readers fill,
/// so the diagnostics panel shows what `mihomo` actually printed — startup
/// errors, rule parse failures, `proxy [PROXY] not found` — instead of a
/// synthesised "核心未运行" placeholder. An empty list means nothing was captured
/// yet (fresh start, or mobile where no desktop child exists), never an error.
#[tauri::command]
pub fn get_core_logs(state: State<'_, AppState>) -> Vec<String> {
    state.get_core_logs()
}
