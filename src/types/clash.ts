/**
 * Clash App Proxy — shared IPC data contract.
 *
 * This file is the single source of truth for the TypeScript side of every
 * Tauri command. `src-tauri/src/models.rs` mirrors it struct-for-struct with
 * `#[serde(rename_all = "camelCase")]`, so field names here must stay in sync.
 *
 * Conventions
 *  - All wire payloads are camelCase JSON.
 *  - Timestamps are ISO-8601 UTC strings, e.g. "2026-12-08T14:05:40.000Z".
 *  - Ports are integers, delays are milliseconds, byte counters are bytes.
 */

/* ------------------------------------------------------------------------- *
 * Enums / unions
 * ------------------------------------------------------------------------- */

/** Clash routing mode. */
export type ProxyMode = 'rule' | 'global' | 'direct';

/** Rule-mode per-app routing strategy (the flagship feature). */
export type AppProxyMode = 'override' | 'whitelist' | 'blacklist';

/** Per-application routing action inside Rule mode. */
export type AppRuleAction = 'proxy' | 'direct' | 'reject' | 'rule';

/** TUN inbound stack. */
export type TunStack = 'system' | 'gvisor' | 'mixed';

/** Mihomo log verbosity. */
export type LogLevel = 'silent' | 'error' | 'warning' | 'info' | 'debug';

/** UI colour scheme. */
export type ThemeMode = 'system' | 'light' | 'dark';

/** UI language. */
export type AppLanguage = 'zh' | 'en';

/** Application grouping used by the app-picker UI. */
export type AppCategory = 'browser' | 'dev' | 'game' | 'chat' | 'system' | 'custom';

/** Proxy-group kinds reported by the Mihomo controller. */
export type ProxyGroupType =
  | 'Selector'
  | 'URLTest'
  | 'Fallback'
  | 'LoadBalance'
  | 'Relay'
  | 'Direct'
  | 'Reject';

/* ------------------------------------------------------------------------- *
 * Per-app proxy (flagship)
 * ------------------------------------------------------------------------- */

export interface AppProxyRule {
  /** Stable id, generated Rust-side or by the UI as `app-<random>`. */
  id: string;
  /** e.g. "chrome.exe", "firefox", "com.android.chrome". */
  processName: string;
  /** Optional full executable path; required when `matchByPath` is true. */
  processPath?: string;
  /** Human readable name, e.g. "Google Chrome". */
  displayName: string;
  /** 'proxy' | 'direct' | 'reject' | 'rule' (follow profile rules). */
  action: AppRuleAction;
  /** Target proxy group when `action === 'proxy'`, e.g. "PROXY". */
  targetGroup?: string;
  enabled: boolean;
  /** true => PROCESS-PATH match, false => PROCESS-NAME match. */
  matchByPath: boolean;
  /** UI bucket, e.g. 'browser' | 'dev' | 'game' | 'chat' | 'system' | 'custom'. */
  category?: AppCategory;
}

export interface AppProxyConfig {
  /** Master switch for per-app routing (applies only in Rule mode). */
  enabled: boolean;
  mode: AppProxyMode;
  /** Fallback group used when a rule has `action: 'proxy'` and no targetGroup. */
  defaultProxyGroup: string;
  /** Also populate tun.include-process / tun.exclude-process. */
  applyToTun: boolean;
  rules: AppProxyRule[];
}

/** An application found on the host, either running or installed. */
export interface DiscoveredApp {
  id: string;
  name: string;
  processName: string;
  executablePath: string;
  isRunning: boolean;
  pid?: number;
  /** Base64 data URL of the extracted icon, when available. */
  iconDataUrl?: string;
  category: string;
}

/* ------------------------------------------------------------------------- *
 * Profiles
 * ------------------------------------------------------------------------- */

export interface ProfileItem {
  id: string;
  name: string;
  /** Subscription URL, absent for locally imported YAML. */
  url?: string;
  /** Absolute path of the stored profile YAML. */
  filePath: string;
  updatedAt: string;
  nodeCount: number;
  ruleCount: number;
  /** True for the currently active profile. */
  active: boolean;
}

/* ------------------------------------------------------------------------- *
 * Settings & core status
 * ------------------------------------------------------------------------- */

