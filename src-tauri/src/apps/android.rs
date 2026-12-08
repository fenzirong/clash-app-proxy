//! Android application discovery.
//!
//! On Android the routable identity of an application is its **package name**,
//! not a filesystem path: `VpnService` per-app routing takes
//! `Builder::addAllowedApplication` / `addDisallowedApplication` package
//! arguments, and Mihomo's `find-process-mode: always` resolves the same
//! package name for `PROCESS-NAME` rules. So every row here reports the package
//! name in both `process_name` and `executable_path`, with `pid` left empty
//! (a package can own several processes and no single PID is meaningful).
//!
//! Three sources, best-effort and in order:
//!
//! 1. `pm list packages` — works when the app is allowed to exec `pm`.
//! 2. `/data/system/packages.list` — only readable on rooted devices.
//! 3. A curated list of the apps users actually route, so the picker is never
//!    empty on a stock device.

use std::collections::HashSet;

use crate::apps::{build_discovered, merge_apps};
use crate::models::DiscoveredApp;

/// `(package_name, display_name)` for the apps people put behind a proxy.
/// Ordered by how often they are the *reason* someone installs this client.
const CURATED_APPS: &[(&str, &str)] = &[
    // browsers
    ("com.android.chrome", "Chrome"),
    ("org.mozilla.firefox", "Firefox"),
    ("com.brave.browser", "Brave"),
    ("com.microsoft.emmx", "Microsoft Edge"),
    ("com.opera.browser", "Opera"),
    ("org.chromium.chrome", "Chromium"),
    // chat
    ("org.telegram.messenger", "Telegram"),
    ("org.telegram.messenger.web", "Telegram X"),
    ("org.thunderdog.challegram", "Telegram X"),
    ("com.discord", "Discord"),
    ("com.whatsapp", "WhatsApp"),
    ("org.thoughtcrime.securesms", "Signal"),
    ("com.tencent.mm", "微信"),
    ("com.tencent.mobileqq", "QQ"),
    ("jp.naver.line.android", "LINE"),
    ("com.instagram.android", "Instagram"),
    ("com.twitter.android", "X"),
    ("com.linkedin.android", "LinkedIn"),
    ("com.facebook.katana", "Facebook"),
    ("com.facebook.orca", "Messenger"),
    // video / media
    ("com.google.android.youtube", "YouTube"),
    ("com.google.android.apps.youtube.music", "YouTube Music"),
    ("com.spotify.music", "Spotify"),
    ("com.netflix.mediaclient", "Netflix"),
    ("tv.twitch.android.app", "Twitch"),
    ("tv.danmaku.bili", "哔哩哔哩"),
    ("com.ss.android.ugc.aweme", "抖音"),
    ("com.google.android.apps.photos", "Google 相册"),
    // dev / tools
    ("com.github.android", "GitHub"),
    ("com.termux", "Termux"),
    ("com.android.vending", "Google Play 商店"),
    ("com.google.android.gms", "Google Play 服务"),
    ("com.google.android.gsf", "Google 服务框架"),
    ("com.google.android.apps.maps", "Google 地图"),
    ("com.google.android.gm", "Gmail"),
    ("com.google.android.apps.docs", "Google 云端硬盘"),
    ("com.google.android.calendar", "Google 日历"),
    ("com.openai.chatgpt", "ChatGPT"),
    ("com.anthropic.claude", "Claude"),
    ("com.huawei.appmarket", "华为应用市场"),
    // system / shell surfaces users occasionally must exclude
    ("com.android.systemui", "系统界面"),
    ("com.android.settings", "设置"),
    ("com.android.phone", "电话"),
    ("android", "Android 系统"),
];

/// Enumerate applications.
///
/// `running_only == true` narrows the result to packages whose process is live
/// right now (read from `/proc/<pid>/cmdline`, which is always available to us);
/// otherwise the full installed/curated set is returned with `is_running`
/// annotated.
pub fn list_discovered_apps(running_only: bool) -> Vec<DiscoveredApp> {
    let running = running_packages();

    let mut packages: Vec<(String, Option<String>)> = Vec::new();
    for (package, name) in CURATED_APPS {
        packages.push(((*package).to_string(), Some((*name).to_string())));
    }
    for package in installed_packages() {
        packages.push((package, None));
    }

    let mut rows = Vec::new();
    for (package, name) in packages {
        let Some(mut app) = build_discovered(&package, name.as_deref(), None) else {
            continue;
        };
        app.is_running = running.contains(&package.to_lowercase());
        // A package has no single PID; the picker keys on the package name.
        app.pid = None;

        if running_only && !app.is_running {
            continue;
        }
        rows.push(app);
    }

    merge_apps(rows)
}

