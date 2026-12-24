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

  /* --- Subscription quota, parsed from `subscription-userinfo` --- */
  /** Bytes uploaded through this subscription since it was issued. */
  upload: number;
  /** Bytes downloaded through this subscription since it was issued. */
  download: number;
  /** Quota in bytes; `0` means unlimited / unknown. */
  total: number;
  /** Unix epoch **seconds** when the subscription expires; absent = never. */
  expire?: number;
  /** Auto-update cadence in hours; `0` disables scheduled updates. */
  updateIntervalHours: number;
  /** Provider dashboard / home page URL, when the subscription advertises one. */
  homeUrl?: string;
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

  /* --- Window / lifecycle --- */
  /** Closing the main window hides it to the tray instead of quitting. */
  closeToTray: boolean;
  /** Start hidden in the tray without showing the main window. */
  silentStart: boolean;
  /** Register the app for login autostart. */
  autoLaunch: boolean;

  /* --- Delay test --- */
  /** Probe URL used by group / node delay tests. */
  delayTestUrl: string;
  /** Per-probe timeout in milliseconds. */
  delayTestTimeoutMs: number;

  /* --- GeoIP / GeoSite data --- */
  /** Refresh `geoip.metadb` / `geosite.dat` automatically. */
  geoAutoUpdate: boolean;
  /** Geo data refresh cadence in hours; `0` disables it. */
  geoUpdateIntervalHours: number;
}

/* ------------------------------------------------------------------------- *
 * User rules (overrides merged on top of the active profile)
 * ------------------------------------------------------------------------- */

/** One hand-written rule from the global override editor. */
export interface UserRule {
  /** Stable id, e.g. "rule-1a2b". */
  id: string;
  /** `DOMAIN` | `DOMAIN-SUFFIX` | `IP-CIDR` | `GEOIP` | `PROCESS-NAME` | `MATCH` | ... */
  ruleType: string;
  /** Match value, e.g. "google.com"; empty for `MATCH`. */
  payload: string;
  /** Target group or built-in (PROXY / DIRECT / REJECT). */
  target: string;
  enabled: boolean;
  /** Free-form note shown in the editor UI. */
  comment?: string;
}

/* ------------------------------------------------------------------------- *
 * DNS configuration
 * ------------------------------------------------------------------------- */

/** Mihomo `dns:` block; defaults follow Clash Verge Rev. */
export interface DnsConfig {
  /** Master switch for the core's internal DNS server. */
  enable: boolean;
  /** `fake-ip` | `redir-host`. */
  enhancedMode: string;
  /** CIDR pool handed out for fake-IP answers. */
  fakeIpRange: string;
  /** Domains that must resolve to real IPs even in fake-IP mode. */
  fakeIpFilter: string[];
  /** Nameservers used for plain A/AAAA lookups. */
  defaultNameserver: string[];
  /** Resolvers for proxied / non-CN domain lookups. */
  nameserver: string[];
  /** Resolvers used when `nameserver` answers are polluted. */
  fallback: string[];
  /** Route DNS lookups through the rule engine. */
  respectRules: boolean;
  /**
   * Resolvers used to look up the `server:` of every proxy node.
   *
   * Mihomo v1.19+ refuses to start when `respectRules` is on while this list is
   * empty, so the backend always fills it in before writing the runtime config.
   */
  proxyServerNameserver?: string[];
  /** Prefer HTTP/3 (QUIC) for DoH resolvers. */
  preferH3: boolean;
}

/* ------------------------------------------------------------------------- *
 * WebDAV backup
 * ------------------------------------------------------------------------- */

export interface WebDavConfig {
  enabled: boolean;
  /** Base collection URL, e.g. "https://dav.example.com/remote.php/dav/files/me". */
  url: string;
  username: string;
  /** Sent as HTTP Basic Auth; stays local, never logged. */
  password: string;
  /** File name inside `url`; defaults to "clash-app-proxy-backup.json". */
  remotePath: string;
}

/* ------------------------------------------------------------------------- *
 * Toolbox: IP info / connectivity / core manager / backup summary
 * ------------------------------------------------------------------------- */

/** Result of an outbound IP lookup, either direct or through the proxy. */
export interface IpInfoResult {
  ip: string;
  country: string;
  region: string;
  city: string;
  isp: string;
  /** Round-trip of the lookup request itself, in milliseconds. */
  latencyMs: number;
  /** true => the request went through the mixed inbound port. */
  viaProxy: boolean;
  /** Populated instead of the geo fields when the lookup failed. */
  error?: string;
}

/** One entry of the connectivity test matrix. */
export interface ConnectivityTargetResult {
  name: string;
  url: string;
  ok: boolean;
  /** HTTP status; 0 when the request never completed. */
  statusCode: number;
  latencyMs: number;
  /** Human readable outcome ("204 No Content", "timeout", "dns error", ...). */
  detail: string;
}

/** Latest published Mihomo release vs. the bundled binary. */
export interface CoreReleaseInfo {
  currentVersion: string;
  latestVersion: string;
  /** Direct download URL of the platform asset. */
  downloadUrl: string;
  /** Asset file name, e.g. "mihomo-windows-amd64.exe". */
  assetName: string;
  /** ISO-8601 UTC release timestamp. */
  publishedAt: string;
  hasUpdate: boolean;
}

