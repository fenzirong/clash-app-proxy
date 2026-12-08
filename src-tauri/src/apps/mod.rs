//! Host application discovery for rule-mode per-app proxy routing.
//!
//! [`list_discovered_apps`] delegates to exactly one platform module per target
//! OS (Windows / Linux / Android) and falls back to an empty list everywhere
//! else. The platform modules only gather raw facts — display name, process
//! name, executable path, PID — while this file owns every shared rule:
//!
//! * one stable `id` per process name (`app-<slug>`),
//! * deduplication by lowercase process name (running beats installed),
//! * the `classify_app` category vocabulary used by the picker UI,
//! * a deterministic sort order (running first, then category, then name).
//!
//! Nothing here spawns a process, writes to disk, or talks to the Mihomo core;
//! the discovery surface is read-only and safe to call on a timer.

use crate::models::DiscoveredApp;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

/* ------------------------------------------------------------------------- *
 * Platform dispatch
 *
 * One `list_discovered_apps` per target OS keeps the delegation compile-time
 * and avoids a runtime `match` that would need every platform module present.
 * ------------------------------------------------------------------------- */

/// Enumerate candidate applications on this host.
///
/// `running_only == true` restricts the result to processes that are live right
/// now (the cheap, low-noise view). `false` additionally merges installed
/// applications that are not currently running, with `is_running = false`.
#[cfg(target_os = "windows")]
pub fn list_discovered_apps(running_only: bool) -> Vec<DiscoveredApp> {
    windows::list_discovered_apps(running_only)
}

/// Enumerate candidate applications on this host.
#[cfg(target_os = "linux")]
pub fn list_discovered_apps(running_only: bool) -> Vec<DiscoveredApp> {
    linux::list_discovered_apps(running_only)
}

/// Enumerate candidate applications on this host.
#[cfg(target_os = "android")]
pub fn list_discovered_apps(running_only: bool) -> Vec<DiscoveredApp> {
    android::list_discovered_apps(running_only)
}

/// Fallback for macOS / iOS and any other target: nothing is discovered, so the
/// UI can only offer the manual file picker (or the package-name editor on iOS).
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
pub fn list_discovered_apps(_running_only: bool) -> Vec<DiscoveredApp> {
    Vec::new()
}

/* ------------------------------------------------------------------------- *
 * Manual file picker
 * ------------------------------------------------------------------------- */

/// Open the native file dialog and return the picked executable as a
/// [`DiscoveredApp`] ready to be turned into an `AppProxyRule`.
///
/// Desktop only; on Android/iOS there is no meaningful "executable path" to
/// hand to the core, so this returns `None` and the UI falls back to the
/// package-name flow backed by [`list_discovered_apps`].
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn pick_executable_file() -> Option<DiscoveredApp> {
    let mut dialog = rfd::FileDialog::new().set_title("选择要分流的应用程序");

    // Desktop filter sets differ per OS; Linux binaries usually have no
    // extension at all, so the filter there is advisory only.
    #[cfg(target_os = "windows")]
    {
        dialog = dialog.add_filter("可执行文件 (*.exe)", &["exe", "bat", "cmd"]);
        dialog = dialog.add_filter("所有文件", &["*"]);
    }
    #[cfg(target_os = "linux")]
    {
        dialog = dialog.add_filter("所有文件", &["*"]);
    }

    if let Some(home) = home_directory() {
        if home.is_dir() {
            dialog = dialog.set_directory(home);
        }
    }

    let picked = dialog.pick_file()?;
    let path = normalize_path(&picked.to_string_lossy());

    build_discovered(&path, None, None)
}

/// Mobile: the picker has no filesystem view of applications.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub fn pick_executable_file() -> Option<DiscoveredApp> {
    None
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn home_directory() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("USERPROFILE").map(std::path::PathBuf::from)
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("HOME").map(std::path::PathBuf::from)
    }
}

/* ------------------------------------------------------------------------- *
 * Shared normalisation helpers (used by the platform modules)
 * ------------------------------------------------------------------------- */

