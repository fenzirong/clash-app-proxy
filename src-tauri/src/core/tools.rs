//! Toolbox: OS integration + outbound network probes.
//!
//! Everything the "工具箱" page needs that is *not* part of the core lifecycle:
//!
//! | function                       | platform | what it does                                    |
//! |--------------------------------|----------|-------------------------------------------------|
//! | [`apply_auto_launch`]          | all      | login autostart (registry / `.desktop` / no-op) |
//! | [`check_ip_info`]              | all      | IP + geo lookup, direct or through the mixed port |
//! | [`check_connectivity`]         | all      | 8-target reachability matrix through the proxy  |
//! | [`check_core_latest_release`]  | all      | newest Mihomo tag + platform asset              |
//! | [`download_core_bytes`]        | all      | release lookup + archive bytes (proxy aware)    |
//! | [`install_core_bytes`]         | desktop  | unpack an archive into the data dir             |
//! | [`download_mihomo_core`]       | desktop  | the two steps above in one call                 |
//! | [`open_data_dir`]              | desktop  | reveal the data folder                          |
//! | [`run_uwp_loopback_exempt`]    | windows  | list UWP loopback exemptions                    |
//! | [`webdav_put`] / [`webdav_get`]| all      | WebDAV backup upload / download                  |
//!
//! Design rules
//! ------------
//! * **Never panic.** Every entry point returns `Result` or a struct with an
//!   `error` field; a dead network, a missing binary or an unusual platform
//!   downgrades to an explanatory value instead of a crash.
//! * **Loopback only when proxying.** The probe clients set
//!   `reqwest::Proxy::all("http://127.0.0.1:<mixed_port>")` explicitly and switch
//!   environment proxies off with `no_proxy()`, so a probe can never bounce off a
//!   corporate proxy the user did not configure here.
//! * **Android is a first-class `cfg`.** Anything that shells out is guarded to
//!   Windows/Linux; on Android the functions return a descriptive value.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde_json::Value;

use crate::models::{ConnectivityTargetResult, CoreReleaseInfo, IpInfoResult, WebDavConfig};

/// Value name written under `HKCU\...\Run`.
pub const AUTO_LAUNCH_VALUE_NAME: &str = "ClashAppProxy";

/// `~/.config/autostart/<file>` on Linux.
pub const AUTOSTART_FILE_NAME: &str = "clash-app-proxy.desktop";

/// Default remote file name used when the config leaves it blank.
pub const DEFAULT_BACKUP_FILE_NAME: &str = "clash-app-proxy-backup.json";

/// Primary IP lookup (works from the CN network without a key).
pub const IPINFO_PRIMARY: &str = "https://ipwho.is/";
/// Fallback IP lookup.
pub const IPINFO_FALLBACK: &str = "https://ipapi.co/json/";

/// Latest Mihomo release metadata.
pub const MIHOMO_RELEASES_API: &str =
    "https://api.github.com/repos/MetaCubeX/mihomo/releases/latest";

/// GitHub rejects requests without a User-Agent.
const GITHUB_USER_AGENT: &str = "clash-app-proxy";

/// Per-target budget for the connectivity matrix.
const PROBE_TIMEOUT: Duration = Duration::from_secs(6);
/// IP lookup budget.
const IP_LOOKUP_TIMEOUT: Duration = Duration::from_secs(8);
/// Release metadata budget.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(15);
/// Core download budget (a ~15 MB binary on a slow line).
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
/// WebDAV transfer budget.
const WEBDAV_TIMEOUT: Duration = Duration::from_secs(60);

/// How many times a core-binary replacement is retried.
///
/// Windows keeps an exclusive handle on a just-terminated `mihomo.exe` for a few
/// milliseconds, so the first `rename`/`write` right after `stop()` can still fail
/// with "另一个程序正在使用此文件". A short bounded retry wins that race without
/// delaying the successful path at all.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const CORE_REPLACE_ATTEMPTS: u32 = 8;
/// Delay between those replacement attempts.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const CORE_REPLACE_DELAY: Duration = Duration::from_millis(150);

/// The connectivity matrix, in display order.
const CONNECTIVITY_TARGETS: [(&str, &str); 8] = [
    ("Google", "https://www.google.com/generate_204"),
    ("GitHub", "https://github.com"),
    ("YouTube", "https://www.youtube.com"),
    ("OpenAI / ChatGPT", "https://chatgpt.com"),
    ("Claude", "https://claude.ai"),
    ("Netflix", "https://www.netflix.com"),
    ("Telegram", "https://web.telegram.org"),
    ("Cloudflare", "https://www.cloudflare.com/cdn-cgi/trace"),
];

/* ------------------------------------------------------------------------- *
 * Autostart
 * ------------------------------------------------------------------------- */

/// Register (or remove) the application for login autostart.
///
/// * **Windows** — writes/deletes
///   `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\ClashAppProxy`. HKCU
///   needs no elevation, which keeps the toggle usable from a normal session.
/// * **Linux** — writes/removes `~/.config/autostart/clash-app-proxy.desktop`
///   (XDG autostart, honoured by GNOME/KDE/XFCE).
/// * **Android / iOS** — no desktop login concept: a no-op success.
///
/// Deleting an entry that does not exist is a success, so the call is idempotent
/// in both directions.
pub fn apply_auto_launch(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        return windows_autostart::apply(enabled);
    }

    #[cfg(target_os = "linux")]
    {
        return linux_autostart::apply(enabled);
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = enabled;
        Ok(())
    }
}

#[cfg(target_os = "windows")]
mod windows_autostart {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    use winreg::RegKey;

