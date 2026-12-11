//! System-wide HTTP/SOCKS proxy switch.
//!
//! * **Windows** — writes the classic WinINet registry values under
//!   `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings`
//!   (`ProxyEnable`, `ProxyServer`, `ProxyOverride`). This is what Chrome, Edge,
//!   IE/WinINet clients and most .NET apps read.
//! * **Linux** — best effort `gsettings`, i.e. GNOME's
//!   `org.gnome.system.proxy` schema. Headless / non-GNOME hosts report failure
//!   from the tool itself, and that is treated as "nothing to do" rather than an
//!   error, because the app still works through the TUN inbound.
//! * **Android / iOS** — no-op: there is no system proxy to toggle, traffic is
//!   captured by `VpnService` instead.
//!
//! Everything here is synchronous and short; callers may run it inside an async
//! handler as long as no lock is held across the call.

/// Host the proxy listens on (the core never binds the system proxy elsewhere).
pub const PROXY_HOST: &str = "127.0.0.1";

/// WinINet bypass list: loopback, RFC1918 and the `<local>` catch-all.
pub const WINDOWS_PROXY_OVERRIDE: &str = "localhost;127.*;10.*;192.168.*;<local>";

/// Enable or disable the OS-level proxy pointing at `127.0.0.1:<port>`.
///
/// `enabled == false` clears the proxy regardless of `port`.
pub fn apply_system_proxy(enabled: bool, port: u16) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        return windows::apply(enabled, port);
    }

    #[cfg(target_os = "linux")]
    {
        return linux::apply(enabled, port);
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        // Android/iOS: `VpnService` owns routing; macOS is out of scope for this
        // build. Keep the call a no-op so the command stays uniform.
        let _ = (enabled, port);
        Ok(())
    }
}

/* ------------------------------------------------------------------------- *
 * Windows
 * ------------------------------------------------------------------------- */

/// WinINet's "the settings changed" broadcast (39).
#[cfg(target_os = "windows")]
const INTERNET_OPTION_SETTINGS_CHANGED: u32 = 39;

/// WinINet's "re-read the settings you cached" request (37).
#[cfg(target_os = "windows")]
const INTERNET_OPTION_REFRESH: u32 = 37;

// `wininet.dll` is a system DLL, so declaring the single entry point we need is
// cheaper (and avoids a `windows-sys` dependency) than binding the whole API.
//
// `h_internet == NULL` applies the call to every WinINet session in the process;
// that is exactly what a global setting change needs. (`rustdoc` does not
// document `extern` blocks, so this stays a plain comment.)
#[cfg(target_os = "windows")]
#[link(name = "wininet")]
extern "system" {
    fn InternetSetOptionW(
        h_internet: *mut core::ffi::c_void,
        dw_option: u32,
        lp_buffer: *mut core::ffi::c_void,
        dw_buffer_length: u32,
    ) -> i32;
}

