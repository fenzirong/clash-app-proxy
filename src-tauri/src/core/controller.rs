//! Thin async client for the Mihomo **external controller**.
//!
//! All WebView traffic is proxied through these Rust calls (the dashboard,
//! connections and rules pages never `fetch()` `127.0.0.1:<port>` directly), so
//! there is no CORS problem on desktop and Android alike.
//!
//! Endpoint map (`http://127.0.0.1:<controller_port>`):
//!
//! | method | path                        | used for                       |
//! |--------|-----------------------------|--------------------------------|
//! | GET    | `/version`                  | readiness probe                |
//! | PUT    | `/configs?force=true`       | hot-reload the runtime config  |
//! | PATCH  | `/configs`                  | switch rule/global/direct      |
//! | POST   | `/configs/geo`              | refresh geoip / geosite data   |
//! | GET    | `/proxies`                  | proxy groups + nodes           |
//! | PUT    | `/proxies/<group>`          | select a node in a group       |
//! | GET    | `/proxies/<name>/delay`     | latency probe                  |
//! | GET    | `/providers/proxies`        | proxy providers (subscriptions)|
//! | PUT    | `/providers/proxies/<name>` | force-refresh one provider     |
//! | GET    | `/providers/proxies/<name>/healthcheck` | re-probe one provider |
//! | GET    | `/providers/rules`          | rule providers                 |
//! | PUT    | `/providers/rules/<name>`   | force-refresh one rule provider|
//! | POST   | `/cache/fakeip/flush`       | drop the fake-IP cache         |
//! | GET    | `/memory`                   | Go runtime memory (NDJSON)     |
//! | GET    | `/rules`                    | active rule list               |
//! | GET    | `/connections`              | live connections + totals      |
//! | DELETE | `/connections/<id>`         | close one connection           |
//! | DELETE | `/connections`              | close all connections          |
//!
//! The shared `reqwest::Client` is built with **`no_proxy()`**: the controller is
//! loopback-only, and honouring `HTTP_PROXY`/the system proxy we just enabled
//! would send our own control traffic into the core (a loop).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use once_cell::sync::OnceCell;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{json, Value};

use crate::models::{ProxyMode, TrafficSnapshot};

use super::app_proxy::proxy_mode_str;
use super::lock;

/// Default probe target used when the UI does not pass one.
pub const DEFAULT_TEST_URL: &str = "https://www.gstatic.com/generate_204";

/// Default probe timeout in milliseconds.
pub const DEFAULT_TEST_TIMEOUT_MS: u32 = 5000;

/// Total budget for draining the first `GET /memory` sample. The endpoint is a
/// streaming NDJSON feed that never closes on its own, so the client must stop.
const MEMORY_READ_BUDGET: Duration = Duration::from_secs(2);

/// Process-wide HTTP client.
///
/// One client means one connection pool (and one TLS backend setup) for the whole
/// app; `no_proxy()` is deliberate, see the module docs.
pub fn shared_client() -> &'static Client {
    static CLIENT: OnceCell<Client> = OnceCell::new();
    CLIENT.get_or_init(|| {
        Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|err| {
                log::warn!("构建 HTTP 客户端失败，回退到默认配置: {err}");
                Client::new()
            })
    })
}

/* ------------------------------------------------------------------------- *
 * Traffic rate bookkeeping
 * ------------------------------------------------------------------------- */

/// Previous cumulative sample, used to turn Mihomo's byte totals into rates.
#[derive(Debug, Default)]
struct TrafficMeter {
    last: Option<(Instant, u64, u64)>,
}

/* ------------------------------------------------------------------------- *
 * Client
 * ------------------------------------------------------------------------- */

/// Cloneable handle. Clones share the traffic meter (`Arc`), so a snapshot taken
/// through any clone is consistent with the previous one.
#[derive(Clone)]
pub struct ControllerClient {
    base_url: String,
    secret: Option<String>,
    traffic: Arc<Mutex<TrafficMeter>>,
}

