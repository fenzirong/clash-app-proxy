//! Linux application discovery.
//!
//! Running processes come from [`sysinfo::System`]; installed applications come
//! from the freedesktop `.desktop` entries that every desktop environment
//! already aggregates for us. That is a much better signal than scanning
//! `/usr/bin`, because it carries the user-visible `Name=` and marks the helper
//! entries we must hide with `NoDisplay=true` / `Hidden=true`.
//!
//! `.desktop` parsing is kept deliberately small: we only need `Type`, `Name`,
//! `Exec`, `NoDisplay`, `Hidden` and `Terminal` from the `[Desktop Entry]`
//! group. No `gio`, no `xdg` crate dependency.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use sysinfo::{ProcessesToUpdate, System};

use crate::apps::{build_discovered, is_noise_process, merge_apps, process_name_of};
use crate::models::DiscoveredApp;

/// Guard against pathological directory trees and runaway symlink loops.
const MAX_DESKTOP_FILES: usize = 5_000;

/// Enumerate applications: running processes, plus `.desktop` entries when
/// `running_only` is false.
pub fn list_discovered_apps(running_only: bool) -> Vec<DiscoveredApp> {
    let mut rows = Vec::new();

    if !running_only {
        rows.extend(desktop_file_apps());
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
        let Some(exe) = process.exe() else { continue };
        let exe = exe.to_string_lossy().to_string();
        if exe.trim().is_empty() {
            continue;
        }

        let process_name = process_name_of(&exe);
        if process_name.is_empty() || is_noise_process(&process_name) {
            continue;
        }
        // Deduplicate multi-process apps (Electron, Chromium) by process name.
        if !seen.insert(process_name.to_lowercase()) {
            continue;
        }

        if let Some(app) = build_discovered(&exe, None, Some(process.pid().as_u32())) {
            rows.push(app);
        }
    }

    rows
}

/* ------------------------------------------------------------------------- *
 * Source 2 — .desktop entries
 * ------------------------------------------------------------------------- */

fn desktop_file_apps() -> Vec<DiscoveredApp> {
    let mut rows = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut visited = 0usize;

    for dir in application_directories() {
        if visited >= MAX_DESKTOP_FILES {
            break;
        }
        for file in collect_desktop_files(&dir, &mut visited) {
            let Some(entry) = parse_desktop_entry(&file) else {
                continue;
            };
            if entry.no_display || entry.hidden || entry.terminal {
                continue;
            }
            if let Some(entry_type) = entry.entry_type.as_deref() {
                if !entry_type.eq_ignore_ascii_case("Application") {
                    continue;
                }
            }

            let Some(display_name) = entry.name.clone() else {
                continue;
            };
            let Some(exec) = entry.exec.as_deref().and_then(resolve_exec) else {
                continue;
            };

            let process_name = process_name_of(&exec);
            if process_name.is_empty() || is_noise_process(&process_name) {
                continue;
            }
            if !seen.insert(process_name.to_lowercase()) {
                continue;
            }

            if let Some(app) = build_discovered(&exec, Some(&display_name), None) {
                rows.push(app);
            }
        }
    }

    rows
}

/// Directories that hold `.desktop` launchers, in priority order: user-local
/// first (a user override of a system entry should win), then the system,
/// XDG_DATA_DIRS, and the Flatpak export paths.
fn application_directories() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();

    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        dirs.push(home.join(".local/share/applications"));
        dirs.push(home.join(".local/share/flatpak/exports/share/applications"));
    }

    if let Some(data_dirs) = std::env::var_os("XDG_DATA_DIRS") {
        for part in std::env::split_paths(&data_dirs) {
            dirs.push(part.join("applications"));
        }
    }

    dirs.push(PathBuf::from("/usr/share/applications"));
    dirs.push(PathBuf::from("/usr/local/share/applications"));
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));

    dirs.retain(|dir| dir.is_dir());
    dirs
}

fn collect_desktop_files(dir: &Path, visited: &mut usize) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut queue = vec![dir.to_path_buf()];

    while let Some(current) = queue.pop() {
        if *visited >= MAX_DESKTOP_FILES {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            if *visited >= MAX_DESKTOP_FILES {
                break;
            }
            *visited += 1;
            let path = entry.path();
            match entry.file_type() {
                Ok(file_type) if file_type.is_dir() => queue.push(path),
                Ok(file_type) if file_type.is_file() => {
                    if path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .map(|ext| ext.eq_ignore_ascii_case("desktop"))
                        == Some(true)
                    {
                        files.push(path);
                    }
                }
                _ => {}
            }
        }
    }

    files
}

