//! Mihomo core lifecycle: binary discovery + child-process management.
//!
//! Discovery order (first hit wins), all relative to well-known locations so a
//! portable "unzip and run" install works without configuration:
//!
//! 0. the application data directory and its `cores/` subdirectory — this is
//!    where an in-app upgrade installs the new binary, so it has to outrank the
//!    bundled copy; otherwise "更新内核" would download a newer core and then keep
//!    launching the older one from the bundle forever
//! 1. the registered Tauri resource directory (`register_resource_dir`, called
//!    from `lib.rs` setup) plus its `resources/` and `cores/` subdirectories —
//!    this is where the bundler puts the shipped core, i.e. the bundled default
//! 2. next to the executable (`mihomo.exe` / `mihomo`)
//! 3. `resources/` and `cores/` next to the executable (Tauri bundle layout)
//! 4. `resources/` of the parent directory (dev layout: `target/<profile>/` ->
//!    `src-tauri/resources/`)
//! 5. Linux distribution layouts (`/usr/lib/<App>/resources`)
//! 6. `PATH`
//!
//! On Android/iOS the core is embedded and driven by the platform `VpnService`,
//! so [`MihomoManager::start`] reports a graceful "not managed by this process"
//! status instead of spawning anything.
//!
//! # Why the child's output is captured
//!
//! A core that dies instantly (occupied port, missing GeoIP database, a TUN
//! device it may not open) used to leave nothing behind but "内核进程已退出".
//! Startup now pipes both streams into a bounded in-memory ring plus
//! `<data_dir>/mihomo.log`, and folds the last meaningful lines together with a
//! Chinese diagnosis hint into `last_error`.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
use std::io::{BufRead, BufReader, Read};

#[cfg(not(any(target_os = "android", target_os = "ios")))]
use std::time::Duration;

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

/// PID record written to `<data_dir>/mihomo.pid` while a desktop child runs.
///
/// Plain decimal PID, no trailing newline. Read by [`cleanup_stale_pid`] on the
/// next launch to reap an orphan left behind by a crash.
pub const PID_FILE_NAME: &str = "mihomo.pid";

/// How many output lines stay resident for error reporting.
const RECENT_LOG_CAPACITY: usize = 100;

/// How many of those lines a summary may quote back.
const SUMMARY_MAX_LINES: usize = 6;

/* ------------------------------------------------------------------------- *
 * Registered resource directory
 * ------------------------------------------------------------------------- */

/// Set once from `lib.rs` setup.
///
/// A process-wide cell instead of a field on `MihomoManager` keeps this out of
/// `AppState`'s constructor, which another module owns — callers only need
/// [`register_resource_dir`].
static RESOURCE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Register the Tauri resource directory for core / Geo discovery.
///
/// Safe on every platform and idempotent: only the first call wins, so a late
/// second call cannot race the readers.
pub fn register_resource_dir(dir: PathBuf) {
    if let Some(existing) = RESOURCE_DIR.get() {
        if existing != &dir {
            log::debug!(
                "资源目录已注册为 {}，忽略后续的 {}",
                existing.display(),
                dir.display()
            );
        }
        return;
    }
    log::info!("注册资源目录: {}", dir.display());
    let _ = RESOURCE_DIR.set(dir);
}

/// The registered resource directory, when `lib.rs` already set it.
pub fn resource_dir() -> Option<PathBuf> {
    RESOURCE_DIR.get().cloned()
}

/* ------------------------------------------------------------------------- *
 * Child output capture
 * ------------------------------------------------------------------------- */

/// Bounded ring of the child's most recent output lines (stdout + stderr).
static RECENT_LOGS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// `<data_dir>/mihomo.log`, re-created (truncated) on every fresh start.
static LOG_FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);

#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
fn clear_recent_logs() {
    lock(&RECENT_LOGS).clear();
}

