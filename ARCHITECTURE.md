# Clash App Proxy — Architecture & Interface Contract

A modern cross-platform Clash GUI client (Windows, Linux, Android) built with **Tauri v2 (Rust + React/TypeScript + Tailwind CSS)** and **Mihomo (Clash.Meta)** core.
UI inspired by **Clash Verge Rev** & **Clash Nyanpasu** with responsive desktop sidebar and mobile bottom navigation.

## Flagship Feature: Rule-Mode Per-App Proxy (规则模式应用分流)

In **Rule Mode (`rule`)**, users can explicitly control which applications route through the proxy:

1. **Modes (`AppProxyMode`)**:
   - `override` (按应用覆盖): Standard Clash Rule mode, with per-app overrides (`proxy` -> target group, `direct`, `reject`, `rule` -> follow profile rules).
   - `whitelist` (仅选中应用代理): Only selected applications follow proxy/rules; all other apps are routed `DIRECT`.
   - `blacklist` (选中应用直连): Selected applications bypass proxy (`DIRECT`); all other apps follow Clash rules.
2. **Rule Injection Engine (`src-tauri/src/core/app_proxy.rs`)**:
   - Ensures `find-process-mode: always` in runtime Mihomo config.
   - Injects `PROCESS-NAME,<proc>,<TARGET>` (or `PROCESS-PATH,<path>,<TARGET>` when exact path matching is enabled) rules at the **top** of `rules:` in the generated `runtime-config.yaml`.
   - In `whitelist` mode:
     - For each selected app with action `proxy`, prepends `PROCESS-NAME,<proc>,<targetGroup>` (or if action is `rule`, keeps profile rules scoped; for simplicity and deterministic behavior: `proxy` -> `<targetGroup>`, `direct` -> `DIRECT`, `reject` -> `REJECT`, and when `whitelist` is active with `whitelist_follow_rules: false`, non-matching traffic falls back to `DIRECT` by replacing/prepending fallback `MATCH,DIRECT` when TUN/Rule whitelist is active; when TUN is enabled, also populates `tun.include-process` / `tun.exclude-process`).
   - Hot-reloads Mihomo immediately via `PUT http://127.0.0.1:<controller_port>/configs?force=true`.

## Shared TypeScript ↔ Rust IPC Contracts

All Tauri commands use `snake_case` command names and JSON-serialized structs (`camelCase` on the wire via `#[serde(rename_all = "camelCase")]`).

### Data Models (`src/types/clash.ts` & `src-tauri/src/models.rs`)

```ts
export type ProxyMode = 'rule' | 'global' | 'direct';
export type AppProxyMode = 'override' | 'whitelist' | 'blacklist';
export type AppRuleAction = 'proxy' | 'direct' | 'reject' | 'rule';

export interface AppProxyRule {
  id: string;
  processName: string;      // e.g. "chrome.exe", "firefox", "com.android.chrome"
  processPath?: string;     // optional full executable path
  displayName: string;      // e.g. "Google Chrome"
  action: AppRuleAction;    // 'proxy' | 'direct' | 'reject' | 'rule'
  targetGroup?: string;     // e.g. "PROXY" or specific proxy group name
  enabled: boolean;
  matchByPath: boolean;     // true => PROCESS-PATH, false => PROCESS-NAME
  category?: string;        // 'browser' | 'dev' | 'game' | 'chat' | 'system' | 'custom'
}

export interface AppProxyConfig {
  enabled: boolean;
  mode: AppProxyMode;
  defaultProxyGroup: string;
  applyToTun: boolean;
  rules: AppProxyRule[];
}

export interface DiscoveredApp {
  id: string;
  name: string;
  processName: string;
  executablePath: string;
  isRunning: boolean;
  pid?: number;
  iconDataUrl?: string;
  category: string;
}

export interface ProfileItem {
  id: string;
  name: string;
  url?: string;
  filePath: string;
  updatedAt: string;
  nodeCount: number;
  ruleCount: number;
  active: boolean;
}

export interface AppSettings {
  mixedPort: number;
  controllerPort: number;
  controllerSecret: string;
  allowLan: boolean;
  ipv6: boolean;
  proxyMode: ProxyMode;
  systemProxy: boolean;
  tunEnabled: boolean;
  tunStack: 'system' | 'gvisor' | 'mixed';
  logLevel: 'silent' | 'error' | 'warning' | 'info' | 'debug';
  theme: 'system' | 'light' | 'dark';
  language: 'zh' | 'en';
  autoStartCore: boolean;
}

export interface CoreStatus {
  running: boolean;
  version: string;
  corePath: string;
  coreFound: boolean;
  controllerUrl: string;
  uptimeSeconds: number;
  platform: string;
  lastError?: string;
}
```