#[derive(Default)]
struct DesktopEntry {
    entry_type: Option<String>,
    name: Option<String>,
    exec: Option<String>,
    no_display: bool,
    hidden: bool,
    terminal: bool,
}

fn parse_desktop_entry(path: &Path) -> Option<DesktopEntry> {
    let content = std::fs::read_to_string(path).ok()?;

    let mut entry = DesktopEntry::default();
    let mut in_desktop_entry = false;

    for line in content.lines() {
        let line = line.trim();

        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            // Only the primary group matters; `[Desktop Action …]` overrides
            // `Name=`/`Exec=` and would confuse the picker.
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();

        match key {
            // Localised `Name[zh_CN]=` variants are ignored: the UI applies its
            // own i18n, and the unlocalised `Name=` is always present.
            "Name" => entry.name = Some(value.to_string()),
            "Exec" => entry.exec = Some(value.to_string()),
            "Type" => entry.entry_type = Some(value.to_string()),
            "NoDisplay" => entry.no_display = value.eq_ignore_ascii_case("true"),
            "Hidden" => entry.hidden = value.eq_ignore_ascii_case("true"),
            "Terminal" => entry.terminal = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    Some(entry)
}

/// Turn an `Exec=` value into an executable path.
///
/// Handles the three shapes that actually occur:
/// `firefox %u`, `"/opt/My App/app" --flag %F`, and
/// `env FOO=1 /usr/bin/app %U`. Field codes (`%u %U %f %F %i %c %k`) are
/// stripped, and a bare command name is resolved through `PATH`.
fn resolve_exec(raw: &str) -> Option<String> {
    let mut tokens = split_exec(raw);

    // `env VAR=value command …`
    while let Some(first) = tokens.first() {
        if first == "env" || first == "/usr/bin/env" {
            tokens.remove(0);
            while tokens
                .first()
                .map(|token| token.contains('=') && !token.starts_with('/'))
                .unwrap_or(false)
            {
                tokens.remove(0);
            }
            continue;
        }
        break;
    }

    let candidate = tokens
        .into_iter()
        .find(|token| !token.starts_with('-') && !token.starts_with('%'))?;

    resolve_binary(&candidate)
}

fn split_exec(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;

    for ch in raw.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }

    // Drop freedesktop field codes.
    tokens.retain(|token| {
        !matches!(
            token.as_str(),
            "%f" | "%F"
                | "%u"
                | "%U"
                | "%i"
                | "%c"
                | "%k"
                | "%d"
                | "%D"
                | "%n"
                | "%N"
                | "%v"
                | "%m"
        )
    });
    tokens
}

fn resolve_binary(candidate: &str) -> Option<String> {
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return None;
    }

    let path = Path::new(candidate);
    if path.is_absolute() {
        return Some(candidate.to_string());
    }
    // Relative paths (`./run.sh`) are not routable processes; resolve via PATH.
    if candidate.contains('/') {
        return None;
    }

    let search_path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&search_path) {
        let full = dir.join(candidate);
        if full.is_file() {
            return Some(full.to_string_lossy().to_string());
        }
    }

    // Not on PATH (snap / flatpak shims sometimes are not); keep the raw name so
    // the user can still create a `PROCESS-NAME` rule from it.
    Some(candidate.to_string())
}

/* ------------------------------------------------------------------------- *
 * Tests — `.desktop` parsing is pure, so it is worth covering here.
 * ------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_field_codes_are_stripped() {
        assert_eq!(resolve_exec("firefox %u").as_deref(), Some("firefox"));
        assert_eq!(
            resolve_exec("\"/opt/My App/app\" --flag %F").as_deref(),
            Some("/opt/My App/app")
        );
        assert_eq!(
            resolve_exec("env FOO=1 /usr/bin/app %U").as_deref(),
            Some("/usr/bin/app")
        );
    }

    #[test]
    fn desktop_entry_flags_are_parsed() {
        let dir = std::env::temp_dir().join("cap-desktop-entry-test");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("fake.desktop");
        std::fs::write(
            &file,
            "[Desktop Entry]\nType=Application\nName=Fake App\nExec=/usr/bin/fake %U\nNoDisplay=true\n",
        )
        .expect("write fixture");

        let entry = parse_desktop_entry(&file).expect("parse fixture");
        assert_eq!(entry.name.as_deref(), Some("Fake App"));
        assert_eq!(entry.exec.as_deref(), Some("/usr/bin/fake %U"));
        assert_eq!(entry.entry_type.as_deref(), Some("Application"));
        assert!(entry.no_display);
        assert!(!entry.hidden);

        let _ = std::fs::remove_file(&file);
    }
}