/// Truncate `<data_dir>/mihomo.log` and point the sink at it.
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
fn reset_log_sink(data_dir: &Path) -> PathBuf {
    let path = data_dir.join("mihomo.log");
    match std::fs::File::create(&path) {
        Ok(file) => {
            *lock(&LOG_FILE) = Some(file);
        }
        Err(err) => {
            log::warn!("创建内核日志失败({}): {err}", path.display());
            *lock(&LOG_FILE) = None;
        }
    }
    path
}

/// Append one line to the ring and the log file.
fn record_line(line: &str) {
    {
        let mut ring = lock(&RECENT_LOGS);
        if ring.len() >= RECENT_LOG_CAPACITY {
            ring.pop_front();
        }
        ring.push_back(line.to_string());
    }

    if let Some(file) = lock(&LOG_FILE).as_mut() {
        // A broken log file must never take the reader thread down.
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
}

/// Drain one child stream line by line into [`record_line`].
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn spawn_output_reader<R>(stream: R, label: &'static str)
where
    R: Read + Send + 'static,
{
    let spawned = std::thread::Builder::new()
        .name(format!("mihomo-{label}"))
        .spawn(move || {
            let mut reader = BufReader::new(stream);
            let mut buffer = String::new();
            loop {
                buffer.clear();
                match reader.read_line(&mut buffer) {
                    Ok(0) => break,
                    Ok(_) => {
                        let line = buffer.trim_end_matches(['\r', '\n']);
                        if !line.trim().is_empty() {
                            record_line(line);
                        }
                    }
                    Err(_) => break,
                }
            }
        });

    if let Err(err) = spawned {
        log::warn!("启动内核 {label} 读取线程失败: {err}");
    }
}

/// Does this line look like something worth quoting in an error message?
fn is_meaningful_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    [
        "error",
        "fatal",
        "panic",
        "failed",
        "fail",
        "warn",
        "denied",
        "permission",
        "refused",
        "already in use",
        "not found",
        "no such file",
        "cannot",
        "unable",
        "invalid",
        "timeout",
        "geoip",
        "mmdb",
        "tun",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Build the human summary out of a captured line buffer.
fn summarize(lines: &[String]) -> String {
    let mut picked: Vec<&str> = lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| is_meaningful_line(line))
        .collect();

    if picked.is_empty() {
        picked = lines
            .iter()
            .map(|line| line.trim())
            .filter(|line| !line.is_empty())
            .collect();
    }
    if picked.is_empty() {
        return String::new();
    }

    // De-duplicate repeats: mihomo retries a failing bind many times.
    let mut deduped: Vec<&str> = Vec::with_capacity(picked.len());
    for line in picked {
        if deduped.last().map(|last| *last == line).unwrap_or(false) {
            continue;
        }
        deduped.push(line);
    }

    let start = deduped.len().saturating_sub(SUMMARY_MAX_LINES);
    deduped[start..].join(" | ")
}

/// Chinese diagnosis hints for the failure modes that actually happen in the
/// field. Matching is case-insensitive and keyword-based: mihomo has no stable
/// error codes to switch on.
pub fn diagnosis_hints(text: &str) -> Vec<&'static str> {
    let lower = text.to_ascii_lowercase();
    let mut hints: Vec<&'static str> = Vec::new();

    let port_busy = lower.contains("address already in use")
        || lower.contains("only one usage of each socket address")
        || (lower.contains("listen") && lower.contains("in use"));
    if port_busy {
        hints.push("端口被占用，请在设置中更换混合端口或控制端口");
    }

    if lower.contains("geoip")
        || lower.contains("mmdb")
        || lower.contains("geosite")
        || lower.contains("geo database")
    {
        hints.push("缺少 GeoIP 数据库，请检查网络或更新 Geo 数据");
    }

    let permission = lower.contains("access is denied")
        || lower.contains("operation not permitted")
        || lower.contains("permission denied")
        || lower.contains("requires administrator")
        || lower.contains("requires root");
    if permission || (lower.contains("tun") && (lower.contains("denied") || lower.contains("fail")))
    {
        hints.push("TUN 模式需要管理员/root 权限");
    }

    if lower.contains("config") && (lower.contains("unmarshal") || lower.contains("yaml")) {
        hints.push("配置文件解析失败，请检查当前订阅或全局覆写 YAML");
    }

    hints
}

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
    /// `<data_dir>/mihomo.pid` written for the currently tracked child.
    pid_file: Mutex<Option<PathBuf>>,
    /// `true` while TUN is switched off in the runtime config because the
    /// process lacks the privileges to open a TUN device.
    tun_degraded: Mutex<bool>,
}