impl ControllerClient {
    /// `port` is the `external-controller` port, `secret` the optional Bearer
    /// token (blank = no `Authorization` header).
    pub fn new(port: u16, secret: &str) -> Self {
        let trimmed = secret.trim();
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            secret: if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            },
            traffic: Arc::new(Mutex::new(TrafficMeter::default())),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn has_secret(&self) -> bool {
        self.secret.is_some()
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn auth(&self, request: RequestBuilder) -> RequestBuilder {
        match &self.secret {
            Some(secret) => request.bearer_auth(secret),
            None => request,
        }
    }

    /* ------------------------------ core ------------------------------- */

    /// Readiness probe: succeeds once the controller answers.
    pub async fn get_version(&self) -> Result<Value, String> {
        self.get_json("/version", "读取内核版本失败").await
    }

    /// `PUT /configs?force=true` — reload the whole runtime config.
    pub async fn put_configs(&self, runtime_path: &str) -> Result<(), String> {
        let body = json!({ "path": runtime_path });
        let response = self
            .auth(
                shared_client()
                    .put(self.endpoint("/configs"))
                    .query(&[("force", "true")])
                    .json(&body),
            )
            .send()
            .await
            .map_err(|err| format!("更新内核配置失败: {err}"))?;

        expect_success(response, "更新内核配置失败").await
    }

    /// `PATCH /configs` — switch routing mode without a full reload.
    pub async fn patch_mode(&self, mode: ProxyMode) -> Result<(), String> {
        let body = json!({ "mode": proxy_mode_str(mode) });
        let response = self
            .auth(shared_client().patch(self.endpoint("/configs")).json(&body))
            .send()
            .await
            .map_err(|err| format!("切换代理模式失败: {err}"))?;

        expect_success(response, "切换代理模式失败").await
    }

    /* ----------------------------- proxies ----------------------------- */

    pub async fn get_proxies(&self) -> Result<Value, String> {
        self.get_json("/proxies", "读取代理列表失败").await
    }

    /// Select `name` inside `group` (`PUT /proxies/<group>`).
    pub async fn select_proxy(&self, group: &str, name: &str) -> Result<(), String> {
        let path = format!("/proxies/{}", encode_component(group));
        let body = json!({ "name": name });
        let response = self
            .auth(shared_client().put(self.endpoint(&path)).json(&body))
            .send()
            .await
            .map_err(|err| format!("切换节点失败: {err}"))?;

        expect_success(response, "切换节点失败").await
    }

    /// Latency probe. Returns `0` for a timeout, matching the model contract
    /// ("0 means the probe failed") instead of surfacing an error for the most
    /// common, expected outcome.
    pub async fn test_delay(
        &self,
        name: &str,
        url: Option<&str>,
        timeout_ms: Option<u32>,
    ) -> Result<u32, String> {
        let target = url
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(DEFAULT_TEST_URL);
        let timeout = timeout_ms
            .unwrap_or(DEFAULT_TEST_TIMEOUT_MS)
            .clamp(500, 60_000);
        let timeout_text = timeout.to_string();

        let path = format!("/proxies/{}/delay", encode_component(name));
        let response = self
            .auth(
                shared_client()
                    .get(self.endpoint(&path))
                    .query(&[("url", target), ("timeout", timeout_text.as_str())])
                    // Give the core a moment past its own budget before giving up.
                    .timeout(Duration::from_millis(u64::from(timeout) + 2_000)),
            )
            .send()
            .await
            .map_err(|err| format!("测速请求失败({name}): {err}"))?;

        let status = response.status();
        if status == StatusCode::REQUEST_TIMEOUT {
            return Ok(0);
        }
        if !status.is_success() {
            // Draining the body keeps the pooled connection reusable.
            let _ = response.text().await;
            return Ok(0);
        }

        let payload = response
            .json::<Value>()
            .await
            .map_err(|err| format!("解析测速结果失败({name}): {err}"))?;

        let delay = payload
            .get("delay")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(u64::from(u32::MAX));

        Ok(delay as u32)
    }

    /* ------------------------------ rules ------------------------------ */

    pub async fn get_rules(&self) -> Result<Value, String> {
        self.get_json("/rules", "读取规则失败").await
    }

    /* --------------------------- connections --------------------------- */

    pub async fn get_connections(&self) -> Result<Value, String> {
        self.get_json("/connections", "读取连接失败").await
    }

    pub async fn close_connection(&self, id: &str) -> Result<(), String> {
        let path = format!("/connections/{}", encode_component(id));
        let response = self
            .auth(shared_client().delete(self.endpoint(&path)))
            .send()
            .await
            .map_err(|err| format!("关闭连接失败: {err}"))?;

        expect_success(response, "关闭连接失败").await
    }

    pub async fn close_all_connections(&self) -> Result<(), String> {
        let response = self
            .auth(shared_client().delete(self.endpoint("/connections")))
            .send()
            .await
            .map_err(|err| format!("关闭全部连接失败: {err}"))?;

        expect_success(response, "关闭全部连接失败").await
    }

    /* ----------------------------- traffic ----------------------------- */

    /// Byte totals from `/connections`, converted into per-second rates against
    /// the previous call. The first call reports `(0, 0)` — there is no earlier
    /// sample to diff against — but always reports accurate totals.
    pub async fn get_traffic_snapshot(&self) -> Result<TrafficSnapshot, String> {
        let payload = self.get_connections().await?;

        let up_total = payload
            .get("uploadTotal")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let down_total = payload
            .get("downloadTotal")
            .and_then(Value::as_u64)
            .unwrap_or(0);

        let now = Instant::now();
        let mut meter = lock(&self.traffic);

        let (up, down) = match meter.last {
            Some((last_at, last_up, last_down)) => {
                let elapsed = now.saturating_duration_since(last_at).as_secs_f64();
                if elapsed < 0.001 {
                    // Two snapshots in the same instant: report zero instead of
                    // a meaningless spike.
                    (0, 0)
                } else {
                    let delta_up = up_total.saturating_sub(last_up) as f64;
                    let delta_down = down_total.saturating_sub(last_down) as f64;
                    ((delta_up / elapsed) as u64, (delta_down / elapsed) as u64)
                }
            }
            None => (0, 0),
        };

        meter.last = Some((now, up_total, down_total));

        Ok(TrafficSnapshot {
            up,
            down,
            up_total,
            down_total,
        })
    }

    /* ---------------------- providers & cache (Verge) ------------------ */

    /// `GET /providers/proxies` — every `proxy-provider` with its members and the
    /// `subscription-userinfo` the core cached for it.
    pub async fn get_proxy_providers(&self) -> Result<Value, String> {
        self.get_json("/providers/proxies", "读取代理提供者失败")
            .await
    }

    /// `PUT /providers/proxies/<name>` — force the core to re-download one
    /// provider instead of waiting for its `interval`.
    pub async fn update_proxy_provider(&self, name: &str) -> Result<(), String> {
        let path = format!("/providers/proxies/{}", encode_component(name));
        self.put_empty(&path, "更新代理提供者失败").await
    }

    /// `GET /providers/proxies/<name>/healthcheck` — re-probe every node in the
    /// provider immediately.
    pub async fn healthcheck_proxy_provider(&self, name: &str) -> Result<(), String> {
        let path = format!("/providers/proxies/{}/healthcheck", encode_component(name));
        let response = self
            .auth(shared_client().get(self.endpoint(&path)))
            .send()
            .await
            .map_err(|err| format!("代理提供者健康检查失败: {err}"))?;

        expect_success(response, "代理提供者健康检查失败").await
    }

    /// `GET /providers/rules`.
    pub async fn get_rule_providers(&self) -> Result<Value, String> {
        self.get_json("/providers/rules", "读取规则提供者失败").await
    }

    /// `PUT /providers/rules/<name>`.
    pub async fn update_rule_provider(&self, name: &str) -> Result<(), String> {
        let path = format!("/providers/rules/{}", encode_component(name));
        self.put_empty(&path, "更新规则提供者失败").await
    }

    /// `POST /cache/fakeip/flush` — drop every cached fake IP mapping.
    pub async fn flush_fake_ip(&self) -> Result<(), String> {
        self.post_empty("/cache/fakeip/flush", "清理 Fake-IP 缓存失败")
            .await
    }

    /// `POST /configs/geo` — re-download `geoip.metadb` / `geosite.dat`.
    ///
    /// The core expects a (possibly empty) JSON object rather than no body.
    pub async fn update_geo(&self) -> Result<(), String> {
        let response = self
            .auth(
                shared_client()
                    .post(self.endpoint("/configs/geo"))
                    .json(&json!({})),
            )
            .send()
            .await
            .map_err(|err| format!("更新 GEO 数据库失败: {err}"))?;

        expect_success(response, "更新 GEO 数据库失败").await
    }

    /// `GET /memory` — Go runtime memory picture.
    ///
    /// Mihomo streams this endpoint as NDJSON (`{"inuse":…,"oslimit":…}\n` every
    /// second) and never closes the connection, so a plain `json()` call would
    /// hang forever. The first complete JSON line wins; anything else (timeout,
    /// half-written line, HTTP error) degrades to a zeroed snapshot so the UI can
    /// keep rendering instead of showing an error.
    pub async fn get_memory(&self) -> Result<Value, String> {
        let response = self
            .auth(
                shared_client()
                    .get(self.endpoint("/memory"))
                    // A short *response* timeout is enough: the headers arrive at
                    // once, the body is what trickles.
                    .timeout(MEMORY_READ_BUDGET),
            )
            .send()
            .await
            .map_err(|err| format!("读取内核内存失败: {err}"))?;

        let status = response.status();
        if !status.is_success() {
            // Drain so the pooled connection stays reusable.
            let _ = response.text().await;
            log::debug!("内核 /memory 返回 HTTP {status}，使用空快照");
            return Ok(memory_fallback());
        }

        let mut response = response;
        let mut buffer: Vec<u8> = Vec::new();
        let deadline = Instant::now() + MEMORY_READ_BUDGET;

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }

            match tokio::time::timeout(remaining, response.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    buffer.extend_from_slice(&chunk);
                    if let Some(sample) = first_json_object(&buffer) {
                        return Ok(sample);
                    }
                }
                // Stream closed cleanly: parse whatever we already have.
                Ok(Ok(None)) => break,
                Ok(Err(err)) => {
                    log::debug!("读取内核 /memory 流失败: {err}");
                    break;
                }
                // Budget exhausted — expected, the stream never ends by itself.
                Err(_) => break,
            }
        }

        match first_json_object(&buffer) {
            Some(sample) => Ok(sample),
            None => {
                log::debug!("内核 /memory 未返回可用样本，使用空快照");
                Ok(memory_fallback())
            }
        }
    }

    /* ------------------------------ helpers ---------------------------- */

    async fn put_empty(&self, path: &str, context: &str) -> Result<(), String> {
        let response = self
            .auth(shared_client().put(self.endpoint(path)))
            .send()
            .await
            .map_err(|err| format!("{context}: {err}"))?;

        expect_success(response, context).await
    }

    async fn post_empty(&self, path: &str, context: &str) -> Result<(), String> {
        let response = self
            .auth(shared_client().post(self.endpoint(path)))
            .send()
            .await
            .map_err(|err| format!("{context}: {err}"))?;

        expect_success(response, context).await
    }

    async fn get_json(&self, path: &str, context: &str) -> Result<Value, String> {
        let response = self
            .auth(shared_client().get(self.endpoint(path)))
            .send()
            .await
            .map_err(|err| format!("{context}: {err}"))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(format!("{context}: HTTP {status} {body}")
                .trim_end()
                .to_string());
        }

        response
            .json::<Value>()
            .await
            .map_err(|err| format!("{context}: 解析响应失败: {err}"))
    }
}