#[allow(dead_code)]
pub(crate) fn normalize_path(raw: &str) -> String {
    raw.trim().trim_matches('"').trim().to_string()
}

/// `C:\Program Files\Google\Chrome\Application\chrome.exe` -> `chrome.exe`
///
/// Also accepts POSIX separators so the same helper works for `.desktop`
/// `Exec=` values on Linux and for Android package names.
#[allow(dead_code)]
pub(crate) fn process_name_of(path: &str) -> String {
    let normalized = path.trim().trim_matches('"').replace('\\', "/");
    let last = normalized
        .rsplit('/')
        .find(|segment| !segment.is_empty())
        .unwrap_or(normalized.as_str());
    last.trim().to_string()
}

/// Stable, collision-resistant-enough id for a process name.
///
/// `chrome.exe` -> `app-chrome.exe`, `com.android.chrome` -> `app-com.android.chrome`
#[allow(dead_code)]
pub(crate) fn slug_id(process_name: &str) -> String {
    let mut slug = String::with_capacity(process_name.len() + 4);
    let mut pending_dash = false;

    for ch in process_name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '.' {
            slug.push(lower);
            pending_dash = false;
        } else if !pending_dash && !slug.is_empty() {
            slug.push('-');
            pending_dash = true;
        }
    }

    let slug = slug.trim_matches('-').trim_matches('.').to_string();
    if slug.is_empty() {
        "app-unknown".to_string()
    } else {
        format!("app-{slug}")
    }
}

/// Build one normalised [`DiscoveredApp`] row.
///
/// `display_name` wins when the platform knows the human readable name
/// (registry `DisplayName`, `.desktop` `Name=`); otherwise the process name is
/// prettified. Returns `None` for rows without a usable process name.
#[allow(dead_code)]
pub(crate) fn build_discovered(
    executable_path: &str,
    display_name: Option<&str>,
    pid: Option<u32>,
) -> Option<DiscoveredApp> {
    let path = normalize_path(executable_path);
    if path.is_empty() {
        return None;
    }

    let process_name = process_name_of(&path);
    if process_name.is_empty() {
        return None;
    }

    let name = display_name
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| prettify_name(&process_name));

    let category = classify_app(&name, &process_name);

    Some(DiscoveredApp {
        id: slug_id(&process_name),
        name,
        process_name,
        executable_path: path,
        is_running: pid.is_some(),
        pid,
        icon_data_url: None,
        category,
    })
}

/// Human readable name for well-known executables, otherwise a de-slugged
/// version of the file stem.
#[allow(dead_code)]
pub(crate) fn prettify_name(process_name: &str) -> String {
    let lower = process_name.to_lowercase();
    let stem = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".bin"))
        .unwrap_or(lower.as_str());

    if let Some(known) = known_display_name(stem) {
        return known.to_string();
    }

    // `com.android.chrome` -> `com android chrome`; `my_app` -> `my app`.
    let cleaned = process_name
        .trim_end_matches(".exe")
        .replace(['_', '-', '.'], " ");
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        process_name.to_string()
    } else {
        cleaned.to_string()
    }
}