    use super::AUTO_LAUNCH_VALUE_NAME;

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    pub fn apply(enabled: bool) -> Result<(), String> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);

        if !enabled {
            let key = hkcu
                .open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
                .map_err(|err| format!("打开开机自启注册表项失败: {err}"))?;
            return match key.delete_value(AUTO_LAUNCH_VALUE_NAME) {
                Ok(()) => {
                    log::info!("已移除开机自启项");
                    Ok(())
                }
                // Nothing to delete: the desired end state already holds.
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(format!("删除开机自启项失败: {err}")),
            };
        }

        let exe = std::env::current_exe()
            .map_err(|err| format!("获取当前程序路径失败，无法设置开机自启: {err}"))?;
        // Quoted so a path with spaces (`C:\Program Files\...`) stays one token.
        // `--silent` boots straight into the tray: login must never flash a window.
        let command = format!("\"{}\" --silent", exe.display());

        let (key, _) = hkcu
            .create_subkey(RUN_KEY)
            .map_err(|err| format!("打开开机自启注册表项失败: {err}"))?;
        key.set_value(AUTO_LAUNCH_VALUE_NAME, &command)
            .map_err(|err| format!("写入开机自启项失败: {err}"))?;

        log::info!("已设置开机自启: {command}");
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod linux_autostart {
    use std::path::PathBuf;

    use super::AUTOSTART_FILE_NAME;

    /// `$XDG_CONFIG_HOME/autostart` or `$HOME/.config/autostart`.
    fn autostart_dir() -> Result<PathBuf, String> {
        if let Some(base) = std::env::var_os("XDG_CONFIG_HOME") {
            let base = PathBuf::from(base);
            if !base.as_os_str().is_empty() {
                return Ok(base.join("autostart"));
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            if !home.as_os_str().is_empty() {
                return Ok(home.join(".config").join("autostart"));
            }
        }
        Err("无法确定用户主目录，未修改开机自启".to_string())
    }

    pub fn apply(enabled: bool) -> Result<(), String> {
        let path = autostart_dir()?.join(AUTOSTART_FILE_NAME);

        if !enabled {
            return match std::fs::remove_file(&path) {
                Ok(()) => {
                    log::info!("已移除开机自启项: {}", path.display());
                    Ok(())
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(format!("删除开机自启文件失败({}): {err}", path.display())),
            };
        }

        let exe = std::env::current_exe()
            .map_err(|err| format!("获取当前程序路径失败，无法设置开机自启: {err}"))?;

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("创建 autostart 目录失败({}): {err}", parent.display()))?;
        }

        // `--silent` boots straight into the tray: login must never flash a window.
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Clash App Proxy\nComment=Clash GUI with rule-mode per-app proxy\nExec=\"{}\" --silent\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
            exe.display()
        );
        std::fs::write(&path, entry)
            .map_err(|err| format!("写入开机自启文件失败({}): {err}", path.display()))?;

        log::info!("已设置开机自启: {}", path.display());
        Ok(())
    }
}

/* ------------------------------------------------------------------------- *
 * HTTP clients
 * ------------------------------------------------------------------------- */

/// Client with proxy support switched **off** (never inherits `HTTP_PROXY`).
fn plain_client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .map_err(|err| format!("构建 HTTP 客户端失败: {err}"))
}

/// Client that routes every request through the local mixed inbound port.
fn proxied_client(mixed_port: u16, timeout: Duration) -> Result<reqwest::Client, String> {
    proxy_endpoint_client(&format!("http://127.0.0.1:{mixed_port}"), timeout)
}

/// A proxy value copied out of the OS settings may be a bare `host:port`
/// (`127.0.0.1:7890`) or a per-protocol list survivor; `reqwest::Proxy::all`
/// needs an absolute URL, so a scheme is added when the platform omits one.
fn ensure_proxy_scheme(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim();
    let lower = trimmed.to_ascii_lowercase();
    for scheme in [
        "http://",
        "https://",
        "socks5h://",
        "socks5://",
        "socks4://",
        "socks://",
    ] {
        if lower.starts_with(scheme) {
            return trimmed.to_string();
        }
    }
    format!("http://{trimmed}")
}

/// Client pinned to one explicit proxy endpoint (loopback or system proxy).
///
/// `no_proxy()` is deliberately **not** called here: it would clear the proxy
/// that was just attached. Environment proxies are only ever consulted when the
/// caller passes `None` and this function is out of the picture.
fn proxy_endpoint_client(proxy_url: &str, timeout: Duration) -> Result<reqwest::Client, String> {
    let endpoint = ensure_proxy_scheme(proxy_url);
    let proxy = reqwest::Proxy::all(&endpoint)
        .map_err(|err| format!("构建代理失败({endpoint}): {err}"))?;

    reqwest::Client::builder()
        .proxy(proxy)
        .timeout(timeout)
        .build()
        .map_err(|err| format!("构建代理 HTTP 客户端失败({endpoint}): {err}"))
}

/// `Some(client)` for the preferred proxy, `None` when the caller asked for direct.
fn preferred_client(
    proxy_url: Option<&str>,
    timeout: Duration,
) -> Option<Result<reqwest::Client, String>> {
    proxy_url
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| proxy_endpoint_client(value, timeout))
}

fn elapsed_ms(since: Instant) -> u32 {
    u32::try_from(since.elapsed().as_millis()).unwrap_or(u32::MAX)
}

fn text_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

/* ------------------------------------------------------------------------- *
 * IP info
 * ------------------------------------------------------------------------- */

/// Look up the current outbound IP, directly or through the mixed inbound.
///
/// Tries [`IPINFO_PRIMARY`] first and [`IPINFO_FALLBACK`] second. A failure never
/// panics: the returned struct carries the collected reason in `error` plus the
/// measured latency, which is exactly what the UI wants to show.
pub async fn check_ip_info(via_proxy: bool, mixed_port: u16) -> IpInfoResult {
    let mut result = IpInfoResult {
        via_proxy,
        ..IpInfoResult::default()
    };

    let client = match if via_proxy {
        proxied_client(mixed_port, IP_LOOKUP_TIMEOUT)
    } else {
        plain_client(IP_LOOKUP_TIMEOUT)
    } {
        Ok(client) => client,
        Err(err) => {
            result.error = Some(err);
            return result;
        }
    };

    let started = Instant::now();
    let mut reasons: Vec<String> = Vec::new();

    let sources: [(&str, fn(&Value) -> Option<IpInfoResult>); 2] =
        [(IPINFO_PRIMARY, parse_ipwho), (IPINFO_FALLBACK, parse_ipapi)];

    for (url, parse) in sources {
        match client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
        {
            Ok(response) => {
                let status = response.status();
                if !status.is_success() {
                    reasons.push(format!("{url} HTTP {status}"));
                    continue;
                }
                match response.json::<Value>().await {
                    Ok(payload) => match parse(&payload) {
                        Some(mut parsed) => {
                            parsed.latency_ms = elapsed_ms(started);
                            parsed.via_proxy = via_proxy;
                            return parsed;
                        }
                        None => reasons.push(format!("{url} 返回了无法识别的内容")),
                    },
                    Err(err) => reasons.push(format!("{url} 解析失败: {err}")),
                }
            }
            Err(err) => reasons.push(format!("{url} 请求失败: {err}")),
        }
    }

    result.latency_ms = elapsed_ms(started);
    result.error = Some(if reasons.is_empty() {
        "IP 查询失败".to_string()
    } else {
        reasons.join("；")
    });
    result
}