export interface AppSettings {
  /** Mixed HTTP/SOCKS inbound port. */
  mixedPort: number;
  /** Mihomo external-controller port. */
  controllerPort: number;
  controllerSecret: string;
  allowLan: boolean;
  ipv6: boolean;
  proxyMode: ProxyMode;
  systemProxy: boolean;
  tunEnabled: boolean;
  tunStack: TunStack;
  logLevel: LogLevel;
  theme: ThemeMode;
  language: AppLanguage;
  /** Launch the Mihomo core when the GUI starts. */
  autoStartCore: boolean;
}

export interface CoreStatus {
  running: boolean;
  version: string;
  corePath: string;
  coreFound: boolean;
  /** e.g. "http://127.0.0.1:9090". */
  controllerUrl: string;
  uptimeSeconds: number;
  /** "windows" | "linux" | "android" | "macos". */
  platform: string;
  lastError?: string;
}

/* ------------------------------------------------------------------------- *
 * Mihomo data (proxies / rules / connections / traffic / logs)
 * ------------------------------------------------------------------------- */

export interface DelayHistoryPoint {
  /** ISO-8601 UTC timestamp of the probe. */
  time: string;
  /** Round-trip delay in milliseconds; 0 means the probe failed. */
  delay: number;
}

/** A leaf proxy node. */
export interface ProxyNode {
  name: string;
  /** Mihomo proxy type: Shadowsocks, Vmess, Trojan, Hysteria2, WireGuard, ... */
  type: string;
  server?: string;
  port?: number;
  udp?: boolean;
  alive?: boolean;
  /** Last measured delay in ms; 0 == timeout. */
  delay?: number;
  history?: DelayHistoryPoint[];
  /** Provider / subscription label when known. */
  provider?: string;
}

/** A proxy group (Selector / URLTest / Fallback / ...). */
export interface ProxyGroup {
  name: string;
  type: ProxyGroupType | string;
  /** Currently selected member, for Selector / URLTest / Fallback. */
  now?: string;
  all: string[];
  udp?: boolean;
  alive?: boolean;
  delay?: number;
  hidden?: boolean;
  icon?: string;
  testUrl?: string;
  history?: DelayHistoryPoint[];
}

export type ProxyEntry = ProxyNode | ProxyGroup;

/** Shape of `GET /proxies` from the Mihomo controller. */
export interface MihomoProxiesPayload {
  proxies: Record<string, ProxyEntry>;
}

export interface ClashRule {
  type: string;
  payload: string;
  /** Target group or built-in (DIRECT / REJECT). */
  proxy: string;
  /** Hit count, when the controller reports it. */
  size?: number;
  /** 0-based position inside the rule list. */
  index?: number;
}

export interface ConnectionMetadata {
  network?: string;
  type?: string;
  sourceIP?: string;
  destinationIP?: string;
  sourcePort?: string;
  destinationPort?: string;
  host?: string;
  dnsMode?: string;
  /** Full executable path of the originating process (rule-mode per-app). */
  processPath?: string;
  /** Process name reported by the core, when available. */
  process?: string;
  specialProxy?: string;
  specialRules?: string;
  remoteDestination?: string;
  sniffHost?: string;
}

export interface ClashConnection {
  id: string;
  /** Bytes uploaded by this connection. */
  upload: number;
  /** Bytes downloaded by this connection. */
  download: number;
  /** ISO-8601 UTC start time. */
  start: string;
  /** Applied proxy chain, outermost last. */
  chains: string[];
  rule: string;
  rulePayload: string;
  metadata: ConnectionMetadata;
}

/** Shape of `GET /connections`. */
export interface ConnectionsPayload {
  downloadTotal: number;
  uploadTotal: number;
  connections: ClashConnection[];
}

/** One traffic sample returned by `mihomo_get_traffic_snapshot`. */
export interface TrafficSnapshot {
  /** Bytes/second up. */
  up: number;
  /** Bytes/second down. */
  down: number;
  /** Cumulative bytes up since core start. */
  upTotal: number;
  /** Cumulative bytes down since core start. */
  downTotal: number;
}

/** Time-series point for the dashboard traffic chart. */
export interface TrafficPoint {
  /** Unix epoch milliseconds. */
  time: number;
  up: number;
  down: number;
}

export interface LogEntry {
  /** Monotonic client-side id, e.g. "log-42". */
  id?: string;
  /** ISO-8601 UTC timestamp. */
  time: string;
  level: LogLevel | string;
  message: string;
  /** "mihomo" | "app" | "controller". */
  source?: string;
}