### Tauri Commands (`invoke(...)`)

- Core & Settings:
  - `get_core_status() -> CoreStatus`
  - `start_core() -> CoreStatus`
  - `stop_core() -> CoreStatus`
  - `restart_core() -> CoreStatus`
  - `get_settings() -> AppSettings`
  - `update_settings(settings: AppSettings) -> AppSettings`
  - `set_system_proxy(enabled: boolean) -> boolean`
  - `set_proxy_mode(mode: ProxyMode) -> ProxyMode`
- Per-App Proxy (Flagship):
  - `get_app_proxy_config() -> AppProxyConfig`
  - `save_app_proxy_config(config: AppProxyConfig) -> AppProxyConfig`
  - `preview_injected_rules(config: AppProxyConfig) -> string[]`
  - `list_discovered_apps(runningOnly: boolean) -> DiscoveredApp[]`
  - `pick_executable_file() -> DiscoveredApp | null`
- Profiles:
  - `list_profiles() -> ProfileItem[]`
  - `import_profile_url(name: string, url: string) -> ProfileItem`
  - `import_profile_yaml(name: string, yamlContent: string) -> ProfileItem`
  - `activate_profile(id: string) -> ProfileItem`
  - `delete_profile(id: string) -> boolean`
  - `get_profile_content(id: string) -> string`
  - `save_profile_content(id: string, content: string) -> boolean`
  - `get_runtime_config_yaml() -> string`
- Mihomo Controller Proxy (Rust-backed to avoid CORS issues on WebView/Android):
  - `mihomo_get_proxies() -> any`
  - `mihomo_select_proxy(group: string, name: string) -> boolean`
  - `mihomo_test_delay(name: string, url?: string, timeoutMs?: number) -> number`
  - `mihomo_get_rules() -> any`
  - `mihomo_get_connections() -> any`
  - `mihomo_close_connection(id: string) -> boolean`
  - `mihomo_close_all_connections() -> boolean`
  - `mihomo_get_traffic_snapshot() -> { up: number; down: number; upTotal: number; downTotal: number }`

## Directory Ownership for Parallel DSH Execution

1. **Scaffold (Sequential Step 1)**: `package.json`, `vite.config.ts`, `tsconfig.json`, `index.html`, `src/main.tsx`, `src/index.css`, `src/types/clash.ts`, `src/services/tauriApi.ts`, `src-tauri/Cargo.toml`, `src-tauri/tauri.conf.json`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/icons/*`, `src-tauri/src/models.rs`, `src-tauri/src/main.rs`, `src-tauri/src/lib.rs`.
2. **Worker A (`rust-core-engine`)**: `src-tauri/src/core/` (`mod.rs`, `app_proxy.rs`, `config_manager.rs`, `mihomo.rs`, `sysproxy.rs`, `controller.rs`).
3. **Worker B (`rust-app-discovery`)**: `src-tauri/src/apps/` (`mod.rs`, `windows.rs`, `linux.rs`, `android.rs`) and `src-tauri/src/commands/` (`mod.rs`, `core_cmds.rs`, `app_proxy_cmds.rs`, `profile_cmds.rs`, `mihomo_cmds.rs`).
4. **Worker C (`ui-shell-and-app-proxy`)**: `src/stores/useAppStore.ts`, `src/i18n/index.ts`, `src/components/Layout.tsx`, `src/components/TrafficChart.tsx`, `src/App.tsx`, `src/pages/Dashboard.tsx`, `src/pages/AppProxy.tsx`.
5. **Worker D (`ui-clash-pages-and-ci`)**: `src/pages/Proxies.tsx`, `src/pages/Profiles.tsx`, `src/pages/Rules.tsx`, `src/pages/Connections.tsx`, `src/pages/Logs.tsx`, `src/pages/Settings.tsx`, `.github/workflows/build.yml`, `README.md`.