/// `ipwho.is` payload: `{ success, ip, country, region, city, connection: { isp } }`.
fn parse_ipwho(payload: &Value) -> Option<IpInfoResult> {
    if payload.get("success").and_then(Value::as_bool) == Some(false) {
        return None;
    }

    let ip = text_of(payload, "ip");
    if ip.is_empty() {
        return None;
    }

    Some(IpInfoResult {
        ip,
        country: text_of(payload, "country"),
        region: text_of(payload, "region"),
        city: text_of(payload, "city"),
        isp: payload
            .get("connection")
            .map(|connection| text_of(connection, "isp"))
            .unwrap_or_default(),
        ..IpInfoResult::default()
    })
}

/// `ipapi.co` payload: `{ ip, country_name, region, city, org }`.
fn parse_ipapi(payload: &Value) -> Option<IpInfoResult> {
    if payload.get("error").and_then(Value::as_bool) == Some(true) {
        return None;
    }

    let ip = text_of(payload, "ip");
    if ip.is_empty() {
        return None;
    }

    let isp = {
        let org = text_of(payload, "org");
        if org.is_empty() {
            text_of(payload, "org_name")
        } else {
            org
        }
    };

    Some(IpInfoResult {
        ip,
        country: text_of(payload, "country_name"),
        region: text_of(payload, "region"),
        city: text_of(payload, "city"),
        isp,
        ..IpInfoResult::default()
    })
}

/* ------------------------------------------------------------------------- *
 * Connectivity matrix
 * ------------------------------------------------------------------------- */

/// Probe every target in [`CONNECTIVITY_TARGETS`] concurrently through the local
/// mixed inbound, each with its own [`PROBE_TIMEOUT`].
///
/// The result is always the full matrix in declaration order (one entry per
/// target) so the UI grid never shifts: a worker that failed to run simply reports
/// `ok: false` with a reason.
pub async fn check_connectivity(mixed_port: u16) -> Vec<ConnectivityTargetResult> {
    let client = match proxied_client(mixed_port, PROBE_TIMEOUT) {
        Ok(client) => client,
        Err(err) => {
            return CONNECTIVITY_TARGETS
                .iter()
                .map(|(name, url)| ConnectivityTargetResult {
                    name: (*name).to_string(),
                    url: (*url).to_string(),
                    ok: false,
                    status_code: 0,
                    latency_ms: 0,
                    detail: err.clone(),
                })
                .collect();
        }
    };

    let mut set = tokio::task::JoinSet::new();
    for (index, (name, url)) in CONNECTIVITY_TARGETS.iter().enumerate() {
        let client = client.clone();
        let name = (*name).to_string();
        let url = (*url).to_string();
        set.spawn(async move { (index, probe_target(&client, name, url).await) });
    }

    let mut slots: Vec<Option<ConnectivityTargetResult>> =
        (0..CONNECTIVITY_TARGETS.len()).map(|_| None).collect();

    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((index, result)) => {
                if let Some(slot) = slots.get_mut(index) {
                    *slot = Some(result);
                }
            }
            // A panicking/cancelled worker must not lose its row.
            Err(err) => log::warn!("连通性探测任务失败: {err}"),
        }
    }

    slots
        .into_iter()
        .enumerate()
        .map(|(index, slot)| {
            slot.unwrap_or_else(|| ConnectivityTargetResult {
                name: CONNECTIVITY_TARGETS[index].0.to_string(),
                url: CONNECTIVITY_TARGETS[index].1.to_string(),
                ok: false,
                status_code: 0,
                latency_ms: 0,
                detail: "探测未完成".to_string(),
            })
        })
        .collect()
}

async fn probe_target(
    client: &reqwest::Client,
    name: String,
    url: String,
) -> ConnectivityTargetResult {
    let started = Instant::now();
    let mut result = ConnectivityTargetResult {
        name,
        url: url.clone(),
        ..ConnectivityTargetResult::default()
    };

    match client
        .get(&url)
        .header(reqwest::header::ACCEPT, "*/*")
        .timeout(PROBE_TIMEOUT)
        .send()
        .await
    {
        Ok(response) => {
            let status = response.status().as_u16();
            result.status_code = status;
            // Any real HTTP answer below 500 means the route works (a 403 from
            // Cloudflare still proves reachability); 5xx means the far end broke.
            result.ok = status > 0 && status < 500;
            result.latency_ms = elapsed_ms(started);
            result.detail = format!("HTTP {status}");
        }
        Err(err) => {
            result.latency_ms = elapsed_ms(started);
            result.detail = describe_request_error(&err);
        }
    }

    result
}

fn describe_request_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "timeout".to_string()
    } else if err.is_connect() {
        format!("connect error: {err}")
    } else if err.is_body() || err.is_decode() {
        format!("decode error: {err}")
    } else if err.is_request() {
        format!("request error: {err}")
    } else {
        err.to_string()
    }
}

/* ------------------------------------------------------------------------- *
 * Core manager: release lookup + download + extract
 * ------------------------------------------------------------------------- */

/// `1.18.0` for `Mihomo Meta v1.18.0 linux amd64 ...` and for `v1.18.0`.
///
/// Used both for the current binary (`mihomo -v` output) and for the release tag,
/// so the comparison is "does the version component differ".
pub fn normalize_version(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let token = trimmed
        .split_whitespace()
        .find(|part| part.contains('.') && part.chars().any(|ch| ch.is_ascii_digit()))
        .unwrap_or(trimmed);

    token
        .trim_start_matches(|ch| ch == 'v' || ch == 'V')
        .trim()
        .to_string()
}

