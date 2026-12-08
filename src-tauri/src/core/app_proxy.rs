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

use std::collections::HashSet;

use serde_yaml::{Mapping, Value};

use crate::models::{
    AppProxyConfig, AppProxyMode, AppRuleAction, AppSettings, LogLevel, ProxyMode, TunStack,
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
    }

    if config.mode == AppProxyMode::Whitelist {
        // Fail closed: anything not matched above goes direct.
        lines.push(WHITELIST_TERMINAL_RULE.to_string());
    }

    lines
}

/* ------------------------------------------------------------------------- *
 * Runtime config merge
 * ------------------------------------------------------------------------- */

/// Merge `base_yaml` (the user's profile) with the app settings and per-app
/// config, producing the runtime config consumed by the Mihomo core.
///
/// Always enforced:
///  * `mixed-port`, `allow-lan`, `ipv6`, `mode`, `log-level`
///  * `external-controller: 127.0.0.1:<controller_port>` + `secret`
///  * `find-process-mode: always`
///
/// When `settings.tun_enabled`:
///  * `tun.enable: true`, `tun.stack`, `tun.auto-route`, `tun.auto-detect-interface`
///  * `tun.include-process` (whitelist) or `tun.exclude-process` (blacklist) when
///    `app_proxy.enabled && app_proxy.apply_to_tun`
///
/// When `app_proxy.enabled`, the per-app rules are prepended to `rules:`.
///
/// The function is idempotent: `merge(merge(x))` equals `merge(x)`.
pub fn merge_runtime_config(
    base_yaml: &str,
    settings: &AppSettings,
    app_proxy: &AppProxyConfig,
) -> Result<String, String> {
    let mut doc = parse_document(base_yaml)?;

    set_key(
        &mut doc,
        "mixed-port",
        Value::from(u64::from(settings.mixed_port)),
    );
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

    apply_tun_block(&mut doc, settings, app_proxy);
    apply_rules(&mut doc, app_proxy)?;

    serde_yaml::to_string(&Value::Mapping(doc))
        .map_err(|err| format!("序列化运行时配置失败: {err}"))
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

/// Patch the `tun:` block.
fn apply_tun_block(map: &mut Mapping, settings: &AppSettings, app_proxy: &AppProxyConfig) {
    let has_tun = find(map, "tun").is_some();
    let mut tun = match find(map, "tun").and_then(|value| value.as_mapping()) {
        Some(existing) => existing.clone(),
        None => Mapping::new(),
    };

    if !settings.tun_enabled {
        // TUN switched off in the GUI: honour the profile's other tun keys but
        // make sure the inbound cannot silently stay enabled, and drop stale
        // per-app scoping from a previous session.
        if has_tun {
            set_key(&mut tun, "enable", Value::from(false));
            remove_key(&mut tun, "include-process");
            remove_key(&mut tun, "exclude-process");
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

    let scoped_to_tun = app_proxy.enabled && app_proxy.apply_to_tun;

    let include = if scoped_to_tun && app_proxy.mode == AppProxyMode::Whitelist {
        collect_processes(app_proxy, true)
    } else {
        Vec::new()
    };
    let exclude = if scoped_to_tun && app_proxy.mode == AppProxyMode::Blacklist {
        collect_processes(app_proxy, false)
    } else {
        Vec::new()
    };

    // Each mode only owns its own list; the other one is always removed so a
    // stale value can never cross over after a mode switch.
    if include.is_empty() {
        remove_key(&mut tun, "include-process");
    } else {
        set_key(&mut tun, "include-process", seq_of(&include));
    }
    if exclude.is_empty() {
        remove_key(&mut tun, "exclude-process");
    } else {
        set_key(&mut tun, "exclude-process", seq_of(&exclude));
    }

    set_key(map, "tun", Value::Mapping(tun));
}

/// Process names for `tun.include-process` / `tun.exclude-process`.
///
/// `whitelist` skips apps explicitly set to `direct` (they are not proxied, so
/// including them would be misleading); `blacklist` takes every enabled entry.
fn collect_processes(app_proxy: &AppProxyConfig, skip_direct: bool) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();

    for rule in &app_proxy.rules {
        if !rule.enabled {
            continue;
        }
        if skip_direct && rule.action == AppRuleAction::Direct {
            continue;
        }
        let name = rule.process_name.trim();
        if name.is_empty() {
            continue;
        }
        if seen.insert(name.to_string()) {
            out.push(name.to_string());
        }
    }

    out
}

/// Prepend the injected per-app rules and normalise the `rules:` list.
///
/// Idempotency contract: given `base` = output of a previous merge with the same
/// settings/config, this function yields the same list again. It achieves that by
/// dropping every incoming rule line that is byte-identical to a line the current
/// config would inject, then prepending exactly one fresh copy of the block.
///
/// The dropped line and the prepended line are the same rule with the same
/// target, and the prepended copy sits above it in evaluation order — so the
/// routing decision for that process is unchanged. Only the duplicate vanishes.
fn apply_rules(map: &mut Mapping, app_proxy: &AppProxyConfig) -> Result<(), String> {
    let had_rules = find(map, "rules").is_some();

    let mut profile_rules: Vec<String> = match find(map, "rules") {
        Some(Value::Sequence(seq)) => seq.iter().filter_map(rule_line).collect(),
        Some(Value::Null) | None => Vec::new(),
        Some(other) => return Err(format!("rules 字段必须是列表，实际是 {}", yaml_kind(other))),
    };

    let mut rules: Vec<String> = Vec::new();

    if app_proxy.enabled {
        let injected = compute_injected_rules(app_proxy);

        if app_proxy.mode == AppProxyMode::Whitelist {
            // The injected block already terminates with MATCH,DIRECT. The
            // profile's own terminal MATCH would be unreachable below it, so
            // drop it rather than emit a dead rule.
            profile_rules.retain(|line| !is_terminal_match(line));
        }

        if !injected.is_empty() {
            // Strip the block a previous merge already prepended. Without this,
            // re-merging a generated runtime config doubles every per-app rule.
            let injected_set: HashSet<&str> = injected.iter().map(String::as_str).collect();
            profile_rules.retain(|line| !injected_set.contains(line.as_str()));
        }

        rules.extend(injected);
    }

    rules.extend(profile_rules);

    if rules.is_empty() && !had_rules {
        return Ok(());
    }

    set_key(map, "rules", seq_of(&rules));
    Ok(())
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
            vec![
                "PROCESS-NAME,chrome.exe,PROXY".to_string(),
                "PROCESS-NAME,steam.exe,DIRECT".to_string(),
                "PROCESS-NAME,qbittorrent.exe,REJECT".to_string(),
                "PROCESS-NAME,Telegram.exe,AUTO".to_string(),
            ],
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
            vec![WHITELIST_TERMINAL_RULE.to_string()]
        );
    }

    /* ------------------------ injection: blacklist -------------------- */

    #[test]
    fn blacklist_mode_forces_direct_regardless_of_action() {
        let lines = compute_injected_rules(&config(AppProxyMode::Blacklist, true));

        assert_eq!(
            lines,
            vec![
                "PROCESS-NAME,chrome.exe,DIRECT".to_string(),
                "PROCESS-NAME,Code.exe,DIRECT".to_string(),
                "PROCESS-NAME,steam.exe,DIRECT".to_string(),
                "PROCESS-NAME,qbittorrent.exe,DIRECT".to_string(),
                "PROCESS-NAME,Telegram.exe,DIRECT".to_string(),
            ],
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
            vec![
                "PROCESS-PATH,C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe,PROXY"
                    .to_string(),
                "PROCESS-NAME,blank.exe,PROXY".to_string(),
                "PROCESS-NAME,missing.exe,PROXY".to_string(),
            ],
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
            vec!["PROCESS-NAME,chrome.exe,PROXY".to_string()]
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
            vec![format!("PROCESS-NAME,a.exe,{FALLBACK_GROUP}")]
        );

        let cfg = AppProxyConfig {
            default_proxy_group: "节点选择".to_string(),
            ..cfg
        };
        assert_eq!(
            compute_injected_rules(&cfg),
            vec!["PROCESS-NAME,a.exe,节点选择".to_string()]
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
            vec!["PROCESS-NAME,chrome.exe,PROXY".to_string()]
        );
    }

    /* ---------------------- merge: enforced keys --------------------- */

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
        assert_eq!(
            seq_at(&doc, "rules"),
            vec![
                "PROCESS-NAME,chrome.exe,PROXY".to_string(),
                "PROCESS-NAME,steam.exe,DIRECT".to_string(),
                "PROCESS-NAME,qbittorrent.exe,REJECT".to_string(),
                "PROCESS-NAME,Telegram.exe,AUTO".to_string(),
            ]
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
            vec![
                "PROCESS-NAME,chrome.exe,PROXY".to_string(),
                "PROCESS-NAME,steam.exe,DIRECT".to_string(),
                "PROCESS-NAME,qbittorrent.exe,REJECT".to_string(),
                "PROCESS-NAME,Telegram.exe,AUTO".to_string(),
                "DOMAIN-SUFFIX,google.com,PROXY".to_string(),
                "GEOIP,CN,DIRECT".to_string(),
                "MATCH,PROXY".to_string(),
            ],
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
            vec![
                "PROCESS-NAME,chrome.exe,PROXY".to_string(),
                "PROCESS-NAME,steam.exe,DIRECT".to_string(),
                "PROCESS-NAME,qbittorrent.exe,REJECT".to_string(),
                "PROCESS-NAME,Telegram.exe,AUTO".to_string(),
                WHITELIST_TERMINAL_RULE.to_string(),
                "DOMAIN-SUFFIX,google.com,PROXY".to_string(),
                "GEOIP,CN,DIRECT".to_string(),
            ],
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
        assert!(rules[..5]
            .iter()
            .all(|line| line.ends_with(",DIRECT") && line.starts_with("PROCESS-NAME,")));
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
    }

    #[test]
    fn merge_tun_whitelist_sets_include_process() {
        let merged = merge_runtime_config(
            BASE_YAML,
            &tun_settings(),
            &config(AppProxyMode::Whitelist, true),
        )
        .expect("merge must succeed");
        let tun = tun_at(&parse(&merged));

        assert_eq!(
            seq_at(&tun, "include-process"),
            vec![
                "chrome.exe".to_string(),
                "Code.exe".to_string(),
                "qbittorrent.exe".to_string(),
                "Telegram.exe".to_string(),
            ],
            "whitelist includes every enabled app except action=direct ones"
        );
        assert!(
            find(&tun, "exclude-process").is_none(),
            "the two lists are mutually exclusive per mode"
        );
    }

    #[test]
    fn merge_tun_blacklist_sets_exclude_process() {
        let merged = merge_runtime_config(
            BASE_YAML,
            &tun_settings(),
            &config(AppProxyMode::Blacklist, true),
        )
        .expect("merge must succeed");
        let tun = tun_at(&parse(&merged));

        assert_eq!(
            seq_at(&tun, "exclude-process"),
            vec![
                "chrome.exe".to_string(),
                "Code.exe".to_string(),
                "steam.exe".to_string(),
                "qbittorrent.exe".to_string(),
                "Telegram.exe".to_string(),
            ],
            "blacklist excludes every enabled selection"
        );
        assert!(find(&tun, "include-process").is_none());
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
            rules.first().map(String::as_str),
            Some("PROCESS-NAME,chrome.exe,PROXY"),
            "the surviving copy must sit in the prepended block (top priority)"
        );
    }
}
