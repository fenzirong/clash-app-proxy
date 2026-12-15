//! Rule injection engine for **Rule-mode per-app proxy** (规则模式应用分流).
//!
//! This module is the single source of truth for two things:
//!
//! 1. [`compute_injected_rules`] — the `PROCESS-NAME` / `PROCESS-PATH` lines that
//!    get **prepended** to `rules:` (mirrored 1:1 by `computeInjectedRules` in
//!    `src/services/tauriApi.ts`, which drives the browser mock preview).
//! 2. [`merge_runtime_config`] — takes the user's *base* profile YAML plus the
//!    current [`AppSettings`] + [`AppProxyConfig`] and produces the
//!    `runtime-config.yaml` that is handed to the Mihomo core
//!    (`mihomo -f runtime-config.yaml`).
//!
//! Design notes
//! ------------
//! * `find-process-mode: always` is mandatory: without it Mihomo only resolves
//!   the owning process for a subset of connections and per-app routing is
//!   unreliable.
//! * Injected rules are prepended, because Clash evaluates rules top-to-bottom
//!   and stops at the first match.
//! * `whitelist` therefore ends its injected block with `MATCH,DIRECT`. Since the
//!   block sits above the profile rules, that terminal match shadows the
//!   profile's own `MATCH,...` — every unselected application goes direct.
//!   The profile's stale terminal `MATCH` line is dropped so the generated file
//!   states the intent explicitly instead of carrying a dead rule.
//! * The base config is edited **structurally** (a `serde_yaml::Mapping`), never
//!   with string surgery, so untouched sections survive verbatim and no
//!   accidental duplicate keys are introduced.
//! * The merge is **idempotent**: lines a previous merge already injected are
//!   stripped from the incoming `rules:` before the fresh block is prepended, so
//!   merging generated output into itself converges instead of stacking a second
//!   copy of every `PROCESS-NAME` rule.
//!
//! Full-parity layering
//! --------------------
//! [`merge_runtime_config`] is the historical three-argument entry point and stays
//! compatible (it forwards defaults). [`merge_runtime_config_full`] adds the three
//! Verge-parity layers, applied **in this order**:
//!
//! 1. `override_yaml` — the user's "全局覆写" document. Its top-level keys are
//!    deep-merged into the base profile *before* anything else, so the app's own
//!    settings (ports, mode, TUN, DNS, rules) always win over a stale override.
//! 2. `dns` — the structured DNS form, written as a full `dns:` mapping.
//! 3. `user_rules` — hand-written rules, injected directly below the per-app
//!    block and above the profile's own rules.

use std::collections::HashSet;
use std::path::Path;

use serde_yaml::{Mapping, Value};

use crate::models::{
    AppProxyConfig, AppProxyMode, AppRuleAction, AppSettings, DnsConfig, LogLevel, ProxyMode,
    TunStack, UserRule,
};

/* ------------------------------------------------------------------------- *
 * Constants
 * ------------------------------------------------------------------------- */

/// Built-in target for "go direct".
pub const TARGET_DIRECT: &str = "DIRECT";
/// Built-in target for "block".
pub const TARGET_REJECT: &str = "REJECT";
/// Fallback proxy group when `default_proxy_group` is blank.
pub const FALLBACK_GROUP: &str = "PROXY";

/// Terminal rule that makes `whitelist` mode fail closed (everything else direct).
pub const WHITELIST_TERMINAL_RULE: &str = "MATCH,DIRECT";

/// `find-process-mode` value required for per-app routing.
pub const FIND_PROCESS_MODE: &str = "always";

/// **Loopback guard** — the three rules that must sit at the absolute top of
/// `rules:`, above every `PROCESS-NAME` / `PROCESS-PATH` / `PROCESS-PATH-REGEX`
/// line.
///
/// Multi-process desktop apps (Antigravity, VS Code, JetBrains IDEs, Docker
/// Desktop, …) split into a UI process and a language/worker process that talk
/// to each other over `127.0.0.1:<port>` or `::1:<port>`. Mihomo decides the
/// route **per connection**, and the rule list stops at the first match — so a
/// `PROCESS-NAME,Antigravity.exe,PROXY` line sitting at position 1 also captured
/// the connection the UI made to its *own* `language_server_windows_x64.exe`
/// and shipped the loopback traffic to a remote proxy server. The IDE then
/// hangs on "starting language server" while the proxy log fills with
/// `127.0.0.1` CONNECTs.
///
/// Keeping the guard above the per-app block is therefore not cosmetic: those
/// three lines are the only thing that makes local IPC keep working while the
/// same executable is being proxied for its *external* traffic.
///
/// `no-resolve` matters for the CIDR forms: without it Mihomo would try to
/// resolve whatever hostname is involved before comparing, which defeats the
/// purpose (and produces DNS noise) for an address that is already an IP.
pub const LOOPBACK_GUARD_RULES: [&str; 3] = [
    "IP-CIDR,127.0.0.0/8,DIRECT,no-resolve",
    "IP-CIDR6,::1/128,DIRECT,no-resolve",
    "DOMAIN,localhost,DIRECT",
];

/// [`LOOPBACK_GUARD_RULES`] as owned lines, ready to be prepended.
pub fn loopback_guard_rules() -> Vec<String> {
    LOOPBACK_GUARD_RULES
        .iter()
        .map(|line| (*line).to_string())
        .collect()
}

/// Helper binaries a main process spawns that must share its route.
///
/// Antigravity ships its language servers as standalone executables
/// (`language_server_windows_x64.exe`, `language_server.exe`, …) started from the
/// app's own folder, and Steam delegates every network request to
/// `steamwebhelper.exe`. Matching only the launcher leaves the helpers unrouted,
/// so the UI is proxied while the process that actually fetches the content is
/// not.
///
/// The lookup is keyed by the **lower-cased** process name and returns the
/// canonical casing Mihomo should match against.
pub fn companion_processes(process_lower: &str) -> &'static [&'static str] {
    match process_lower {
        "antigravity.exe" => &[
            "language_server_windows_x64.exe",
            "language_server_windows_arm64.exe",
            // Some Antigravity builds (and every re-spawned server) ship the
            // helper under the un-suffixed name, so the arch-tagged entries alone
            // leave those installs with an unrouted model/telemetry channel.
            "language_server.exe",
        ],
        "antigravity" => &["language_server_linux_x64", "language_server_linux_arm64"],
        "steam.exe" => &["steamwebhelper.exe"],
        _ => &[],
    }
}

/// Directories that identify a *container* rather than a product, so a
/// `PROCESS-PATH-REGEX` anchored on them would sweep in unrelated software
/// (`C:\Windows\System32\…`, `C:\Program Files\…`, `/usr/bin/…`).
const GENERIC_PARENT_DIRS: [&str; 14] = [
    "windows",
    "system32",
    "syswow64",
    "program files",
    "program files (x86)",
    "programs",
    "bin",
    "usr",
    "local",
    "desktop",
    "downloads",
    "temp",
    "appdata",
    "roaming",
];

/// Escape a literal filesystem directory for use inside a Mihomo regex rule.
///
/// Backslashes are doubled (a Windows path must reach the regex engine as
/// `\\`) and every other metacharacter is neutralised, so `C:\Program Files
/// (x86)\App` can never turn into a group or a wildcard.
fn escape_regex_dir(dir: &str) -> String {
    let mut out = String::with_capacity(dir.len() * 2);
    for ch in dir.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '|' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Build a `PROCESS-PATH-REGEX` pattern that covers **every** binary inside the
/// directory a rule's executable lives in — the app's own install folder.
///
/// Returns `None` when the parent directory is not a dedicated app folder:
/// generic containers (`C:\Windows\System32`, `/usr/bin`, `…\Downloads`), a
/// drive root (`C:\`), an empty parent, or a directory containing a comma (which
/// Mihomo would read as the next rule field and reject).
fn app_install_regex(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }

    let parent = Path::new(trimmed).parent()?;
    let dir = parent.to_string_lossy();
    let dir = dir.trim();
    if dir.is_empty() {
        return None;
    }

    // Last path component: `C:\Apps\Antigravity` -> `Antigravity`. A trailing
    // separator yields an empty component, which is exactly how a drive root
    // ("C:\") is rejected.
    let last = dir.rsplit(['\\', '/']).next().unwrap_or_default();
    if last.is_empty() || last.ends_with(':') {
        return None;
    }
    let lower = last.to_ascii_lowercase();
    if GENERIC_PARENT_DIRS.contains(&lower.as_str()) {
        return None;
    }

    // A comma would be parsed as a field separator by Mihomo's rule matcher.
    if dir.contains(',') {
        return None;
    }

    // `[\\/]` accepts both separators, `(?i)` makes the match case-insensitive
    // on Windows, `^` anchors at the start of the full executable path and `.*`
    // covers the binary (and any nested sub-directory inside the app folder).
    Some(format!(r"(?i)^{}[\\/].*", escape_regex_dir(dir)))
}

/* ------------------------------------------------------------------------- *
 * Rule injection
 * ------------------------------------------------------------------------- */

/// Compute the process rules that must be prepended to `rules:`.
///
/// Semantics — kept in lock-step with `computeInjectedRules()` in
/// `src/services/tauriApi.ts`:
///
/// | mode        | selected app becomes                                          |
/// |-------------|---------------------------------------------------------------|
/// | `override`  | `proxy` -> target group · `direct` -> DIRECT · `reject` -> REJECT · `rule` -> *nothing* (profile decides) |
/// | `whitelist` | same as `override`, plus a trailing `MATCH,DIRECT`             |
/// | `blacklist` | always `DIRECT`, regardless of the stored action               |
///
/// Disabled rules, blank process names and duplicate lines are skipped.
/// Order is preserved (highest priority first).
pub fn compute_injected_rules(config: &AppProxyConfig) -> Vec<String> {
    if !config.enabled {
        return Vec::new();
    }

    let fallback_group = {
        let trimmed = config.default_proxy_group.trim();
        if trimmed.is_empty() {
            FALLBACK_GROUP
        } else {
            trimmed
        }
    };

    let mut lines: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // The loopback guard is unconditionally the first thing in the list. It is
    // seeded before the per-app loop and de-duplicated through the same `seen`
    // set, so it can never be pushed twice no matter how often the config is
    // merged.
    for guard in LOOPBACK_GUARD_RULES {
        if seen.insert(guard.to_string()) {
            lines.push(guard.to_string());
        }
    }

    for rule in &config.rules {
        if !rule.enabled {
            continue;
        }

        // `PROCESS-PATH` only wins when an exact path is actually available;
        // otherwise fall back to the process name so the rule is not lost.
        let path = rule
            .process_path
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let use_path = rule.match_by_path && path.is_some();

        let (field, value) = if use_path {
            ("PROCESS-PATH", path.unwrap_or_default())
        } else {
            ("PROCESS-NAME", rule.process_name.trim())
        };

        if value.is_empty() {
            continue;
        }

        let target = if config.mode == AppProxyMode::Blacklist {
            // Selected apps bypass the proxy regardless of their stored action.
            TARGET_DIRECT
        } else {
            match rule.action {
                // Follow the profile's own rules for this app: inject nothing.
                AppRuleAction::Rule => continue,
                AppRuleAction::Proxy => match rule.target_group.as_deref().map(str::trim) {
                    Some(group) if !group.is_empty() => group,
                    _ => fallback_group,
                },
                AppRuleAction::Direct => TARGET_DIRECT,
                AppRuleAction::Reject => TARGET_REJECT,
            }
        };

        let line = format!("{field},{value},{target}");
        if seen.insert(line.clone()) {
            lines.push(line);
        }

        // A `PROCESS-PATH` match is already exhaustive: the user pinned one
        // binary, so neither the companion helpers nor the install-folder
        // sweep may widen it behind their back.
        if use_path {
            continue;
        }

        // 1. Companion helpers: the language server / renderer / helper exe a
        //    multi-process app spawns. Right after the main rule so the group
        //    is contiguous and readable.
        for helper in companion_processes(&value.to_ascii_lowercase()) {
            let helper_line = format!("PROCESS-NAME,{helper},{target}");
            if seen.insert(helper_line.clone()) {
                lines.push(helper_line);
            }
        }

        // 2. Everything else inside the app's own install folder. Antigravity
        //    keeps its language server under
        //    `...\Antigravity\resources\app\...`, i.e. a *sub*-directory of the
        //    folder the launcher lives in, so anchoring on the parent covers
        //    it without listing each helper by hand.
        if let Some(pattern) = path.and_then(app_install_regex) {
            let regex_line = format!("PROCESS-PATH-REGEX,{pattern},{target}");
            if seen.insert(regex_line.clone()) {
                lines.push(regex_line);
            }
        }
    }

    if config.mode == AppProxyMode::Whitelist {
        // Fail closed: anything not matched above goes direct.
        lines.push(WHITELIST_TERMINAL_RULE.to_string());
    }

    lines
}

/* ------------------------------------------------------------------------- *
 * User rules ("全局扩展规则")
 * ------------------------------------------------------------------------- */

/// Render the enabled [`UserRule`]s as Clash rule lines.
///
/// Format is `<rule_type>,<payload>,<target>`; a `MATCH` rule carries no payload
/// and is rendered as `MATCH,<target>`. Disabled entries, blank rule types and
/// non-`MATCH` rules without a payload are skipped (Mihomo would reject them),
/// and byte-identical duplicates collapse into the first occurrence so a rule
/// can never be injected twice.
pub fn compute_user_rules(rules: &[UserRule]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for rule in rules {
        if !rule.enabled {
            continue;
        }

        let rule_type = rule.rule_type.trim();
        if rule_type.is_empty() {
            continue;
        }

        let payload = rule.payload.trim();
        let target = rule.target.trim();
        if target.is_empty() {
            continue;
        }

        let is_match = rule_type.eq_ignore_ascii_case("MATCH");
        let line = if payload.is_empty() {
            if !is_match {
                // Every non-terminal rule type needs a payload to match on.
                continue;
            }
            format!("{rule_type},{target}")
        } else {
            format!("{rule_type},{payload},{target}")
        };

        if seen.insert(line.clone()) {
            out.push(line);
        }
    }

    out
}

/* ------------------------------------------------------------------------- *
 * Runtime config merge
 * ------------------------------------------------------------------------- */