/// `(asset keyword, expected archive extension)` for the current platform.
///
/// `None` means "this platform has no downloadable core" (Android/iOS/macOS),
/// which the caller turns into an explanatory error.
pub fn platform_asset_matcher() -> Option<(&'static str, &'static str)> {
    #[cfg(target_os = "windows")]
    {
        return Some(("windows-amd64", "zip"));
    }

    #[cfg(target_os = "linux")]
    {
        return Some(match std::env::consts::ARCH {
            "aarch64" => ("linux-arm64", "gz"),
            "arm" => ("linux-armv7", "gz"),
            "x86" => ("linux-386", "gz"),
            _ => ("linux-amd64", "gz"),
        });
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        None
    }
}

/// Pick the asset whose name matches `keyword`, preferring `extension`.
fn select_asset(assets: &[Value], keyword: &str, extension: &str) -> Option<(String, String)> {
    let wanted_suffix = format!(".{extension}");
    let mut fallback: Option<(String, String)> = None;

    for asset in assets {
        let name = asset.get("name").and_then(Value::as_str).unwrap_or("");
        let url = asset
            .get("browser_download_url")
            .and_then(Value::as_str)
            .unwrap_or("");

        if name.is_empty() || url.is_empty() || !name.contains(keyword) {
            continue;
        }

        if name.to_ascii_lowercase().ends_with(&wanted_suffix) {
            return Some((name.to_string(), url.to_string()));
        }
        if fallback.is_none() {
            fallback = Some((name.to_string(), url.to_string()));
        }
    }

    fallback
}

/// Fetch + validate the release document with one client.
///
/// Errors carry no URL prefix: callers already know which route failed and add
/// the context themselves when they compose the final message.
async fn fetch_release_payload(client: &reqwest::Client) -> Result<Value, String> {
    let response = client
        .get(MIHOMO_RELEASES_API)
        .header(reqwest::header::USER_AGENT, GITHUB_USER_AGENT)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|err| format!("请求失败: {err}"))?;

    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!("HTTP {status} {}", body.trim()).trim_end().to_string());
    }

    response
        .json::<Value>()
        .await
        .map_err(|err| format!("解析响应失败: {err}"))
}

/// Query the newest Mihomo release and resolve the asset for this platform.
///
/// `proxy_url` is the route the caller would like to use (the running core's
/// mixed port, or the system proxy). A censored network can reach GitHub only
/// through such a proxy, while a proxy left over from a crashed session can be
/// dead — so **direct is always attempted afterwards** and the first success
/// wins. Both failures are reported together when neither works.
pub async fn check_core_latest_release(
    current_version: &str,
    proxy_url: Option<&str>,
) -> Result<CoreReleaseInfo, String> {
    let (keyword, extension) = platform_asset_matcher().ok_or_else(|| {
        format!(
            "当前平台({}/{})暂不支持自动更新内核，请手动替换内核文件",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;

    let mut reasons: Vec<String> = Vec::new();
    let mut payload: Option<Value> = None;

    if let Some(client) = preferred_client(proxy_url, RELEASE_TIMEOUT) {
        let endpoint = ensure_proxy_scheme(proxy_url.unwrap_or_default());
        match client {
            Ok(client) => match fetch_release_payload(&client).await {
                Ok(value) => {
                    log::info!("通过代理 {endpoint} 查询 Mihomo 最新版本成功");
                    payload = Some(value);
                }
                Err(err) => {
                    log::warn!("通过代理 {endpoint} 查询 Mihomo 最新版本失败，改用直连: {err}");
                    reasons.push(format!("经代理 {endpoint}: {err}"));
                }
            },
            Err(err) => {
                log::warn!("代理 {endpoint} 不可用，改用直连: {err}");
                reasons.push(format!("代理不可用({endpoint}): {err}"));
            }
        }
    }

    if payload.is_none() {
        let client = plain_client(RELEASE_TIMEOUT)?;
        match fetch_release_payload(&client).await {
            Ok(value) => payload = Some(value),
            Err(err) => reasons.push(format!("直连: {err}")),
        }
    }

    let payload = payload.ok_or_else(|| {
        format!("查询 Mihomo 最新版本失败: {}", reasons.join("；")).trim_end().to_string()
    })?;

    let tag = text_of(&payload, "tag_name");
    let published_at = text_of(&payload, "published_at");
    let assets = payload
        .get("assets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let (asset_name, download_url) =
        select_asset(&assets, keyword, extension).ok_or_else(|| {
            format!("最新发布中没有匹配 {keyword} 的资源，请手动下载内核")
        })?;

    let latest_version = normalize_version(&tag);
    let current = normalize_version(current_version);
    let has_update =
        !latest_version.is_empty() && (current.is_empty() || current != latest_version);

    Ok(CoreReleaseInfo {
        current_version: current,
        latest_version,
        download_url,
        asset_name,
        published_at,
        has_update,
    })
}

/// A downloaded core archive, still packed.
///
/// Splitting "fetch" from "install" is what makes a live upgrade safe: the slow,
/// network-bound half runs while the user's proxy is still up, and the child is
/// only stopped for the few milliseconds needed to overwrite its binary.
#[derive(Debug, Clone)]
pub struct CoreArchive {
    /// Release asset file name, e.g. `mihomo-windows-amd64-v1.19.1.zip`.
    pub asset_name: String,
    /// Absolute URL the bytes came from (logged, not persisted).
    pub download_url: String,
    /// Raw archive payload.
    pub bytes: Vec<u8>,
}

/// Read one download URL into memory through a single client.
async fn fetch_archive_bytes(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let response = client
        .get(url)
        .header(reqwest::header::USER_AGENT, GITHUB_USER_AGENT)
        .send()
        .await
        .map_err(|err| format!("请求失败: {err}"))?;

    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }

    let bytes = response
        .bytes()
        .await
        .map_err(|err| format!("读取内核数据失败: {err}"))?;
    if bytes.is_empty() {
        return Err("下载到的内核文件为空".to_string());
    }

    Ok(bytes.to_vec())
}

/// Resolve the newest release and download its archive into memory.
///
/// Proxy first, direct second — see [`check_core_latest_release`]. No file in the
/// data directory is touched, so this is safe to call while the core is running.
pub async fn download_core_bytes(proxy_url: Option<&str>) -> Result<CoreArchive, String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = proxy_url;
        return Err(
            "移动端内核由系统 VpnService 内置托管，不支持自动下载替换，请通过应用安装包更新"
                .to_string(),
        );
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let release = check_core_latest_release("", proxy_url).await?;
        let mut reasons: Vec<String> = Vec::new();

        if let Some(client) = preferred_client(proxy_url, DOWNLOAD_TIMEOUT) {
            let endpoint = ensure_proxy_scheme(proxy_url.unwrap_or_default());
            match client {
                Ok(client) => match fetch_archive_bytes(&client, &release.download_url).await {
                    Ok(bytes) => {
                        log::info!("通过代理 {endpoint} 下载内核成功 ({} 字节)", bytes.len());
                        return Ok(CoreArchive {
                            asset_name: release.asset_name,
                            download_url: release.download_url,
                            bytes,
                        });
                    }
                    Err(err) => {
                        log::warn!("通过代理 {endpoint} 下载内核失败，改用直连: {err}");
                        reasons.push(format!("经代理 {endpoint}: {err}"));
                    }
                },
                Err(err) => {
                    log::warn!("代理 {endpoint} 不可用，改用直连下载: {err}");
                    reasons.push(format!("代理不可用({endpoint}): {err}"));
                }
            }
        }

        let client = plain_client(DOWNLOAD_TIMEOUT)?;
        let bytes = fetch_archive_bytes(&client, &release.download_url)
            .await
            .map_err(|err| {
                let combined = if reasons.is_empty() {
                    format!("下载内核失败: {err}")
                } else {
                    format!("下载内核失败: {err}（{}）", reasons.join("；"))
                };
                combined.trim_end().to_string()
            })?;

        Ok(CoreArchive {
            asset_name: release.asset_name,
            download_url: release.download_url,
            bytes,
        })
    }
}

/// Unpack an already-downloaded archive into `<data_dir>/mihomo[.exe]`.
///
/// The running child must be stopped beforehand: on Windows an active
/// `mihomo.exe` holds an exclusive handle and the replacement cannot be written.
/// [`replace_binary`] additionally retries, because the handle is not always
/// released the instant `stop()` returns.
pub fn install_core_bytes(
    data_dir: &Path,
    asset_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = (data_dir, asset_name, bytes);
        return Err(
            "移动端内核由系统 VpnService 内置托管，不支持自动下载替换，请通过应用安装包更新"
                .to_string(),
        );
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        std::fs::create_dir_all(data_dir)
            .map_err(|err| format!("创建数据目录失败({}): {err}", data_dir.display()))?;

        extract_core(data_dir, asset_name, bytes)
    }
}