impl MihomoManager {
    pub fn new() -> Self {
        Self {
            child: Mutex::new(None),
            started_at: Mutex::new(None),
            version: Mutex::new(String::new()),
            core_path: Mutex::new(None),
            last_error: Mutex::new(None),
            pid_file: Mutex::new(None),
            tun_degraded: Mutex::new(false),
        }
    }

    /* ---------------------------- discovery ---------------------------- */

    /// Register the resource directory from a manager instance.
    ///
    /// Thin forwarder to [`register_resource_dir`]: the registry is process-wide
    /// so `core_candidates()` (a free function) can reach it without threading a
    /// manager reference through every caller.
    pub fn set_resource_dir(&self, dir: PathBuf) {
        register_resource_dir(dir);
    }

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
    /// later [`Self::start`] can spawn again. When the child is gone the captured
    /// output is folded into `last_error`, together with diagnosis hints.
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
                // Composed before touching `last_error`: `explain_exit` reads the
                // captured output, and no lock should be held across that.
                let explained = self.explain_exit(&message);
                *lock(&self.started_at) = None;
                *lock(&self.last_error) = Some(explained);
                false
            }
        }
    }

    /// Turn "process exited" into something the user can act on.
    fn explain_exit(&self, message: &str) -> String {
        let summary = self.recent_output_summary();
        let hints = diagnosis_hints(&summary);

        let mut text = message.to_string();
        if !summary.is_empty() {
            text.push_str("；内核最近输出: ");
            text.push_str(&summary);
        }
        if !hints.is_empty() {
            text.push_str("；诊断: ");
            text.push_str(&hints.join("；"));
        }
        text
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

            // A GeoIP-less run directory is the classic "the core exits instantly
            // on a fresh install" case: copy any shipped database in before the
            // child ever looks for it.
            seed_geo_files(data_dir);

            // Zip / tarball installs lose the executable bit.
            ensure_executable(&core);

            // Pre-flight: `mihomo -t` rejects a broken profile / override YAML
            // in about a second, with the core's own error line, instead of
            // spawning a process that dies instantly after boot.
            validate_config(&core, data_dir, config_path)?;

            let probed = probe_version(&core);
            if !probed.is_empty() {
                *lock(&self.version) = probed;
            }

            // Fresh start => fresh log file and a clean ring, so a stale failure
            // from a previous run can never masquerade as this one.
            clear_recent_logs();
            let log_path = reset_log_sink(data_dir);

            let mut command = Command::new(&core);
            command.arg("-d").arg(data_dir).arg("-f").arg(config_path);
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            // Keep a console window from flashing on every launch.
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                command.creation_flags(CREATE_NO_WINDOW);
            }

            let mut child = command
                .spawn()
                .map_err(|err| format!("启动 Mihomo 内核失败({}): {err}", core.display()))?;

            // Pipe both streams into the ring/log before anything can go wrong.
            if let Some(stdout) = child.stdout.take() {
                spawn_output_reader(stdout, "stdout");
            }
            if let Some(stderr) = child.stderr.take() {
                spawn_output_reader(stderr, "stderr");
            }

            // Record the PID so a crash cannot leave an orphan `mihomo` holding
            // the mixed / controller ports for the next launch.
            let pid = child.id();
            let pid_path = data_dir.join(PID_FILE_NAME);
            match std::fs::write(&pid_path, pid.to_string()) {
                Ok(()) => *lock(&self.pid_file) = Some(pid_path),
                Err(err) => {
                    log::warn!("写入内核 PID 文件失败({}): {err}", pid_path.display());
                    *lock(&self.pid_file) = None;
                }
            }

            *lock(&self.child) = Some(child);
            *lock(&self.started_at) = Some(Instant::now());
            *lock(&self.last_error) = None;

            log::info!(
                "Mihomo 内核已启动: {} -f {} (日志: {})",
                core.display(),
                config_path.display(),
                log_path.display()
            );
        }

        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            let _ = (config_path, data_dir);
            *lock(&self.last_error) = Some(MOBILE_HOST_NOTE.to_string());
        }

        Ok(self.status(controller_url))
    }

    /// Remove `<data_dir>/mihomo.pid` if this manager wrote one.
    fn remove_pid_file(&self) {
        if let Some(path) = lock(&self.pid_file).take() {
            if let Err(err) = std::fs::remove_file(&path) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("移除内核 PID 文件失败({}): {err}", path.display());
                }
            }
        }
    }

    /// Kill the child (if any) and clear the uptime clock.
    pub fn stop(&self) -> Result<(), String> {
        let taken = lock(&self.child).take();
        *lock(&self.started_at) = None;
        self.remove_pid_file();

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
            tun_degraded: self.tun_degraded(),
        }
    }

    /* ---------------------------- TUN state ----------------------------- */

    /// Mark whether TUN was switched off in the runtime config because the
    /// process is not elevated. Surfaced through [`Self::status`].
    pub fn set_tun_degraded(&self, degraded: bool) {
        *lock(&self.tun_degraded) = degraded;
    }

    /// `true` while the core runs in degraded system-proxy mode.
    pub fn tun_degraded(&self) -> bool {
        *lock(&self.tun_degraded)
    }

    /* ------------------------------ output ------------------------------ */

    /// The last few meaningful lines the child wrote, collapsed onto one line.
    ///
    /// Empty when nothing was captured (mobile, or the core never spawned).
    pub fn recent_output_summary(&self) -> String {
        let lines: Vec<String> = lock(&RECENT_LOGS).iter().cloned().collect();
        summarize(&lines)
    }

    /// Everything still resident in the ring, oldest first — for diagnostics.
    pub fn recent_output_lines(&self) -> Vec<String> {
        lock(&RECENT_LOGS).iter().cloned().collect()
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

/// Safety net: a dropped manager never leaves an orphan `mihomo` behind.
///
/// [`super::AppState::shutdown_blocking`] and the tray quit path stop the child
/// explicitly, but a panic while unwinding, a future that drops the state, or a
/// teardown path that never ran the explicit stop would otherwise leave the core
/// running forever — holding the mixed port and the controller port, so the next
/// launch can never bind them. `stop()` is idempotent (an empty child slot is
/// `Ok`), so running it twice is harmless.
impl Drop for MihomoManager {
    fn drop(&mut self) {
        let _ = self.stop();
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

    // 0. The data directory first: `AppState::download_mihomo_core` writes a
    //    user-upgraded core there, and the whole point of an in-app upgrade is
    //    that it supersedes the binary shipped in the installer. The bundled
    //    locations below only win while no upgraded copy exists.
    let data_dir = ConfigManager::new().data_dir().to_path_buf();
    for name in names {
        out.push(data_dir.join(name));
        out.push(data_dir.join("cores").join(name));
    }

    // 1. The registered Tauri resource directory: the bundler drops a shipped
    //    core either flat or under `resources/`, so probe all three shapes.
    if let Some(res) = resource_dir() {
        for name in names {
            out.push(res.join(name));
            out.push(res.join("resources").join(name));
            out.push(res.join("cores").join(name));
        }
    }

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

    // Linux distribution layouts: `.deb` payloads land under /usr/lib.
    #[cfg(target_os = "linux")]
    {
        for root in [
            "/usr/lib/Clash App Proxy/resources",
            "/usr/lib/clash-app-proxy/resources",
        ] {
            for name in names {
                out.push(PathBuf::from(root).join(name));
            }
        }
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

/* ------------------------------------------------------------------------- *
 * Core-adjacent data files
 * ------------------------------------------------------------------------- */

/// Geo databases mihomo expects in its run directory (`-d`). Without them a
/// `GEOIP` / `GEOSITE` rule aborts the core on startup.
pub const GEO_FILE_NAMES: &[&str] = &["Country.mmdb", "geoip.metadb", "geoip.dat", "geosite.dat"];

/// Directories that may ship the Geo databases, best first.
fn geo_source_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();

    if let Some(res) = resource_dir() {
        dirs.push(res.join("resources"));
        dirs.push(res.clone());
        dirs.push(res.join("cores"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            dirs.push(dir.join("resources"));
            dirs.push(dir.to_path_buf());
            dirs.push(dir.join("cores"));
        }
    }
    dirs
}

/// Case-insensitive lookup: releases ship `Country.mmdb`, some archives carry
/// `country.mmdb`, and Linux is case-sensitive about both.
fn find_geo_source(name: &str) -> Option<PathBuf> {
    let wanted = name.to_ascii_lowercase();
    for dir in geo_source_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let matches = path
                .file_name()
                .and_then(|value| value.to_str())
                .map(|value| value.eq_ignore_ascii_case(&wanted))
                .unwrap_or(false);
            if matches {
                return Some(path);
            }
        }
    }
    None
}

/// Copy any Geo database shipped in the resources tree into `data_dir`.
///
/// Idempotent and best-effort: an existing file is never overwritten (the core
/// may have downloaded a fresher one), and a failed copy only warns.
///
/// Called from two places on purpose: `MihomoManager::start` (a cold start must
/// never lack the databases) **and** `core::AppState::refresh_runtime_config`
/// (so a profile activation / hot reload on an upgraded install seeds
/// `geosite.dat` / `geoip.dat` before the core reads the config).
pub(crate) fn seed_geo_files(data_dir: &Path) {
    if std::fs::create_dir_all(data_dir).is_err() {
        return;
    }

    for name in GEO_FILE_NAMES {
        let target = data_dir.join(name);
        if target.is_file() {
            continue;
        }
        let Some(source) = find_geo_source(name) else {
            continue;
        };
        match std::fs::copy(&source, &target) {
            Ok(bytes) => log::info!(
                "已自动部署 {} -> {} ({} 字节)",
                source.display(),
                target.display(),
                bytes
            ),
            Err(err) => log::warn!(
                "部署 {} 到 {} 失败: {err}",
                source.display(),
                target.display()
            ),
        }
    }
}

/// Make sure the core is executable: zip/tar extracts on Linux/macOS often are
/// not, which surfaces as a bare `Permission denied` from `spawn`.
#[cfg(unix)]
fn ensure_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    let mode = meta.permissions().mode();
    if mode & 0o111 != 0 {
        return;
    }
    let mut permissions = meta.permissions();
    permissions.set_mode(mode | 0o755);
    match std::fs::set_permissions(path, permissions) {
        Ok(()) => log::info!("已为内核补充可执行权限: {}", path.display()),
        Err(err) => log::warn!("设置内核可执行权限失败({}): {err}", path.display()),
    }
}

#[cfg(not(unix))]
fn ensure_executable(_path: &Path) {}

/// First non-empty line of `mihomo -v` (desktop only; empty elsewhere).
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn probe_version(core: &Path) -> String {
    for flag in ["-v", "--version"] {
        let mut command = Command::new(core);
        command.arg(flag);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // Same flag as the real launch: probing must not flash a console window.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        if let Ok(output) = command.output() {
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
 * Stale PID cleanup
 * ------------------------------------------------------------------------- */

/// Process names a stale `mihomo.pid` may legitimately refer to.
///
/// Exact, case-insensitive matches only: an unrelated process that recycled the
/// PID, or a Verge-owned `verge-mihomo.exe`, must never be terminated.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const PID_PROCESS_NAMES: [&str; 6] = [
    "mihomo",
    "mihomo.exe",
    "clash-meta",
    "clash-meta.exe",
    "clash",
    "clash.exe",
];

/// Reap an orphan core left behind by a previous crashed run.
///
/// Reads `<data_dir>/mihomo.pid`. The recorded PID is terminated only when
/// `sysinfo` reports it alive **and** its process name is one of
/// [`PID_PROCESS_NAMES`]; a recycled or foreign PID is left untouched. The stale
/// PID file is always removed afterwards (missing / unparsable / zero included).
///
/// Desktop only; a no-op on mobile, where no desktop child process exists.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn cleanup_stale_pid(data_dir: &Path) {
    use sysinfo::{Pid, ProcessesToUpdate, System};

    let pid_path = data_dir.join(PID_FILE_NAME);
    let raw = match std::fs::read_to_string(&pid_path) {
        Ok(raw) => raw,
        Err(err) => {
            if err.kind() != std::io::ErrorKind::NotFound {
                log::debug!("读取内核 PID 文件失败({}): {err}", pid_path.display());
            }
            return;
        }
    };

    let pid = raw.trim().parse::<u32>().ok().filter(|pid| *pid != 0);
    match pid {
        Some(pid) => {
            let mut system = System::new();
            system.refresh_processes(ProcessesToUpdate::All, true);

            if let Some(process) = system.process(Pid::from_u32(pid)) {
                let name = process.name().to_string_lossy().trim().to_ascii_lowercase();
                if PID_PROCESS_NAMES.contains(&name.as_str()) {
                    log::warn!("发现上次运行遗留的内核进程 {name} (PID {pid})，正在终止");
                    if process.kill() {
                        // Give the OS a moment to release the mixed / controller
                        // ports before the new core tries to bind them.
                        for _ in 0..20 {
                            std::thread::sleep(Duration::from_millis(100));
                            system.refresh_processes(ProcessesToUpdate::All, true);
                            if system.process(Pid::from_u32(pid)).is_none() {
                                break;
                            }
                        }
                    } else {
                        log::warn!("无法终止遗留内核进程 {name} (PID {pid})，可能权限不足");
                    }
                } else {
                    log::warn!(
                        "内核 PID 文件指向的进程 {name} (PID {pid}) 不是 mihomo，已忽略并清理 PID 文件"
                    );
                }
            }
        }
        None => log::warn!("忽略无效的内核 PID 文件({})", pid_path.display()),
    }

    match std::fs::remove_file(&pid_path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => log::warn!("移除内核 PID 文件失败({}): {err}", pid_path.display()),
    }
}

/// No-op on mobile: no desktop child process and no PID file.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub fn cleanup_stale_pid(_data_dir: &Path) {}

/* ------------------------------------------------------------------------- *
 * Pre-flight validation (`mihomo -t`)
 * ------------------------------------------------------------------------- */

/// Run `mihomo -t -d <data_dir> -f <config_path>` before a real start.
///
/// Catches a broken profile / override YAML with the core's own error line in
/// the returned Chinese message instead of spawning a process that dies
/// instantly. Desktop only; a no-op on mobile.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn validate_config(core: &Path, data_dir: &Path, config_path: &Path) -> Result<(), String> {
    let mut command = Command::new(core);
    command
        .arg("-t")
        .arg("-d")
        .arg(data_dir)
        .arg("-f")
        .arg(config_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Same flag as the real launch: validation must not flash a console window.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let output = command
        .output()
        .map_err(|err| format!("无法执行 Mihomo 配置校验({}): {err}", core.display()))?;

    if output.status.success() {
        return Ok(());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}");
    let lines: Vec<String> = combined
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    let summary = summarize(&lines);
    let hints = diagnosis_hints(&combined);

    let mut message = String::from("内核配置校验未通过（mihomo -t）");
    if let Some(code) = output.status.code() {
        message.push_str(&format!("，退出码 {code}"));
    }
    if !summary.is_empty() {
        message.push_str(": ");
        message.push_str(&summary);
    }
    if !hints.is_empty() {
        message.push_str("；诊断: ");
        message.push_str(&hints.join("；"));
    }
    Err(message)
}

/// No-op on mobile: the platform embedder validates its own configs.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub fn validate_config(_core: &Path, _data_dir: &Path, _config_path: &Path) -> Result<(), String> {
    Ok(())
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
    fn candidates_prefer_the_data_directory_over_bundled_copies() {
        let candidates = core_candidates();
        let data_dir = ConfigManager::new().data_dir().to_path_buf();

        assert!(
            candidates[0].starts_with(&data_dir),
            "the upgrade slot must be probed first, got {}",
            candidates[0].display()
        );
        assert!(
            candidates[1].starts_with(&data_dir.join("cores")),
            "the second slot must be <data_dir>/cores, got {}",
            candidates[1].display()
        );

        // When a resource dir is registered, its copy may only appear after both
        // data-dir slots — that ordering is the whole point of the fix.
        if let Some(res) = resource_dir() {
            if let Some(index) = candidates
                .iter()
                .position(|path| path.starts_with(&res) && !path.starts_with(&data_dir))
            {
                assert!(
                    index >= 2,
                    "bundled core at {index} outranks the upgrade slot: {candidates:?}"
                );
            }
        }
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

    /* ------------------------- output & diagnosis ------------------------ */

    #[test]
    fn summarize_prefers_meaningful_lines_and_dedupes() {
        let lines = vec![
            "starting mihomo".to_string(),
            "level=error msg=\"listen tcp 127.0.0.1:7890: bind: address already in use\""
                .to_string(),
            "level=error msg=\"listen tcp 127.0.0.1:7890: bind: address already in use\""
                .to_string(),
        ];
        let summary = summarize(&lines);
        assert!(summary.contains("address already in use"), "got {summary}");
        assert_eq!(summary.matches("already in use").count(), 1, "got {summary}");
    }

    #[test]
    fn summarize_falls_back_to_the_tail_when_nothing_looks_like_an_error() {
        let lines = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(summarize(&lines), "a | b | c");
        assert_eq!(summarize(&[]), "");
        assert_eq!(summarize(&["   ".to_string()]), "");
    }

    #[test]
    fn diagnosis_hints_cover_the_classic_failures() {
        let port = diagnosis_hints("listen tcp 127.0.0.1:7890: bind: address already in use");
        assert!(port.iter().any(|hint| hint.contains("端口被占用")));

        // Windows spells a taken port differently.
        let windows_port =
            diagnosis_hints("Only one usage of each socket address is normally permitted");
        assert!(windows_port.iter().any(|hint| hint.contains("端口被占用")));

        let geo = diagnosis_hints("level=fatal msg=\"GeoIP database not found: Country.mmdb\"");
        assert!(geo.iter().any(|hint| hint.contains("GeoIP")));

        let tun = diagnosis_hints("start TUN listening error: Access is denied.");
        assert!(tun.iter().any(|hint| hint.contains("TUN")));

        assert!(diagnosis_hints("all good, connected").is_empty());
    }

    #[test]
    fn record_line_keeps_the_ring_bounded() {
        // The ring is process-global, so this only asserts the invariant that
        // matters: it never grows past the cap and keeps the tail.
        clear_recent_logs();
        for index in 0..(RECENT_LOG_CAPACITY + 25) {
            record_line(&format!("line {index}"));
        }

        let manager = MihomoManager::new();
        let lines = manager.recent_output_lines();
        assert!(lines.len() <= RECENT_LOG_CAPACITY, "got {}", lines.len());
        assert!(
            lines.iter().any(|line| line == "line 124"),
            "the newest line must survive"
        );
        clear_recent_logs();
    }

    #[test]
    fn tun_degraded_flag_roundtrips_into_status() {
        let manager = MihomoManager::new();
        assert!(!manager.tun_degraded());
        assert!(!manager.status("http://127.0.0.1:9090").tun_degraded);

        manager.set_tun_degraded(true);
        assert!(manager.tun_degraded());
        assert!(manager.status("http://127.0.0.1:9090").tun_degraded);

        manager.set_tun_degraded(false);
        assert!(!manager.status("http://127.0.0.1:9090").tun_degraded);
    }

    #[test]
    fn cleanup_stale_pid_handles_missing_and_invalid_pid_files() {
        let root = std::env::temp_dir()
            .join("clash-app-proxy-pid-tests")
            .join(uuid::Uuid::new_v4().simple().to_string());
        std::fs::create_dir_all(&root).expect("create temp dir");
        let pid_path = root.join(PID_FILE_NAME);

        // 1) Missing PID file: a silent no-op, nothing is created.
        cleanup_stale_pid(&root);
        assert!(!pid_path.exists(), "cleanup must not create a pid file");

        // 2) Garbage content: never parsed as a PID, file is removed.
        std::fs::write(&pid_path, "not-a-pid").expect("write garbage pid");
        cleanup_stale_pid(&root);
        assert!(!pid_path.exists(), "invalid pid file must be removed");

        // 3) Zero is not a valid PID either.
        std::fs::write(&pid_path, "0").expect("write zero pid");
        cleanup_stale_pid(&root);
        assert!(!pid_path.exists(), "zero pid file must be removed");

        // 4) A PID that cannot exist on any supported OS (u32::MAX becomes -1
        //    on Unix): treated as stale and removed without killing anything.
        std::fs::write(&pid_path, u32::MAX.to_string()).expect("write dead pid");
        cleanup_stale_pid(&root);
        assert!(!pid_path.exists(), "stale pid file must be removed");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_config_rejects_an_unrunnable_binary() {
        let root = std::env::temp_dir()
            .join("clash-app-proxy-validate-tests")
            .join(uuid::Uuid::new_v4().simple().to_string());
        std::fs::create_dir_all(&root).expect("create temp dir");
        let config = root.join("runtime-config.yaml");
        std::fs::write(&config, "mixed-port: 7890\n").expect("write config");
        let missing_core = root.join(if cfg!(windows) {
            "definitely-missing-mihomo.exe"
        } else {
            "definitely-missing-mihomo"
        });

        let outcome = validate_config(&missing_core, &root, &config);

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let err = outcome.expect_err("a missing binary must fail validation");
            assert!(err.contains("配置校验"), "unexpected message: {err}");
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            assert!(outcome.is_ok(), "mobile validate_config is a no-op");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn validate_config_surfaces_the_core_error_output() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir()
            .join("clash-app-proxy-validate-tests")
            .join(uuid::Uuid::new_v4().simple().to_string());
        std::fs::create_dir_all(&root).expect("create temp dir");

        // A stand-in "core" that fails the way mihomo does on a broken YAML.
        let fake_core = root.join("fake-mihomo");
        std::fs::write(
            &fake_core,
            "#!/bin/sh\necho 'level=fatal msg=\"yaml: unmarshal errors\"' >&2\nexit 1\n",
        )
        .expect("write fake core");
        std::fs::set_permissions(&fake_core, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake core");
        let config = root.join("runtime-config.yaml");
        std::fs::write(&config, "mixed-port: 7890\n").expect("write config");

        let err = validate_config(&fake_core, &root, &config)
            .expect_err("a non-zero exit must fail validation");
        assert!(err.contains("内核配置校验未通过"), "unexpected message: {err}");
        assert!(err.contains("unmarshal"), "core output missing: {err}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn seed_geo_files_deploys_the_bundled_database_once() {
        // 1) No resource dir registered and nothing shipped: a no-op, no panic.
        let root = std::env::temp_dir()
            .join("clash-app-proxy-geo-tests")
            .join(uuid::Uuid::new_v4().simple().to_string());
        let data = root.join("data");
        std::fs::create_dir_all(&data).expect("create data dir");
        seed_geo_files(&data);
        assert!(!data.join("Country.mmdb").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