/// Display names for the executables users actually route, so the picker does
/// not show `code` / `chrome` / `com.android.chrome`.
fn known_display_name(stem: &str) -> Option<&'static str> {
    let name = match stem {
        // browsers
        "chrome" => "Google Chrome",
        "msedge" | "microsoftedge" => "Microsoft Edge",
        "firefox" => "Mozilla Firefox",
        "brave" => "Brave Browser",
        "opera" | "opera_gx" => "Opera",
        "vivaldi" => "Vivaldi",
        "chromium" => "Chromium",
        "librewolf" => "LibreWolf",
        "tor" | "torbrowser" => "Tor Browser",
        "360se" | "360chrome" => "360 浏览器",
        "sogouexplorer" => "搜狗浏览器",
        "qqbrowser" => "QQ 浏览器",
        "yandex" => "Yandex Browser",
        "arc" => "Arc",
        // dev
        "code" => "Visual Studio Code",
        "code - insiders" => "VS Code Insiders",
        "cursor" => "Cursor",
        "windsurf" => "Windsurf",
        "sublime_text" => "Sublime Text",
        "idea64" | "idea" => "IntelliJ IDEA",
        "pycharm64" | "pycharm" => "PyCharm",
        "webstorm64" | "webstorm" => "WebStorm",
        "goland64" | "goland" => "GoLand",
        "clion64" | "clion" => "CLion",
        "rustrover" | "rustrover64" => "RustRover",
        "studio64" | "studio" => "Android Studio",
        "devenv" => "Visual Studio",
        "docker desktop" | "docker" => "Docker Desktop",
        "postman" => "Postman",
        "windowsterminal" | "wt" => "Windows Terminal",
        "powershell" | "pwsh" => "PowerShell",
        "cmd" => "命令提示符",
        "nvim" | "vim" => "Neovim",
        "zed" => "Zed",
        // games
        "steam" | "steamwebhelper" => "Steam",
        "epicgameslauncher" => "Epic Games Launcher",
        "battle.net" => "Battle.net",
        "eadesktop" | "origin" => "EA App",
        "ubisoftconnect" | "uplay" => "Ubisoft Connect",
        "riotclientservices" | "riotclient" => "Riot Client",
        "minecraft" | "minecraftlauncher" => "Minecraft",
        "yuanshen" | "genshinimpact" => "原神",
        "starrail" => "崩坏：星穹铁道",
        "dota2" => "Dota 2",
        "cs2" | "csgo" => "Counter-Strike 2",
        "valorant" | "valorant-win64-shipping" => "VALORANT",
        // chat
        "telegram" => "Telegram Desktop",
        "discord" => "Discord",
        "whatsapp" | "whatsapp desktop" => "WhatsApp",
        "signal" => "Signal",
        "wechat" | "weixin" => "微信",
        "wecom" => "企业微信",
        "qq" | "qqnt" => "QQ",
        "tim" => "TIM",
        "slack" => "Slack",
        "teams" | "ms-teams" => "Microsoft Teams",
        "zoom" => "Zoom",
        "skype" => "Skype",
        "line" => "LINE",
        "element" => "Element",
        "dingtalk" => "钉钉",
        "feishu" | "lark" => "飞书",
        // media
        "spotify" => "Spotify",
        "vlc" => "VLC",
        "mpv" => "mpv",
        "potplayer" | "potplayermini64" => "PotPlayer",
        "foobar2000" => "foobar2000",
        "obs64" | "obs" => "OBS Studio",
        "cloudmusic" => "网易云音乐",
        "qqmusic" => "QQ 音乐",
        "kugou" => "酷狗音乐",
        "bilibili" | "bilibili-livehime" => "哔哩哔哩",
        "iqiyi" => "爱奇艺",
        "youku" => "优酷",
        "plex" | "plexmediaplayer" => "Plex",
        "stremio" => "Stremio",
        // android packages
        "com.android.chrome" => "Chrome",
        "com.android.vending" => "Google Play 商店",
        "com.google.android.youtube" => "YouTube",
        "com.google.android.gms" => "Google Play 服务",
        "org.telegram.messenger" => "Telegram",
        "com.discord" => "Discord",
        "com.github.android" => "GitHub",
        "com.termux" => "Termux",
        "com.twitter.android" => "X",
        "com.spotify.music" => "Spotify",
        "com.whatsapp" => "WhatsApp",
        "com.instagram.android" => "Instagram",
        "com.netflix.mediaclient" => "Netflix",
        "com.android.systemui" => "系统界面",
        "com.android.settings" => "设置",
        _ => return None,
    };
    Some(name)
}

/* ------------------------------------------------------------------------- *
 * Categorisation
 * ------------------------------------------------------------------------- */