/** Header of a local backup export, so the UI can confirm what it captured. */
export interface BackupSummary {
  /** ISO-8601 UTC export timestamp. */
  exportedAt: string;
  profileCount: number;
  appRuleCount: number;
  userRuleCount: number;
}

/* ------------------------------------------------------------------------- *
 * Mihomo providers & memory
 * ------------------------------------------------------------------------- */

/** A `proxy-provider` block as reported by `GET /providers/proxies`. */
export interface ProxyProvider {
  name: string;
  /** Always "Proxy" for proxy providers. */
  type: string;
  /** `HTTP` | `File` | `Inline`. */
  vehicleType: string;
  /** Members currently loaded from the provider. */
  proxies: ProxyNode[];
  /** ISO-8601 UTC timestamp of the last successful fetch. */
  updatedAt: string;
  /** Subscription usage mirror, when the provider carries `subscription-userinfo`. */
  subscriptionInfo?: {
    upload: number;
    download: number;
    total: number;
    /** Unix epoch seconds; 0 = never expires. */
    expire: number;
  };
}

/** Shape of `GET /providers/proxies`. */
export interface ProxyProvidersPayload {
  providers: Record<string, ProxyProvider>;
}

/** A `rule-provider` block as reported by `GET /providers/rules`. */
export interface RuleProvider {
  name: string;
  /** Always "Rule" for rule providers. */
  type: string;
  /** `HTTP` | `File` | `Inline`. */
  vehicleType: string;
  /** `domain` | `ipcidr` | `classical`. */
  behavior: string;
  ruleCount: number;
  /** ISO-8601 UTC timestamp of the last successful fetch. */
  updatedAt: string;
}

/** Shape of `GET /providers/rules`. */
export interface RuleProvidersPayload {
  providers: Record<string, RuleProvider>;
}

/** Shape of `GET /memory` — the core's Go runtime memory picture. */
export interface MemorySnapshot {
  /** Bytes currently in use by the core. */
  inuse: number;
  /** OS limit in bytes; 0 when unlimited. */
  oslimit: number;
  /** Goroutine count, when the controller reports it. */
  goroutines?: number;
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
  /**
   * True when TUN could not be started (no administrator rights) and the boot
   * pipeline fell back to system-proxy mode. The core stays running, but
   * without the virtual adapter. Absent/false means TUN is not degraded.
   */
  tunDegraded?: boolean;
  lastError?: string;
}

/* ------------------------------------------------------------------------- *
 * Android VPN launch spec
 * ------------------------------------------------------------------------- */

/**
 * Mirrors `AndroidVpnLaunchSpec` in `src-tauri/src/models.rs`.
 *
 * Android cannot reuse the desktop spawn path — the platform owns the tun
 * device — so a Kotlin `VpnService` starts the bundled core itself. This is the
 * complete spec it needs: the generated config, the data directory, the ports
 * and the per-app allow/deny lists.
 */
export interface AndroidVpnLaunchSpec {
  /** Absolute path of the freshly generated `runtime-config.yaml`. */
  configPath: string;
  /** Absolute path of the data directory (`profiles/`, `cores/`, `logs/`, ...). */
  dataDir: string;
  /** Mixed HTTP/SOCKS inbound port the core binds on loopback. */
  mixedPort: number;
  /** Mihomo external-controller port. */
  controllerPort: number;
  /**
   * `'override' | 'whitelist' | 'blacklist'`.
   *
   * Always `'override'` when per-app routing is switched off.
   */
  appProxyMode: 'override' | 'whitelist' | 'blacklist' | string;
  /** Packages the tunnel must carry (`whitelist` mode). */
  allowedPackages: string[];
  /** Packages the tunnel must skip (`blacklist` mode, or `direct` rules). */
  disallowedPackages: string[];
}

/**
 * The native bridge injected by the Android host, which owns the `VpnService`
 * and the `mihomo` child process.
 *
 * Every method that can fail returns a JSON document
 * (`{"ok":true}` / `{"ok":false,"error":"…"}`), so this is the only place the
 * WebView touches Android at all. Desktop builds never define it, and every
 * wrapper in `tauriApi.ts` falls back to the Tauri IPC path when it is absent.
 */
export interface ClashAndroidBridgeApi {
  /** True once the bridge is wired up and the service can be reached. */
  isAvailable(): boolean;
  /** Start the `VpnService` from a serialized `AndroidVpnLaunchSpec`. */
  startVpn(launchJson: string): string;
  /** Tear the tunnel down and stop the core. */
  stopVpn(): string;
  /** JSON snapshot merged into `CoreStatus` (`running`, `version`, ...). */
  getVpnStatusJson(): string;
  /** JSON array of the core's recent output lines. */
  getCoreLogsJson(): string;
  /** JSON array of installed packages, mapped to `DiscoveredApp`. */
  listInstalledAppsJson(): string;
}

declare global {
  interface Window {
    /** Present only inside the Android WebView; absent on desktop and browsers. */
    ClashAndroidBridge?: ClashAndroidBridgeApi;
  }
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
