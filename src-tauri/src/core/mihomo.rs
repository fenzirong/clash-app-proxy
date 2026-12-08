//! Mihomo core lifecycle: binary discovery + child-process management.
//!
//! Discovery order (first hit wins), all relative to well-known locations so a
//! portable "unzip and run" install works without configuration:
//!
//! 1. next to the executable (`mihomo.exe` / `mihomo`)
//! 2. `resources/` and `cores/` next to the executable (Tauri bundle layout)
//! 3. `resources/` of the parent directory (dev layout: `target/<profile>/` ->
//!    `src-tauri/resources/`)
//! 4. the application data directory and its `cores/` subdirectory
//! 5. `PATH`
//!
//! On Android/iOS the core is embedded and driven by the platform `VpnService`,
//! so [`MihomoManager::start`] reports a graceful "not managed by this process"
//! status instead of spawning anything.

use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Mutex;
use std::time::Instant;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
use std::process::{Command, Stdio};

use crate::models::CoreStatus;

use super::config_manager::ConfigManager;
use super::lock;

/// Shown when no binary could be located.
pub const CORE_MISSING_MESSAGE: &str =
    "未找到 Mihomo 内核，请将 mihomo(.exe) 放到程序目录、resources/ 或加入 PATH";

/// Shown on mobile, where no desktop child process exists.
pub const MOBILE_HOST_NOTE: &str = "移动端由系统 VpnService 托管内核，无桌面子进程";

/* ------------------------------------------------------------------------- *
 * Manager
 * ------------------------------------------------------------------------- */

/// Outcome of probing the child process slot.
enum ChildProbe {
    /// No child was ever spawned (or it was already stopped).
    Absent,
    /// Child exists and is still running.
    Alive,
    /// Child existed but is gone / unqueryable; the message explains why.
    Gone(String),
}

/// Owns the child process and its bookkeeping.
///
/// `std::sync::Mutex` (not tokio) because every critical section is a few field
/// reads/writes with no I/O; no guard is ever held across an `.await`.
pub struct MihomoManager {
    child: Mutex<Option<Child>>,
    started_at: Mutex<Option<Instant>>,
    version: Mutex<String>,
    core_path: Mutex<Option<PathBuf>>,
    last_error: Mutex<Option<String>>,
}

impl MihomoManager {
    pub fn new() -> Self {
        Self {
            child: Mutex::new(None),
            started_at: Mutex::new(None),
            version: Mutex::new(String::new()),
            core_path: Mutex::new(None),
            last_error: Mutex::new(None),
        }
    }

    /* ---------------------------- discovery ---------------------------- */

    /// Locate the core binary, caching a successful hit.
    pub fn locate_core(&self) -> Option<PathBuf> {
        if let Some(cached) = lock(&self.core_path).clone() {
            if cached.is_file() {
                return Some(cached);
            }
        }

        let found = core_candidates().into_iter().find(|path| path.is_file());
        if let Some(path) = &found {
            *lock(&self.core_path) = Some(path.clone());
        }
        found
    }

    /// Forget a cached path (used after the user moves/replaces the binary).
    pub fn invalidate_core_path(&self) {
        *lock(&self.core_path) = None;
    }

    /* ----------------------------- lifecycle ---------------------------- */