/// Download the newest Mihomo binary and place it at `<data_dir>/mihomo[.exe]`.
///
/// * Windows — the release ships a `.zip`; extraction uses PowerShell's
///   `Expand-Archive`, so no extra crate is needed.
/// * Linux — the release ships a `.gz`; `gzip -d` + mode `0o755`.
/// * Android/iOS — the core is embedded and driven by `VpnService`, so this is an
///   informative error rather than a silent no-op.
///
/// Convenience wrapper around [`download_core_bytes`] + [`install_core_bytes`].
/// Callers that must keep the core running during the download (see
/// `AppState::download_mihomo_core`) use those two directly.
pub async fn download_mihomo_core(
    data_dir: &Path,
    proxy_url: Option<&str>,
) -> Result<PathBuf, String> {
    let archive = download_core_bytes(proxy_url).await?;
    install_core_bytes(data_dir, &archive.asset_name, &archive.bytes)
}

/// Move the freshly extracted binary into place, tolerating a short file lock.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn replace_binary(source: &Path, target: &Path) -> Result<(), String> {
    let mut last = format!("未能写入 {}", target.display());

    for attempt in 0..CORE_REPLACE_ATTEMPTS {
        // `remove_file` may legitimately fail with NotFound on a first install.
        let _ = std::fs::remove_file(target);

        match std::fs::rename(source, target) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last = format!("{}: {err}", target.display());
            }
        }

        // A copy works over an existing file and keeps `source` for a retry.
        if let Ok(bytes) = std::fs::read(source) {
            if std::fs::write(target, &bytes).is_ok() {
                return Ok(());
            }
        }

        if attempt + 1 < CORE_REPLACE_ATTEMPTS {
            std::thread::sleep(CORE_REPLACE_DELAY);
        }
    }

    Err(format!("写入内核失败({last})"))
}

/// Unpack the downloaded archive next to the app data and return the binary path.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn extract_core(data_dir: &Path, asset_name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let lowered = asset_name.to_ascii_lowercase();

    if lowered.ends_with(".zip") {
        return extract_zip(data_dir, bytes);
    }
    if lowered.ends_with(".gz") {
        return extract_gz(data_dir, bytes);
    }

    Err(format!(
        "不支持的内核压缩格式: {asset_name}（仅支持 .zip / .gz）"
    ))
}

#[cfg(target_os = "windows")]
fn extract_zip(data_dir: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let archive = data_dir.join("mihomo-download.zip");
    let extract_dir = data_dir.join("mihomo-extract");

    std::fs::write(&archive, bytes)
        .map_err(|err| format!("写入临时压缩包失败({}): {err}", archive.display()))?;
    let _ = std::fs::remove_dir_all(&extract_dir);
    std::fs::create_dir_all(&extract_dir)
        .map_err(|err| format!("创建解压目录失败({}): {err}", extract_dir.display()))?;

    let script = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        powershell_quote(&archive),
        powershell_quote(&extract_dir)
    );

    let mut command = std::process::Command::new("powershell");
    command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);

    // No console flash: the Tauri process is a GUI subsystem binary, so a child
    // console app would otherwise pop a black window for the whole unzip.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let output = command
        .output()
        .map_err(|err| format!("调用 PowerShell 解压失败: {err}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let _ = std::fs::remove_dir_all(&extract_dir);
        let _ = std::fs::remove_file(&archive);
        return Err(format!("解压内核失败: {stderr}"));
    }

    let mut found: Option<PathBuf> = None;
    if let Ok(entries) = std::fs::read_dir(&extract_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_exe = path
                .extension()
                .map(|ext| ext.eq_ignore_ascii_case("exe"))
                .unwrap_or(false);
            if path.is_file() && is_exe {
                found = Some(path);
                break;
            }
        }
    }

    let found = found.ok_or_else(|| "解压后未找到 mihomo.exe".to_string())?;
    let target = data_dir.join("mihomo.exe");
    replace_binary(&found, &target)?;

    let _ = std::fs::remove_dir_all(&extract_dir);
    let _ = std::fs::remove_file(&archive);

    log::info!("内核已更新: {}", target.display());
    Ok(target)
}