/// Merge `base_yaml` (the user's profile) with the app settings and per-app
/// config, producing the runtime config consumed by the Mihomo core.
///
/// Always enforced:
///  * `mixed-port`, `allow-lan`, `ipv6`, `mode`, `log-level`
///  * `port` / `socks-port` are **deleted**: they would bind two extra listeners
///    and, on the usual `port: 7890` subscription, collide with `mixed-port`
///  * `external-controller: 127.0.0.1:<controller_port>` + `secret`
///  * `find-process-mode: always`
///
/// When `settings.tun_enabled`:
///  * `tun.enable: true`, `tun.stack`, `tun.auto-route`, `tun.auto-detect-interface`
///  * `tun.strict-route: true`, `tun.dns-hijack`, `tun.route-exclude-address`
///  * `dns.enable: true` (a hijacked `any:53` query only works with the internal
///    resolver running)
///
/// `tun.include-process` / `tun.exclude-process` are deliberately **not**
/// written: the shipping Mihomo build has no such fields and silently ignores
/// them (see [`UNSUPPORTED_TUN_KEYS`]). Per-app scoping comes from
/// `find-process-mode: always` plus the process rules.
///
/// When `app_proxy.enabled`, the loopback guard and the per-app rules are
/// prepended to `rules:` — in that order, because a `PROCESS-NAME` line above
/// the guard would route `127.0.0.1` through the proxy.
///
/// The function is idempotent: `merge(merge(x))` equals `merge(x)`.
///
/// This is the historical entry point; it forwards to
/// [`merge_runtime_config_full`] with empty user rules, the default DNS block and
/// no override document.
pub fn merge_runtime_config(
    base_yaml: &str,
    settings: &AppSettings,
    app_proxy: &AppProxyConfig,
) -> Result<String, String> {
    merge_runtime_config_full(
        base_yaml,
        settings,
        app_proxy,
        &[],
        &DnsConfig::default(),
        "",
    )
}

/// Full-parity merge: profile + settings + per-app rules + user rules + DNS +
/// global override document.
///
/// Layer order (later layers win):
///
/// 1. `base_yaml` — the active profile, untouched sections preserved verbatim.
/// 2. `override_yaml` — deep-merged top-level keys (a broken or non-mapping
///    override is ignored with a warning: an optional file must never be able to
///    stop the core from starting).
/// 3. enforced settings keys + the `tun:` block.
/// 4. `dns:` block, derived from the structured [`DnsConfig`].
/// 5. `rules:` — per-app block, then user rules, then the profile's own rules.
///
/// Idempotent for every layer: the DNS block is rewritten (never duplicated), and
/// rule lines that are already present from a previous merge are stripped before
/// the fresh blocks are prepended.
pub fn merge_runtime_config_full(
    base_yaml: &str,
    settings: &AppSettings,
    app_proxy: &AppProxyConfig,
    user_rules: &[UserRule],
    dns: &DnsConfig,
    override_yaml: &str,
) -> Result<String, String> {
    let mut doc = parse_document(base_yaml)?;

    apply_override_document(&mut doc, override_yaml);

    set_key(
        &mut doc,
        "mixed-port",
        Value::from(u64::from(settings.mixed_port)),
    );
    // A subscription that ships `port:` / `socks-port:` keeps those listeners
    // bound *alongside* the mixed listener. When the profile and the app agree on
    // the number — the very common `port: 7890` against the default
    // `mixed-port: 7890` — the core dies on startup with "address already in
    // use"; when they differ the user silently gets two extra listeners on ports
    // the UI never shows. `mixed-port` is the single source of truth here, so
    // both per-protocol keys are dropped from the merged document.
    remove_key(&mut doc, "port");
    remove_key(&mut doc, "socks-port");
    set_key(&mut doc, "allow-lan", Value::from(settings.allow_lan));
    set_key(&mut doc, "ipv6", Value::from(settings.ipv6));
    set_key(
        &mut doc,
        "mode",
        Value::from(proxy_mode_str(settings.proxy_mode)),
    );
    set_key(
        &mut doc,
        "log-level",
        Value::from(log_level_str(settings.log_level)),
    );
    set_key(
        &mut doc,
        "external-controller",
        Value::from(format!("127.0.0.1:{}", settings.controller_port)),
    );
    set_key(
        &mut doc,
        "secret",
        Value::from(settings.controller_secret.clone()),
    );
    set_key(
        &mut doc,
        "find-process-mode",
        Value::from(FIND_PROCESS_MODE),
    );

    apply_tun_block(&mut doc, settings);
    // Mihomo hijacks port 53 through the TUN interface (`dns-hijack`), but a
    // hijacked query is only answered when the internal DNS server is running.
    // With `dns.enable: false` the tunnel comes up and every lookup inside it
    // stalls, so "TUN on" implies "DNS on".
    apply_dns_block(&mut doc, dns, settings.tun_enabled);
    apply_rules(&mut doc, app_proxy, user_rules)?;

    serde_yaml::to_string(&Value::Mapping(doc))
        .map_err(|err| format!("序列化运行时配置失败: {err}"))
}

/* ------------------------------------------------------------------------- *
 * GeoSite graceful fallback
 * ------------------------------------------------------------------------- */

/// File name mihomo looks for when a `GEOSITE` rule or `dns.fallback-filter`
/// entry is used.
pub const GEOSITE_FILE_NAME: &str = "geosite.dat";

/// Warning logged when the runtime config had to be neutered because the GeoSite
/// database is absent. Mihomo otherwise aborts with
/// `can't download GeoSite.dat: ...` *before* the proxy is up, which is exactly
/// the failure mode that strands an upgrading user with a dead core.
pub const GEOSITE_MISSING_WARNING: &str =
    "未找到 geosite.dat，已临时跳过 dns.fallback-filter.geosite 以便内核顺利启动";

/// Does `data_dir` contain a GeoSite database?
///
/// Case-insensitive on purpose: CI ships `geosite.dat`, some archives carry
/// `GeoSite.dat`, and Linux is case-sensitive about both. A missing/unreadable
/// directory simply means "not present" — the caller degrades gracefully.
pub fn geosite_dat_present(data_dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return false;
    };

    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_str()
            .map(|name| name.eq_ignore_ascii_case(GEOSITE_FILE_NAME))
            .unwrap_or(false)
    })
}

/// Degrade a runtime config that references the GeoSite database when that
/// database is **not** available.
///
/// Contract:
///  * `geosite.dat` present in `data_dir` -> the YAML is returned **verbatim**
///    (`fallback-filter.geosite` and every `GEOSITE` rule survive untouched).
///    This is the normal v0.2.7 case, because the installer/portable zip ships
///    the database and `seed_geo_files` deploys it into the run directory.
///  * `geosite.dat` absent -> `dns.fallback-filter.geosite` is dropped and every
///    `GEOSITE,...` rule is removed, so the core can boot without going online to
///    fetch a database it cannot reach yet.
///  * Anything unparsable is returned unchanged: a stale profile must never be
///    turned into a startup failure by the fallback itself.
pub fn strip_missing_geo_references(yaml: &str, data_dir: &Path) -> String {
    if geosite_dat_present(data_dir) {
        return yaml.to_string();
    }

    let Ok(mut doc) = parse_document(yaml) else {
        return yaml.to_string();
    };

    let dropped_fallback_filter = strip_fallback_filter_geosite(&mut doc);
    let dropped_rules = strip_geosite_rules(&mut doc);

    if !dropped_fallback_filter && dropped_rules == 0 {
        // Nothing referenced GeoSite: leave the document byte-identical so the
        // merge stays idempotent.
        return yaml.to_string();
    }

    log::warn!("{GEOSITE_MISSING_WARNING}");
    if dropped_rules > 0 {
        log::warn!("未找到 geosite.dat，已临时跳过 {dropped_rules} 条 GEOSITE 规则");
    }

    serde_yaml::to_string(&Value::Mapping(doc)).unwrap_or_else(|_| yaml.to_string())
}

/// Remove `dns.fallback-filter.geosite`. Returns whether anything changed.
fn strip_fallback_filter_geosite(map: &mut Mapping) -> bool {
    let Some(mut dns) = find(map, "dns")
        .and_then(Value::as_mapping)
        .cloned()
    else {
        return false;
    };

    let Some(mut filter) = find(&dns, "fallback-filter")
        .and_then(Value::as_mapping)
        .cloned()
    else {
        return false;
    };

    if find(&filter, "geosite").is_none() {
        return false;
    }

    remove_key(&mut filter, "geosite");
    set_key(&mut dns, "fallback-filter", Value::Mapping(filter));
    set_key(map, "dns", Value::Mapping(dns));
    true
}

/// Drop every `GEOSITE,...` entry from `rules:`. Returns how many were removed.
fn strip_geosite_rules(map: &mut Mapping) -> usize {
    let Some(rules) = find(map, "rules").and_then(Value::as_sequence).cloned() else {
        return 0;
    };

    let total = rules.len();
    let kept: Vec<Value> = rules
        .into_iter()
        .filter(|rule| !is_geosite_rule(rule))
        .collect();
    let dropped = total - kept.len();

    if dropped > 0 {
        set_key(map, "rules", Value::Sequence(kept));
    }

    dropped
}

/// Is this a `GEOSITE,<payload>,<target>` rule (any case, any whitespace)?
fn is_geosite_rule(value: &Value) -> bool {
    let Some(line) = rule_line(value) else {
        return false;
    };

    line.split(',')
        .next()
        .map(|head| head.trim().eq_ignore_ascii_case("GEOSITE"))
        .unwrap_or(false)
}

/// Parse the profile YAML into a mapping. An empty document is treated as an
/// empty mapping so a brand-new install can still start the core.
fn parse_document(base_yaml: &str) -> Result<Mapping, String> {
    if base_yaml.trim().is_empty() {
        return Ok(Mapping::new());
    }

    match serde_yaml::from_str::<Value>(base_yaml) {
        Ok(Value::Mapping(map)) => Ok(map),
        Ok(Value::Null) => Ok(Mapping::new()),
        Ok(other) => Err(format!(
            "基础配置的根节点必须是映射(map)，实际是 {}",
            yaml_kind(&other)
        )),
        Err(err) => Err(format!("解析基础配置失败: {err}")),
    }
}

/* ------------------------------------------------------------------------- *
 * Global override document ("全局覆写")
 * ------------------------------------------------------------------------- */

/// Deep-merge the user's override document into the profile document.
///
/// Contract:
///  * an empty / whitespace-only document is a no-op;
///  * a non-mapping document (list, scalar) is ignored with a warning — the merge
///    must stay usable so a stale override can never block a core start;
///  * mapping values merge recursively (override wins on every leaf), everything
///    else replaces the base value.
fn apply_override_document(map: &mut Mapping, override_yaml: &str) {
    let trimmed = override_yaml.trim();
    if trimmed.is_empty() {
        return;
    }

    let parsed = match serde_yaml::from_str::<Value>(trimmed) {
        Ok(value) => value,
        Err(err) => {
            log::warn!("全局覆写不是合法 YAML，已忽略: {err}");
            return;
        }
    };

    match parsed {
        Value::Null => {}
        Value::Mapping(over) => deep_merge_mapping(map, &over),
        other => log::warn!(
            "全局覆写的根节点必须是映射(map)，实际是 {}，已忽略",
            yaml_kind(&other)
        ),
    }
}

