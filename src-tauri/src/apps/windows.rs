//! Windows application discovery.
//!
//! Two sources are merged:
//!
//! 1. **Live processes** — [`sysinfo::System`] gives us `exe()` (the full image
//!    path, which is what `PROCESS-PATH` rules need) and `pid()`.
//! 2. **Installed applications** — the `Uninstall` registry keys give a curated
//!    display name plus `DisplayIcon` (usually the main executable), and a
//!    bounded sweep of the usual install roots catches apps that never register
//!    an uninstall entry (portable builds, `%LOCALAPPDATA%\Programs`, …).
//!
//! Everything is normalised through `crate::apps::{build_discovered, merge_apps}`,
//! so deduplication by lowercase process name and the running-beats-installed
//! merge rule live in one place.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use sysinfo::{ProcessesToUpdate, System};

use crate::apps::{build_discovered, is_noise_process, merge_apps, process_name_of};
use crate::models::DiscoveredApp;

/// How deep the Program Files sweep descends (`Vendor\Product\bin\x64\app.exe`
/// is depth 4).
const MAX_SCAN_DEPTH: usize = 4;
/// Hard cap on directory entries visited, so a pathological tree cannot stall
/// the command thread.
const MAX_SCAN_ENTRIES: usize = 25_000;

/// Enumerate applications: running processes, plus installed apps when
/// `running_only` is false. The result is deduplicated and sorted.
pub fn list_discovered_apps(running_only: bool) -> Vec<DiscoveredApp> {
    let mut rows = Vec::new();

    if !running_only {
        // Registry names come first so they win the display-name contest in
        // `merge_apps` (first row for a process name keeps its name).
        rows.extend(registry_installed_apps());
        rows.extend(program_files_apps());
    }

    rows.extend(running_processes());
    merge_apps(rows)
}

/* ------------------------------------------------------------------------- *
 * Source 1 — running processes
 * ------------------------------------------------------------------------- */

fn running_processes() -> Vec<DiscoveredApp> {
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::All, true);

    let mut rows = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for process in system.processes().values() {
        // `exe()` is None for protected / elevated processes we cannot inspect.
        let Some(exe) = process.exe() else { continue };
        let exe = exe.to_string_lossy().to_string();
        if exe.trim().is_empty() {
            continue;
        }

        let process_name = process_name_of(&exe);
        if process_name.is_empty() || is_noise_process(&process_name) {
            continue;
        }

        // Deduplicate by lowercase process name: multi-process apps (Chrome,
        // Electron) appear dozens of times and only need one row.
        let key = process_name.to_lowercase();
        if !seen.insert(key) {
            continue;
        }

        if let Some(app) = build_discovered(&exe, None, Some(process.pid().as_u32())) {
            rows.push(app);
        }
    }

    rows
}

/* ------------------------------------------------------------------------- *
 * Source 2a — Uninstall registry keys
 * ------------------------------------------------------------------------- */

fn registry_installed_apps() -> Vec<DiscoveredApp> {
    use winreg::enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    };
    use winreg::RegKey;

    const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
    const UNINSTALL_WOW: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);

    let roots: [(&RegKey, &str, u32); 4] = [
        (&hklm, UNINSTALL, KEY_READ | KEY_WOW64_64KEY),
        (&hklm, UNINSTALL_WOW, KEY_READ | KEY_WOW64_32KEY),
        (&hkcu, UNINSTALL, KEY_READ | KEY_WOW64_64KEY),
        (&hkcu, UNINSTALL_WOW, KEY_READ | KEY_WOW64_32KEY),
    ];

    let mut rows: Vec<DiscoveredApp> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for (root, path, flags) in roots {
        let Ok(key) = root.open_subkey_with_flags(path, flags) else {
            continue;
        };

        for sub in key.enum_keys().flatten() {
            let Ok(entry) = key.open_subkey_with_flags(&sub, flags) else {
                continue;
            };

            // `SystemComponent = 1` marks runtime pieces and update stubs that
            // must not be offered as routable applications.
            if entry.get_value::<u32, _>("SystemComponent").unwrap_or(0) == 1 {
                continue;
            }

            // Skip patches / hotfixes that also live under Uninstall.
            if let Ok(release_type) = entry.get_value::<String, _>("ReleaseType") {
                let release_type = release_type.to_lowercase();
                if release_type.contains("update") || release_type.contains("hotfix") {
                    continue;
                }
            }

            let Ok(display_name) = entry.get_value::<String, _>("DisplayName") else {
                continue;
            };
            let display_name = display_name.trim().to_string();
            if display_name.is_empty() || is_uninstall_entry_name(&display_name) {
                continue;
            }

            let icon = entry
                .get_value::<String, _>("DisplayIcon")
                .unwrap_or_default();
            let Some(exe) = exe_from_display_icon(&icon) else {
                continue;
            };

            // The same product often appears in both the 64-bit and the
            // 32-bit view; the first registration wins.
            if !seen.insert(process_name_of(&exe).to_lowercase()) {
                continue;
            }

            if let Some(app) = build_discovered(&exe, Some(&display_name), None) {
                rows.push(app);
            }
        }
    }

    rows
}