/* ------------------------------------------------------------------------- *
 * Helpers
 * ------------------------------------------------------------------------- */

async fn expect_success(response: reqwest::Response, context: &str) -> Result<(), String> {
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }

    let body = response.text().await.unwrap_or_default();
    if body.is_empty() {
        Err(format!("{context}: HTTP {status}"))
    } else {
        Err(format!("{context}: HTTP {status} — {body}"))
    }
}

/// Zeroed `/memory` snapshot, matching `MemorySnapshot::default()` on the wire.
fn memory_fallback() -> Value {
    json!({ "inuse": 0, "oslimit": 0 })
}

/// First complete JSON object in a (possibly still-growing) NDJSON buffer.
///
/// Only lines that parse as a JSON object count: the streaming endpoint emits
/// one object per tick, and a half-received line must be skipped rather than
/// turned into a parse error.
fn first_json_object(buffer: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(buffer);
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
            continue;
        }
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
            return Some(Value::Object(map));
        }
    }
    None
}

/// Percent-encode one path segment (proxy group names are user data: CJK,
/// spaces, emoji flags). Unreserved characters are kept verbatim.
pub fn encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/* ------------------------------------------------------------------------- *
 * Tests
 * ------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_builds_loopback_base_url() {
        let client = ControllerClient::new(9090, "");
        assert_eq!(client.base_url(), "http://127.0.0.1:9090");
        assert!(!client.has_secret());
        assert_eq!(client.endpoint("/configs"), "http://127.0.0.1:9090/configs");
    }

    #[test]
    fn blank_secret_is_treated_as_absent() {
        assert!(!ControllerClient::new(9090, "").has_secret());
        assert!(!ControllerClient::new(9090, "   ").has_secret());
        assert!(ControllerClient::new(9090, "s3cret").has_secret());
    }

    #[test]
    fn encode_component_keeps_unreserved_bytes() {
        assert_eq!(encode_component("PROXY"), "PROXY");
        assert_eq!(encode_component("AUTO-1_x.y~z"), "AUTO-1_x.y~z");
    }

    #[test]
    fn encode_component_escapes_reserved_and_unicode() {
        assert_eq!(encode_component("a b"), "a%20b");
        assert_eq!(encode_component("a/b"), "a%2Fb");
        assert_eq!(
            encode_component("节点选择"),
            "%E8%8A%82%E7%82%B9%E9%80%89%E6%8B%A9"
        );
        assert_eq!(
            encode_component("🇭🇰 HK 01"),
            "%F0%9F%87%AD%F0%9F%87%B0%20HK%2001"
        );
    }

    #[test]
    fn clones_share_the_traffic_meter() {
        let client = ControllerClient::new(9090, "");
        let clone = client.clone();
        assert!(Arc::ptr_eq(&client.traffic, &clone.traffic));
    }

    #[test]
    fn default_probe_constants_are_sane() {
        assert!(DEFAULT_TEST_URL.starts_with("https://"));
        assert!(DEFAULT_TEST_TIMEOUT_MS >= 1000);
    }

    #[test]
    fn first_json_object_reads_the_first_complete_line() {
        assert_eq!(
            first_json_object(b"{\"inuse\":1024,\"oslimit\":0}\n{\"inuse\":2048,\"oslimit\":0}\n"),
            Some(json!({ "inuse": 1024, "oslimit": 0 })),
            "the first sample wins; later ticks are ignored"
        );
        assert_eq!(
            first_json_object(b"{\"inuse\":12"),
            None,
            "a half-received line must not be parsed"
        );
        assert_eq!(
            first_json_object(b"not json\n{\"inuse\":7,\"oslimit\":9}"),
            Some(json!({ "inuse": 7, "oslimit": 9 }))
        );
        assert_eq!(first_json_object(b""), None);
    }

    #[test]
    fn memory_fallback_is_a_safe_zero_snapshot() {
        assert_eq!(memory_fallback(), json!({ "inuse": 0, "oslimit": 0 }));
        // Serialises exactly like `MemorySnapshot::default()`.
        assert_eq!(memory_fallback().to_string(), "{\"inuse\":0,\"oslimit\":0}");
    }
}