/* ------------------------------------------------------------------------- *
 * Running processes — /proc/<pid>/cmdline
 * ------------------------------------------------------------------------- */

/// Package names currently alive, lowercased.
///
/// Android's `/proc/<pid>/cmdline` starts with the process name, which for an
/// app process is its package name (`com.tencent.mm`). Shell/daemon processes
/// without a dotted name are ignored — they cannot be a package target.
fn running_packages() -> HashSet<String> {
    let mut running = HashSet::new();

    let Ok(entries) = std::fs::read_dir("/proc") else {
        return running;
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str() else { continue };
        if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }

        let cmdline_path = entry.path().join("cmdline");
        let Ok(raw) = std::fs::read(&cmdline_path) else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }

        let first = raw.split(|byte| *byte == 0).next().unwrap_or_default();
        let process = String::from_utf8_lossy(first).trim().to_string();
        if process.is_empty() || !process.contains('.') {
            continue;
        }
        // Sub-processes are reported as `com.foo.bar:remote`; the routable
        // identity is the part before the colon.
        let package = process.split(':').next().unwrap_or(process.as_str());
        running.insert(package.to_lowercase());
    }

    running
}

/* ------------------------------------------------------------------------- *
 * Installed packages
 * ------------------------------------------------------------------------- */

fn installed_packages() -> Vec<String> {
    // `pm list packages` needs no special permission on a debuggable build and
    // silently fails otherwise, which is why every path is best-effort.
    for args in [vec!["list", "packages", "-3"], vec!["list", "packages"]] {
        if let Some(packages) = pm_list_packages(&args) {
            if !packages.is_empty() {
                return packages;
            }
        }
    }

    packages_list_file()
}

fn pm_list_packages(args: &[&str]) -> Option<Vec<String>> {
    let output = std::process::Command::new("pm").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }

    let mut packages = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let line = line.trim();
        let Some(package) = line.strip_prefix("package:") else {
            continue;
        };
        let package = package.trim();
        if is_plausible_package(package) {
            packages.push(package.to_string());
        }
    }
    Some(packages)
}

/// `/data/system/packages.list` — first column is the package name. Root only.
fn packages_list_file() -> Vec<String> {
    let Ok(content) = std::fs::read_to_string("/data/system/packages.list") else {
        return Vec::new();
    };

    content
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|package| is_plausible_package(package))
        .map(|package| package.to_string())
        .collect()
}

fn is_plausible_package(candidate: &str) -> bool {
    if candidate.len() < 3 || candidate.len() > 128 {
        return false;
    }
    // Must look reverse-DNS-ish: contains a dot, no spaces or slashes.
    // `android` (the system framework package) is the documented exception.
    if candidate == "android" {
        return true;
    }
    candidate.contains('.')
        && candidate
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'_')
}

/* ------------------------------------------------------------------------- *
 * Tests
 * ------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_are_validated() {
        assert!(is_plausible_package("com.android.chrome"));
        assert!(is_plausible_package("android"));
        assert!(!is_plausible_package("no-dots-here"));
        assert!(!is_plausible_package("com/foo/bar"));
        assert!(!is_plausible_package(""));
    }

    #[test]
    fn curated_rows_are_routable() {
        let apps = list_discovered_apps(false);
        assert!(!apps.is_empty(), "curated list must never be empty");

        let chrome = apps
            .iter()
            .find(|app| app.process_name == "com.android.chrome")
            .expect("chrome row");
        assert_eq!(chrome.id, "app-com.android.chrome");
        assert_eq!(chrome.executable_path, "com.android.chrome");
        assert_eq!(chrome.category, "browser");
        assert!(chrome.pid.is_none());
    }

    #[test]
    fn running_only_is_a_subset() {
        let all = list_discovered_apps(false);
        let running = list_discovered_apps(true);
        assert!(running.len() <= all.len());
        assert!(running.iter().all(|app| app.is_running));
    }
}