/// Categorise an application for the picker's filter chips.
///
/// Returns one of `browser`, `dev`, `game`, `chat`, `media`, `system`, `other`.
/// Matching is case-insensitive and deliberately substring-based, because the
/// same app shows up as `chrome.exe`, `chrome`, `google-chrome-stable` and
/// `com.android.chrome` depending on the platform.
pub fn classify_app(name: &str, process_name: &str) -> String {
    let haystack = format!("{} {}", name.to_lowercase(), process_name.to_lowercase());

    // System noise first: these should never be lumped into a user-visible app
    // category even when their name accidentally contains a keyword.
    const SYSTEM: &[&str] = &[
        "svchost",
        "explorer.exe",
        "winlogon",
        "lsass",
        "csrss",
        "smss",
        "services.exe",
        "dwm.exe",
        "taskhostw",
        "runtimebroker",
        "searchhost",
        "startmenuexperiencehost",
        "shellexperiencehost",
        "textinputhost",
        "applicationframehost",
        "wmiprvse",
        "spoolsv",
        "msmpeng",
        "securityhealth",
        "system idle",
        "kernel_task",
        "launchd",
        "systemd",
        "gnome-shell",
        "plasmashell",
        "kwin",
        "xdg-desktop-portal",
        "com.android.systemui",
        "com.android.settings",
        "com.google.android.gms",
        "com.android.phone",
        "com.android.providers",
        "com.android.bluetooth",
    ];

    const BROWSER: &[&str] = &[
        "chrome",
        "chromium",
        "msedge",
        "microsoft edge",
        "firefox",
        "brave",
        "opera",
        "vivaldi",
        "safari",
        "yandex",
        "librewolf",
        "waterfox",
        "tor browser",
        "thorium",
        "arc",
        "360se",
        "360chrome",
        "sogou",
        "qqbrowser",
        "maxthon",
        "browser",
        "com.android.chrome",
        "org.mozilla.firefox",
    ];

    const DEV: &[&str] = &[
        "visual studio",
        "vs code",
        "vscode",
        "code.exe",
        "code - insiders",
        "cursor",
        "windsurf",
        "sublime",
        "intellij",
        "pycharm",
        "webstorm",
        "goland",
        "clion",
        "rustrover",
        "android studio",
        "jetbrains",
        "toolbox",
        "docker",
        "postman",
        "insomnia",
        "terminal",
        "powershell",
        "pwsh",
        "wt.exe",
        "windows terminal",
        "gnome-terminal",
        "konsole",
        "alacritty",
        "kitty",
        "wezterm",
        "hyper",
        "nvim",
        "neovim",
        "vim",
        "emacs",
        "zed",
        "xcode",
        "eclipse",
        "netbeans",
        "git",
        "github",
        "gitkraken",
        "sourcetree",
        "node",
        "python",
        "java",
        "javaw",
        "gcc",
        "cargo",
        "rustc",
        "clash",
        "mihomo",
        "com.termux",
        "com.github.android",
    ];

    const GAME: &[&str] = &[
        "steam",
        "epic games",
        "epicgameslauncher",
        "battle.net",
        "blizzard",
        "origin",
        "ea app",
        "eadesktop",
        "uplay",
        "ubisoft",
        "gog galaxy",
        "riot",
        "league of legends",
        "leagueclient",
        "valorant",
        "minecraft",
        "hoyoplay",
        "genshin",
        "yuanshen",
        "starrail",
        "dota",
        "cs2",
        "csgo",
        "counter-strike",
        "pubg",
        "apex legends",
        "fortnite",
        "overwatch",
        "world of warcraft",
        "diablo",
        "final fantasy",
        "ffxiv",
        "emulator",
        "bluestacks",
        "ldplayer",
        "mumu",
        "nox",
        "game",
    ];

    const CHAT: &[&str] = &[
        "telegram",
        "discord",
        "whatsapp",
        "signal",
        "wechat",
        "weixin",
        "微信",
        "qq",
        "tim",
        "slack",
        "teams",
        "zoom",
        "skype",
        "line",
        "kakaotalk",
        "viber",
        "element",
        "matrix",
        "rocket.chat",
        "messenger",
        "dingtalk",
        "钉钉",
        "feishu",
        "lark",
        "飞书",
        "wecom",
        "企业微信",
        "tencent meeting",
        "wemeet",
        "voov",
        "com.tencent.mm",
        "org.telegram.messenger",
        "com.discord",
    ];

    const MEDIA: &[&str] = &[
        "spotify",
        "netflix",
        "youtube",
        "bilibili",
        "哔哩哔哩",
        "iqiyi",
        "爱奇艺",
        "youku",
        "优酷",
        "tencent video",
        "qqmusic",
        "cloudmusic",
        "网易云音乐",
        "kugou",
        "酷狗",
        "foobar",
        "vlc",
        "mpv",
        "potplayer",
        "obs",
        "plex",
        "jellyfin",
        "stremio",
        "itunes",
        "apple music",
        "tidal",
        "deezer",
        "kmplayer",
        "media player",
        "com.netflix.mediaclient",
        "com.google.android.youtube",
        "com.spotify.music",
        "twitch",
    ];

    let contains_any = |needles: &[&str]| needles.iter().any(|needle| haystack.contains(needle));

    if contains_any(SYSTEM) {
        return "system".to_string();
    }
    if contains_any(BROWSER) {
        return "browser".to_string();
    }
    if contains_any(DEV) {
        return "dev".to_string();
    }
    if contains_any(GAME) {
        return "game".to_string();
    }
    if contains_any(CHAT) {
        return "chat".to_string();
    }
    if contains_any(MEDIA) {
        return "media".to_string();
    }

    "other".to_string()
}