/// `DisplayIcon` is either `"C:\path\app.exe",0`, `C:\path\app.exe,-101` or a
/// plain `.ico`. Only the first two give us a routable executable.
fn exe_from_display_icon(raw: &str) -> Option<String> {
    let mut value = raw.trim();
    if value.is_empty() {
        return None;
    }

    if let Some(rest) = value.strip_prefix('"') {
        let end = rest.find('"')?;
        value = rest[..end].trim();
    } else if let Some((head, tail)) = value.rsplit_once(',') {
        // `path.exe,-123` — the suffix is a resource id, never part of the path.
        if tail.trim().parse::<i32>().is_ok() {
            value = head.trim();
        }
    }

    let expanded = expand_env_vars(value);
    if !expanded.to_lowercase().ends_with(".exe") {
        return None;
    }

    let process_name = process_name_of(&expanded).to_lowercase();
    if process_name.is_empty() || is_helper_executable(&process_name) {
        return None;
    }

    Some(expanded)
}

/// `%ProgramFiles%\Foo\foo.exe` -> `C:\Program Files\Foo\foo.exe`
fn expand_env_vars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;

    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let var = &after[..end];
                match std::env::var(var) {
                    Ok(value) if !var.is_empty() => out.push_str(&value),
                    _ => {
                        out.push('%');
                        out.push_str(var);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }

    out.push_str(rest);
    out
}

/* ------------------------------------------------------------------------- *
 * Source 2b — install roots sweep
 * ------------------------------------------------------------------------- */

fn program_files_apps() -> Vec<DiscoveredApp> {
    let mut rows = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut budget = MAX_SCAN_ENTRIES;

    for root in install_roots() {
        if budget == 0 {
            break;
        }
        for exe in scan_for_executables(&root, MAX_SCAN_DEPTH, &mut budget) {
            let exe = exe.to_string_lossy().to_string();
            let process_name = process_name_of(&exe);
            if process_name.is_empty() {
                continue;
            }
            let key = process_name.to_lowercase();
            if is_helper_executable(&key) || !seen.insert(key) {
                continue;
            }
            if let Some(app) = build_discovered(&exe, None, None) {
                rows.push(app);
            }
        }
    }

    rows
}

fn install_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Some(value) = std::env::var_os(var) {
            roots.push(PathBuf::from(value));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Programs"));
    }
    if let Some(roaming) = std::env::var_os("APPDATA") {
        // `%APPDATA%\Telegram Desktop`, `%APPDATA%\Spotify`, `%APPDATA%\discord`.
        roots.push(PathBuf::from(roaming));
    }

    roots.retain(|root| root.is_dir());
    roots
}

/// Depth-first sweep for `*.exe`, bounded by `budget` visited entries.
fn scan_for_executables(root: &Path, max_depth: usize, budget: &mut usize) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut queue: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];

    while let Some((dir, depth)) = queue.pop() {
        if depth > max_depth || *budget == 0 {
            continue;
        }

        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };

        for entry in entries.flatten() {
            if *budget == 0 {
                break;
            }
            *budget -= 1;

            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };

            if file_type.is_dir() {
                if !should_skip_directory(&path) {
                    queue.push((path, depth + 1));
                }
                continue;
            }

            if !file_type.is_file() {
                continue;
            }
            if path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("exe"))
                != Some(true)
            {
                continue;
            }

            found.push(path);
        }
    }

    found
}

fn should_skip_directory(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return true;
    };
    let name = name.to_lowercase();

    matches!(
        name.as_str(),
        "windowsapps"
            | "uninstall"
            | "installer"
            | "installers"
            | "update"
            | "updates"
            | "cache"
            | "caches"
            | "temp"
            | "tmp"
            | "logs"
            | "locales"
            | "resources"
            | "node_modules"
            | "redist"
            | "redistributables"
            | "winsxs"
    ) || name.starts_with('.')
}

/* ------------------------------------------------------------------------- *
 * Filtering helpers
 * ------------------------------------------------------------------------- */

/// Installer / uninstaller / updater binaries are registry entries, not apps.
fn is_helper_executable(process_name_lower: &str) -> bool {
    const FRAGMENTS: &[&str] = &[
        "unins",
        "uninst",
        "uninstall",
        "setup",
        "installer",
        "vc_redist",
        "vcredist",
        "dxsetup",
        "dxwebsetup",
        "updater",
        "update",
        "crashpad",
        "crashhandler",
        "crashreporter",
        "reporter",
        "maintenancetool",
        "repair",
        "register",
        "regsvr",
        "installshield",
        "elevate",
        "notification_helper",
        "notificationhelper",
    ];

    let stem = process_name_lower.trim_end_matches(".exe");
    FRAGMENTS.iter().any(|fragment| stem.contains(fragment))
}

/// Uninstall entries that describe runtimes, drivers or updates rather than a
/// routable application.
fn is_uninstall_entry_name(display_name: &str) -> bool {
    let lower = display_name.to_lowercase();
    const MARKERS: &[&str] = &[
        "update for",
        "security update",
        "hotfix",
        "redistributable",
        "runtime",
        ".net framework",
        "visual c++",
        "driver",
        "sdk",
        "windows software development kit",
        "language pack",
        "kb0",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}