    /// Is a child process alive right now?
    ///
    /// Also reaps an exited child so [`Self::status`] reports the truth and a
    /// later [`Self::start`] can spawn again.
    pub fn is_running(&self) -> bool {
        // Probe first, mutate afterwards: the `as_mut()` borrow must be finished
        // before the slot is cleared, otherwise this needs a second unwrap dance.
        let mut slot = lock(&self.child);
        let probe = match slot.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(None) => ChildProbe::Alive,
                Ok(Some(status)) => ChildProbe::Gone(format!("内核进程已退出: {status}")),
                Err(err) => ChildProbe::Gone(format!("无法获取内核进程状态: {err}")),
            },
            None => ChildProbe::Absent,
        };

        match probe {
            ChildProbe::Alive => true,
            ChildProbe::Absent => false,
            ChildProbe::Gone(message) => {
                *slot = None;
                drop(slot);
                *lock(&self.started_at) = None;
                *lock(&self.last_error) = Some(message);
                false
            }
        }
    }

    /// Spawn the core with `-d <data_dir> -f <runtime config>`.
    ///
    /// Returns the post-spawn status; on mobile it returns a non-running status
    /// with an explanatory `last_error` instead of failing.
    pub async fn start(
        &self,
        config_path: &Path,
        data_dir: &Path,
        controller_url: &str,
    ) -> Result<CoreStatus, String> {
        if self.is_running() {
            return Ok(self.status(controller_url));
        }

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let core = self
                .locate_core()
                .ok_or_else(|| CORE_MISSING_MESSAGE.to_string())?;

            let probed = probe_version(&core);
            if !probed.is_empty() {
                *lock(&self.version) = probed;
            }

            let mut command = Command::new(&core);
            command.arg("-d").arg(data_dir).arg("-f").arg(config_path);
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());

            // Keep a console window from flashing on every launch.
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                command.creation_flags(CREATE_NO_WINDOW);
            }

            let child = command
                .spawn()
                .map_err(|err| format!("启动 Mihomo 内核失败({}): {err}", core.display()))?;

            *lock(&self.child) = Some(child);
            *lock(&self.started_at) = Some(Instant::now());
            *lock(&self.last_error) = None;

            log::info!(
                "Mihomo 内核已启动: {} -f {}",
                core.display(),
                config_path.display()
            );
        }

        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            let _ = (config_path, data_dir);
            *lock(&self.last_error) = Some(MOBILE_HOST_NOTE.to_string());
        }

        Ok(self.status(controller_url))
    }

    /// Kill the child (if any) and clear the uptime clock.
    pub fn stop(&self) -> Result<(), String> {
        let taken = lock(&self.child).take();
        *lock(&self.started_at) = None;

        match taken {
            Some(mut child) => {
                // `kill` fails if the process already exited; that is fine.
                let _ = child.kill();
                child
                    .wait()
                    .map_err(|err| format!("等待内核退出失败: {err}"))?;
                log::info!("Mihomo 内核已停止");
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Snapshot for the `get_core_status` IPC call.
    pub fn status(&self, controller_url: &str) -> CoreStatus {
        let located = self.locate_core();
        let running = self.is_running();
        let uptime_seconds = if running {
            // `Option<Instant>` is `Copy`, so this copies out of the guard and
            // never holds the lock for the rest of the function.
            let started = *lock(&self.started_at);
            started.map(|value| value.elapsed().as_secs()).unwrap_or(0)
        } else {
            0
        };

        CoreStatus {
            running,
            version: lock(&self.version).clone(),
            core_path: located
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            core_found: located.is_some(),
            controller_url: controller_url.to_string(),
            uptime_seconds,
            platform: std::env::consts::OS.to_string(),
            last_error: lock(&self.last_error).clone(),
        }
    }

    /* ------------------------------ errors ------------------------------ */

    pub fn set_last_error(&self, message: impl Into<String>) {
        *lock(&self.last_error) = Some(message.into());
    }

    pub fn clear_last_error(&self) {
        *lock(&self.last_error) = None;
    }

    pub fn last_error(&self) -> Option<String> {
        lock(&self.last_error).clone()
    }
}

impl Default for MihomoManager {
    fn default() -> Self {
        Self::new()
    }
}

/* ------------------------------------------------------------------------- *
 * Discovery helpers
 * ------------------------------------------------------------------------- */

/// Binary names tried on this platform, most specific first.
pub fn core_binary_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["mihomo.exe", "clash-meta.exe", "clash.exe"]
    } else {
        &["mihomo", "clash-meta", "clash"]
    }
}