#[cfg(all(not(target_os = "windows"), not(any(target_os = "android", target_os = "ios"))))]
fn extract_zip(_data_dir: &Path, _bytes: &[u8]) -> Result<PathBuf, String> {
    Err("当前平台不支持 zip 内核包，请手动解压后放到数据目录".to_string())
}

#[cfg(target_os = "linux")]
fn extract_gz(data_dir: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let archive = data_dir.join("mihomo-download.gz");
    std::fs::write(&archive, bytes)
        .map_err(|err| format!("写入临时压缩包失败({}): {err}", archive.display()))?;

    let output = std::process::Command::new("gzip")
        .arg("-df")
        .arg(&archive)
        .output()
        .map_err(|err| format!("调用 gzip 解压失败: {err}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let _ = std::fs::remove_file(&archive);
        return Err(format!("解压内核失败: {stderr}"));
    }

    let extracted = data_dir.join("mihomo-download");
    if !extracted.is_file() {
        return Err("解压后未找到 mihomo 可执行文件".to_string());
    }

    let target = data_dir.join("mihomo");
    replace_binary(&extracted, &target)?;

    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&target)
            .map_err(|err| format!("读取内核权限失败: {err}"))?
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&target, permissions)
            .map_err(|err| format!("设置内核可执行权限失败: {err}"))?;
    }

    log::info!("内核已更新: {}", target.display());
    Ok(target)
}

#[cfg(all(not(target_os = "linux"), not(any(target_os = "android", target_os = "ios"))))]
fn extract_gz(_data_dir: &Path, _bytes: &[u8]) -> Result<PathBuf, String> {
    Err("当前平台不支持 gzip 内核包，请手动解压后放到数据目录".to_string())
}

/// Escape a path for a PowerShell single-quoted string literal.
#[cfg(target_os = "windows")]
fn powershell_quote(path: &Path) -> String {
    path.display().to_string().replace('\'', "''")
}

/* ------------------------------------------------------------------------- *
 * Data folder / UWP
 * ------------------------------------------------------------------------- */

/// Reveal the data directory in the OS file manager.
///
/// Returns `Ok(false)` on platforms without a desktop shell (Android), so the
/// caller can toast "not supported here" instead of reporting a failure.
pub fn open_data_dir(data_dir: &Path) -> Result<bool, String> {
    #[cfg(target_os = "windows")]
    {
        std::fs::create_dir_all(data_dir)
            .map_err(|err| format!("创建数据目录失败({}): {err}", data_dir.display()))?;
        std::process::Command::new("explorer")
            .arg(data_dir)
            .spawn()
            .map_err(|err| format!("打开数据目录失败: {err}"))?;
        return Ok(true);
    }

    #[cfg(target_os = "linux")]
    {
        std::fs::create_dir_all(data_dir)
            .map_err(|err| format!("创建数据目录失败({}): {err}", data_dir.display()))?;
        std::process::Command::new("xdg-open")
            .arg(data_dir)
            .spawn()
            .map_err(|err| format!("打开数据目录失败(需要 xdg-open): {err}"))?;
        return Ok(true);
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = data_dir;
        Ok(false)
    }
}

/// List the UWP loopback exemptions (`CheckNetIsolation LoopbackExempt -s`).
///
/// Windows-only: the command does not exist elsewhere, and a readable message
/// beats an obscure "program not found" error.
pub fn run_uwp_loopback_exempt() -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        let mut command = std::process::Command::new("CheckNetIsolation.exe");
        command.args(["LoopbackExempt", "-s"]);

        // `CheckNetIsolation.exe` is a console app: without CREATE_NO_WINDOW a
        // black console flashes on every tools-page refresh.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let output = command
            .output()
            .map_err(|err| format!("调用 CheckNetIsolation 失败: {err}"))?;

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

        if !output.status.success() && stdout.is_empty() {
            return Err(if stderr.is_empty() {
                "UWP 回环豁免查询失败".to_string()
            } else {
                format!("UWP 回环豁免查询失败: {stderr}")
            });
        }

        if stdout.is_empty() {
            return Ok("UWP 回环豁免列表为空（当前没有应用被豁免）".to_string());
        }

        return Ok(stdout);
    }

    #[cfg(not(target_os = "windows"))]
    {
        Ok(format!(
            "UWP 回环豁免仅适用于 Windows，当前系统为 {}，无需处理",
            std::env::consts::OS
        ))
    }
}

/* ------------------------------------------------------------------------- *
 * Elevation (TUN needs an Administrator token on Windows)
 * ------------------------------------------------------------------------- */