/* ------------------------------------------------------------------------- *
 * Merging / ordering
 * ------------------------------------------------------------------------- */

/// Merge discovered rows into one deterministic list.
///
/// * duplicates (same lowercase process name) collapse into a single row,
/// * a running row always wins the `is_running` / `pid` / path contest,
/// * a richer display name (registry / `.desktop`) wins over a prettified stem,
/// * running rows sort first, then by category, then by name.
#[allow(dead_code)]
pub(crate) fn merge_apps(apps: Vec<DiscoveredApp>) -> Vec<DiscoveredApp> {
    use std::collections::HashMap;

    let mut merged: HashMap<String, DiscoveredApp> = HashMap::new();

    for app in apps {
        let key = app.process_name.to_lowercase();
        match merged.get_mut(&key) {
            None => {
                merged.insert(key, app);
            }
            Some(existing) => {
                // Copy what we need before `app` may be moved into `*existing`.
                let incoming_is_running = app.is_running;
                let incoming_pid = app.pid;
                let incoming_icon = app.icon_data_url.clone();
                let incoming_path = app.executable_path.clone();
                let incoming_name = app.name.clone();

                if incoming_is_running && !existing.is_running {
                    // The running row owns the authoritative path and pid.
                    let keep_id = existing.id.clone();
                    let keep_name = std::mem::take(&mut existing.name);
                    *existing = app;
                    existing.id = keep_id;
                    // Prefer the richer installed name over a prettified stem.
                    if incoming_name.starts_with("app-") && !keep_name.is_empty() {
                        existing.name = keep_name;
                    }
                } else {
                    if existing.pid.is_none() {
                        existing.pid = incoming_pid;
                    }
                    if existing.icon_data_url.is_none() {
                        existing.icon_data_url = incoming_icon;
                    }
                    if existing.executable_path.is_empty() && !incoming_path.is_empty() {
                        existing.executable_path = incoming_path;
                    }
                }
            }
        }
    }

    let category_rank = |category: &str| match category {
        "browser" => 0,
        "chat" => 1,
        "dev" => 2,
        "media" => 3,
        "game" => 4,
        "system" => 5,
        _ => 6,
    };

    let mut out: Vec<DiscoveredApp> = merged.into_values().collect();
    out.sort_by(|a, b| {
        b.is_running
            .cmp(&a.is_running)
            .then_with(|| category_rank(&a.category).cmp(&category_rank(&b.category)))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.process_name.cmp(&b.process_name))
    });
    out
}