/// Recursive mapping merge: `over` wins, nested mappings merge key by key.
fn deep_merge_mapping(base: &mut Mapping, over: &Mapping) {
    for (key, value) in over.iter() {
        let Some(name) = key.as_str() else {
            // Non-string keys cannot be looked up by name: replace verbatim.
            base.insert(key.clone(), value.clone());
            continue;
        };

        // Clone the base branch out first: `find` borrows `base`, and the branch
        // is mutated below.
        let existing = find(base, name).and_then(|value| value.as_mapping().cloned());

        match (existing, value) {
            (Some(mut branch), Value::Mapping(incoming)) => {
                deep_merge_mapping(&mut branch, incoming);
                set_key(base, name, Value::Mapping(branch));
            }
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

/* ------------------------------------------------------------------------- *
 * DNS block
 * ------------------------------------------------------------------------- */

/// Write the `dns:` block from the structured [`DnsConfig`].
///
/// Unknown keys already present in the profile's own `dns:` block (for example
/// `nameserver-policy` or `fake-ip-filter-mode`) survive untouched, and the keys
/// this function owns are always rewritten to the same value, which keeps the
/// merge idempotent. When `enable` is false the block is only neutered (if the
/// profile had one) instead of being deleted, mirroring the `tun:` behaviour.
/// Patch the `dns:` block.
///
/// `force_enable` is set whenever TUN is on: the tunnel hijacks `any:53`, and a
/// hijacked query is answered only by Mihomo's own DNS server. Turning DNS off
/// while TUN is up yields a core that is "running" but cannot resolve anything
/// inside the tunnel, so the switch is overridden (with a warning) rather than
/// honoured into a broken state.
fn apply_dns_block(map: &mut Mapping, dns: &DnsConfig, force_enable: bool) {
    let has_block = find(map, "dns").is_some();
    let mut block = find(map, "dns")
        .and_then(|value| value.as_mapping())
        .cloned()
        .unwrap_or_default();

    if !dns.enable && !force_enable {
        if has_block {
            set_key(&mut block, "enable", Value::from(false));
            set_key(map, "dns", Value::Mapping(block));
        }
        return;
    }

    if !dns.enable {
        log::warn!("TUN 已开启，DNS 被强制启用（Mihomo 需要内部 DNS 才能响应 dns-hijack 的 any:53 查询）");
    }

    set_key(&mut block, "enable", Value::from(true));

    let enhanced_mode = dns.enhanced_mode.trim();
    if enhanced_mode.is_empty() {
        remove_key(&mut block, "enhanced-mode");
    } else {
        set_key(&mut block, "enhanced-mode", Value::from(enhanced_mode));
    }

    let fake_ip_range = dns.fake_ip_range.trim();
    if fake_ip_range.is_empty() {
        remove_key(&mut block, "fake-ip-range");
    } else {
        set_key(&mut block, "fake-ip-range", Value::from(fake_ip_range));
    }

    set_seq_if_any(&mut block, "fake-ip-filter", &dns.fake_ip_filter);
    set_seq_if_any(&mut block, "default-nameserver", &dns.default_nameserver);
    set_seq_if_any(&mut block, "nameserver", &dns.nameserver);
    set_seq_if_any(&mut block, "fallback", &dns.fallback);
    set_seq_if_any(
        &mut block,
        "proxy-server-nameserver",
        &dns.proxy_server_nameserver,
    );

    set_key(&mut block, "respect-rules", Value::from(dns.respect_rules));
    set_key(&mut block, "prefer-h3", Value::from(dns.prefer_h3));

    // Hard guard: Mihomo v1.19+ aborts the whole start with
    //   `if "respect-rules" is turned on, "proxy-server-nameserver" cannot be empty`
    // so the pair is repaired here, after every layer (structured config, the
    // profile's own `dns:` block, an old saved `dns-config.json`) has been merged.
    ensure_respect_rules_nameserver(&mut block, dns);

    // Enabling DNS on TUN's behalf is only useful if there is a resolver to
    // answer with; a block carrying `enable: true` and no `nameserver` makes
    // Mihomo fall back to an empty resolver set.
    if force_enable && !dns.enable {
        ensure_hijack_nameserver(&mut block);
    }

    set_key(map, "dns", Value::Mapping(block));
}

/// Guarantee a usable `nameserver` when DNS was force-enabled on TUN's behalf.
fn ensure_hijack_nameserver(block: &mut Mapping) {
    if has_non_blank_entry(find(block, "nameserver")) {
        return;
    }

    let fallback: Vec<String> = RESPECT_RULES_FALLBACK_NAMESERVER
        .iter()
        .map(|ns| (*ns).to_string())
        .collect();

    log::warn!("TUN 需要 DNS 但未配置 nameserver，已补全为 {fallback:?}");
    set_key(block, "nameserver", seq_of(&fallback));
    if !has_non_blank_entry(find(block, "default-nameserver")) {
        set_key(block, "default-nameserver", seq_of(&fallback));
    }
}

/// Fallback resolvers used when `respect-rules` is on but nothing usable was
/// configured: plain UDP resolvers work before any tunnel exists.
const RESPECT_RULES_FALLBACK_NAMESERVER: [&str; 2] = ["223.5.5.5", "119.29.29.29"];

/// Whether a YAML sequence holds at least one non-blank string.
fn has_non_blank_entry(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_sequence)
        .map(|seq| {
            seq.iter()
                .any(|item| item.as_str().is_some_and(|text| !text.trim().is_empty()))
        })
        .unwrap_or(false)
}

/// Guarantee that `respect-rules: true` never ships with an empty
/// `proxy-server-nameserver`.
///
/// Runs against the *merged* block, so it also repairs a profile that hard-codes
/// `respect-rules: true` in its own `dns:` section, and a stale `dns-config.json`
/// written by an older release. Without it Mihomo v1.19+ refuses to start and the
/// UI only shows a fatal DNS error.
fn ensure_respect_rules_nameserver(block: &mut Mapping, dns: &DnsConfig) {
    let respect_rules = find(block, "respect-rules")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if !respect_rules {
        return;
    }

    if has_non_blank_entry(find(block, "proxy-server-nameserver")) {
        return;
    }

    // Prefer the plain resolvers the user already configured — that is exactly
    // what `default-nameserver` holds; otherwise use the built-in pair.
    let source: Vec<String> = if dns.default_nameserver.iter().any(|ns| !ns.trim().is_empty()) {
        dns.default_nameserver.clone()
    } else {
        RESPECT_RULES_FALLBACK_NAMESERVER
            .iter()
            .map(|ns| (*ns).to_string())
            .collect()
    };

    let cleaned: Vec<String> = source
        .iter()
        .map(|ns| ns.trim().to_string())
        .filter(|ns| !ns.is_empty())
        .collect();

    log::warn!(
        "respect-rules 已开启但 proxy-server-nameserver 为空，已自动补全为 {cleaned:?}（Mihomo v1.19+ 拒绝该组合）"
    );
    set_key(block, "proxy-server-nameserver", seq_of(&cleaned));
}

/// Keys older releases wrote into `tun:` that the shipping Mihomo build does
/// **not** implement.
///
/// Verified against `Mihomo Meta v1.19.33` (the binary bundled with Clash
/// Verge): the `tun:` decoder has no `include-process` / `exclude-process` field
/// at all — the strings `include-process`, `IncludeProcess` and
/// `exclude-process` do not occur anywhere in the executable, while its
/// neighbours (`include-uid`, `include-package`, `dns-hijack`,
/// `strict-route`, `route-exclude-address`) do. `mihomo -t` therefore prints
/// `test is successful` and the key is **silently dropped** — the worst
/// possible outcome, because the UI claims "per-app TUN scoping" while TUN
/// happily routes everything.
///
/// Desktop per-app scoping is already fully covered by
/// `find-process-mode: always` + the `PROCESS-NAME` / `PROCESS-PATH` /
/// `PROCESS-PATH-REGEX` rules, so these keys are stripped instead of being
/// emitted as decoration.
const UNSUPPORTED_TUN_KEYS: [&str; 2] = ["include-process", "exclude-process"];

/// DNS hijack targets: plain UDP and TCP port 53 on every interface, so a
/// hard-coded resolver inside an application cannot escape the tunnel.
const TUN_DNS_HIJACK: [&str; 2] = ["any:53", "tcp://any:53"];

/// Addresses the TUN route must never touch.
///
/// `127.0.0.0/8` / `::1` belong to the host: routing them through the tunnel
/// breaks every local IPC channel — IDE language servers, Docker, local
/// databases, `localhost` admin panels — and is the second half of the
/// Antigravity failure (the first half being the missing rule guard).
const TUN_ROUTE_EXCLUDE_ADDRESS: [&str; 2] = ["127.0.0.0/8", "::1/128"];

/// Patch the `tun:` block.
///
/// Always enforced when TUN is on: `enable`, `stack`, `auto-route`,
/// `auto-detect-interface`, `strict-route`, `dns-hijack`,
/// `route-exclude-address`. `strict-route` makes the OS-level route the only
/// path out (no leak when an app binds its own socket), and the DNS hijack +
/// `route-exclude-address` pair is what keeps `any:53` hijackable without
/// swallowing loopback.
fn apply_tun_block(map: &mut Mapping, settings: &AppSettings) {
    let has_tun = find(map, "tun").is_some();
    let mut tun = match find(map, "tun").and_then(|value| value.as_mapping()) {
        Some(existing) => existing.clone(),
        None => Mapping::new(),
    };

    // Whatever the switch says, the dead keys never survive: a profile copied
    // from an older version would otherwise keep advertising scoping that the
    // core ignores.
    for key in UNSUPPORTED_TUN_KEYS {
        remove_key(&mut tun, key);
    }

    if !settings.tun_enabled {
        // TUN switched off in the GUI: honour the profile's other tun keys but
        // make sure the inbound cannot silently stay enabled.
        if has_tun {
            set_key(&mut tun, "enable", Value::from(false));
            set_key(map, "tun", Value::Mapping(tun));
        }
        return;
    }

    set_key(&mut tun, "enable", Value::from(true));
    set_key(
        &mut tun,
        "stack",
        Value::from(tun_stack_str(settings.tun_stack)),
    );
    set_key(&mut tun, "auto-route", Value::from(true));
    set_key(&mut tun, "auto-detect-interface", Value::from(true));
    set_key(&mut tun, "strict-route", Value::from(true));
    set_key(
        &mut tun,
        "dns-hijack",
        seq_of(&TUN_DNS_HIJACK.map(str::to_string)),
    );
    set_key(
        &mut tun,
        "route-exclude-address",
        seq_of(&TUN_ROUTE_EXCLUDE_ADDRESS.map(str::to_string)),
    );

    set_key(map, "tun", Value::Mapping(tun));
}

/// Prepend the injected per-app rules, then the user rules, and normalise the
/// `rules:` list.
///
/// Idempotency contract: given `base` = output of a previous merge with the same
/// settings/config/rules, this function yields the same list again. It achieves
/// that by dropping every incoming rule line that is byte-identical to a line the
/// current config would inject or would add from the user-rule editor, then
/// prepending exactly one fresh copy of each block.
///
/// The dropped line and the prepended line are the same rule with the same
/// target, and the prepended copy sits above it in evaluation order — so the
/// routing decision for that process is unchanged. Only the duplicate vanishes.
fn apply_rules(
    map: &mut Mapping,
    app_proxy: &AppProxyConfig,
    user_rules: &[UserRule],
) -> Result<(), String> {
    let had_rules = find(map, "rules").is_some();

    let mut profile_rules: Vec<String> = match find(map, "rules") {
        Some(Value::Sequence(seq)) => seq.iter().filter_map(rule_line).collect(),
        Some(Value::Null) | None => Vec::new(),
        Some(other) => return Err(format!("rules 字段必须是列表，实际是 {}", yaml_kind(other))),
    };

    let mut injected: Vec<String> = if app_proxy.enabled {
        compute_injected_rules(app_proxy)
    } else {
        Vec::new()
    };
    let mut user_block = compute_user_rules(user_rules);

    // Both blocks are generated before anything is written so the outbound
    // sanity pass below runs exactly once per merge, against the document that
    // already carries the profile's `proxies:` and `proxy-groups:`.
    remap_unknown_targets(map, &mut injected, &mut user_block);

    let user_block_has_match = user_block.iter().any(|line| is_terminal_match(line));

    // When per-app routing is off but the user hand-wrote rules, the loopback
    // guard still has to be there: a user rule like `PROCESS-NAME,Antigravity.exe,
    // PROXY` (or a `DOMAIN-SUFFIX` line for an app that also opens a local
    // socket) captures `127.0.0.1` exactly the same way. `compute_injected_rules`
    // already seeds the guard, so this only fills the gap left by an empty
    // per-app block.
    let guard: Vec<String> = if injected.is_empty() && !user_block.is_empty() {
        loopback_guard_rules()
    } else {
        Vec::new()
    };

    let mut rules: Vec<String> = Vec::new();

    if !injected.is_empty() {
        if app_proxy.mode == AppProxyMode::Whitelist {
            // The injected block already terminates with MATCH,DIRECT. The
            // profile's own terminal MATCH would be unreachable below it, so
            // drop it rather than emit a dead rule.
            profile_rules.retain(|line| !is_terminal_match(line));
        }
    }

    if !user_block.is_empty() && user_block_has_match {
        // A user MATCH rule shadows whatever the profile ends with, so the
        // profile's own terminal MATCH is dropped as a dead rule.
        profile_rules.retain(|line| !is_terminal_match(line));
    }

    // Order: loopback guard -> per-app block -> user block -> profile rules.
    // Everything is collected first so a single retain pass can drop the copy a
    // previous merge (or a hand-written duplicate) left in the profile — that is
    // what keeps re-merging idempotent instead of stacking a second copy of the
    // guard and of every `PROCESS-NAME` line.
    rules.extend(guard);
    rules.extend(injected);
    rules.extend(user_block);

    if !rules.is_empty() {
        let emitted: HashSet<&str> = rules.iter().map(String::as_str).collect();
        profile_rules.retain(|line| !emitted.contains(line.as_str()));
    }

    rules.extend(profile_rules);

    if rules.is_empty() && !had_rules {
        return Ok(());
    }

    set_key(map, "rules", seq_of(&rules));
    Ok(())
}

/* ------------------------------------------------------------------------- *
 * Outbound sanity pass ("Proxy [PROXY] not found")
 * ------------------------------------------------------------------------- *
 *
 * Per-app rules and user rules are written against `default_proxy_group` (a
 * hard-coded `PROXY` whenever the user never picked one). Airport subscriptions
 * are free to name their groups anything — `🚀 节点选择`, `Proxy`, `漏网之鱼` — and
 * frequently ship **no** `PROXY` group at all. Mihomo then refuses the whole
 * configuration:
 *
 * ```text
 * parse config error: proxy [PROXY] not found
 * ```
 *
 * ...and the core exits on startup, which the UI can only report as "内核启动后
 * 意外退出". Rather than making the user hunt for a rule they never wrote, every
 * generated target is validated against the outbounds the merged document
 * actually declares and re-pointed at the best available group.
 */

/// Targets Mihomo always accepts, whether or not the profile declares them.
///
/// `DIRECT` / `REJECT` are the two documented rule actions, `PASS` and
/// `COMPATIBLE` are the rule-level control targets, `REJECT-DROP` is the
/// silent-drop variant, and `GLOBAL` is the selector group Mihomo synthesises for
/// every runtime — so a `MATCH,GLOBAL` rule a user wrote by hand is valid and
/// must never be "repaired" into something else.
const BUILTIN_OUTBOUNDS: [&str; 6] = [
    TARGET_DIRECT,
    TARGET_REJECT,
    "PASS",
    "COMPATIBLE",
    "REJECT-DROP",
    "GLOBAL",
];

/// Optional trailing flag on `IP-CIDR` / `IP-CIDR6` / `GEOIP` rules.
const NO_RESOLVE_FLAG: &str = "no-resolve";

/// Every name a rule may legally point at in this document.
///
/// `proxies` contributes the nodes, `proxy-groups` the policy groups, and
/// [`BUILTIN_OUTBOUNDS`] the four targets that need no declaration.
fn collect_outbound_names(map: &Mapping) -> HashSet<String> {
    let mut names: HashSet<String> = BUILTIN_OUTBOUNDS
        .iter()
        .map(|name| (*name).to_string())
        .collect();

    for key in ["proxies", "proxy-groups"] {
        let Some(Value::Sequence(entries)) = find(map, key) else {
            continue;
        };

        for entry in entries {
            let Some(name) = entry
                .as_mapping()
                .and_then(|mapping| find(mapping, "name"))
                .and_then(Value::as_str)
            else {
                continue;
            };

            let trimmed = name.trim();
            if !trimmed.is_empty() {
                names.insert(trimmed.to_string());
            }
        }
    }

    names
}

/// Best replacement target for an unknown group name.
///
/// Preference order: the first `select` group (the one a user actually clicks in
/// a panel), then the first declared group of any type, then `DIRECT` — a direct
/// rule always parses, so the core boots even on a profile with no groups at all.
fn fallback_proxy_group(map: &Mapping) -> String {
    let Some(Value::Sequence(groups)) = find(map, "proxy-groups") else {
        return TARGET_DIRECT.to_string();
    };

    let group_name = |entry: &Value| -> Option<String> {
        entry
            .as_mapping()
            .and_then(|mapping| find(mapping, "name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
    };

    let group_type = |entry: &Value| -> String {
        entry
            .as_mapping()
            .and_then(|mapping| find(mapping, "type"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    };

    // A `select` group is the only one a user can steer from the panel, so it is
    // the most useful place to dump traffic that was meant for a missing group.
    if let Some(name) = groups
        .iter()
        .find(|entry| group_type(entry) == "select")
        .and_then(group_name)
    {
        return name;
    }

    groups
        .iter()
        .find_map(group_name)
        .unwrap_or_else(|| TARGET_DIRECT.to_string())
}

/// Re-point every generated rule whose target is not a declared outbound.
///
/// Only the generated blocks (per-app + user rules) are rewritten: the profile's
/// own rules are the subscription author's business, and mangling them would hide
/// a real problem from the user instead of fixing ours.
fn remap_unknown_targets(map: &Mapping, injected: &mut [String], user_block: &mut [String]) {
    if injected.is_empty() && user_block.is_empty() {
        return;
    }

    let valid = collect_outbound_names(map);
    let fallback = fallback_proxy_group(map);

    let remapped =
        remap_targets(injected, &valid, &fallback) + remap_targets(user_block, &valid, &fallback);

    if remapped > 0 {
        log::warn!(
            "{remapped} 条规则的代理策略组在当前配置中不存在，已回退到 \"{fallback}\"（避免内核报 Proxy not found 无法启动）"
        );
    }
}

/// Rewrite one block in place; returns how many lines changed.
fn remap_targets(lines: &mut [String], valid: &HashSet<String>, fallback: &str) -> usize {
    let mut remapped = 0;

    for line in lines.iter_mut() {
        let Some(fixed) = remap_rule_target(line, valid, fallback) else {
            continue;
        };

        log::warn!("规则 \"{}\" 的目标不存在，已改为 \"{fixed}\"", line.as_str());
        *line = fixed;
        remapped += 1;
    }

    remapped
}

/// Return the line with its target replaced, or `None` when it is already valid.
///
/// The target is the last comma-separated field, except on `IP-CIDR` / `GEOIP`
/// style rules where an optional trailing `no-resolve` flag follows it.
fn remap_rule_target(line: &str, valid: &HashSet<String>, fallback: &str) -> Option<String> {
    let mut fields: Vec<&str> = line.split(',').collect();
    if fields.len() < 2 {
        return None;
    }

    let mut index = fields.len() - 1;
    if fields[index].trim().eq_ignore_ascii_case(NO_RESOLVE_FLAG) {
        if index == 0 {
            return None;
        }
        index -= 1;
    }

    // `index == 0` would mean the rule type itself is the target: malformed, and
    // not something a rewrite could improve.
    if index == 0 {
        return None;
    }

    let target = fields[index].trim();
    if target.is_empty() || valid.contains(target) {
        return None;
    }

    fields[index] = fallback;

    // Rebuild canonically: Clash tolerates spaces around the commas, but the
    // generated file should not depend on how the user typed the rule.
    Some(
        fields
            .iter()
            .map(|field| field.trim())
            .collect::<Vec<&str>>()
            .join(","),
    )
}

/// Turn one `rules:` entry into the canonical `TYPE,PAYLOAD,TARGET` string.
fn rule_line(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        let trimmed = text.trim();
        return if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }

    if value.is_null() {
        return None;
    }

    // Tolerate structured (map/list) rule entries by rendering them back to
    // YAML — better a verbose-but-correct rule than a silently dropped one.
    serde_yaml::to_string(value)
        .ok()
        .map(|rendered| rendered.trim().to_string())
        .filter(|rendered| !rendered.is_empty())
}

/// Is this the catch-all `MATCH` rule (with or without an explicit target)?
fn is_terminal_match(line: &str) -> bool {
    match line.split(',').next() {
        Some(head) => head.trim().eq_ignore_ascii_case("MATCH"),
        None => false,
    }
}

/* ------------------------------------------------------------------------- *
 * serde_yaml helpers (only iter/insert/clone — no fragile index impls)
 * ------------------------------------------------------------------------- */

fn find<'a>(map: &'a Mapping, key: &str) -> Option<&'a Value> {
    map.iter()
        .find(|(candidate, _)| candidate.as_str() == Some(key))
        .map(|(_, value)| value)
}

/// Insert-or-replace. `Mapping` keeps the original position of an existing key,
/// so key order in the generated file stays stable across regenerations.
fn set_key(map: &mut Mapping, key: &str, value: Value) {
    map.insert(Value::from(key), value);
}

fn without_key(map: &Mapping, key: &str) -> Mapping {
    let mut out = Mapping::new();
    for (candidate, value) in map.iter() {
        if candidate.as_str() == Some(key) {
            continue;
        }
        out.insert(candidate.clone(), value.clone());
    }
    out
}

fn remove_key(map: &mut Mapping, key: &str) {
    if find(map, key).is_none() {
        return;
    }
    let cleaned = without_key(map, key);
    *map = cleaned;
}

fn seq_of(items: &[String]) -> Value {
    Value::Sequence(items.iter().map(|item| Value::from(item.clone())).collect())
}

/// Write a string list, trimming entries and dropping blanks. An effectively
/// empty list removes the key instead of emitting `key: []`, so the generated
/// file never overrides a profile value with nothing.
fn set_seq_if_any(map: &mut Mapping, key: &str, items: &[String]) {
    let cleaned: Vec<String> = items
        .iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect();

    if cleaned.is_empty() {
        remove_key(map, key);
    } else {
        set_key(map, key, seq_of(&cleaned));
    }
}

fn yaml_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Sequence(_) => "list",
        Value::Mapping(_) => "map",
        Value::Tagged(_) => "tagged",
    }
}

/* ------------------------------------------------------------------------- *
 * Enum -> Mihomo string
 * ------------------------------------------------------------------------- */

pub(crate) fn proxy_mode_str(mode: ProxyMode) -> &'static str {
    match mode {
        ProxyMode::Rule => "rule",
        ProxyMode::Global => "global",
        ProxyMode::Direct => "direct",
    }
}