#[cfg(target_os = "windows")]
mod windows {
    use super::{PROXY_HOST, WINDOWS_PROXY_OVERRIDE};
    use core::ffi::c_void;
    use core::ptr::null_mut;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE};
    use winreg::RegKey;

    use super::{InternetSetOptionW, INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED};

    const INTERNET_SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

    /// Make every WinINet client notice the registry write immediately.
    ///
    /// Writing `ProxyEnable` / `ProxyServer` only changes what a *newly started*
    /// process reads. Chrome, Edge, IE and every .NET/WinHTTP app keep their
    /// settings cached inside `wininet.dll` per session and would keep using the
    /// old proxy — or keep bypassing it — until restarted:
    ///
    /// * `INTERNET_OPTION_SETTINGS_CHANGED` (39) tells WinINet the registry was
    ///   edited behind its back and invalidates that cache;
    /// * `INTERNET_OPTION_REFRESH` (37) makes the live sessions re-read it.
    ///
    /// Both take `NULL` handles/payloads: no per-connection option, no buffer.
    /// A zero return only means the WinINet session was already gone, which is
    /// not a reason to fail the proxy switch, so it is logged at debug level.
    fn notify_wininet() {
        // SAFETY: both calls pass NULL for the HINTERNET handle and the option
        // payload with a zero length; WinINet documents exactly that combination
        // for these two options and dereferences neither pointer.
        let (settings_changed, refreshed) = unsafe {
            (
                InternetSetOptionW(
                    null_mut::<c_void>(),
                    INTERNET_OPTION_SETTINGS_CHANGED,
                    null_mut::<c_void>(),
                    0,
                ),
                InternetSetOptionW(
                    null_mut::<c_void>(),
                    INTERNET_OPTION_REFRESH,
                    null_mut::<c_void>(),
                    0,
                ),
            )
        };

        if settings_changed == 0 && refreshed == 0 {
            log::debug!("WinINet 代理刷新未生效（无活动 WinINet 会话）");
        } else {
            log::debug!("WinINet 代理设置已广播: changed={settings_changed}, refresh={refreshed}");
        }
    }

    pub fn apply(enabled: bool, port: u16) -> Result<(), String> {
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(INTERNET_SETTINGS, KEY_SET_VALUE | KEY_QUERY_VALUE)
            .map_err(|err| format!("打开 Internet Settings 注册表项失败: {err}"))?;

        key.set_value("ProxyEnable", &u32::from(enabled))
            .map_err(|err| format!("写入 ProxyEnable 失败: {err}"))?;

        if enabled {
            let server = format!("{PROXY_HOST}:{port}");
            key.set_value("ProxyServer", &server)
                .map_err(|err| format!("写入 ProxyServer 失败: {err}"))?;
            key.set_value("ProxyOverride", &WINDOWS_PROXY_OVERRIDE.to_string())
                .map_err(|err| format!("写入 ProxyOverride 失败: {err}"))?;
        }

        // The handle must be closed before the broadcast: an open key with
        // `KEY_SET_VALUE` keeps the hive pinned, and the refresh is supposed to
        // observe the finished write.
        drop(key);
        notify_wininet();

        log::info!(
            "系统代理已{} (127.0.0.1:{port})",
            if enabled { "启用" } else { "停用" }
        );
        Ok(())
    }
}

/* ------------------------------------------------------------------------- *
 * Linux (GNOME / gsettings)
 * ------------------------------------------------------------------------- */

#[cfg(target_os = "linux")]
mod linux {
    use super::PROXY_HOST;
    use std::process::Command;

    /// `gsettings set <schema> <key> <value>`; returns whether the tool ran and
    /// reported success.
    fn set(schema: &str, key: &str, value: &str) -> bool {
        match Command::new("gsettings")
            .args(["set", schema, key, value])
            .output()
        {
            Ok(output) => output.status.success(),
            // No `gsettings` binary (headless server / non-GNOME desktop).
            Err(_) => false,
        }
    }

    pub fn apply(enabled: bool, port: u16) -> Result<(), String> {
        if !enabled {
            let cleared = set("org.gnome.system.proxy", "mode", "none");
            if !cleared {
                log::debug!("gsettings 不可用，跳过系统代理还原");
            }
            return Ok(());
        }

        let port_text = port.to_string();
        let mut any_applied = set("org.gnome.system.proxy", "mode", "manual");

        for schema in [
            "org.gnome.system.proxy.http",
            "org.gnome.system.proxy.https",
            "org.gnome.system.proxy.socks",
        ] {
            any_applied |= set(schema, "host", PROXY_HOST);
            any_applied |= set(schema, "port", &port_text);
        }

        // `use-same-proxy` keeps the GNOME panel consistent with the manual block.
        any_applied |= set("org.gnome.system.proxy", "use-same-proxy", "true");

        if any_applied {
            log::info!("系统代理已启用 (127.0.0.1:{port})");
        } else {
            // Non-fatal by design: TUN still routes traffic on such hosts.
            log::debug!("当前环境没有可用的 gsettings，系统代理未改动");
        }

        Ok(())
    }
}

/* ------------------------------------------------------------------------- *
 * Tests
 * ------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_override_matches_wininet_conventions() {
        assert!(WINDOWS_PROXY_OVERRIDE.starts_with("localhost;"));
        assert!(WINDOWS_PROXY_OVERRIDE.contains("127.*"));
        assert!(WINDOWS_PROXY_OVERRIDE.contains("192.168.*"));
        assert!(WINDOWS_PROXY_OVERRIDE.ends_with("<local>"));
    }

    #[test]
    fn proxy_host_is_loopback() {
        assert_eq!(PROXY_HOST, "127.0.0.1");
    }

    /// Only the platforms whose implementation is a pure no-op are safe to call
    /// in a test run: Windows would edit the live registry and Linux would
    /// reconfigure the developer's desktop.
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    #[test]
    fn apply_is_a_noop_off_desktop() {
        assert!(apply_system_proxy(true, 7890).is_ok());
        assert!(apply_system_proxy(false, 7890).is_ok());
    }
}