/// Every path that could hold the core binary, in priority order.
pub fn core_candidates() -> Vec<PathBuf> {
    let names = core_binary_names();
    let mut out: Vec<PathBuf> = Vec::new();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in names {
                out.push(dir.join(name));
                out.push(dir.join("resources").join(name));
                out.push(dir.join("cores").join(name));
            }
            // Dev layout: `target/<profile>/app` -> `src-tauri/resources`.
            if let Some(parent) = dir.parent() {
                for name in names {
                    out.push(parent.join("resources").join(name));
                    out.push(parent.join(name));
                }
            }
        }
    }

    // Portable installs / downloaded cores live next to the data files.
    let data_dir = ConfigManager::new().data_dir().to_path_buf();
    for name in names {
        out.push(data_dir.join(name));
        out.push(data_dir.join("cores").join(name));
    }

    // Finally the PATH.
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in names {
                out.push(dir.join(name));
            }
        }
    }

    out
}

/// First non-empty line of `mihomo -v` (desktop only; empty elsewhere).
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn probe_version(core: &Path) -> String {
    for flag in ["-v", "--version"] {
        if let Ok(output) = Command::new(core).arg(flag).output() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            if let Some(line) = stdout.lines().map(str::trim).find(|line| !line.is_empty()) {
                return line.to_string();
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            if let Some(line) = stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
                return line.to_string();
            }
        }
    }
    String::new()
}

/* ------------------------------------------------------------------------- *
 * Tests
 * ------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_before_start_is_not_running() {
        let manager = MihomoManager::new();
        let status = manager.status("http://127.0.0.1:9090");

        assert!(!status.running);
        assert_eq!(status.uptime_seconds, 0);
        assert_eq!(status.controller_url, "http://127.0.0.1:9090");
        assert_eq!(status.platform, std::env::consts::OS);
        assert!(status.last_error.is_none());
    }

    #[test]
    fn candidates_use_the_platform_binary_name() {
        let candidates = core_candidates();
        assert!(!candidates.is_empty(), "candidate list must never be empty");

        let expected = if cfg!(windows) {
            "mihomo.exe"
        } else {
            "mihomo"
        };
        assert!(
            candidates.iter().any(|path| path
                .file_name()
                .map(|name| name == expected)
                .unwrap_or(false)),
            "expected a {expected} candidate, got {candidates:?}"
        );
    }

    #[test]
    fn candidates_are_absolute_paths() {
        assert!(core_candidates().iter().all(|path| path.is_absolute()));
    }

    #[test]
    fn locate_core_does_not_panic_when_missing() {
        let manager = MihomoManager::new();
        // Either a real install exists on this machine or it does not; both are
        // valid. The point is that discovery never panics and stays stable.
        let first = manager.locate_core();
        let second = manager.locate_core();
        assert_eq!(first, second, "discovery must be stable within a process");
    }

    #[test]
    fn stop_without_a_child_is_ok() {
        let manager = MihomoManager::new();
        assert!(manager.stop().is_ok());
        assert!(!manager.is_running());
    }

    #[test]
    fn error_state_roundtrip() {
        let manager = MihomoManager::new();
        manager.set_last_error("boom");
        assert_eq!(manager.last_error().as_deref(), Some("boom"));
        assert_eq!(
            manager
                .status("http://127.0.0.1:9090")
                .last_error
                .as_deref(),
            Some("boom")
        );
        manager.clear_last_error();
        assert!(manager.last_error().is_none());
    }

    #[tokio::test]
    async fn start_reports_a_graceful_status_everywhere() {
        let manager = MihomoManager::new();
        let cache = std::env::temp_dir().join("clash-app-proxy-tests");
        let _ = std::fs::create_dir_all(&cache);
        let config = cache.join("runtime-config.yaml");
        let _ = std::fs::write(&config, "mixed-port: 7890\n");

        let outcome = manager
            .start(&config, cache.as_path(), "http://127.0.0.1:9090")
            .await;

        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            let status = outcome.expect("start must not fail on mobile");
            assert!(!status.running);
            assert_eq!(status.last_error.as_deref(), Some(MOBILE_HOST_NOTE));
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            // No core installed in CI: the call errors with an actionable message.
            match outcome {
                Ok(status) => assert!(status.running, "a successful start must be running"),
                Err(err) => assert_eq!(err, CORE_MISSING_MESSAGE),
            }
        }
    }
}