/// Process names that carry no routing value and only add noise to the picker.
#[allow(dead_code)]
pub(crate) fn is_noise_process(process_name: &str) -> bool {
    const NOISE: &[&str] = &[
        "system",
        "system idle process",
        "idle",
        "registry",
        "memory compression",
        "secure system",
        "svchost.exe",
        "conhost.exe",
        "dllhost.exe",
        "runtimebroker.exe",
        "backgroundtaskhost.exe",
        "searchindexer.exe",
        "wmiprvse.exe",
        "taskhostw.exe",
        "sihost.exe",
        "ctfmon.exe",
        "fontdrvhost.exe",
        "dwm.exe",
        "spoolsv.exe",
        "msmpeng.exe",
        "securityhealthservice.exe",
        "smartscreen.exe",
        "audiodg.exe",
        "lsass.exe",
        "csrss.exe",
        "wininit.exe",
        "winlogon.exe",
        "services.exe",
        "smss.exe",
    ];
    let lower = process_name.to_lowercase();
    NOISE.contains(&lower.as_str())
}

/* ------------------------------------------------------------------------- *
 * Tests
 * ------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_name_from_windows_path() {
        assert_eq!(
            process_name_of(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            "chrome.exe"
        );
        assert_eq!(process_name_of("/usr/bin/firefox"), "firefox");
        assert_eq!(process_name_of("com.android.chrome"), "com.android.chrome");
    }

    #[test]
    fn slug_ids_are_stable_and_lowercase() {
        assert_eq!(slug_id("chrome.exe"), "app-chrome.exe");
        assert_eq!(slug_id("Code.exe"), "app-code.exe");
        assert_eq!(slug_id("com.android.chrome"), "app-com.android.chrome");
        assert_eq!(slug_id(""), "app-unknown");
    }

    #[test]
    fn known_apps_get_human_names() {
        let app = build_discovered(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            None,
            Some(4242),
        )
        .expect("chrome row");
        assert_eq!(app.name, "Google Chrome");
        assert_eq!(app.process_name, "chrome.exe");
        assert_eq!(app.category, "browser");
        assert!(app.is_running);
        assert_eq!(app.pid, Some(4242));
    }

    #[test]
    fn registry_display_name_wins() {
        let app = build_discovered(r"C:\Tools\foo\bar.exe", Some("Bar Studio"), None)
            .expect("custom row");
        assert_eq!(app.name, "Bar Studio");
        assert!(!app.is_running);
        assert_eq!(app.category, "other");
    }

    #[test]
    fn classification_covers_every_bucket() {
        assert_eq!(classify_app("Google Chrome", "chrome.exe"), "browser");
        assert_eq!(classify_app("Visual Studio Code", "Code.exe"), "dev");
        assert_eq!(classify_app("Steam", "steam.exe"), "game");
        assert_eq!(classify_app("Telegram Desktop", "Telegram.exe"), "chat");
        assert_eq!(classify_app("Spotify", "Spotify.exe"), "media");
        assert_eq!(classify_app("svchost", "svchost.exe"), "system");
        assert_eq!(classify_app("Unknown Thing", "whatever.exe"), "other");
        assert_eq!(classify_app("Chrome", "com.android.chrome"), "browser");
    }

    #[test]
    fn merge_prefers_running_rows() {
        let installed = build_discovered(
            r"C:\Program Files\Google\Chrome\chrome.exe",
            Some("Google Chrome"),
            None,
        )
        .expect("installed");
        let running = build_discovered(r"D:\Chrome\chrome.exe", Some("Google Chrome"), Some(99))
            .expect("running");
        let merged = merge_apps(vec![installed, running]);
        assert_eq!(merged.len(), 1);
        assert!(merged[0].is_running);
        assert_eq!(merged[0].pid, Some(99));
        assert_eq!(merged[0].executable_path, r"D:\Chrome\chrome.exe");
    }
}