/// Run a console child with `CREATE_NO_WINDOW` and return its **stdout** only when
/// the command reports success.
///
/// Windows-only: `creation_flags` is a `std::os::windows` extension. The flag
/// matters because the Tauri binary is a GUI-subsystem process, so every console
/// child (`net`, `whoami`, `powershell`, …) would otherwise flash a black window
/// — and this probe runs on every Dashboard mount.
#[cfg(target_os = "windows")]
fn run_no_window(program: &str, args: &[&str]) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let output = std::process::Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Does the current process hold the privileges TUN needs?
///
/// TUN builds a virtual adapter and rewrites the system routing table, which only
/// an elevated token may do on Windows; Linux needs root (or `CAP_NET_ADMIN`);
/// Android reaches the same capability through `VpnService`, so it always answers
/// `true` and the UI never nags there.
///
/// Windows probe: `net session` is the cheapest "am I an admin?" shell test — it
/// needs the same token right and returns immediately. It cannot tell "not
/// elevated" apart from "server service stopped", so `whoami /groups` confirms
/// through the token's integrity level. The Administrators *group* SID is useless
/// here (it stays in a filtered token as deny-only), so only the high/system
/// mandatory labels count.
pub fn is_elevated() -> bool {
    #[cfg(target_os = "windows")]
    {
        if run_no_window("net", &["session"]).is_some() {
            return true;
        }

        return match run_no_window("whoami", &["/groups"]) {
            Some(stdout) => ["S-1-16-12288", "S-1-16-16384"]
                .iter()
                .any(|sid| stdout.contains(sid)),
            None => false,
        };
    }

    #[cfg(target_os = "linux")]
    {
        // `geteuid()` without pulling in `libc`: `/proc/self/status` lists
        // `Uid: <real> <effective> <saved> <fs>`, and the effective one is the
        // field capability checks consult.
        let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
            return false;
        };

        return status
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))
            .map(|rest| {
                let mut uids = rest.split_whitespace();
                let real = uids.next();
                uids.next().or(real) == Some("0")
            })
            .unwrap_or(false);
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        // Android: `VpnService` needs no root. iOS would ship its own tunnel
        // extension for the same reason.
        true
    }
}

/// Relaunch this executable with an Administrator token.
///
/// `Start-Process -Verb RunAs` is the shell's own "run as administrator" verb, so
/// the user gets the native UAC consent dialog — no self-signed helper service, no
/// scheduled task. `Ok(true)` means the elevated copy was launched and the caller
/// must shut the current instance down, otherwise both copies fight over the same
/// ports and the second core dies instantly.
pub fn relaunch_as_admin() -> Result<bool, String> {
    #[cfg(target_os = "windows")]
    {
        let exe = std::env::current_exe().map_err(|err| format!("无法定位当前程序路径: {err}"))?;
        let script = format!(
            "Start-Process -FilePath '{}' -Verb RunAs",
            powershell_quote(&exe)
        );

        let mut command = std::process::Command::new("powershell");
        command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let output = command
            .output()
            .map_err(|err| format!("调用 PowerShell 提权失败: {err}"))?;

        if output.status.success() {
            log::info!("已请求以管理员身份重启: {}", exe.display());
            return Ok(true);
        }

        // A declined consent dialog surfaces as a non-zero exit code, not as a
        // spawn failure, so the message has to cover both.
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "提权请求已取消".to_string()
        } else {
            format!("提权请求已取消或失败: {stderr}")
        });
    }

    #[cfg(not(target_os = "windows"))]
    {
        Err("当前系统不支持自动提权重启，请使用 sudo 或手动以管理员运行".to_string())
    }
}

/* ------------------------------------------------------------------------- *
 * WebDAV
 * ------------------------------------------------------------------------- */

/// `<url>/<remote_path>`, with the slashes of both halves normalised.
fn webdav_target(cfg: &WebDavConfig) -> Result<String, String> {
    let base = cfg.url.trim();
    if base.is_empty() {
        return Err("WebDAV 地址为空，请先在设置中填写".to_string());
    }

    let remote = {
        let name = cfg.remote_path.trim();
        if name.is_empty() {
            DEFAULT_BACKUP_FILE_NAME
        } else {
            name
        }
    };
    if remote.contains("..") {
        return Err("WebDAV 备份文件名非法（不允许包含 ..）".to_string());
    }

    Ok(format!(
        "{}/{}",
        base.trim_end_matches('/'),
        remote.trim_start_matches('/')
    ))
}

/// `Basic base64(user:password)`.
fn webdav_auth(cfg: &WebDavConfig) -> String {
    let raw = format!("{}:{}", cfg.username, cfg.password);
    format!("Basic {}", BASE64.encode(raw.as_bytes()))
}

/// Upload the backup JSON to the configured WebDAV collection.
pub async fn webdav_put(cfg: &WebDavConfig, body: &str) -> Result<(), String> {
    let target = webdav_target(cfg)?;
    let client = plain_client(WEBDAV_TIMEOUT)?;

    let response = client
        .put(&target)
        .header(reqwest::header::AUTHORIZATION, webdav_auth(cfg))
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )
        .body(body.to_string())
        .send()
        .await
        .map_err(|err| format!("上传 WebDAV 备份失败: {err}"))?;

    let status = response.status();
    if !status.is_success() {
        let detail = response.text().await.unwrap_or_default();
        return Err(format!("上传 WebDAV 备份失败: HTTP {status} {detail}")
            .trim_end()
            .to_string());
    }

    log::info!("WebDAV 备份已上传: {target}");
    Ok(())
}

/// Download the backup JSON from the configured WebDAV collection.
pub async fn webdav_get(cfg: &WebDavConfig) -> Result<String, String> {
    let target = webdav_target(cfg)?;
    let client = plain_client(WEBDAV_TIMEOUT)?;

    let response = client
        .get(&target)
        .header(reqwest::header::AUTHORIZATION, webdav_auth(cfg))
        .send()
        .await
        .map_err(|err| format!("下载 WebDAV 备份失败: {err}"))?;

    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err("远端没有找到备份文件，请先执行一次备份".to_string());
    }
    if !status.is_success() {
        let detail = response.text().await.unwrap_or_default();
        return Err(format!("下载 WebDAV 备份失败: HTTP {status} {detail}")
            .trim_end()
            .to_string());
    }

    let body = response
        .text()
        .await
        .map_err(|err| format!("读取 WebDAV 备份内容失败: {err}"))?;
    if body.trim().is_empty() {
        return Err("远端备份内容为空".to_string());
    }

    Ok(body)
}