pub(crate) fn tun_stack_str(stack: TunStack) -> &'static str {
    match stack {
        TunStack::System => "system",
        TunStack::Gvisor => "gvisor",
        TunStack::Mixed => "mixed",
    }
}

pub(crate) fn log_level_str(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Silent => "silent",
        LogLevel::Error => "error",
        LogLevel::Warning => "warning",
        LogLevel::Info => "info",
        LogLevel::Debug => "debug",
    }
}

/* ------------------------------------------------------------------------- *
 * Tests
 * ------------------------------------------------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AppCategory, AppProxyRule};

    /* ---------------------------- fixtures ---------------------------- */

    fn rule(
        id: &str,
        process_name: &str,
        action: AppRuleAction,
        target_group: Option<&str>,
    ) -> AppProxyRule {
        AppProxyRule {
            id: id.to_string(),
            process_name: process_name.to_string(),
            process_path: None,
            display_name: process_name.to_string(),
            action,
            target_group: target_group.map(str::to_string),
            enabled: true,
            match_by_path: false,
            category: Some(AppCategory::Custom),
        }
    }

    fn path_rule(id: &str, process_name: &str, path: Option<&str>) -> AppProxyRule {
        AppProxyRule {
            id: id.to_string(),
            process_name: process_name.to_string(),
            process_path: path.map(str::to_string),
            display_name: process_name.to_string(),
            action: AppRuleAction::Proxy,
            target_group: None,
            enabled: true,
            match_by_path: true,
            category: None,
        }
    }

    /// Mixed rule set: proxy / direct / reject / rule / disabled.
    fn sample_rules() -> Vec<AppProxyRule> {
        let mut disabled = rule("app-off", "disabled.exe", AppRuleAction::Proxy, None);
        disabled.enabled = false;

        vec![
            rule(
                "app-chrome",
                "chrome.exe",
                AppRuleAction::Proxy,
                Some("PROXY"),
            ),
            rule("app-code", "Code.exe", AppRuleAction::Rule, None),
            rule("app-steam", "steam.exe", AppRuleAction::Direct, None),
            rule("app-bt", "qbittorrent.exe", AppRuleAction::Reject, None),
            rule("app-tg", "Telegram.exe", AppRuleAction::Proxy, Some("AUTO")),
            disabled,
        ]
    }

    fn config(mode: AppProxyMode, enabled: bool) -> AppProxyConfig {
        AppProxyConfig {
            enabled,
            mode,
            default_proxy_group: "PROXY".to_string(),
            apply_to_tun: true,
            rules: sample_rules(),
        }
    }

    const BASE_YAML: &str = r#"
mixed-port: 1
allow-lan: true
mode: global
log-level: debug
proxies:
  - { name: "HK 01", type: ss, server: hk01.example.net, port: 8443, cipher: aes-256-gcm, password: "PLACEHOLDER" }
proxy-groups:
  - { name: PROXY, type: select, proxies: [AUTO, "HK 01"] }
  - { name: AUTO, type: url-test, proxies: ["HK 01"], url: "https://www.gstatic.com/generate_204", interval: 300 }
rules:
  - DOMAIN-SUFFIX,google.com,PROXY
  - GEOIP,CN,DIRECT
  - MATCH,PROXY
"#;

    fn parse(yaml: &str) -> Mapping {
        match serde_yaml::from_str::<Value>(yaml) {
            Ok(Value::Mapping(map)) => map,
            other => panic!("expected a YAML mapping, got {other:?}"),
        }
    }

    fn text_at(map: &Mapping, key: &str) -> Option<String> {
        find(map, key)
            .and_then(|value| value.as_str())
            .map(str::to_string)
    }

    fn num_at(map: &Mapping, key: &str) -> Option<u64> {
        find(map, key).and_then(|value| value.as_u64())
    }

    fn bool_at(map: &Mapping, key: &str) -> Option<bool> {
        find(map, key).and_then(|value| value.as_bool())
    }

    fn seq_at(map: &Mapping, key: &str) -> Vec<String> {
        find(map, key)
            .and_then(|value| value.as_sequence())
            .map(|seq| {
                seq.iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn tun_at(map: &Mapping) -> Mapping {
        match find(map, "tun").and_then(|value| value.as_mapping()) {
            Some(tun) => tun.clone(),
            None => panic!("missing tun block"),
        }
    }

    /// The lines `rules:` must start with: the loopback guard, then `rest`.
    fn guarded(rest: Vec<String>) -> Vec<String> {
        let mut out = loopback_guard_rules();
        out.extend(rest);
        out
    }

    /// `rules:` of a merged document, as plain lines.
    fn rules_at(map: &Mapping) -> Vec<String> {
        seq_at(map, "rules")
    }

    /* ------------------------ injection: disabled --------------------- */

    #[test]
    fn disabled_config_injects_nothing() {
        let cfg = config(AppProxyMode::Override, false);
        assert!(compute_injected_rules(&cfg).is_empty());
        assert!(compute_injected_rules(&config(AppProxyMode::Whitelist, false)).is_empty());
        assert!(compute_injected_rules(&config(AppProxyMode::Blacklist, false)).is_empty());
    }

    /* ------------------------ injection: override --------------------- */

    #[test]
    fn override_mode_uses_per_app_targets() {
        let lines = compute_injected_rules(&config(AppProxyMode::Override, true));

        assert_eq!(
            lines,
            guarded(vec![
                "PROCESS-NAME,chrome.exe,PROXY".to_string(),
                "PROCESS-NAME,steam.exe,DIRECT".to_string(),
                "PROCESS-NAME,steamwebhelper.exe,DIRECT".to_string(),
                "PROCESS-NAME,qbittorrent.exe,REJECT".to_string(),
                "PROCESS-NAME,Telegram.exe,AUTO".to_string(),
            ]),
            "override mode must keep order, honour targets and skip rule/disabled entries"
        );
    }

    #[test]
    fn override_mode_does_not_append_terminal_match() {
        let lines = compute_injected_rules(&config(AppProxyMode::Override, true));
        assert!(!lines.iter().any(|line| line.starts_with("MATCH")));
    }

    /* ------------------------ injection: whitelist -------------------- */

    #[test]
    fn whitelist_mode_appends_match_direct_last() {
        let lines = compute_injected_rules(&config(AppProxyMode::Whitelist, true));

        assert_eq!(
            lines.last().map(String::as_str),
            Some(WHITELIST_TERMINAL_RULE)
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| *line == WHITELIST_TERMINAL_RULE)
                .count(),
            1,
            "the terminal rule must appear exactly once"
        );
        assert!(lines.contains(&"PROCESS-NAME,chrome.exe,PROXY".to_string()));
        assert!(lines.contains(&"PROCESS-NAME,steam.exe,DIRECT".to_string()));
    }

    #[test]
    fn whitelist_mode_without_rules_still_fails_closed() {
        let cfg = AppProxyConfig {
            enabled: true,
            mode: AppProxyMode::Whitelist,
            default_proxy_group: "PROXY".to_string(),
            apply_to_tun: false,
            rules: Vec::new(),
        };
        assert_eq!(
            compute_injected_rules(&cfg),
            guarded(vec![WHITELIST_TERMINAL_RULE.to_string()])
        );
    }

    /* ------------------------ injection: blacklist -------------------- */

    #[test]
    fn blacklist_mode_forces_direct_regardless_of_action() {
        let lines = compute_injected_rules(&config(AppProxyMode::Blacklist, true));

        assert_eq!(
            lines,
            guarded(vec![
                "PROCESS-NAME,chrome.exe,DIRECT".to_string(),
                "PROCESS-NAME,Code.exe,DIRECT".to_string(),
                // steam.exe is selected for bypass; its rename helper follows it
                // with the same (forced DIRECT) target.
                "PROCESS-NAME,steam.exe,DIRECT".to_string(),
                "PROCESS-NAME,steamwebhelper.exe,DIRECT".to_string(),
                "PROCESS-NAME,qbittorrent.exe,DIRECT".to_string(),
                "PROCESS-NAME,Telegram.exe,DIRECT".to_string(),
            ]),
            "every enabled selection must bypass the proxy, including action=rule"
        );
        assert!(!lines.iter().any(|line| line.starts_with("MATCH")));
    }

    /* --------------------------- path matching ------------------------ */

    #[test]
    fn path_matching_uses_process_path_when_available() {
        let cfg = AppProxyConfig {
            enabled: true,
            mode: AppProxyMode::Override,
            default_proxy_group: "PROXY".to_string(),
            apply_to_tun: false,
            rules: vec![
                path_rule(
                    "app-chrome",
                    "chrome.exe",
                    Some("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"),
                ),
                path_rule("app-blank", "blank.exe", Some("   ")),
                path_rule("app-missing", "missing.exe", None),
            ],
        };

        let lines = compute_injected_rules(&cfg);
        assert_eq!(
            lines,
            guarded(vec![
                "PROCESS-PATH,C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe,PROXY"
                    .to_string(),
                "PROCESS-NAME,blank.exe,PROXY".to_string(),
                "PROCESS-NAME,missing.exe,PROXY".to_string(),
            ]),
            "matchByPath without a usable path must degrade to PROCESS-NAME"
        );
    }

    #[test]
    fn path_matching_ignored_when_match_by_path_is_false() {
        let mut r = path_rule("app-chrome", "chrome.exe", Some("/usr/bin/chrome"));
        r.match_by_path = false;
        let cfg = AppProxyConfig {
            enabled: true,
            mode: AppProxyMode::Override,
            default_proxy_group: "PROXY".to_string(),
            apply_to_tun: false,
            rules: vec![r],
        };
        assert_eq!(
            compute_injected_rules(&cfg),
            guarded(vec!["PROCESS-NAME,chrome.exe,PROXY".to_string()]),
            "/usr/bin is a generic container, so no PROCESS-PATH-REGEX may be emitted"
        );
    }

    /* ------------------------ targets & dedupe ------------------------ */

    #[test]
    fn proxy_without_target_uses_default_group() {
        let cfg = AppProxyConfig {
            enabled: true,
            mode: AppProxyMode::Override,
            default_proxy_group: "  ".to_string(),
            apply_to_tun: false,
            rules: vec![rule("app-a", "a.exe", AppRuleAction::Proxy, None)],
        };
        assert_eq!(
            compute_injected_rules(&cfg),
            guarded(vec![format!("PROCESS-NAME,a.exe,{FALLBACK_GROUP}")])
        );

        let cfg = AppProxyConfig {
            default_proxy_group: "节点选择".to_string(),
            ..cfg
        };
        assert_eq!(
            compute_injected_rules(&cfg),
            guarded(vec!["PROCESS-NAME,a.exe,节点选择".to_string()])
        );
    }

    #[test]
    fn duplicate_rules_are_collapsed() {
        let cfg = AppProxyConfig {
            enabled: true,
            mode: AppProxyMode::Override,
            default_proxy_group: "PROXY".to_string(),
            apply_to_tun: false,
            rules: vec![
                rule("a", "chrome.exe", AppRuleAction::Proxy, Some("PROXY")),
                rule("b", "chrome.exe", AppRuleAction::Proxy, Some("PROXY")),
                rule("c", "  ", AppRuleAction::Proxy, Some("PROXY")),
            ],
        };
        assert_eq!(
            compute_injected_rules(&cfg),
            guarded(vec!["PROCESS-NAME,chrome.exe,PROXY".to_string()])
        );
    }

    /* --------------- multi-process apps (Antigravity et al.) ---------- */

    const ANTIGRAVITY_PATH: &str =
        "C:\\Users\\fzh\\AppData\\Local\\Programs\\Antigravity\\Antigravity.exe";

    fn antigravity_config() -> AppProxyConfig {
        AppProxyConfig {
            enabled: true,
            mode: AppProxyMode::Override,
            default_proxy_group: "PROXY".to_string(),
            apply_to_tun: true,
            rules: vec![AppProxyRule {
                id: "app-antigravity".to_string(),
                process_name: "Antigravity.exe".to_string(),
                process_path: Some(ANTIGRAVITY_PATH.to_string()),
                display_name: "Antigravity".to_string(),
                action: AppRuleAction::Proxy,
                target_group: None,
                enabled: true,
                match_by_path: false,
                category: Some(AppCategory::Custom),
            }],
        }
    }

    #[test]
    fn loopback_guard_sits_strictly_above_the_antigravity_rule() {
        let lines = compute_injected_rules(&antigravity_config());

        assert_eq!(
            &lines[..3],
            &LOOPBACK_GUARD_RULES.map(str::to_string),
            "the guard must own the first three slots: {lines:?}"
        );
        let main = lines
            .iter()
            .position(|line| line == "PROCESS-NAME,Antigravity.exe,PROXY")
            .expect("the antigravity rule itself must still be emitted");

        for guard in LOOPBACK_GUARD_RULES {
            let at = lines
                .iter()
                .position(|line| line.as_str() == guard)
                .unwrap_or_else(|| panic!("missing guard line {guard}"));
            assert!(
                at < main,
                "{guard} must be evaluated before the per-app rule ({at} !< {main}): {lines:?}"
            );
        }

        // Nothing above the guard, ever: rule 0 is the IPv4 loopback block.
        assert!(
            lines.iter().take(3).all(|line| {
                line.starts_with("IP-CIDR,")
                    || line.starts_with("IP-CIDR6,")
                    || line.starts_with("DOMAIN,localhost,")
            }),
            "no PROCESS-* line may precede the guard: {lines:?}"
        );
    }

    #[test]
    fn antigravity_emits_companion_and_install_dir_rules() {
        let lines = compute_injected_rules(&antigravity_config());

        assert_eq!(lines[3], "PROCESS-NAME,Antigravity.exe,PROXY");
        assert_eq!(
            lines[4], "PROCESS-NAME,language_server_windows_x64.exe,PROXY",
            "the Windows x64 language server must follow the launcher"
        );
        assert_eq!(
            lines[5], "PROCESS-NAME,language_server_windows_arm64.exe,PROXY",
            "the Windows arm64 language server must follow the launcher"
        );
        assert_eq!(
            lines[6], "PROCESS-NAME,language_server.exe,PROXY",
            "the un-suffixed helper must follow the launcher too"
        );
        assert_eq!(
            lines[7],
            "PROCESS-PATH-REGEX,(?i)^C:\\\\Users\\\\fzh\\\\AppData\\\\Local\\\\Programs\\\\\
             Antigravity[\\\\/].*,PROXY",
            "the whole install folder must be covered, backslashes escaped"
        );
        assert_eq!(lines.len(), 8, "nothing else may be injected: {lines:?}");
    }

    #[test]
    fn generic_install_dirs_never_get_a_path_regex() {
        for path in [
            "C:\\Windows\\System32\\notepad.exe",
            "C:\\Program Files\\app.exe",
            "C:\\Users\\fzh\\Downloads\\setup.exe",
            "/usr/bin/curl",
            "/",
            "C:\\tool.exe",
            "   ",
        ] {
            assert!(
                app_install_regex(path).is_none(),
                "{path} is a generic container (or no path at all) and must not sweep a regex"
            );
        }

        let dedicated = app_install_regex("C:\\Apps\\Antigravity\\Antigravity.exe")
            .expect("a dedicated app folder must produce a regex");
        assert!(dedicated.starts_with("(?i)^C:\\\\Apps\\\\Antigravity"), "{dedicated}");
        assert!(dedicated.ends_with("[\\\\/].*"), "{dedicated}");
    }

    #[test]
    fn install_dir_regex_escapes_metacharacters_and_rejects_commas() {
        let pattern = app_install_regex("C:\\Apps\\My.App (Beta)+\\app.exe")
            .expect("a dedicated app folder must produce a regex");
        assert!(pattern.contains("My\\.App \\(Beta\\)\\+"), "{pattern}");

        assert!(
            app_install_regex("C:\\Apps\\Weird, Inc\\app.exe").is_none(),
            "a comma would be read as the next rule field and must be refused"
        );
    }

    #[test]
    fn companion_lookup_covers_known_multi_process_apps() {
        assert_eq!(
            companion_processes("antigravity.exe"),
            &[
                "language_server_windows_x64.exe",
                "language_server_windows_arm64.exe",
                "language_server.exe"
            ]
        );
        assert_eq!(
            companion_processes("antigravity"),
            &["language_server_linux_x64", "language_server_linux_arm64"]
        );
        assert_eq!(companion_processes("steam.exe"), &["steamwebhelper.exe"]);
        assert!(companion_processes("chrome.exe").is_empty());
    }

    /// The un-suffixed helper is what a live Antigravity install actually spawns;
    /// without a rule line it keeps reaching the network directly.
    #[test]
    fn antigravity_rules_cover_the_unsuffixed_language_server() {
        let lines = compute_injected_rules(&antigravity_config());
        let helper = "PROCESS-NAME,language_server.exe,PROXY";

        assert!(
            lines.iter().any(|line| line == helper),
            "language_server.exe must be routed like its arch-tagged siblings: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .filter(|line| line.as_str() == helper)
                .count()
                == 1,
            "the helper rule must not stack: {lines:?}"
        );
    }

    #[test]
    fn antigravity_merge_is_idempotent_and_stays_guarded() {
        let settings = tun_settings();
        let cfg = antigravity_config();

        let first = merge_runtime_config(BASE_YAML, &settings, &cfg).expect("first merge");
        let second = merge_runtime_config(&first, &settings, &cfg).expect("second merge");
        assert_eq!(first, second, "re-merging must be a no-op");

        let rules = rules_at(&parse(&second));
        assert_eq!(&rules[..3], &LOOPBACK_GUARD_RULES.map(str::to_string));
        assert_eq!(
            rules
                .iter()
                .filter(|line| line.as_str() == "PROCESS-NAME,Antigravity.exe,PROXY")
                .count(),
            1
        );
        assert_eq!(
            rules
                .iter()
                .filter(|line| line.starts_with("PROCESS-PATH-REGEX,"))
                .count(),
            1,
            "the install-dir regex must not stack: {rules:?}"
        );
        assert_eq!(
            rules
                .iter()
                .filter(|line| line.as_str() == LOOPBACK_GUARD_RULES[0])
                .count(),
            1
        );
    }

    #[test]
    fn tun_forces_dns_enable_but_only_while_tun_is_on() {
        let merged = merge_runtime_config_full(
            BASE_YAML,
            &tun_settings(),
            &antigravity_config(),
            &[],
            &dns_off(),
            "",
        )
        .expect("merge must succeed");
        let doc = parse(&merged);
        let dns = find(&doc, "dns")
            .and_then(|value| value.as_mapping())
            .expect("dns block must exist");

        assert_eq!(
            bool_at(dns, "enable"),
            Some(true),
            "a hijacked any:53 query needs the internal resolver"
        );
        assert!(
            !seq_at(dns, "nameserver").is_empty(),
            "a forced-on DNS block must still carry a resolver"
        );

        // TUN off: the switch is honoured again.
        let merged = merge_runtime_config_full(
            BASE_YAML,
            &AppSettings::default(),
            &antigravity_config(),
            &[],
            &dns_off(),
            "",
        )
        .expect("merge must succeed");
        let doc = parse(&merged);
        // TUN off + DNS off: nothing may force the resolver back on. When the
        // profile carries no `dns:` block the merger writes none at all.
        if let Some(dns) = find(&doc, "dns").and_then(|value| value.as_mapping()) {
            assert_eq!(bool_at(dns, "enable"), Some(false));
        } else {
            assert!(
                find(&doc, "dns").is_none(),
                "no dns block may be synthesised while DNS stays off"
            );
        }
    }

    /* ---------------------- merge: enforced keys --------------------- */

    /// A subscription that also declares `port` / `socks-port` must come out of the
    /// merge with `mixed-port` **only**.
    ///
    /// Live failure this pins down: the profile carried `port: 7890`, the app
    /// enforced `mixed-port: 7890`, and Mihomo refused to start because the same
    /// address was claimed twice. Two listeners the UI never displays is the mild
    /// version of the same bug.
    #[test]
    fn merge_drops_port_and_socks_port_in_favour_of_mixed_port() {
        let profile = r#"
port: 7890
socks-port: 7891
allow-lan: false
proxies:
  - { name: "HK 01", type: ss, server: hk01.example.net, port: 8443, cipher: aes-256-gcm, password: "PLACEHOLDER" }
proxy-groups:
  - { name: PROXY, type: select, proxies: ["HK 01"] }
rules:
  - MATCH,PROXY
"#;

        let merged = merge_runtime_config(
            profile,
            &AppSettings::default(),
            &config(AppProxyMode::Override, false),
        )
        .expect("merge must succeed");

        let doc = parse(&merged);
        assert_eq!(
            num_at(&doc, "mixed-port"),
            Some(7890),
            "mixed-port remains the single inbound listener"
        );
        assert!(
            find(&doc, "port").is_none(),
            "`port:` must be evicted, it collides with mixed-port: {merged}"
        );
        assert!(
            find(&doc, "socks-port").is_none(),
            "`socks-port:` must be evicted: {merged}"
        );

        // The wire format must not carry them either — a stray top-level `port:`
        // line would parse back into the very collision this test is about. Only
        // un-indented lines count: `proxies[].port` is a *node* port and must stay.
        let rendered = serde_yaml::to_string(&Value::Mapping(doc.clone())).expect("re-render");
        for key in ["port:", "socks-port:"] {
            assert!(
                !rendered
                    .lines()
                    .any(|line| !line.starts_with([' ', '\t']) && line.starts_with(key)),
                "top-level `{key}` survived into the emitted YAML: {rendered}"
            );
        }

        // Enforcement is idempotent: merging the already-merged document keeps the
        // key gone instead of resurrecting it from a stale layer.
        let again =
            merge_runtime_config(&merged, &AppSettings::default(), &AppProxyConfig::default())
                .expect("second merge");
        assert!(find(&parse(&again), "port").is_none());
        assert_eq!(num_at(&parse(&again), "mixed-port"), Some(7890));
    }

    #[test]
    fn merge_enforces_core_settings() {
        let settings = AppSettings {
            mixed_port: 7891,
            controller_port: 9091,
            controller_secret: "s3cret".to_string(),
            allow_lan: true,
            ipv6: true,
            proxy_mode: ProxyMode::Rule,
            log_level: LogLevel::Warning,
            ..AppSettings::default()
        };

        let merged =
            merge_runtime_config(BASE_YAML, &settings, &config(AppProxyMode::Override, false))
                .expect("merge must succeed");
        let doc = parse(&merged);

        assert_eq!(num_at(&doc, "mixed-port"), Some(7891));
        assert_eq!(bool_at(&doc, "allow-lan"), Some(true));
        assert_eq!(bool_at(&doc, "ipv6"), Some(true));
        assert_eq!(text_at(&doc, "mode").as_deref(), Some("rule"));
        assert_eq!(text_at(&doc, "log-level").as_deref(), Some("warning"));
        assert_eq!(
            text_at(&doc, "external-controller").as_deref(),
            Some("127.0.0.1:9091")
        );
        assert_eq!(text_at(&doc, "secret").as_deref(), Some("s3cret"));
        assert_eq!(
            text_at(&doc, "find-process-mode").as_deref(),
            Some("always"),
            "per-app routing needs find-process-mode: always"
        );
    }

    #[test]
    fn merge_preserves_untouched_sections() {
        let merged = merge_runtime_config(
            BASE_YAML,
            &AppSettings::default(),
            &config(AppProxyMode::Override, false),
        )
        .expect("merge must succeed");
        let doc = parse(&merged);

        let proxies = find(&doc, "proxies")
            .and_then(|value| value.as_sequence())
            .expect("proxies must survive");
        assert_eq!(proxies.len(), 1);
        let groups = find(&doc, "proxy-groups")
            .and_then(|value| value.as_sequence())
            .expect("proxy-groups must survive");
        assert_eq!(groups.len(), 2);
    }

    #[test]
    fn merge_on_empty_profile_yields_valid_yaml() {
        let merged = merge_runtime_config(
            "   \n",
            &AppSettings::default(),
            &config(AppProxyMode::Override, true),
        )
        .expect("empty base must still merge");
        let doc = parse(&merged);

        assert_eq!(num_at(&doc, "mixed-port"), Some(7890));
        // An empty profile declares neither `proxies` nor `proxy-groups`, so
        // `PROXY` / `AUTO` do not exist and Mihomo would refuse the file with
        // "proxy [PROXY] not found". The outbound sanity pass re-points those
        // rules at `DIRECT` (no group to fall back to), which always parses —
        // the core starts, and the UI can report "no profile selected" instead of
        // "内核启动后意外退出".
        assert_eq!(
            seq_at(&doc, "rules"),
            guarded(vec![
                "PROCESS-NAME,chrome.exe,DIRECT".to_string(),
                "PROCESS-NAME,steam.exe,DIRECT".to_string(),
                "PROCESS-NAME,steamwebhelper.exe,DIRECT".to_string(),
                "PROCESS-NAME,qbittorrent.exe,REJECT".to_string(),
                "PROCESS-NAME,Telegram.exe,DIRECT".to_string(),
            ])
        );
    }

    #[test]
    fn merge_rejects_non_mapping_and_broken_yaml() {
        assert!(merge_runtime_config(
            "- just\n- a\n- list\n",
            &AppSettings::default(),
            &AppProxyConfig::default()
        )
        .is_err());
        assert!(merge_runtime_config(
            "mixed-port: [unclosed\n",
            &AppSettings::default(),
            &AppProxyConfig::default()
        )
        .is_err());
    }

    /* ---------------------- merge: rule ordering --------------------- */

    #[test]
    fn merge_prepends_injected_rules_above_profile_rules() {
        let merged = merge_runtime_config(
            BASE_YAML,
            &AppSettings::default(),
            &config(AppProxyMode::Override, true),
        )
        .expect("merge must succeed");
        let rules = seq_at(&parse(&merged), "rules");

        assert_eq!(
            rules,
            guarded(vec![
                "PROCESS-NAME,chrome.exe,PROXY".to_string(),
                "PROCESS-NAME,steam.exe,DIRECT".to_string(),
                "PROCESS-NAME,steamwebhelper.exe,DIRECT".to_string(),
                "PROCESS-NAME,qbittorrent.exe,REJECT".to_string(),
                "PROCESS-NAME,Telegram.exe,AUTO".to_string(),
                "DOMAIN-SUFFIX,google.com,PROXY".to_string(),
                "GEOIP,CN,DIRECT".to_string(),
                "MATCH,PROXY".to_string(),
            ]),
            "injected rules must sit on top; override mode keeps the profile MATCH"
        );
    }

    #[test]
    fn merge_whitelist_shadows_profile_match_with_direct() {
        let merged = merge_runtime_config(
            BASE_YAML,
            &AppSettings::default(),
            &config(AppProxyMode::Whitelist, true),
        )
        .expect("merge must succeed");
        let rules = seq_at(&parse(&merged), "rules");

        assert_eq!(
            rules,
            guarded(vec![
                "PROCESS-NAME,chrome.exe,PROXY".to_string(),
                "PROCESS-NAME,steam.exe,DIRECT".to_string(),
                "PROCESS-NAME,steamwebhelper.exe,DIRECT".to_string(),
                "PROCESS-NAME,qbittorrent.exe,REJECT".to_string(),
                "PROCESS-NAME,Telegram.exe,AUTO".to_string(),
                WHITELIST_TERMINAL_RULE.to_string(),
                "DOMAIN-SUFFIX,google.com,PROXY".to_string(),
                "GEOIP,CN,DIRECT".to_string(),
            ]),
            "MATCH,DIRECT must be prepended (so it wins) and the profile MATCH dropped"
        );
        assert_eq!(
            rules.iter().filter(|line| is_terminal_match(line)).count(),
            1
        );
    }

    #[test]
    fn merge_blacklist_keeps_profile_fallback() {
        let merged = merge_runtime_config(
            BASE_YAML,
            &AppSettings::default(),
            &config(AppProxyMode::Blacklist, true),
        )
        .expect("merge must succeed");
        let rules = seq_at(&parse(&merged), "rules");

        assert_eq!(
            rules.last().map(String::as_str),
            Some("MATCH,PROXY"),
            "blacklist must not touch the profile fallback"
        );
        // The guard still owns the first three slots — a blacklist that routed
        // loopback through the proxy would break local IPC just as badly.
        assert_eq!(&rules[..3], &LOOPBACK_GUARD_RULES.map(str::to_string));
        assert!(rules[3..9]
            .iter()
            .all(|line| line.starts_with("PROCESS-NAME,") && line.ends_with(",DIRECT")));
    }

    #[test]
    fn merge_without_app_proxy_leaves_rules_untouched() {
        let merged = merge_runtime_config(
            BASE_YAML,
            &AppSettings::default(),
            &config(AppProxyMode::Whitelist, false),
        )
        .expect("merge must succeed");
        assert_eq!(
            seq_at(&parse(&merged), "rules"),
            vec![
                "DOMAIN-SUFFIX,google.com,PROXY".to_string(),
                "GEOIP,CN,DIRECT".to_string(),
                "MATCH,PROXY".to_string(),
            ]
        );
    }

    /* ------------------------- merge: TUN block --------------------- */

    fn tun_settings() -> AppSettings {
        AppSettings {
            tun_enabled: true,
            tun_stack: TunStack::Gvisor,
            ..AppSettings::default()
        }
    }

    #[test]
    fn merge_tun_disabled_forces_enable_false() {
        let base = "tun:\n  enable: true\n  stack: system\n  mtu: 9000\n";
        let merged = merge_runtime_config(
            base,
            &AppSettings::default(),
            &config(AppProxyMode::Whitelist, true),
        )
        .expect("merge must succeed");
        let tun = tun_at(&parse(&merged));

        assert_eq!(bool_at(&tun, "enable"), Some(false));
        assert_eq!(num_at(&tun, "mtu"), Some(9000), "unknown tun keys survive");
        assert!(find(&tun, "include-process").is_none());
        assert!(find(&tun, "exclude-process").is_none());
    }

    #[test]
    fn merge_tun_block_has_required_keys() {
        let merged = merge_runtime_config(
            BASE_YAML,
            &tun_settings(),
            &config(AppProxyMode::Whitelist, true),
        )
        .expect("merge must succeed");
        let tun = tun_at(&parse(&merged));

        assert_eq!(bool_at(&tun, "enable"), Some(true));
        assert_eq!(text_at(&tun, "stack").as_deref(), Some("gvisor"));
        assert_eq!(bool_at(&tun, "auto-route"), Some(true));
        assert_eq!(bool_at(&tun, "auto-detect-interface"), Some(true));
        assert_eq!(bool_at(&tun, "strict-route"), Some(true));
        assert_eq!(
            seq_at(&tun, "dns-hijack"),
            vec!["any:53".to_string(), "tcp://any:53".to_string()]
        );
        assert_eq!(
            seq_at(&tun, "route-exclude-address"),
            vec!["127.0.0.0/8".to_string(), "::1/128".to_string()]
        );
    }

    #[test]
    fn merge_tun_never_emits_dead_process_scoping_keys() {
        // `tun.include-process` / `tun.exclude-process` do not exist in the
        // shipping Mihomo build (verified against v1.19.33: neither the yaml tag
        // nor the Go field name is present in the binary) — writing them produced
        // a config that passes `mihomo -t` while scoping nothing. Both modes must
        // therefore stay out of `tun:` and let the process rules do the work.
        for mode in [
            AppProxyMode::Whitelist,
            AppProxyMode::Blacklist,
            AppProxyMode::Override,
        ] {
            let merged = merge_runtime_config(BASE_YAML, &tun_settings(), &config(mode, true))
                .expect("merge must succeed");
            let tun = tun_at(&parse(&merged));

            assert!(
                find(&tun, "include-process").is_none(),
                "{mode:?}: include-process must never be written"
            );
            assert!(
                find(&tun, "exclude-process").is_none(),
                "{mode:?}: exclude-process must never be written"
            );
        }
    }

    #[test]
    fn merge_tun_strips_stale_process_keys_from_the_profile() {
        let base = "tun:\n  enable: true\n  include-process: [old.exe]\n  exclude-process: [gone.exe]\n";
        let merged = merge_runtime_config(
            base,
            &tun_settings(),
            &config(AppProxyMode::Whitelist, true),
        )
        .expect("merge must succeed");
        let tun = tun_at(&parse(&merged));

        assert!(find(&tun, "include-process").is_none());
        assert!(find(&tun, "exclude-process").is_none());
    }

    #[test]
    fn merge_tun_whitelist_scopes_via_rules_not_tun_keys() {
        let merged = merge_runtime_config(
            BASE_YAML,
            &tun_settings(),
            &config(AppProxyMode::Whitelist, true),
        )
        .expect("merge must succeed");
        let doc = parse(&merged);
        let rules = rules_at(&doc);

        // Whitelist stays fail-closed: the terminal rule is still there and every
        // selected app is still above it.
        assert!(rules.contains(&"PROCESS-NAME,chrome.exe,PROXY".to_string()));
        assert!(rules.contains(&"PROCESS-NAME,Telegram.exe,AUTO".to_string()));
        // The terminal rule closes the *injected* block; profile rules follow it,
        // exactly as before, and remain unreachable for unselected apps.
        assert!(rules.contains(&WHITELIST_TERMINAL_RULE.to_string()));
        assert!(find(&tun_at(&doc), "include-process").is_none());
    }

    #[test]
    fn merge_tun_blacklist_scopes_via_rules_not_tun_keys() {
        let merged = merge_runtime_config(
            BASE_YAML,
            &tun_settings(),
            &config(AppProxyMode::Blacklist, true),
        )
        .expect("merge must succeed");
        let doc = parse(&merged);
        let rules = rules_at(&doc);

        // Blacklist rewrites every selection to DIRECT, above the profile fallback.
        assert!(rules.contains(&"PROCESS-NAME,chrome.exe,DIRECT".to_string()));
        assert_eq!(rules.last().map(String::as_str), Some("MATCH,PROXY"));
        assert!(find(&tun_at(&doc), "exclude-process").is_none());
    }

    #[test]
    fn merge_tun_respects_apply_to_tun_switch() {
        let mut cfg = config(AppProxyMode::Whitelist, true);
        cfg.apply_to_tun = false;

        let tun = tun_at(&parse(
            &merge_runtime_config(BASE_YAML, &tun_settings(), &cfg).expect("merge"),
        ));
        assert!(find(&tun, "include-process").is_none());
        assert!(find(&tun, "exclude-process").is_none());
        assert_eq!(bool_at(&tun, "enable"), Some(true));
    }

    #[test]
    fn merge_tun_ignores_scoping_when_app_proxy_disabled() {
        let mut cfg = config(AppProxyMode::Blacklist, false);
        cfg.apply_to_tun = true;

        let tun = tun_at(&parse(
            &merge_runtime_config(BASE_YAML, &tun_settings(), &cfg).expect("merge"),
        ));
        assert!(find(&tun, "exclude-process").is_none());
    }

    #[test]
    fn merge_override_mode_never_scopes_tun() {
        let merged = merge_runtime_config(
            BASE_YAML,
            &tun_settings(),
            &config(AppProxyMode::Override, true),
        )
        .expect("merge must succeed");
        let tun = tun_at(&parse(&merged));

        assert!(find(&tun, "include-process").is_none());
        assert!(find(&tun, "exclude-process").is_none());
    }

    #[test]
    fn merge_is_deterministic() {
        let settings = tun_settings();
        let cfg = config(AppProxyMode::Whitelist, true);

        let first = merge_runtime_config(BASE_YAML, &settings, &cfg).expect("first merge");
        let second = merge_runtime_config(BASE_YAML, &settings, &cfg).expect("second merge");
        assert_eq!(
            first, second,
            "same inputs must always produce the same file"
        );
    }

    /// The merge is idempotent across **every** mode, with and without TUN
    /// scoping: re-merging generated output must reproduce the file byte-for-byte
    /// instead of stacking a second copy of the injected `PROCESS-NAME` block.
    #[test]
    fn merge_is_idempotent() {
        let settings = tun_settings();

        for mode in [
            AppProxyMode::Override,
            AppProxyMode::Whitelist,
            AppProxyMode::Blacklist,
        ] {
            for enabled in [true, false] {
                let cfg = config(mode, enabled);
                let label = format!("{mode:?}/enabled={enabled}");

                let first = merge_runtime_config(BASE_YAML, &settings, &cfg)
                    .unwrap_or_else(|err| panic!("first merge ({label}) failed: {err}"));
                let second = merge_runtime_config(&first, &settings, &cfg)
                    .unwrap_or_else(|err| panic!("second merge ({label}) failed: {err}"));

                assert_eq!(
                    first, second,
                    "merging generated output must be a no-op ({label})"
                );

                // No injected line may appear twice, whatever the mode.
                let rules = seq_at(&parse(&second), "rules");
                let mut unique: Vec<&String> = rules.iter().collect();
                unique.sort();
                unique.dedup();
                assert_eq!(
                    unique.len(),
                    rules.len(),
                    "duplicate rule lines after re-merge ({label}): {rules:?}"
                );
            }
        }
    }

    /// A hand-written `PROCESS-NAME` line that coincides with an injected one is
    /// folded into the injected block rather than duplicated — same rule, same
    /// target, and the injected copy already wins on evaluation order.
    #[test]
    fn merge_folds_a_matching_handwritten_rule_into_the_injected_block() {
        let settings = tun_settings();
        let cfg = config(AppProxyMode::Override, true);

        let with_handwritten = format!(
            "{BASE_YAML}  - PROCESS-NAME,chrome.exe,PROXY\n  - DOMAIN,example.org,DIRECT\n"
        );
        let merged = merge_runtime_config(&with_handwritten, &settings, &cfg).expect("merge");
        let rules = seq_at(&parse(&merged), "rules");

        assert_eq!(
            rules
                .iter()
                .filter(|line| *line == "PROCESS-NAME,chrome.exe,PROXY")
                .count(),
            1,
            "the duplicated handwritten rule must survive exactly once: {rules:?}"
        );
        assert!(
            rules.iter().any(|line| line == "DOMAIN,example.org,DIRECT"),
            "unrelated profile rules must be preserved verbatim"
        );
        assert_eq!(
            &rules[..3],
            &LOOPBACK_GUARD_RULES.map(str::to_string),
            "the guard owns the top of the list"
        );
        assert_eq!(
            rules.get(3).map(String::as_str),
            Some("PROCESS-NAME,chrome.exe,PROXY"),
            "the surviving copy must sit in the prepended block (top priority)"
        );
    }

    /* ===================================================================== *
     * Full-parity layers: user rules / DNS / global override
     * ===================================================================== */

    /// DNS block that is switched off, i.e. "leave the profile alone".
    fn dns_off() -> DnsConfig {
        DnsConfig {
            enable: false,
            ..DnsConfig::default()
        }
    }

    fn user_rule(id: &str, rule_type: &str, payload: &str, target: &str) -> UserRule {
        UserRule {
            id: id.to_string(),
            rule_type: rule_type.to_string(),
            payload: payload.to_string(),
            target: target.to_string(),
            enabled: true,
            comment: None,
        }
    }

    fn merge_full(
        base: &str,
        cfg: &AppProxyConfig,
        user_rules: &[UserRule],
        dns: &DnsConfig,
        override_yaml: &str,
    ) -> String {
        merge_runtime_config_full(
            base,
            &AppSettings::default(),
            cfg,
            user_rules,
            dns,
            override_yaml,
        )
        .expect("full merge must succeed")
    }

    /* --------------------------- user rules --------------------------- */

    #[test]
    fn compute_user_rules_formats_and_skips_invalid_entries() {
        let mut disabled = user_rule("r-off", "DOMAIN", "off.example", "DIRECT");
        disabled.enabled = false;

        let rules = vec![
            user_rule("r1", " DOMAIN-SUFFIX ", " example.com ", " PROXY "),
            user_rule("r2", "MATCH", "", "GLOBAL"),
            disabled,
            user_rule("r3", "", "blank-type.example", "PROXY"),
            user_rule("r4", "DOMAIN", "no-target.example", "  "),
            user_rule("r5", "DOMAIN", "", "DIRECT"),
            // Duplicate of r1: must collapse.
            user_rule("r6", "DOMAIN-SUFFIX", "example.com", "PROXY"),
        ];

        assert_eq!(
            compute_user_rules(&rules),
            vec![
                "DOMAIN-SUFFIX,example.com,PROXY".to_string(),
                "MATCH,GLOBAL".to_string(),
            ],
            "trimmed, deduplicated, MATCH without payload, invalid entries dropped"
        );
    }

    #[test]
    fn user_rules_sit_between_the_app_block_and_the_profile_rules() {
        let merged = merge_full(
            BASE_YAML,
            &config(AppProxyMode::Override, true),
            &[
                user_rule("r1", "DOMAIN-SUFFIX", "example.com", "DIRECT"),
                user_rule("r2", "MATCH", "", "GLOBAL"),
            ],
            &dns_off(),
            "",
        );
        let rules = seq_at(&parse(&merged), "rules");

        assert_eq!(
            rules,
            guarded(vec![
                // 1. per-app block
                "PROCESS-NAME,chrome.exe,PROXY".to_string(),
                "PROCESS-NAME,steam.exe,DIRECT".to_string(),
                "PROCESS-NAME,steamwebhelper.exe,DIRECT".to_string(),
                "PROCESS-NAME,qbittorrent.exe,REJECT".to_string(),
                "PROCESS-NAME,Telegram.exe,AUTO".to_string(),
                // 2. user rules
                "DOMAIN-SUFFIX,example.com,DIRECT".to_string(),
                "MATCH,GLOBAL".to_string(),
                // 3. profile rules, with the now-dead terminal MATCH dropped
                "DOMAIN-SUFFIX,google.com,PROXY".to_string(),
                "GEOIP,CN,DIRECT".to_string(),
            ]),
            "order must be guard -> per-app -> user -> profile"
        );
    }

    #[test]
    fn user_rules_survive_without_app_proxy() {
        let merged = merge_full(
            BASE_YAML,
            &config(AppProxyMode::Override, false),
            &[user_rule("r1", "DOMAIN", "", "REJECT")],
            &dns_off(),
            "",
        );
        let rules = seq_at(&parse(&merged), "rules");

        assert_eq!(
            rules,
            vec![
                "DOMAIN-SUFFIX,google.com,PROXY".to_string(),
                "GEOIP,CN,DIRECT".to_string(),
                "MATCH,PROXY".to_string(),
            ],
            "a non-MATCH rule without a payload must not be injected (and an empty \
             user block needs no loopback guard)"
        );

        let merged = merge_full(
            BASE_YAML,
            &config(AppProxyMode::Override, false),
            &[user_rule("r1", "DOMAIN", "ads.example", "REJECT")],
            &dns_off(),
            "",
        );
        let rules = seq_at(&parse(&merged), "rules");
        // The guard is prepended even when the per-app block is empty: the user's
        // own DOMAIN/PROCESS rule must not capture `127.0.0.1` either.
        assert_eq!(
            &rules[..3],
            &LOOPBACK_GUARD_RULES.map(str::to_string),
            "user rules alone still require the loopback guard"
        );
        assert_eq!(rules[3], "DOMAIN,ads.example,REJECT");
        assert_eq!(
            rules.last().map(String::as_str),
            Some("MATCH,PROXY"),
            "a non-MATCH user rule keeps the profile fallback"
        );
    }

    #[test]
    fn user_rule_block_is_idempotent() {
        let cfg = config(AppProxyMode::Override, true);
        let rules = vec![
            user_rule("r1", "DOMAIN-SUFFIX", "example.com", "DIRECT"),
            user_rule("r2", "IP-CIDR", "10.0.0.0/8", "DIRECT"),
        ];

        let first = merge_full(BASE_YAML, &cfg, &rules, &dns_off(), "");
        let second = merge_full(&first, &cfg, &rules, &dns_off(), "");
        assert_eq!(first, second, "re-merging must not stack user rules");

        let lines = seq_at(&parse(&second), "rules");
        assert_eq!(
            lines
                .iter()
                .filter(|line| *line == "DOMAIN-SUFFIX,example.com,DIRECT")
                .count(),
            1,
            "duplicate user rule after re-merge: {lines:?}"
        );
        assert_eq!(
            lines.iter().filter(|line| *line == WHITELIST_TERMINAL_RULE).count(),
            0
        );
    }

    #[test]
    fn hand_written_duplicate_of_a_user_rule_is_folded_into_the_block() {
        let base = format!("{BASE_YAML}  - DOMAIN-SUFFIX,example.com,DIRECT\n");
        let merged = merge_full(
            &base,
            &config(AppProxyMode::Override, false),
            &[user_rule("r1", "DOMAIN-SUFFIX", "example.com", "DIRECT")],
            &dns_off(),
            "",
        );
        let rules = seq_at(&parse(&merged), "rules");

        assert_eq!(
            rules
                .iter()
                .filter(|line| *line == "DOMAIN-SUFFIX,example.com,DIRECT")
                .count(),
            1
        );
        assert_eq!(&rules[..3], &LOOPBACK_GUARD_RULES.map(str::to_string));
        assert_eq!(rules[3], "DOMAIN-SUFFIX,example.com,DIRECT");
    }

    /* ------------------------------- DNS ------------------------------ */

    #[test]
    fn dns_block_is_written_from_the_structured_config() {
        let dns = DnsConfig::default();
        let merged = merge_full(
            BASE_YAML,
            &config(AppProxyMode::Override, false),
            &[],
            &dns,
            "",
        );
        let doc = parse(&merged);
        let block = match find(&doc, "dns").and_then(|value| value.as_mapping()) {
            Some(map) => map.clone(),
            None => panic!("dns block missing"),
        };

        assert_eq!(bool_at(&block, "enable"), Some(true));
        assert_eq!(text_at(&block, "enhanced-mode").as_deref(), Some("fake-ip"));
        assert_eq!(
            text_at(&block, "fake-ip-range").as_deref(),
            Some("198.18.0.1/16")
        );
        assert_eq!(bool_at(&block, "respect-rules"), Some(false));
        assert_eq!(bool_at(&block, "prefer-h3"), Some(false));
        assert_eq!(seq_at(&block, "default-nameserver"), dns.default_nameserver);
        assert_eq!(seq_at(&block, "nameserver"), dns.nameserver);
        assert_eq!(seq_at(&block, "fallback"), dns.fallback);
        assert_eq!(seq_at(&block, "fake-ip-filter"), dns.fake_ip_filter);
        assert_eq!(
            seq_at(&block, "proxy-server-nameserver"),
            dns.proxy_server_nameserver
        );
    }

    /// The v1.19 fatal error, first half: the shipped defaults must never emit
    /// `respect-rules: true` without a resolver list.
    #[test]
    fn default_dns_config_is_a_valid_mihomo_v119_dns_block() {
        let block = find(
            &parse(&merge_full(
                BASE_YAML,
                &config(AppProxyMode::Override, false),
                &[],
                &DnsConfig::default(),
                "",
            )),
            "dns",
        )
        .and_then(Value::as_mapping)
        .cloned()
        .expect("dns block");

        if bool_at(&block, "respect-rules") == Some(true) {
            assert!(
                !seq_at(&block, "proxy-server-nameserver").is_empty(),
                "respect-rules:true requires proxy-server-nameserver"
            );
        }
        assert!(!seq_at(&block, "proxy-server-nameserver").is_empty());
    }

    /// The v1.19 fatal error, second half: the guard must repair the pair even
    /// when the structured config itself says `respect-rules: true` with an
    /// empty resolver list.
    #[test]
    fn respect_rules_true_with_empty_nameserver_is_repaired() {
        let dns = DnsConfig {
            enable: true,
            respect_rules: true,
            proxy_server_nameserver: Vec::new(),
            ..DnsConfig::default()
        };

        let block = find(
            &parse(&merge_full(
                BASE_YAML,
                &config(AppProxyMode::Override, false),
                &[],
                &dns,
                "",
            )),
            "dns",
        )
        .and_then(Value::as_mapping)
        .cloned()
        .expect("dns block");

        assert_eq!(bool_at(&block, "respect-rules"), Some(true));
        assert_eq!(
            seq_at(&block, "proxy-server-nameserver"),
            dns.default_nameserver,
            "the guard must fall back to default-nameserver"
        );
        assert!(!seq_at(&block, "proxy-server-nameserver").is_empty());
    }

    /// A profile (or an old `dns-config.json`) that pins `respect-rules: true`
    /// on its own is repaired as well.
    #[test]
    fn profile_respect_rules_without_nameserver_is_repaired() {
        let base = "dns:\n  enable: true\n  respect-rules: true\n  proxy-server-nameserver: []\n";
        let dns = DnsConfig {
            enable: true,
            respect_rules: true,
            proxy_server_nameserver: Vec::new(),
            default_nameserver: Vec::new(),
            ..DnsConfig::default()
        };

        let block = find(
            &parse(&merge_full(
                base,
                &config(AppProxyMode::Override, false),
                &[],
                &dns,
                "",
            )),
            "dns",
        )
        .and_then(Value::as_mapping)
        .cloned()
        .expect("dns block");

        assert_eq!(bool_at(&block, "respect-rules"), Some(true));
        assert_eq!(
            seq_at(&block, "proxy-server-nameserver"),
            vec!["223.5.5.5".to_string(), "119.29.29.29".to_string()],
            "with nothing configured the built-in resolvers must be used"
        );
    }

    #[test]
    fn dns_block_keeps_unknown_profile_keys_and_is_idempotent() {
        let base = "dns:\n  enable: false\n  nameserver-policy:\n    example.com: 1.1.1.1\n";
        let dns = DnsConfig {
            enable: true,
            prefer_h3: true,
            ..DnsConfig::default()
        };

        let first = merge_full(base, &config(AppProxyMode::Override, false), &[], &dns, "");
        let block = match find(&parse(&first), "dns").and_then(|v| v.as_mapping()) {
            Some(map) => map.clone(),
            None => panic!("dns block missing"),
        };
        assert_eq!(bool_at(&block, "enable"), Some(true));
        assert_eq!(bool_at(&block, "prefer-h3"), Some(true));
        assert!(
            find(&block, "nameserver-policy").is_some(),
            "profile-specific dns keys must survive"
        );

        let second = merge_full(&first, &config(AppProxyMode::Override, false), &[], &dns, "");
        assert_eq!(first, second, "the dns block must never be duplicated");
    }

    #[test]
    fn disabled_dns_only_neuters_an_existing_block() {
        // No dns block in the profile: nothing is added.
        let merged = merge_full(
            BASE_YAML,
            &config(AppProxyMode::Override, false),
            &[],
            &dns_off(),
            "",
        );
        assert!(
            find(&parse(&merged), "dns").is_none(),
            "a disabled dns config must not invent a block"
        );

        // Existing block: only `enable` is forced off.
        let base = "dns:\n  enable: true\n  enhanced-mode: redir-host\n";
        let merged = merge_full(base, &config(AppProxyMode::Override, false), &[], &dns_off(), "");
        let block = find(&parse(&merged), "dns")
            .and_then(|v| v.as_mapping())
            .cloned()
            .expect("dns block");
        assert_eq!(bool_at(&block, "enable"), Some(false));
        assert_eq!(text_at(&block, "enhanced-mode").as_deref(), Some("redir-host"));
    }

    #[test]
    fn empty_dns_lists_are_omitted_instead_of_cleared() {
        let dns = DnsConfig {
            enable: true,
            nameserver: vec!["  ".to_string()],
            fallback: Vec::new(),
            ..DnsConfig::default()
        };
        let block = find(
            &parse(&merge_full(
                BASE_YAML,
                &config(AppProxyMode::Override, false),
                &[],
                &dns,
                "",
            )),
            "dns",
        )
        .and_then(|v| v.as_mapping())
        .cloned()
        .expect("dns block");

        assert!(find(&block, "nameserver").is_none());
        assert!(find(&block, "fallback").is_none());
        assert_eq!(bool_at(&block, "enable"), Some(true));
    }

    /* -------------------------- global override ----------------------- */

    #[test]
    fn override_document_is_merged_but_settings_still_win() {
        let override_yaml = r#"
mixed-port: 1234
log-level: debug
tun:
  mtu: 9000
custom-key:
  nested: true
"#;
        let merged = merge_full(
            BASE_YAML,
            &config(AppProxyMode::Override, false),
            &[],
            &dns_off(),
            override_yaml,
        );
        let doc = parse(&merged);

        assert_eq!(
            num_at(&doc, "mixed-port"),
            Some(7890),
            "enforced settings must override the override document"
        );
        assert_eq!(text_at(&doc, "log-level").as_deref(), Some("info"));
        assert!(
            find(&doc, "custom-key").is_some(),
            "unknown top-level keys must be injected verbatim"
        );
        let custom = find(&doc, "custom-key")
            .and_then(|v| v.as_mapping())
            .cloned()
            .expect("custom-key mapping");
        assert_eq!(find(&custom, "nested").and_then(|v| v.as_bool()), Some(true));

        // `tun.mtu` survives because tun_enabled is false and the profile has no
        // tun block to neuter.
        assert_eq!(
            find(&doc, "tun")
                .and_then(|v| v.as_mapping())
                .and_then(|tun| find(tun, "mtu"))
                .and_then(|v| v.as_u64()),
            Some(9000),
            "override-only sections must reach the generated file"
        );
    }

    #[test]
    fn override_merges_recursively_into_existing_sections() {
        let base = "dns:\n  enable: false\n  nameserver:\n    - 9.9.9.9\n  extra:\n    keep: 1\n";
        let merged = merge_full(
            base,
            &config(AppProxyMode::Override, false),
            &[],
            &dns_off(),
            "dns:\n  extra:\n    added: 2\n",
        );
        let block = find(&parse(&merged), "dns")
            .and_then(|v| v.as_mapping())
            .cloned()
            .expect("dns block");
        let extra = find(&block, "extra")
            .and_then(|v| v.as_mapping())
            .cloned()
            .expect("extra mapping");

        assert_eq!(find(&extra, "keep").and_then(|v| v.as_u64()), Some(1));
        assert_eq!(find(&extra, "added").and_then(|v| v.as_u64()), Some(2));
    }

    #[test]
    fn broken_or_non_mapping_override_is_ignored() {
        let cfg = config(AppProxyMode::Override, false);

        for bad in ["mixed-port: [unclosed", "- just\n- a\n- list\n"] {
            let merged = merge_full(BASE_YAML, &cfg, &[], &dns_off(), bad);
            let doc = parse(&merged);
            assert_eq!(num_at(&doc, "mixed-port"), Some(7890));
            assert_eq!(text_at(&doc, "mode").as_deref(), Some("rule"));
        }
    }

    #[test]
    fn full_merge_is_idempotent_with_every_layer() {
        let cfg = config(AppProxyMode::Whitelist, true);
        let rules = vec![user_rule("r1", "DOMAIN-SUFFIX", "example.com", "PROXY")];
        let dns = DnsConfig::default();
        let override_yaml = "custom:\n  a: 1\n";

        let first = merge_full(BASE_YAML, &cfg, &rules, &dns, override_yaml);
        let second = merge_full(&first, &cfg, &rules, &dns, override_yaml);
        assert_eq!(first, second);
    }

    #[test]
    fn legacy_entry_point_matches_full_merge_with_defaults() {
        let cfg = config(AppProxyMode::Override, true);
        assert_eq!(
            merge_runtime_config(BASE_YAML, &AppSettings::default(), &cfg).expect("legacy"),
            merge_runtime_config_full(
                BASE_YAML,
                &AppSettings::default(),
                &cfg,
                &[],
                &DnsConfig::default(),
                ""
            )
            .expect("full"),
            "merge_runtime_config must stay a pure forwarder"
        );
    }

    /* -------------------- GeoSite graceful fallback --------------------- */

    /// A profile/override document that references the GeoSite database in both
    /// places mihomo honours it.
    const GEOSITE_YAML: &str = r#"
mixed-port: 7890
dns:
  enable: true
  enhanced-mode: fake-ip
  fallback-filter:
    geoip: true
    ipcidr:
      - 240.0.0.0/4
    geosite: true
rules:
  - GEOSITE,cn,DIRECT
  - DOMAIN-SUFFIX,example.com,PROXY
  - geosite,google,PROXY
  - MATCH,PROXY
"#;

    fn geo_temp_dir(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir()
            .join("clash-app-proxy-geosite-tests")
            .join(format!("{tag}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).expect("create temp dir");
        root
    }

    #[test]
    fn missing_geosite_strips_the_fallback_filter_and_geosite_rules() {
        let data = geo_temp_dir("missing");
        assert!(!geosite_dat_present(&data));

        let out = strip_missing_geo_references(GEOSITE_YAML, &data);
        let map = parse(&out);

        // `dns.fallback-filter.geosite` is gone, the rest of the block survives.
        let dns = find(&map, "dns")
            .and_then(Value::as_mapping)
            .expect("dns block");
        let filter = find(dns, "fallback-filter")
            .and_then(Value::as_mapping)
            .expect("fallback-filter block");
        assert!(
            find(filter, "geosite").is_none(),
            "dns.fallback-filter.geosite must be dropped while geosite.dat is missing"
        );
        assert_eq!(
            find(filter, "geoip").and_then(Value::as_bool),
            Some(true),
            "unrelated fallback-filter keys must survive"
        );

        // Every GEOSITE rule is dropped (case-insensitively), the rest is kept.
        assert_eq!(
            seq_at(&map, "rules"),
            vec![
                "DOMAIN-SUFFIX,example.com,PROXY".to_string(),
                "MATCH,PROXY".to_string(),
            ],
            "only GEOSITE rules may be removed"
        );

        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn present_geosite_leaves_fallback_filter_and_rules_untouched() {
        // Case-insensitive on purpose: archives and some CI zips ship `GeoSite.dat`.
        let data = geo_temp_dir("present");
        std::fs::write(data.join("GeoSite.dat"), b"synthetic-geosite-fixture")
            .expect("write fixture");
        assert!(geosite_dat_present(&data));

        let out = strip_missing_geo_references(GEOSITE_YAML, &data);

        assert_eq!(
            out, GEOSITE_YAML,
            "with geosite.dat present the runtime config must be byte-identical"
        );
        let map = parse(&out);
        let dns = find(&map, "dns")
            .and_then(Value::as_mapping)
            .expect("dns block");
        let filter = find(dns, "fallback-filter")
            .and_then(Value::as_mapping)
            .expect("fallback-filter block");
        assert_eq!(
            find(filter, "geosite").and_then(Value::as_bool),
            Some(true),
            "fallback-filter.geosite must be preserved"
        );
        assert_eq!(
            seq_at(&map, "rules"),
            vec![
                "GEOSITE,cn,DIRECT".to_string(),
                "DOMAIN-SUFFIX,example.com,PROXY".to_string(),
                "geosite,google,PROXY".to_string(),
                "MATCH,PROXY".to_string(),
            ],
            "GEOSITE rules must be preserved"
        );

        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn geosite_fallback_is_a_no_op_without_any_reference() {
        let data = geo_temp_dir("clean");
        let out = strip_missing_geo_references(BASE_YAML, &data);
        assert_eq!(
            out, BASE_YAML,
            "a config without GeoSite references must not be rewritten"
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    /* -------------------- airport profile: no PROXY group ---------------- */

    /// A realistic airport subscription: one emoji-named `select` group, no
    /// `PROXY` group, and no node that happens to be called `PROXY`.
    const AIRPORT_YAML: &str = r#"
mixed-port: 7890
allow-lan: false
mode: rule
log-level: info
proxies:
  - { name: "🇭🇰 香港 01", type: ss, server: hk01.example.net, port: 8443, cipher: aes-256-gcm, password: "PLACEHOLDER" }
proxy-groups:
  - { name: "🚀 节点选择", type: select, proxies: ["🇭🇰 香港 01", DIRECT] }
  - { name: "♻️ 自动选择", type: url-test, proxies: ["🇭🇰 香港 01"], url: "https://www.gstatic.com/generate_204", interval: 300 }
rules:
  - MATCH,🚀 节点选择
"#;

    #[test]
    fn airport_profile_remaps_missing_proxy_group_to_the_select_group() {
        // `default_proxy_group` is the stock `PROXY`, which this profile does not
        // declare — the exact configuration that made Mihomo refuse to start.
        let cfg = config(AppProxyMode::Override, true);
        assert_eq!(cfg.default_proxy_group, "PROXY");

        let merged = merge_runtime_config(AIRPORT_YAML, &AppSettings::default(), &cfg)
            .expect("an airport profile must merge cleanly");
        let map = parse(&merged);
        let rules = seq_at(&map, "rules");

        // The rewritten target: the first `select` group of the profile.
        assert!(
            rules.contains(&"PROCESS-NAME,chrome.exe,🚀 节点选择".to_string()),
            "chrome.exe must be routed through the airport's select group, got {rules:?}"
        );
        assert!(
            !rules.iter().any(|line| line.ends_with(",PROXY")),
            "no rule may still name the missing PROXY group: {rules:?}"
        );
        // Every generated per-app rule follows the same remap, including the one
        // that explicitly asked for the (also missing) `AUTO` group.
        assert!(rules.contains(&"PROCESS-NAME,Telegram.exe,🚀 节点选择".to_string()));
        assert!(rules.contains(&"PROCESS-NAME,steam.exe,DIRECT".to_string()));
        assert!(rules.contains(&"PROCESS-NAME,qbittorrent.exe,REJECT".to_string()));

        // The profile's own rules are untouched: they already name a real group.
        assert!(rules.contains(&"MATCH,🚀 节点选择".to_string()));
    }

    #[test]
    fn airport_profile_remaps_user_rules_too() {
        let user_rules = vec![
            UserRule {
                id: "u1".to_string(),
                rule_type: "DOMAIN-SUFFIX".to_string(),
                payload: "example.com".to_string(),
                target: "PROXY".to_string(),
                enabled: true,
                comment: None,
            },
            // A built-in target must never be rewritten.
            UserRule {
                id: "u2".to_string(),
                rule_type: "DOMAIN-SUFFIX".to_string(),
                payload: "intranet.example.com".to_string(),
                target: "DIRECT".to_string(),
                enabled: true,
                comment: None,
            },
        ];

        let merged = merge_runtime_config_full(
            AIRPORT_YAML,
            &AppSettings::default(),
            &config(AppProxyMode::Override, false),
            &user_rules,
            &DnsConfig::default(),
            "",
        )
        .expect("merge");

        let rules = seq_at(&parse(&merged), "rules");
        assert!(
            rules.contains(&"DOMAIN-SUFFIX,example.com,🚀 节点选择".to_string()),
            "user rule must be remapped as well, got {rules:?}"
        );
        assert!(rules.contains(&"DOMAIN-SUFFIX,intranet.example.com,DIRECT".to_string()));
    }

    #[test]
    fn declared_proxy_group_is_never_rewritten() {
        // The base fixture *does* declare PROXY, so nothing changes: the remap
        // must be a no-op rather than a blanket "always use the select group".
        let merged = merge_runtime_config(BASE_YAML, &AppSettings::default(), &config(AppProxyMode::Override, true))
            .expect("merge");
        let rules = seq_at(&parse(&merged), "rules");

        assert!(rules.contains(&"PROCESS-NAME,chrome.exe,PROXY".to_string()), "got {rules:?}");
        // `AUTO` is a url-test group the profile declares, so it survives too.
        assert!(rules.contains(&"PROCESS-NAME,Telegram.exe,AUTO".to_string()));
    }

    #[test]
    fn fallback_prefers_select_then_any_group_then_direct() {
        let select_first = parse(
            r#"
proxy-groups:
  - { name: "🚀 节点选择", type: select, proxies: [DIRECT] }
  - { name: "♻️ 自动选择", type: url-test, proxies: [DIRECT] }
"#,
        );
        assert_eq!(fallback_proxy_group(&select_first), "🚀 节点选择");

        // No `select` group at all: the first declared group wins.
        let no_select = parse(
            r#"
proxy-groups:
  - { name: "♻️ 自动选择", type: url-test, proxies: [DIRECT] }
  - { name: "🔁 故障转移", type: fallback, proxies: [DIRECT] }
"#,
        );
        assert_eq!(fallback_proxy_group(&no_select), "♻️ 自动选择");

        // No groups: DIRECT always parses.
        let none = parse("proxies: []\n");
        assert_eq!(fallback_proxy_group(&none), TARGET_DIRECT);
    }

    #[test]
    fn outbound_set_covers_nodes_groups_and_builtins() {
        let map = parse(AIRPORT_YAML);
        let valid = collect_outbound_names(&map);

        assert!(valid.contains("🚀 节点选择"));
        assert!(valid.contains("♻️ 自动选择"));
        assert!(valid.contains("🇭🇰 香港 01"));
        for builtin in BUILTIN_OUTBOUNDS {
            assert!(valid.contains(builtin), "{builtin} must always be valid");
        }
        assert!(!valid.contains("PROXY"), "PROXY is not declared here");
    }

    #[test]
    fn no_resolve_flag_is_kept_while_the_target_moves() {
        let valid = collect_outbound_names(&parse(AIRPORT_YAML));

        // `no-resolve` is a trailing flag, not the target.
        assert_eq!(
            remap_rule_target("IP-CIDR,1.2.3.0/24,PROXY,no-resolve", &valid, "🚀 节点选择")
                .as_deref(),
            Some("IP-CIDR,1.2.3.0/24,🚀 节点选择,no-resolve")
        );

        // A valid target and a two-field MATCH rule are left alone.
        assert!(remap_rule_target("MATCH,DIRECT", &valid, "🚀 节点选择").is_none());
        assert!(remap_rule_target("GEOMATCH", &valid, "🚀 节点选择").is_none());
    }

    #[test]
    fn remapped_airport_merge_stays_idempotent() {
        let cfg = config(AppProxyMode::Whitelist, true);
        let settings = AppSettings::default();

        let first = merge_runtime_config(AIRPORT_YAML, &settings, &cfg).expect("first");
        let second = merge_runtime_config(&first, &settings, &cfg).expect("second");

        assert_eq!(first, second, "remapping must not break idempotency");
        let rules = seq_at(&parse(&second), "rules");
        assert_eq!(
            rules.iter().filter(|line| line.contains("chrome.exe")).count(),
            1,
            "the per-app block must not be duplicated: {rules:?}"
        );
    }
}