/* ------------------------------------------------------------------------- *
 * Tests (offline only — no network, no registry, no destructive filesystem work)
 * ------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_version_strips_the_v_prefix_and_the_banner() {
        assert_eq!(normalize_version("v1.18.0"), "1.18.0");
        assert_eq!(normalize_version("V1.19.1"), "1.19.1");
        assert_eq!(
            normalize_version("Mihomo Meta v1.18.0 linux amd64 with go1.22.3"),
            "1.18.0"
        );
        assert_eq!(normalize_version("  "), "");
        assert_eq!(normalize_version("unreleased"), "unreleased");
    }

    #[test]
    fn proxy_endpoints_get_a_scheme_when_the_platform_omits_one() {
        assert_eq!(ensure_proxy_scheme("127.0.0.1:7890"), "http://127.0.0.1:7890");
        assert_eq!(
            ensure_proxy_scheme("  \"127.0.0.1:7890\"  "),
            "http://127.0.0.1:7890"
        );
        assert_eq!(
            ensure_proxy_scheme("http://127.0.0.1:7891"),
            "http://127.0.0.1:7891"
        );
        assert_eq!(
            ensure_proxy_scheme("SOCKS5://127.0.0.1:1080"),
            "SOCKS5://127.0.0.1:1080"
        );
    }

    #[test]
    fn preferred_client_is_none_only_without_a_usable_proxy() {
        let timeout = Duration::from_secs(1);
        assert!(preferred_client(None, timeout).is_none());
        assert!(preferred_client(Some("   "), timeout).is_none());
        assert!(preferred_client(Some("127.0.0.1:7890"), timeout).is_some());
    }

    #[test]
    fn select_asset_prefers_the_platform_archive_extension() {
        let assets = vec![
            serde_json::json!({ "name": "mihomo-windows-amd64-v1.19.0.zip", "browser_download_url": "https://example.invalid/a.zip" }),
            serde_json::json!({ "name": "mihomo-windows-amd64-v1.19.0.zip.sha256", "browser_download_url": "https://example.invalid/a.sha256" }),
            serde_json::json!({ "name": "mihomo-linux-amd64-v1.19.0.gz", "browser_download_url": "https://example.invalid/b.gz" }),
        ];

        let (name, url) = select_asset(&assets, "windows-amd64", "zip").expect("windows asset");
        assert_eq!(name, "mihomo-windows-amd64-v1.19.0.zip");
        assert_eq!(url, "https://example.invalid/a.zip");

        let (name, _) = select_asset(&assets, "linux-amd64", "gz").expect("linux asset");
        assert_eq!(name, "mihomo-linux-amd64-v1.19.0.gz");

        assert!(
            select_asset(&assets, "linux-arm64", "gz").is_none(),
            "no arm64 asset in this release"
        );
    }

    #[test]
    fn platform_matcher_matches_the_host() {
        let matcher = platform_asset_matcher();
        if cfg!(any(target_os = "windows", target_os = "linux")) {
            let (keyword, extension) = matcher.expect("desktop must have a matcher");
            assert!(
                keyword.starts_with(if cfg!(windows) { "windows" } else { "linux" }),
                "unexpected keyword {keyword}"
            );
            assert!(extension == "zip" || extension == "gz");
        } else {
            assert!(matcher.is_none(), "mobile must not advertise a download");
        }
    }

    #[test]
    fn ip_payloads_are_parsed_from_synthetic_fixtures() {
        let who = serde_json::json!({
            "success": true,
            "ip": "203.0.113.7",
            "country": "Japan",
            "region": "Tokyo",
            "city": "Chiyoda",
            "connection": { "isp": "Example ISP" }
        });
        let parsed = parse_ipwho(&who).expect("ipwho payload");
        assert_eq!(parsed.ip, "203.0.113.7");
        assert_eq!(parsed.country, "Japan");
        assert_eq!(parsed.city, "Chiyoda");
        assert_eq!(parsed.isp, "Example ISP");
        assert_eq!(parsed.latency_ms, 0);
        assert!(!parsed.via_proxy);

        let api = serde_json::json!({
            "ip": "198.51.100.9",
            "country_name": "Singapore",
            "region": "Central",
            "city": "Singapore",
            "org": "AS64500 Example"
        });
        assert_eq!(
            parse_ipapi(&api).expect("ipapi payload").isp,
            "AS64500 Example"
        );

        // Failure payloads resolve to `None` so the second source is tried.
        assert!(parse_ipwho(&serde_json::json!({ "success": false })).is_none());
        assert!(parse_ipapi(&serde_json::json!({ "error": true, "reason": "bad" })).is_none());
        assert!(parse_ipwho(&serde_json::json!({})).is_none());
    }

    #[test]
    fn webdav_target_normalises_slashes() {
        let cfg = WebDavConfig {
            enabled: true,
            url: "  https://dav.example.com/remote.php/dav/files/me/  ".to_string(),
            username: "me".to_string(),
            password: "PLACEHOLDER".to_string(),
            remote_path: "/backup.json".to_string(),
        };
        assert_eq!(
            webdav_target(&cfg).expect("target"),
            "https://dav.example.com/remote.php/dav/files/me/backup.json"
        );

        assert!(
            webdav_target(&WebDavConfig::default()).is_err(),
            "empty url must be rejected"
        );
        assert!(webdav_target(&WebDavConfig {
            url: "https://dav.example.com".to_string(),
            remote_path: "../escape.json".to_string(),
            ..WebDavConfig::default()
        })
        .is_err());
    }

    #[test]
    fn webdav_auth_is_basic_base64() {
        let cfg = WebDavConfig {
            username: "user".to_string(),
            password: "pass".to_string(),
            ..WebDavConfig::default()
        };
        assert_eq!(webdav_auth(&cfg), "Basic dXNlcjpwYXNz");
    }

    #[test]
    fn connectivity_targets_are_all_https_and_unique() {
        let mut names: Vec<&str> = CONNECTIVITY_TARGETS.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), CONNECTIVITY_TARGETS.len());
        assert!(CONNECTIVITY_TARGETS
            .iter()
            .all(|(_, url)| url.starts_with("https://")));
    }

    #[test]
    fn open_data_dir_contract_on_this_platform() {
        // The desktop variants open a window and shell out, so only the mobile
        // contract (a documented `Ok(false)`) is asserted automatically.
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            assert!(!open_data_dir(Path::new(".")).expect("open"), "mobile is a no-op");
        }
    }

    #[test]
    fn uwp_loopback_message_is_descriptive_off_windows() {
        if cfg!(target_os = "windows") {
            return;
        }
        let message = run_uwp_loopback_exempt().expect("uwp message");
        assert!(
            message.contains("Windows") || message.contains("豁免"),
            "unexpected message: {message}"
        );
    }
}
