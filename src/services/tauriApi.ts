/**
 * Clash App Proxy — typed bridge to the Rust backend.
 *
 * Every Tauri command from ARCHITECTURE.md has exactly one wrapper here, so no
 * page or store ever calls `invoke()` directly. That keeps the IPC surface in a
 * single auditable place and lets the browser preview (`pnpm dev` in a normal
 * browser, where `window.__TAURI_INTERNALS__` is absent) run against a realistic
 * in-memory mock instead of throwing.
 *
 * Argument naming: JS passes camelCase keys (e.g. `runningOnly`); Tauri maps
 * them to the Rust `snake_case` parameters automatically.
 */
import { invoke } from '@tauri-apps/api/core';
import type {
  AndroidVpnLaunchSpec,
  AppProxyConfig,
  AppSettings,
  BackupSummary,
  ClashAndroidBridgeApi,
  ClashConnection,
  ClashRule,
  ConnectivityTargetResult,
  ConnectionsPayload,
  CoreReleaseInfo,
  CoreStatus,
  DiscoveredApp,
  DnsConfig,
  IpInfoResult,
  MemorySnapshot,
  MihomoProxiesPayload,
  ProfileItem,
  ProxyEntry,
  ProxyGroup,
  ProxyMode,
  ProxyNode,
  ProxyProvider,
  ProxyProvidersPayload,
  RuleProvider,
  RuleProvidersPayload,
  TrafficSnapshot,
  UserRule,
  WebDavConfig,
} from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Runtime detection
 * ------------------------------------------------------------------------- */

type TauriAwareWindow = Window & { __TAURI_INTERNALS__?: unknown };

/** True when the page runs inside a Tauri webview (Desktop or Mobile). */
export function isTauriRuntime(): boolean {
  if (typeof window === 'undefined') return false;
  return Boolean((window as TauriAwareWindow).__TAURI_INTERNALS__);
}

let forceMockCache: boolean | null = null;

/** `?mock` in the URL forces the mock backend even inside Tauri. */
function forceMock(): boolean {
  if (forceMockCache === null) {
    forceMockCache =
      typeof window !== 'undefined' && new URLSearchParams(window.location.search).has('mock');
  }
  return forceMockCache;
}

/** True when calls are served by the in-memory mock. */
export function isMockMode(): boolean {
  return !isTauriRuntime() || forceMock();
}

/**
 * Route one command either to the Rust backend or to its mock implementation.
 * The mock is a thunk so its latency only applies in preview mode.
 */
async function bridge<T>(
  command: string,
  args: Record<string, unknown>,
  mockImpl: () => T | Promise<T>,
): Promise<T> {
  if (isMockMode()) {
    return await mockImpl();
  }
  return invoke<T>(command, args);
}

/* ------------------------------------------------------------------------- *
 * Android native bridge (VpnService)
 * ------------------------------------------------------------------------- */

/**
 * The Android host's `VpnService` bridge, or `null` on desktop / in the browser.
 *
 * Android cannot use the desktop core-spawn path: the OS owns the tun device, so
 * a Kotlin `VpnService` starts the core and reports through this object. Every
 * wrapper below checks it *first* and falls back to the Tauri IPC path when it
 * is absent, which is what keeps desktop and `?mock` behaviour byte-identical.
 */
export function getAndroidBridge(): ClashAndroidBridgeApi | null {
  if (typeof window === 'undefined') return null;
  const candidate = window.ClashAndroidBridge;
  if (!candidate || typeof candidate.isAvailable !== 'function') return null;
  return candidate.isAvailable() === true ? candidate : null;
}

/** How long `restartCore` lets the tunnel go down before it comes back up. */
const ANDROID_RESTART_DELAY_MS = 300;

/** Read a JSON object out of a bridge reply without ever throwing. */
function parseAndroidJsonObject(raw: string | null | undefined): Record<string, unknown> {
  if (typeof raw !== 'string' || raw.trim() === '') return {};
  try {
    const parsed: unknown = JSON.parse(raw);
    return typeof parsed === 'object' && parsed !== null ? (parsed as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

/** Normalized `{"ok":…,"error":…}` reply from a mutating bridge call. */
interface AndroidBridgeOutcome {
  ok: boolean;
  error?: string;
}

/**
 * Interpret a bridge reply: `{"ok":true}` / `{"ok":false,"error":"…"}`.
 *
 * An empty or non-JSON payload carries no failure signal, so it counts as a
 * dispatch — the status call right after it is the source of truth.
 */
function parseAndroidOutcome(raw: string, action: string): AndroidBridgeOutcome {
  const record = parseAndroidJsonObject(raw);
  if (Object.keys(record).length === 0) return { ok: true };

  const ok = record.ok !== false && record.success !== false;
  if (ok) return { ok: true };

  const error =
    typeof record.error === 'string' && record.error.trim() !== ''
      ? record.error
      : typeof record.message === 'string' && record.message.trim() !== ''
        ? record.message
        : undefined;

  return { ok: false, error: error ?? `${action} 失败` };
}

/** First non-empty string among `value`s, or `undefined`. */
function firstString(...values: unknown[]): string | undefined {
  for (const value of values) {
    if (typeof value === 'string' && value.trim() !== '') return value;
  }
  return undefined;
}

/** Merge the bridge's VPN status with the local settings-derived fields. */
async function androidCoreStatus(bridge: ClashAndroidBridgeApi): Promise<CoreStatus> {
  const raw = parseAndroidJsonObject(bridge.getVpnStatusJson());
  const settings = await getSettings();

  const status: CoreStatus = {
    running: raw.running === true,
    version: firstString(raw.version) ?? '',
    corePath: firstString(raw.corePath) ?? '',
    // A live VpnService implies the bundled core exists on this device.
    coreFound: raw.coreFound !== false,
    controllerUrl: `http://127.0.0.1:${settings.controllerPort}`,
    uptimeSeconds: typeof raw.uptimeSeconds === 'number' ? raw.uptimeSeconds : 0,
    platform: 'android',
    // Android's VpnService owns the tunnel and needs no elevation, so the
    // desktop TUN fallback state never applies here.
    tunDegraded: false,
  };

  const lastError = firstString(raw.lastError);
  if (lastError) status.lastError = lastError;

  return status;
}

/** Turn one bridge log entry (string or `{ message }`) into a raw log line. */
function toAndroidLogLine(value: unknown): string {
  if (typeof value === 'string') return value;
  if (typeof value === 'object' && value !== null) {
    const record = value as Record<string, unknown>;
    return firstString(record.message, record.msg, record.payload, record.line) ?? '';
  }
  return '';
}

/** Parse `getCoreLogsJson()` into the raw line list `getCoreLogs` promises. */
function androidCoreLogs(bridge: ClashAndroidBridgeApi): string[] {
  const raw = bridge.getCoreLogsJson();
  if (typeof raw !== 'string' || raw.trim() === '') return [];

  const fromList = (list: unknown[]): string[] =>
    list
      .map((entry) => toAndroidLogLine(entry))
      .filter((line) => line.trim() !== '');

  try {
    const parsed: unknown = JSON.parse(raw);
    if (Array.isArray(parsed)) return fromList(parsed);
    if (typeof parsed === 'object' && parsed !== null) {
      const logs = (parsed as Record<string, unknown>).logs;
      if (Array.isArray(logs)) return fromList(logs);
    }
  } catch {
    // A raw tail (`line\nline`) is still usable: split it.
  }

  return raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line !== '');
}

/** Map `listInstalledAppsJson()` onto `DiscoveredApp[]`. */
function androidInstalledApps(raw: string): DiscoveredApp[] {
  if (typeof raw !== 'string' || raw.trim() === '') return [];

  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return [];
  }

  let list: unknown[] = [];
  if (Array.isArray(parsed)) {
    list = parsed;
  } else if (typeof parsed === 'object' && parsed !== null) {
    const apps = (parsed as Record<string, unknown>).apps;
    if (Array.isArray(apps)) list = apps;
  }

  const discovered: DiscoveredApp[] = [];

  for (const entry of list) {
    // A bare package name string is still a usable row.
    if (typeof entry === 'string') {
      const packageName = entry.trim();
      if (!packageName) continue;
      discovered.push({
        id: `app-${packageName}`,
        name: packageName,
        processName: packageName,
        executablePath: packageName,
        isRunning: false,
        category: 'custom',
      });
      continue;
    }

    if (typeof entry !== 'object' || entry === null) continue;
    const record = entry as Record<string, unknown>;

    const processName = firstString(
      record.processName,
      record.packageName,
      record.package,
      record.name,
    );
    if (!processName) continue;

    const app: DiscoveredApp = {
      id: firstString(record.id) ?? `app-${processName}`,
      name: firstString(record.name, record.label, record.appName) ?? processName,
      processName,
      executablePath: firstString(record.executablePath, record.packageName) ?? processName,
      isRunning: record.isRunning === true,
      category: firstString(record.category) ?? 'custom',
    };

    if (typeof record.pid === 'number') app.pid = record.pid;
    const icon = firstString(record.iconDataUrl);
    if (icon) app.iconDataUrl = icon;

    discovered.push(app);
  }

  return discovered;
}

/* ------------------------------------------------------------------------- *
 * Mock helpers
 * ------------------------------------------------------------------------- */

const MOCK_LATENCY_MS = 90;

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

const clone = <T,>(value: T): T =>
  typeof structuredClone === 'function'
    ? structuredClone(value)
    : (JSON.parse(JSON.stringify(value)) as T);

const isoNow = (): string => new Date().toISOString();

let idSeq = 0;
const nextId = (prefix: string): string => {
  idSeq += 1;
  return `${prefix}-${idSeq.toString(36)}${Math.random().toString(36).slice(2, 6)}`;
};

function detectPlatform(): string {
  if (typeof navigator === 'undefined') return 'windows';
  const ua = navigator.userAgent.toLowerCase();
  if (ua.includes('android')) return 'android';
  if (ua.includes('iphone') || ua.includes('ipad')) return 'ios';
  if (ua.includes('mac os')) return 'macos';
  if (ua.includes('linux')) return 'linux';
  return 'windows';
}

/* ------------------------------------------------------------------------- *
 * Rule injection engine — mirrors src-tauri/src/core/app_proxy.rs
 * ------------------------------------------------------------------------- */

/**
 * Loopback guard — mirrors `LOOPBACK_GUARD_RULES` in `core/app_proxy.rs`.
 *
 * Multi-process apps (Antigravity, VS Code, Docker Desktop, …) talk to their own
 * helper executables over `127.0.0.1:<port>`. Because the injected block is
 * prepended and Clash stops at the first match, these three lines must stay
 * ABOVE every `PROCESS-*` line, or the IDE's local IPC gets shipped to the
 * remote proxy and the language server never starts.
 */
export const LOOPBACK_GUARD_RULES: readonly string[] = [
  'IP-CIDR,127.0.0.0/8,DIRECT,no-resolve',
  'IP-CIDR6,::1/128,DIRECT,no-resolve',
  'DOMAIN,localhost,DIRECT',
];

/** Mirrors `companion_processes()` in `core/app_proxy.rs` (keys are lower-case). */
const COMPANION_PROCESSES: Record<string, readonly string[]> = {
  'antigravity.exe': [
    'language_server_windows_x64.exe',
    'language_server_windows_arm64.exe',
    'language_server.exe',
  ],
  antigravity: ['language_server_linux_x64', 'language_server_linux_arm64'],
  'steam.exe': ['steamwebhelper.exe'],
};

/** Mirrors `GENERIC_PARENT_DIRS`: containers, never a single product folder. */
const GENERIC_PARENT_DIRS = new Set([
  'windows',
  'system32',
  'syswow64',
  'program files',
  'program files (x86)',
  'programs',
  'bin',
  'usr',
  'local',
  'desktop',
  'downloads',
  'temp',
  'appdata',
  'roaming',
]);

/**
 * Mirrors `app_install_regex()`: a `PROCESS-PATH-REGEX` pattern anchored on the
 * executable's own install folder, or `null` when that folder is a generic
 * container / drive root (where the sweep would hit unrelated software).
 */
export function appInstallRegex(rawPath: string): string | null {
  const trimmed = rawPath.trim();
  if (!trimmed) return null;

  const sep = /[\\/]/;
  let end = trimmed.length - 1;
  while (end > 0 && sep.test(trimmed[end])) end -= 1;

  const cut = Math.max(trimmed.lastIndexOf('\\', end), trimmed.lastIndexOf('/', end));
  if (cut <= 0) return null;

  const dir = trimmed.slice(0, cut);
  const leaf = dir.slice(Math.max(dir.lastIndexOf('\\'), dir.lastIndexOf('/')) + 1);
  if (!leaf || leaf.endsWith(':')) return null;
  if (GENERIC_PARENT_DIRS.has(leaf.toLowerCase())) return null;
  // A comma would be parsed as the next rule field by the core.
  if (dir.includes(',')) return null;

  const escaped = dir.replace(/[\\^$.*+?()[\]{}|]/g, (ch) => (ch === '\\' ? '\\\\' : `\\${ch}`));
  return `(?i)^${escaped}[\\\\/].*`;
}

/**
 * Compute the `PROCESS-NAME` / `PROCESS-PATH` rules that the core engine
 * prepends to `rules:` in the generated runtime config.
 *
 * Semantics (kept in lock-step with the Rust implementation):
 *  - `disabled`                      -> no rules at all.
 *  - `override` (按应用覆盖)          -> explicit target per app; `rule` falls through to the profile.
 *  - `whitelist` (仅选中应用代理)      -> explicit target per app, then `MATCH,DIRECT` so every
 *                                       unlisted process goes direct. Because this block is
 *                                       PREPENDED, that terminal match shadows the profile fallback.
 *  - `blacklist` (选中应用直连)        -> every selected app becomes `DIRECT`; profile fallback untouched.
 *
 * The loopback guard is always emitted first, then each app's own line, then its
 * companion helpers (`language_server_*`, `steamwebhelper.exe`) and finally a
 * `PROCESS-PATH-REGEX` covering the rest of the install folder — so every child
 * binary of a multi-process app is routed the same way as its launcher.
 *
 * @returns rule lines in match order (highest priority first).
 */
export function computeInjectedRules(config: AppProxyConfig): string[] {
  if (!config.enabled) return [];

  const fallbackGroup = config.defaultProxyGroup?.trim() || 'PROXY';
  const lines: string[] = [];
  const seen = new Set<string>();

  for (const guard of LOOPBACK_GUARD_RULES) {
    if (seen.has(guard)) continue;
    seen.add(guard);
    lines.push(guard);
  }

  for (const rule of config.rules) {
    if (!rule.enabled) continue;

    const usePath = rule.matchByPath && Boolean(rule.processPath && rule.processPath.trim());
    const field = usePath ? 'PROCESS-PATH' : 'PROCESS-NAME';
    const value = (usePath ? rule.processPath : rule.processName)?.trim();
    if (!value) continue;

    let target: string | null = null;

    if (config.mode === 'blacklist') {
      // Selected apps bypass the proxy regardless of their stored action.
      target = 'DIRECT';
    } else if (rule.action === 'rule') {
      // Follow the profile's own rules for this app.
      target = null;
    } else if (rule.action === 'proxy') {
      target = rule.targetGroup?.trim() || fallbackGroup;
    } else if (rule.action === 'direct') {
      target = 'DIRECT';
    } else {
      target = 'REJECT';
    }

    if (!target) continue;

    const line = `${field},${value},${target}`;
    if (!seen.has(line)) {
      seen.add(line);
      lines.push(line);
    }

    // A pinned `PROCESS-PATH` is exhaustive on purpose: no widening.
    if (usePath) continue;

    for (const helper of COMPANION_PROCESSES[value.toLowerCase()] ?? []) {
      const helperLine = `PROCESS-NAME,${helper},${target}`;
      if (seen.has(helperLine)) continue;
      seen.add(helperLine);
      lines.push(helperLine);
    }

    const pattern = rule.processPath ? appInstallRegex(rule.processPath) : null;
    if (pattern) {
      const regexLine = `PROCESS-PATH-REGEX,${pattern},${target}`;
      if (!seen.has(regexLine)) {
        seen.add(regexLine);
        lines.push(regexLine);
      }
    }
  }

  if (config.mode === 'whitelist') {
    lines.push('MATCH,DIRECT');
  }

  return lines;
}

/* ------------------------------------------------------------------------- *
 * Mock backend state
 * ------------------------------------------------------------------------- */

interface MockTrafficState {
  up: number;
  down: number;
  upTotal: number;
  downTotal: number;
  lastSnapshotAt: number;
}

interface MockState {
  coreRunning: boolean;
  coreStartedAt: number | null;
  settings: AppSettings;
  appProxy: AppProxyConfig;
  profiles: ProfileItem[];
  profileContents: Record<string, string>;
  nodes: Record<string, ProxyNode>;
  groups: Record<string, ProxyGroup>;
  rules: ClashRule[];
  connections: ClashConnection[];
  traffic: MockTrafficState;
  discovered: DiscoveredApp[];
  /* --- Verge-parity extensions --- */
  userRules: UserRule[];
  dnsConfig: DnsConfig;
  webdav: WebDavConfig;
  globalOverrideYaml: string;
  proxyProviders: Record<string, ProxyProvider>;
  ruleProviders: Record<string, RuleProvider>;
  geoUpdatedAt: string;
  lastBackupAt: string | null;
}

const NODE_DEFS: Array<{ name: string; type: string; server: string; port: number }> = [
  { name: '🇭🇰 香港 01 | IPLC', type: 'Shadowsocks', server: 'hk01.example.net', port: 8443 },
  { name: '🇭🇰 香港 02 | 中转', type: 'Shadowsocks', server: 'hk02.example.net', port: 8444 },
  { name: '🇯🇵 日本 01 | BGP', type: 'Vmess', server: 'jp01.example.net', port: 443 },
  { name: '🇯🇵 日本 02 | Premium', type: 'Trojan', server: 'jp02.example.net', port: 443 },
  { name: '🇸🇬 新加坡 01', type: 'Hysteria2', server: 'sg01.example.net', port: 8443 },
  { name: '🇺🇸 美国 01 | 流媒体', type: 'Trojan', server: 'us01.example.net', port: 8443 },
  { name: '🇺🇸 美国 02 | 家宽', type: 'Vless', server: 'us02.example.net', port: 8443 },
  { name: '🇩🇪 德国 01', type: 'Shadowsocks', server: 'de01.example.net', port: 8443 },
  { name: '🇹🇼 台湾 01', type: 'Vmess', server: 'tw01.example.net', port: 443 },
  { name: '🇰🇷 韩国 01', type: 'Shadowsocks', server: 'kr01.example.net', port: 8443 },
];

const NODE_NAMES = NODE_DEFS.map((node) => node.name);

function buildNodes(): Record<string, ProxyNode> {
  const nodes: Record<string, ProxyNode> = {};
  for (const def of NODE_DEFS) {
    nodes[def.name] = {
      name: def.name,
      type: def.type,
      server: def.server,
      port: def.port,
      udp: def.type !== 'Vmess',
      alive: true,
      delay: 40 + Math.round(Math.random() * 180),
      history: [],
      provider: 'mock-provider',
    };
  }
  return nodes;
}

function buildGroups(): Record<string, ProxyGroup> {
  return {
    PROXY: {
      name: 'PROXY',
      type: 'Selector',
      now: NODE_NAMES[0],
      all: ['AUTO', ...NODE_NAMES],
      udp: true,
      alive: true,
      delay: 62,
    },
    AUTO: {
      name: 'AUTO',
      type: 'URLTest',
      now: NODE_NAMES[2],
      all: NODE_NAMES,
      udp: true,
      alive: true,
      delay: 88,
      testUrl: 'https://www.gstatic.com/generate_204',
      hidden: false,
    },
    '节点选择': {
      name: '节点选择',
      type: 'Selector',
      now: 'PROXY',
      all: ['PROXY', 'AUTO', 'DIRECT'],
      udp: true,
      alive: true,
    },
    DIRECT: { name: 'DIRECT', type: 'Direct', all: [], alive: true },
    REJECT: { name: 'REJECT', type: 'Reject', all: [], alive: false },
  };
}

const PROFILE_RULES: Array<{ type: string; payload: string; proxy: string }> = [
  { type: 'DOMAIN-SUFFIX', payload: 'google.com', proxy: 'PROXY' },
  { type: 'DOMAIN-SUFFIX', payload: 'github.com', proxy: 'PROXY' },
  { type: 'DOMAIN-SUFFIX', payload: 'githubusercontent.com', proxy: 'PROXY' },
  { type: 'DOMAIN-SUFFIX', payload: 'openai.com', proxy: 'PROXY' },
  { type: 'DOMAIN-SUFFIX', payload: 'youtube.com', proxy: 'PROXY' },
  { type: 'DOMAIN-KEYWORD', payload: 'telegram', proxy: 'PROXY' },
  { type: 'DOMAIN-SUFFIX', payload: 'bilibili.com', proxy: 'DIRECT' },
  { type: 'DOMAIN-SUFFIX', payload: 'cn', proxy: 'DIRECT' },
  { type: 'IP-CIDR', payload: '10.0.0.0/8', proxy: 'DIRECT' },
  { type: 'IP-CIDR', payload: '192.168.0.0/16', proxy: 'DIRECT' },
  { type: 'GEOIP', payload: 'CN', proxy: 'DIRECT' },
  { type: 'MATCH', payload: '', proxy: 'PROXY' },
];

function buildRules(): ClashRule[] {
  return PROFILE_RULES.map((rule, index) => ({
    ...rule,
    index,
    size: Math.round(Math.random() * 400),
  }));
}

const MOCK_APP_CATALOG: Array<Omit<DiscoveredApp, 'id' | 'isRunning' | 'pid' | 'iconDataUrl'>> = [
  {
    name: 'Google Chrome',
    processName: 'chrome.exe',
    executablePath: 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
    category: 'browser',
  },
  {
    name: 'Microsoft Edge',
    processName: 'msedge.exe',
    executablePath: 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
    category: 'browser',
  },
  {
    name: 'Mozilla Firefox',
    processName: 'firefox.exe',
    executablePath: 'C:\\Program Files\\Mozilla Firefox\\firefox.exe',
    category: 'browser',
  },
  {
    name: 'Visual Studio Code',
    processName: 'Code.exe',
    executablePath: 'C:\\Users\\Public\\AppData\\Local\\Programs\\Microsoft VS Code\\Code.exe',
    category: 'dev',
  },
  {
    name: 'Steam',
    processName: 'steam.exe',
    executablePath: 'C:\\Program Files (x86)\\Steam\\steam.exe',
    category: 'game',
  },
  {
    name: 'Telegram Desktop',
    processName: 'Telegram.exe',
    executablePath: 'C:\\Users\\Public\\AppData\\Roaming\\Telegram Desktop\\Telegram.exe',
    category: 'chat',
  },
  {
    name: 'Discord',
    processName: 'Discord.exe',
    executablePath: 'C:\\Users\\Public\\AppData\\Local\\Discord\\app-1.0.9166\\Discord.exe',
    category: 'chat',
  },
  {
    name: 'Spotify',
    processName: 'Spotify.exe',
    executablePath: 'C:\\Users\\Public\\AppData\\Roaming\\Spotify\\Spotify.exe',
    category: 'system',
  },
  {
    name: 'WeChat',
    processName: 'WeChat.exe',
    executablePath: 'C:\\Program Files\\Tencent\\WeChat\\WeChat.exe',
    category: 'chat',
  },
  {
    name: 'Custom Binary',
    processName: 'custom-app.exe',
    executablePath: 'D:\\Tools\\custom-app\\custom-app.exe',
    category: 'custom',
  },
];

function buildDiscovered(): DiscoveredApp[] {
  return MOCK_APP_CATALOG.map((app, index) => {
    const running = index % 2 === 0;
    return {
      ...app,
      id: `app-${app.processName.replace(/\.[^.]+$/, '')}`,
      isRunning: running,
      pid: running ? 4000 + index * 37 : undefined,
    };
  });
}

const DEFAULT_PROFILE_YAML = `# mock-profile.yaml
mixed-port: 7890
allow-lan: false
mode: rule
log-level: info
proxies:
  - { name: "HK 01", type: ss, server: hk01.example.net, port: 8443, cipher: aes-256-gcm, password: "PLACEHOLDER" }
  - { name: "JP 01", type: vmess, server: jp01.example.net, port: 443, uuid: "PLACEHOLDER", alterId: 0 }
proxy-groups:
  - { name: PROXY, type: select, proxies: [AUTO, "HK 01", "JP 01"] }
  - { name: AUTO, type: url-test, proxies: ["HK 01", "JP 01"], url: "https://www.gstatic.com/generate_204", interval: 300 }
rules:
  - DOMAIN-SUFFIX,google.com,PROXY
  - GEOIP,CN,DIRECT
  - MATCH,PROXY
`;

const defaultDelayTestUrl = (): string => 'https://www.gstatic.com/generate_204';

/** Mirrors `DnsConfig::default()` in `src-tauri/src/models.rs`. */
const DEFAULT_DNS_CONFIG: DnsConfig = {
  enable: true,
  enhancedMode: 'fake-ip',
  fakeIpRange: '198.18.0.1/16',
  fakeIpFilter: [
    '*.lan',
    '*.local',
    '*.localdomain',
    '*.home.arpa',
    'localhost.ptlogin2.qq.com',
    'time.*.com',
    'stun.*.*',
  ],
  defaultNameserver: ['223.5.5.5', '119.29.29.29', '8.8.8.8'],
  nameserver: ['https://doh.pub/dns-query', 'https://dns.alidns.com/dns-query'],
  fallback: ['https://1.1.1.1/dns-query', 'https://dns.google/dns-query'],
  // Mihomo v1.19+ refuses to start with `respectRules` on and an empty
  // `proxyServerNameserver`, so both track the Rust defaults.
  respectRules: false,
  proxyServerNameserver: ['https://223.5.5.5/dns-query', 'https://doh.pub/dns-query'],
  preferH3: false,
};

const DEFAULT_GLOBAL_OVERRIDE_YAML = `# 全局扩展配置 (mock preview — 不会写入磁盘)
# 这里的内容会合并到当前订阅生成的运行时配置之上：
#   - rules 会插到订阅规则之前
#   - proxy-groups 会与订阅同名组合并
prepend-rules:
  - DOMAIN-SUFFIX,openai.com,PROXY
  - DOMAIN-KEYWORD,telegram,PROXY
  - PROCESS-NAME,Telegram.exe,PROXY
append-rules:
  - GEOIP,LAN,DIRECT,no-resolve
`;

const DEFAULT_WEBDAV: WebDavConfig = {
  enabled: false,
  url: 'https://dav.example.com/remote.php/dav/files/PLACEHOLDER',
  username: 'PLACEHOLDER-USER',
  password: '',
  remotePath: 'clash-app-proxy-backup.json',
};

function buildUserRules(): UserRule[] {
  return [
    {
      id: 'rule-1',
      ruleType: 'DOMAIN-SUFFIX',
      payload: 'openai.com',
      target: 'PROXY',
      enabled: true,
      comment: 'ChatGPT / API 走代理',
    },
    {
      id: 'rule-2',
      ruleType: 'DOMAIN-SUFFIX',
      payload: 'github.com',
      target: 'PROXY',
      enabled: true,
      comment: 'GitHub 直连不稳',
    },
    {
      id: 'rule-3',
      ruleType: 'PROCESS-NAME',
      payload: 'Steam.exe',
      target: 'DIRECT',
      enabled: true,
      comment: 'Steam 下载走直连',
    },
    {
      id: 'rule-4',
      ruleType: 'IP-CIDR',
      payload: '10.0.0.0/8',
      target: 'DIRECT',
      enabled: false,
      comment: '内网地址，默认关闭',
    },
  ];
}

/** `GET /providers/proxies` mock: one HTTP provider holding every mock node. */
function buildProxyProviders(): Record<string, ProxyProvider> {
  const nodes = Object.values(buildNodes()).map((node) => ({
    ...node,
    provider: 'mock-provider',
  }));
  return {
    'mock-provider': {
      name: 'mock-provider',
      type: 'Proxy',
      vehicleType: 'HTTP',
      proxies: nodes,
      updatedAt: '2026-12-08T02:11:30.000Z',
      subscriptionInfo: {
        upload: 12_789_302_477,
        download: 196_436_148_224,
        total: 536_870_912_000,
        expire: 1_830_297_600,
      },
    },
    'local-provider': {
      name: 'local-provider',
      type: 'Proxy',
      vehicleType: 'File',
      proxies: nodes.slice(0, 3).map((node) => ({ ...node, provider: 'local-provider' })),
      updatedAt: '2026-11-30T07:45:00.000Z',
    },
  };
}

/** `GET /providers/rules` mock. */
function buildRuleProviders(): Record<string, RuleProvider> {
  return {
    ads: {
      name: 'ads',
      type: 'Rule',
      vehicleType: 'HTTP',
      behavior: 'domain',
      ruleCount: 32_187,
      updatedAt: '2026-12-08T02:11:32.000Z',
    },
    'cn-site': {
      name: 'cn-site',
      type: 'Rule',
      vehicleType: 'HTTP',
      behavior: 'domain',
      ruleCount: 4_512,
      updatedAt: '2026-12-08T02:11:33.000Z',
    },
    'telegram-ip': {
      name: 'telegram-ip',
      type: 'Rule',
      vehicleType: 'File',
      behavior: 'ipcidr',
      ruleCount: 96,
      updatedAt: '2026-11-30T07:45:02.000Z',
    },
  };
}

/** Synthetic IP-geo answer for the toolbox tab. */
function mockIpInfo(viaProxy: boolean): IpInfoResult {
  const latencyMs = viaProxy
    ? 180 + Math.round(Math.random() * 220)
    : 24 + Math.round(Math.random() * 60);
  return {
    ip: viaProxy ? '203.0.113.42' : '198.51.100.17',
    country: viaProxy ? 'Hong Kong' : 'China',
    region: viaProxy ? 'Central and Western' : 'Guangdong',
    city: viaProxy ? 'Hong Kong' : 'Shenzhen',
    isp: viaProxy ? 'Example Transit Ltd' : 'CHINANET',
    latencyMs,
    viaProxy,
  };
}

/** Connectivity matrix entries, ordered by importance. */
const CONNECTIVITY_TARGETS: Array<{ name: string; url: string }> = [
  { name: 'Google', url: 'https://www.gstatic.com/generate_204' },
  { name: 'GitHub', url: 'https://api.github.com/zen' },
  { name: 'YouTube', url: 'https://www.youtube.com/generate_204' },
  { name: 'OpenAI', url: 'https://api.openai.com/v1/models' },
  { name: 'Telegram', url: 'https://api.telegram.org' },
  { name: 'Cloudflare', url: 'https://1.1.1.1/cdn-cgi/trace' },
];

function mockConnectivity(): ConnectivityTargetResult[] {
  return CONNECTIVITY_TARGETS.map((target, index) => {
    // Deterministic-ish: the last entry is the "unreachable" sample.
    const ok = index !== CONNECTIVITY_TARGETS.length - 1;
    const latencyMs = ok ? 90 + index * 47 + Math.round(Math.random() * 120) : 0;
    return {
      name: target.name,
      url: target.url,
      ok,
      statusCode: ok ? (target.name === 'Google' || target.name === 'YouTube' ? 204 : 200) : 0,
      latencyMs,
      detail: ok
        ? `${latencyMs} ms · ${target.name.toLowerCase()} 可达`
        : '连接超时（10000 ms）· 建议切换节点',
    };
  });
}

function mockCoreRelease(currentVersion: string): CoreReleaseInfo {
  // Tauri reports the bare tag; the release feed uses the v-prefixed tag.
  const latestVersion = 'v1.19.8';
  const normalized = currentVersion.replace(/^v/, '');
  return {
    currentVersion,
    latestVersion,
    downloadUrl: `https://github.com/MetaCubeX/mihomo/releases/download/${latestVersion}/mihomo-windows-amd64-${latestVersion}.zip`,
    assetName: `mihomo-windows-amd64-${latestVersion}.zip`,
    publishedAt: '2026-12-04T09:00:00.000Z',
    hasUpdate: normalized !== latestVersion.replace(/^v/, ''),
  };
}

function mockMemory(): MemorySnapshot {
  const inuse = 72_000_000 + Math.round(Math.random() * 18_000_000);
  return { inuse, oslimit: 0, goroutines: 120 + Math.round(Math.random() * 40) };
}

const MOCK_DATA_DIR = 'C:\\Users\\Public\\AppData\\Roaming\\clash-app-proxy';

/** Payload shape produced by `export_backup_json` / uploaded by WebDAV. */
interface BackupPayload {
  version: number;
  summary: BackupSummary;
  settings: AppSettings;
  appProxy: AppProxyConfig;
  userRules: UserRule[];
  dnsConfig: DnsConfig;
}

function buildBackup(): BackupPayload {
  return {
    version: 1,
    summary: {
      exportedAt: isoNow(),
      profileCount: state.profiles.length,
      appRuleCount: state.appProxy.rules.length,
      userRuleCount: state.userRules.length,
    },
    settings: clone(state.settings),
    appProxy: clone(state.appProxy),
    userRules: clone(state.userRules),
    dnsConfig: clone(state.dnsConfig),
  };
}

function buildProfiles(): ProfileItem[] {
  return [
    {
      id: 'profile-default',
      name: '默认订阅 (Mock)',
      url: 'https://example.com/api/v1/client/subscribe?token=PLACEHOLDER',
      filePath: 'C:\\Users\\Public\\AppData\\Roaming\\clash-app-proxy\\profiles\\profile-default.yaml',
      updatedAt: '2026-12-07T09:12:00.000Z',
      nodeCount: 42,
      ruleCount: 891,
      active: true,
      upload: 12_789_302_477,
      download: 196_436_148_224,
      total: 536_870_912_000,
      expire: 1_830_297_600,
      updateIntervalHours: 12,
      homeUrl: 'https://example.com/user/PLACEHOLDER',
    },
    {
      id: 'profile-airport',
      name: 'Airport B',
      url: 'https://example.net/sub?token=PLACEHOLDER',
      filePath: 'C:\\Users\\Public\\AppData\\Roaming\\clash-app-proxy\\profiles\\profile-airport.yaml',
      updatedAt: '2026-12-05T18:44:00.000Z',
      nodeCount: 68,
      ruleCount: 1204,
      active: false,
      upload: 3_221_225_472,
      download: 88_104_566_784,
      total: 214_748_364_800,
      expire: 1_798_761_600,
      updateIntervalHours: 24,
      homeUrl: 'https://example.net/dashboard',
    },
    {
      id: 'profile-local',
      name: '本地规则集',
      filePath: 'C:\\Users\\Public\\AppData\\Roaming\\clash-app-proxy\\profiles\\profile-local.yaml',
      updatedAt: '2026-11-28T03:05:00.000Z',
      nodeCount: 6,
      ruleCount: 57,
      active: false,
      upload: 0,
      download: 0,
      total: 0,
      updateIntervalHours: 0,
    },
  ];
}

function buildConnections(): ClashConnection[] {
  const now = Date.now();
  const defs: Array<{
    host: string;
    network: string;
    type: string;
    rule: string;
    rulePayload: string;
    chain: string;
    processPath: string;
    process: string;
  }> = [
    {
      host: 'www.youtube.com',
      network: 'tcp',
      type: 'HTTPS',
      rule: 'DOMAIN-SUFFIX',
      rulePayload: 'youtube.com',
      chain: NODE_NAMES[2],
      processPath: 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
      process: 'chrome.exe',
    },
    {
      host: 'api.github.com',
      network: 'tcp',
      type: 'HTTPS',
      rule: 'DOMAIN-SUFFIX',
      rulePayload: 'github.com',
      chain: NODE_NAMES[0],
      processPath: 'C:\\Users\\Public\\AppData\\Local\\Programs\\Microsoft VS Code\\Code.exe',
      process: 'Code.exe',
    },
    {
      host: 'cdn.telegram.org',
      network: 'tcp',
      type: 'HTTPS',
      rule: 'DOMAIN-KEYWORD',
      rulePayload: 'telegram',
      chain: NODE_NAMES[5],
      processPath: 'C:\\Users\\Public\\AppData\\Roaming\\Telegram Desktop\\Telegram.exe',
      process: 'Telegram.exe',
    },
    {
      host: 'www.bilibili.com',
      network: 'tcp',
      type: 'HTTPS',
      rule: 'DOMAIN-SUFFIX',
      rulePayload: 'bilibili.com',
      chain: 'DIRECT',
      processPath: 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
      process: 'msedge.exe',
    },
    {
      host: '8.8.8.8',
      network: 'udp',
      type: 'DNS',
      rule: 'GEOIP',
      rulePayload: 'CN',
      chain: 'DIRECT',
      processPath: 'C:\\Windows\\System32\\svchost.exe',
      process: 'svchost.exe',
    },
    {
      host: 'store.steampowered.com',
      network: 'tcp',
      type: 'HTTPS',
      rule: 'MATCH',
      rulePayload: '',
      chain: 'PROXY',
      processPath: 'C:\\Program Files (x86)\\Steam\\steam.exe',
      process: 'steam.exe',
    },
  ];

  return defs.map((def, index) => ({
    id: nextId('conn'),
    upload: 2_400 + index * 13_700,
    download: 180_000 + index * 640_000,
    start: new Date(now - (index + 1) * 47_000).toISOString(),
    chains: ['PROXY', def.chain].filter((value, position, all) => all.indexOf(value) === position),
    rule: def.rule,
    rulePayload: def.rulePayload,
    metadata: {
      network: def.network,
      type: def.type,
      sourceIP: '127.0.0.1',
      destinationIP: `203.0.113.${10 + index}`,
      sourcePort: String(49152 + index * 7),
      destinationPort: def.network === 'udp' ? '53' : '443',
      host: def.host,
      dnsMode: 'fake-ip',
      processPath: def.processPath,
      process: def.process,
      sniffHost: def.host,
    },
  }));
}

function buildInitialState(): MockState {
  return {
    coreRunning: true,
    coreStartedAt: Date.now() - 1000 * 60 * 37,
    settings: {
      mixedPort: 7890,
      controllerPort: 9090,
      controllerSecret: '',
      allowLan: false,
      ipv6: false,
      proxyMode: 'rule',
      systemProxy: false,
      tunEnabled: false,
      tunStack: 'mixed',
      logLevel: 'info',
      theme: 'system',
      language: 'zh',
      autoStartCore: true,
      closeToTray: true,
      silentStart: false,
      autoLaunch: false,
      delayTestUrl: defaultDelayTestUrl(),
      delayTestTimeoutMs: 5000,
      geoAutoUpdate: false,
      geoUpdateIntervalHours: 24,
    },
    appProxy: {
      enabled: true,
      mode: 'override',
      defaultProxyGroup: 'PROXY',
      applyToTun: true,
      rules: [
        {
          id: 'app-chrome',
          processName: 'chrome.exe',
          processPath: 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
          displayName: 'Google Chrome',
          action: 'proxy',
          targetGroup: 'PROXY',
          enabled: true,
          matchByPath: false,
          category: 'browser',
        },
        {
          id: 'app-code',
          processName: 'Code.exe',
          displayName: 'Visual Studio Code',
          action: 'rule',
          enabled: true,
          matchByPath: false,
          category: 'dev',
        },
        {
          id: 'app-steam',
          processName: 'steam.exe',
          displayName: 'Steam',
          action: 'direct',
          enabled: true,
          matchByPath: false,
          category: 'game',
        },
        {
          id: 'app-telegram',
          processName: 'Telegram.exe',
          displayName: 'Telegram Desktop',
          action: 'proxy',
          targetGroup: 'AUTO',
          enabled: true,
          matchByPath: false,
          category: 'chat',
        },
      ],
    },
    profiles: buildProfiles(),
    profileContents: {
      'profile-default': DEFAULT_PROFILE_YAML,
      'profile-airport': DEFAULT_PROFILE_YAML,
      'profile-local': DEFAULT_PROFILE_YAML,
    },
    nodes: buildNodes(),
    groups: buildGroups(),
    rules: buildRules(),
    connections: buildConnections(),
    traffic: {
      up: 0,
      down: 0,
      upTotal: 1_284_559_910,
      downTotal: 18_442_119_003,
      lastSnapshotAt: Date.now(),
    },
    discovered: buildDiscovered(),
    userRules: buildUserRules(),
    dnsConfig: { ...DEFAULT_DNS_CONFIG },
    webdav: { ...DEFAULT_WEBDAV },
    globalOverrideYaml: DEFAULT_GLOBAL_OVERRIDE_YAML,
    proxyProviders: buildProxyProviders(),
    ruleProviders: buildRuleProviders(),
    geoUpdatedAt: '2026-11-20T05:30:00.000Z',
    lastBackupAt: null,
  };
}

const state: MockState = buildInitialState();

/* ------------------------------------------------------------------------- *
 * Mock command implementations
 * ------------------------------------------------------------------------- */

function mockCoreStatus(): CoreStatus {
  const uptime =
    state.coreRunning && state.coreStartedAt !== null
      ? Math.max(0, Math.floor((Date.now() - state.coreStartedAt) / 1000))
      : 0;

  return {
    running: state.coreRunning,
    version: 'v1.19.0-meta',
    corePath: 'C:\\Users\\Public\\AppData\\Roaming\\clash-app-proxy\\cores\\mihomo.exe',
    coreFound: true,
    controllerUrl: `http://127.0.0.1:${state.settings.controllerPort}`,
    uptimeSeconds: uptime,
    platform: detectPlatform(),
    tunDegraded: false,
  };
}

/** Preview-only mirror of `AppState::prepare_android_vpn_launch`. */
function mockAndroidLaunchSpec(): AndroidVpnLaunchSpec {
  const appProxy = state.appProxy;
  const allowedPackages: string[] = [];
  const disallowedPackages: string[] = [];

  if (appProxy.enabled) {
    for (const rule of appProxy.rules) {
      if (!rule.enabled) continue;
      const packageName = rule.processName?.trim();
      if (!packageName) continue;

      if (appProxy.mode === 'whitelist') {
        if (rule.action !== 'direct' && !allowedPackages.includes(packageName)) {
          allowedPackages.push(packageName);
        }
      } else if (appProxy.mode === 'blacklist') {
        if (!disallowedPackages.includes(packageName)) disallowedPackages.push(packageName);
      } else if (rule.action === 'direct' && !disallowedPackages.includes(packageName)) {
        disallowedPackages.push(packageName);
      }
    }
  }

  return {
    configPath: `${MOCK_DATA_DIR}\\runtime-config.yaml`,
    dataDir: MOCK_DATA_DIR,
    mixedPort: state.settings.mixedPort,
    controllerPort: state.settings.controllerPort,
    appProxyMode: appProxy.enabled ? appProxy.mode : 'override',
    allowedPackages,
    disallowedPackages,
  };
}

function mockProxiesPayload(): MihomoProxiesPayload {
  const proxies: Record<string, ProxyEntry> = {};
  for (const [name, group] of Object.entries(state.groups)) proxies[name] = clone(group);
  for (const [name, node] of Object.entries(state.nodes)) proxies[name] = clone(node);
  return { proxies };
}

function mockRuntimeConfigYaml(): string {
  const s = state.settings;
  const appProxy = state.appProxy;
  const injected = computeInjectedRules(appProxy);

  const profileRules = state.rules.map((rule) =>
    rule.payload ? `${rule.type},${rule.payload},${rule.proxy}` : `${rule.type},${rule.proxy}`,
  );

  const listBlock = (items: string[], indent = '    '): string =>
    items.length === 0 ? ' []' : `\n${items.map((item) => `${indent}- ${item}`).join('\n')}`;

  // `tun.include-process` / `tun.exclude-process` are NOT rendered: the shipping
  // Mihomo build has no such fields and drops them silently, so the preview would
  // be advertising scoping that never happens. Desktop per-app routing comes from
  // `find-process-mode: always` + the process rules above.
  // In whitelist mode the injected block already ends with MATCH,DIRECT, which —
  // because the block is prepended — intentionally shadows the profile fallback.
  const effectiveRules =
    appProxy.enabled && appProxy.mode === 'whitelist'
      ? [...injected, ...profileRules.filter((line) => !line.startsWith('MATCH,'))]
      : [...injected, ...profileRules];

  return [
    '# Generated by clash-app-proxy (mock preview — not written to disk)',
    `mixed-port: ${s.mixedPort}`,
    `allow-lan: ${s.allowLan}`,
    `ipv6: ${s.ipv6}`,
    `mode: ${s.proxyMode}`,
    `log-level: ${s.logLevel}`,
    `external-controller: 127.0.0.1:${s.controllerPort}`,
    `secret: "${s.controllerSecret}"`,
    // Rule-mode per-app routing needs the core to resolve owning processes.
    `find-process-mode: ${appProxy.enabled && s.proxyMode === 'rule' ? 'always' : 'strict'}`,
    'tun:',
    `  enable: ${s.tunEnabled}`,
    `  stack: ${s.tunStack}`,
    '  auto-route: true',
    '  auto-detect-interface: true',
    '  strict-route: true',
    '  dns-hijack:',
    '    - any:53',
    '    - tcp://any:53',
    '  route-exclude-address:',
    '    - 127.0.0.0/8',
    '    - ::1/128',
    'dns:',
    // TUN hijacks any:53; without the internal resolver a hijacked query dies,
    // which is why the Rust merger forces `dns.enable: true` whenever TUN is on.
    `  enable: ${s.tunEnabled || state.dnsConfig.enable ? 'true' : 'false'}`,
    'proxy-groups:',
    ...Object.keys(state.groups)
      .filter((group) => group !== 'DIRECT' && group !== 'REJECT')
      .map((group) => `  ${group}: { type: ${state.groups[group].type} }`),
    `rules:${listBlock(effectiveRules, '  ')}`,
    '',
  ].join('\n');
}

function mockTrafficSnapshot(): TrafficSnapshot {
  const now = Date.now();
  const elapsed = Math.min(5, Math.max(0.2, (now - state.traffic.lastSnapshotAt) / 1000));
  state.traffic.lastSnapshotAt = now;

  const down = 180_000 + Math.round(Math.random() * 1_400_000);
  const up = 14_000 + Math.round(Math.random() * 90_000);

  state.traffic.down = down;
  state.traffic.up = up;
  state.traffic.upTotal += Math.round(up * elapsed);
  state.traffic.downTotal += Math.round(down * elapsed);

  return {
    up,
    down,
    upTotal: state.traffic.upTotal,
    downTotal: state.traffic.downTotal,
  };
}

/* ------------------------------------------------------------------------- *
 * Core & settings
 * ------------------------------------------------------------------------- */

export function getCoreStatus(): Promise<CoreStatus> {
  const android = getAndroidBridge();
  if (android) return androidCoreStatus(android);

  return bridge('get_core_status', {}, async () => {
    await sleep(MOCK_LATENCY_MS);
    return mockCoreStatus();
  });
}

/**
 * Build the Android `VpnService` launch spec.
 *
 * A no-op on desktop, where the core is spawned directly; the Android host is
 * the only consumer, and it needs the freshly written runtime config plus the
 * per-app allow/deny lists before it can raise the tunnel.
 */
export function prepareAndroidVpnLaunch(): Promise<AndroidVpnLaunchSpec> {
  return bridge('prepare_android_vpn_launch', {}, async () => {
    await sleep(60);
    return mockAndroidLaunchSpec();
  });
}

export function startCore(): Promise<CoreStatus> {
  const android = getAndroidBridge();
  if (android) {
    // Android: regenerate the config, hand it to the VpnService, then report the
    // tunnel's own view of the core.
    return (async () => {
      const spec = await prepareAndroidVpnLaunch();
      const outcome = parseAndroidOutcome(android.startVpn(JSON.stringify(spec)), '启动 VPN');
      if (!outcome.ok) throw new Error(outcome.error);
      return androidCoreStatus(android);
    })();
  }

  return bridge('start_core', {}, async () => {
    await sleep(420);
    state.coreRunning = true;
    state.coreStartedAt = Date.now();
    return mockCoreStatus();
  });
}

export function stopCore(): Promise<CoreStatus> {
  const android = getAndroidBridge();
  if (android) {
    return (async () => {
      const outcome = parseAndroidOutcome(android.stopVpn(), '停止 VPN');
      if (!outcome.ok) throw new Error(outcome.error);
      return androidCoreStatus(android);
    })();
  }

  return bridge('stop_core', {}, async () => {
    await sleep(320);
    state.coreRunning = false;
    state.coreStartedAt = null;
    return mockCoreStatus();
  });
}

export function restartCore(): Promise<CoreStatus> {
  const android = getAndroidBridge();
  if (android) {
    // The platform needs a beat to tear the tun device down before the service
    // can be bound again with a new config.
    return (async () => {
      android.stopVpn();
      await sleep(ANDROID_RESTART_DELAY_MS);
      return startCore();
    })();
  }

  return bridge('restart_core', {}, async () => {
    await sleep(700);
    state.coreRunning = true;
    state.coreStartedAt = Date.now();
    return mockCoreStatus();
  });
}

export function getSettings(): Promise<AppSettings> {
  return bridge('get_settings', {}, async () => {
    await sleep(MOCK_LATENCY_MS);
    return clone(state.settings);
  });
}

export function updateSettings(settings: AppSettings): Promise<AppSettings> {
  return bridge('update_settings', { settings }, async () => {
    await sleep(MOCK_LATENCY_MS);
    state.settings = clone(settings);
    return clone(state.settings);
  });
}

export function setSystemProxy(enabled: boolean): Promise<boolean> {
  return bridge('set_system_proxy', { enabled }, async () => {
    await sleep(160);
    state.settings.systemProxy = enabled;
    return enabled;
  });
}

export function setProxyMode(mode: ProxyMode): Promise<ProxyMode> {
  return bridge('set_proxy_mode', { mode }, async () => {
    await sleep(140);
    state.settings.proxyMode = mode;
    return mode;
  });
}

/* ------------------------------------------------------------------------- *
 * Per-app proxy (flagship)
 * ------------------------------------------------------------------------- */

export function getAppProxyConfig(): Promise<AppProxyConfig> {
  return bridge('get_app_proxy_config', {}, async () => {
    await sleep(MOCK_LATENCY_MS);
    return clone(state.appProxy);
  });
}

export function saveAppProxyConfig(config: AppProxyConfig): Promise<AppProxyConfig> {
  const android = getAndroidBridge();
  if (android) {
    return (async () => {
      // The Rust store owns the config either way; only the *transport* differs.
      const saved = await invoke<AppProxyConfig>('save_app_proxy_config', { config });

      // Android applies the allow/disallow lists in the OS, not in the core, so a
      // live tunnel has to be rebuilt for the change to take effect.
      const status = parseAndroidJsonObject(android.getVpnStatusJson());
      if (status.running === true) {
        await restartCore();
      }

      return saved;
    })();
  }

  return bridge('save_app_proxy_config', { config }, async () => {
    await sleep(MOCK_LATENCY_MS);
    state.appProxy = clone(config);
    return clone(state.appProxy);
  });
}

export function previewInjectedRules(config: AppProxyConfig): Promise<string[]> {
  return bridge('preview_injected_rules', { config }, async () => {
    await sleep(40);
    return computeInjectedRules(config);
  });
}

export function listDiscoveredApps(runningOnly = false): Promise<DiscoveredApp[]> {
  const android = getAndroidBridge();
  if (android) {
    return (async () => {
      const installed = androidInstalledApps(android.listInstalledAppsJson());
      const filtered = runningOnly ? installed.filter((app) => app.isRunning) : installed;
      if (filtered.length > 0) return filtered;
      // An empty bridge answer means "not scanned yet", not "no apps installed":
      // fall back to the Rust enumeration so the picker is never blank.
      return invoke<DiscoveredApp[]>('list_discovered_apps', { runningOnly });
    })();
  }

  return bridge('list_discovered_apps', { runningOnly }, async () => {
    await sleep(260);
    const apps = state.discovered.filter((app) => (runningOnly ? app.isRunning : true));
    return clone(apps);
  });
}

export function pickExecutableFile(): Promise<DiscoveredApp | null> {
  return bridge('pick_executable_file', {}, async () => {
    await sleep(180);
    const picked = state.discovered[state.discovered.length - 1] ?? null;
    return picked ? clone(picked) : null;
  });
}

/* ------------------------------------------------------------------------- *
 * Profiles
 * ------------------------------------------------------------------------- */

export function listProfiles(): Promise<ProfileItem[]> {
  return bridge('list_profiles', {}, async () => {
    await sleep(MOCK_LATENCY_MS);
    return clone(state.profiles);
  });
}

export function importProfileUrl(
  name: string,
  url: string,
  proxyUrl?: string,
): Promise<ProfileItem> {
  const cleanProxy = proxyUrl?.trim() || undefined;
  return bridge('import_profile_url', { name, url, proxyUrl: cleanProxy }, async () => {
    await sleep(900);
    const id = nextId('profile');
    const profile: ProfileItem = {
      id,
      name: name || '新建订阅',
      url,
      filePath: `C:\\Users\\Public\\AppData\\Roaming\\clash-app-proxy\\profiles\\${id}.yaml`,
      updatedAt: isoNow(),
      nodeCount: 24 + Math.round(Math.random() * 60),
      ruleCount: 300 + Math.round(Math.random() * 900),
      active: false,
      upload: 0,
      download: 0,
      total: 0,
      updateIntervalHours: 24,
    };
    state.profiles.push(profile);
    state.profileContents[id] = DEFAULT_PROFILE_YAML;
    return clone(profile);
  });
}

export function importProfileYaml(name: string, yamlContent: string): Promise<ProfileItem> {
  return bridge('import_profile_yaml', { name, yamlContent }, async () => {
    await sleep(320);
    const nodeMatches = yamlContent.match(/^\s*-\s*\{?\s*name:/gm);
    const ruleMatches = yamlContent.match(
      /^\s*-\s*(DOMAIN|DOMAIN-SUFFIX|DOMAIN-KEYWORD|IP-CIDR|GEOIP|PROCESS-NAME|PROCESS-PATH|RULE-SET|MATCH)/gm,
    );
    const id = nextId('profile');
    const profile: ProfileItem = {
      id,
      name: name || '本地文件',
      filePath: `C:\\Users\\Public\\AppData\\Roaming\\clash-app-proxy\\profiles\\${id}.yaml`,
      updatedAt: isoNow(),
      nodeCount: nodeMatches ? nodeMatches.length : 0,
      ruleCount: ruleMatches ? ruleMatches.length : 0,
      active: false,
      upload: 0,
      download: 0,
      total: 0,
      updateIntervalHours: 0,
    };
    state.profiles.push(profile);
    state.profileContents[id] = yamlContent;
    return clone(profile);
  });
}

export function activateProfile(id: string): Promise<ProfileItem> {
  return bridge('activate_profile', { id }, async () => {
    await sleep(380);
    state.profiles = state.profiles.map((profile) => ({ ...profile, active: profile.id === id }));
    const activated = state.profiles.find((profile) => profile.id === id) ?? state.profiles[0];
    return clone(activated);
  });
}

export function deleteProfile(id: string): Promise<boolean> {
  return bridge('delete_profile', { id }, async () => {
    await sleep(200);
    const before = state.profiles.length;
    state.profiles = state.profiles.filter((profile) => profile.id !== id);
    delete state.profileContents[id];
    return state.profiles.length < before;
  });
}

export function getProfileContent(id: string): Promise<string> {
  return bridge('get_profile_content', { id }, async () => {
    await sleep(140);
    return state.profileContents[id] ?? DEFAULT_PROFILE_YAML;
  });
}

export function saveProfileContent(id: string, content: string): Promise<boolean> {
  return bridge('save_profile_content', { id, content }, async () => {
    await sleep(180);
    state.profileContents[id] = content;
    state.profiles = state.profiles.map((profile) =>
      profile.id === id ? { ...profile, updatedAt: isoNow() } : profile,
    );
    return true;
  });
}

export function getRuntimeConfigYaml(): Promise<string> {
  return bridge('get_runtime_config_yaml', {}, async () => {
    await sleep(120);
    return mockRuntimeConfigYaml();
  });
}

/** Refresh one subscription from its `url`; returns the rewritten index entry. */
export function updateProfile(id: string): Promise<ProfileItem> {
  return bridge('update_profile', { id }, async () => {
    await sleep(880);
    const index = state.profiles.findIndex((profile) => profile.id === id);
    if (index === -1) throw new Error(`配置不存在: ${id}`);

    const current = state.profiles[index];
    const refreshed: ProfileItem = {
      ...current,
      updatedAt: isoNow(),
      nodeCount: 30 + Math.round(Math.random() * 50),
      ruleCount: 400 + Math.round(Math.random() * 900),
      // A successful fetch reports fresh quota numbers in `subscription-userinfo`.
      download: current.download + Math.round(Math.random() * 900_000_000),
      updateIntervalHours: current.updateIntervalHours || 24,
    };
    state.profiles[index] = refreshed;
    return clone(refreshed);
  });
}

/** Refresh every subscription that has a `url`; local YAML imports are skipped. */
export function updateAllProfiles(): Promise<ProfileItem[]> {
  return bridge('update_all_profiles', {}, async () => {
    await sleep(1600);
    state.profiles = state.profiles.map((profile) =>
      profile.url
        ? {
            ...profile,
            updatedAt: isoNow(),
            nodeCount: 30 + Math.round(Math.random() * 50),
            ruleCount: 400 + Math.round(Math.random() * 900),
            updateIntervalHours: profile.updateIntervalHours || 24,
          }
        : profile,
    );
    return clone(state.profiles);
  });
}

/** The "全局扩展配置" YAML merged on top of every generated runtime config. */
export function getGlobalOverrideYaml(): Promise<string> {
  return bridge('get_global_override_yaml', {}, async () => {
    await sleep(110);
    return state.globalOverrideYaml;
  });
}

export function saveGlobalOverrideYaml(content: string): Promise<boolean> {
  return bridge('save_global_override_yaml', { content }, async () => {
    await sleep(160);
    state.globalOverrideYaml = content;
    return true;
  });
}

/* ------------------------------------------------------------------------- *
 * User rules (merged over the active profile)
 * ------------------------------------------------------------------------- */

export function getUserRules(): Promise<UserRule[]> {
  return bridge('get_user_rules', {}, async () => {
    await sleep(MOCK_LATENCY_MS);
    return clone(state.userRules);
  });
}

export function saveUserRules(rules: UserRule[]): Promise<UserRule[]> {
  return bridge('save_user_rules', { rules }, async () => {
    await sleep(180);
    // Give anonymous rows a stable id so the UI can key them after a reload.
    state.userRules = rules.map((rule) => ({
      ...rule,
      id: rule.id?.trim() ? rule.id : nextId('rule'),
    }));
    return clone(state.userRules);
  });
}

/* ------------------------------------------------------------------------- *
 * DNS configuration
 * ------------------------------------------------------------------------- */

export function getDnsConfig(): Promise<DnsConfig> {
  return bridge('get_dns_config', {}, async () => {
    await sleep(MOCK_LATENCY_MS);
    return clone(state.dnsConfig);
  });
}

export function saveDnsConfig(config: DnsConfig): Promise<DnsConfig> {
  return bridge('save_dns_config', { config }, async () => {
    await sleep(220);
    state.dnsConfig = clone(config);
    return clone(state.dnsConfig);
  });
}

/* ------------------------------------------------------------------------- *
 * Mihomo controller (proxied through Rust to avoid WebView CORS)
 * ------------------------------------------------------------------------- */

export function mihomoGetProxies(): Promise<MihomoProxiesPayload> {
  return bridge('mihomo_get_proxies', {}, async () => {
    await sleep(MOCK_LATENCY_MS);
    return mockProxiesPayload();
  });
}

export function mihomoSelectProxy(group: string, name: string): Promise<boolean> {
  return bridge('mihomo_select_proxy', { group, name }, async () => {
    await sleep(160);
    const target = state.groups[group];
    if (!target || !target.all.includes(name)) return false;
    target.now = name;
    return true;
  });
}

export function mihomoTestDelay(name: string, url?: string, timeoutMs?: number): Promise<number> {
  return bridge('mihomo_test_delay', { name, url, timeoutMs }, async () => {
    await sleep(240);
    const limit = timeoutMs && timeoutMs > 0 ? timeoutMs : 5000;
    const delay = 25 + Math.round(Math.random() * 260);
    // Simulate a probe timeout for unreachable / rejected entries.
    if (delay > limit || name === 'REJECT') return 0;
    const node = state.nodes[name];
    if (node) {
      node.delay = delay;
      node.alive = true;
      node.history = [...(node.history ?? []), { time: isoNow(), delay }].slice(-20);
    }
    return delay;
  });
}

/* ---- payload normalizers ------------------------------------------------ *
 * The Rust side is free to hand back either the raw Mihomo document
 * (`{ rules: [...] }`) or the already-unwrapped array. Every consumer expects
 * `ClashRule[]`, so normalize here — once — instead of letting a missing
 * `.map` crash the Rules page into a white screen.
 * ------------------------------------------------------------------------- */

type LooseObject = Record<string, unknown>;

const isRecord = (value: unknown): value is LooseObject =>
  typeof value === 'object' && value !== null;

/** Coerce a JSON number / numeric string into a finite number. */
function asNumber(value: unknown): number {
  if (typeof value === 'number' && Number.isFinite(value)) return value;
  if (typeof value === 'string' && value.trim() !== '') {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) return parsed;
  }
  return 0;
}

/** First key in `keys` that actually exists on `source`, coerced to a number. */
function pickNumber(source: LooseObject, keys: string[]): number {
  for (const key of keys) {
    if (key in source) return asNumber(source[key]);
  }
  return 0;
}

function pickString(source: LooseObject, keys: string[], fallback = ''): string {
  for (const key of keys) {
    const value = source[key];
    if (typeof value === 'string' && value.trim() !== '') return value;
  }
  return fallback;
}

/**
 * Normalize `mihomo_get_rules` into `ClashRule[]`.
 *
 * Accepts `[...]`, `{ rules: [...] }`, `{ Rules: [...] }`, arrays of
 * `"TYPE,PAYLOAD,PROXY"` strings, and objects using Mihomo's capitalized
 * field names (`Type` / `Payload` / `Proxy`). Always returns an array.
 */
export function normalizeClashRules(raw: unknown): ClashRule[] {
  let source: unknown[] = [];

  if (Array.isArray(raw)) {
    source = raw;
  } else if (isRecord(raw)) {
    const candidate = raw.rules ?? raw.Rules ?? raw.rule ?? raw.data;
    if (Array.isArray(candidate)) source = candidate;
  }

  const rules: ClashRule[] = [];

  source.forEach((entry, position) => {
    if (typeof entry === 'string') {
      // Tolerate plain "DOMAIN-SUFFIX,google.com,PROXY" lines.
      const [type = '', payload = '', proxy = ''] = entry.split(',');
      if (!type.trim() && !payload.trim()) return;
      rules.push({
        type: type.trim(),
        payload: payload.trim(),
        proxy: proxy.trim(),
        index: rules.length,
      });
      return;
    }

    if (!isRecord(entry)) return;

    const rule: ClashRule = {
      type: pickString(entry, ['type', 'Type'], 'MATCH'),
      payload: pickString(entry, ['payload', 'Payload']),
      proxy: pickString(entry, ['proxy', 'Proxy', 'target', 'Target']),
      index: typeof entry.index === 'number' ? entry.index : position,
    };

    const size = entry.size ?? entry.Size;
    if (typeof size === 'number' && Number.isFinite(size)) rule.size = size;

    rules.push(rule);
  });

  // Fill any gap so the table never renders a blank index column.
  rules.forEach((rule, position) => {
    if (typeof rule.index !== 'number' || !Number.isFinite(rule.index)) rule.index = position;
  });

  return rules;
}

export function mihomoGetRules(): Promise<ClashRule[]> {
  return bridge<unknown>('mihomo_get_rules', {}, async () => {
    await sleep(MOCK_LATENCY_MS);
    // The mock mirrors the Rust envelope, so both paths exercise the normalizer.
    return { rules: clone(state.rules) };
  }).then((raw) => normalizeClashRules(raw));
}

export function mihomoGetConnections(): Promise<ConnectionsPayload> {
  return bridge('mihomo_get_connections', {}, async () => {
    await sleep(MOCK_LATENCY_MS);
    return {
      downloadTotal: state.traffic.downTotal,
      uploadTotal: state.traffic.upTotal,
      connections: clone(state.connections),
    };
  });
}

export function mihomoCloseConnection(id: string): Promise<boolean> {
  return bridge('mihomo_close_connection', { id }, async () => {
    await sleep(80);
    const before = state.connections.length;
    state.connections = state.connections.filter((connection) => connection.id !== id);
    return state.connections.length < before;
  });
}

export function mihomoCloseAllConnections(): Promise<boolean> {
  return bridge('mihomo_close_all_connections', {}, async () => {
    await sleep(120);
    state.connections = [];
    return true;
  });
}

export function mihomoGetTrafficSnapshot(): Promise<TrafficSnapshot> {
  return bridge('mihomo_get_traffic_snapshot', {}, async () => {
    await sleep(30);
    return mockTrafficSnapshot();
  });
}

/* ------------------------------------------------------------------------- *
 * Core logs
 * ------------------------------------------------------------------------- */

/** Rotating cursor so each poll hands back a fresh, realistic batch. */
let coreLogTick = 0;

const CORE_LOG_HOSTS = [
  'www.google.com',
  'api.github.com',
  'cdn.jsdelivr.net',
  'gateway.icloud.com',
  'www.youtube.com',
  'registry.npmjs.org',
];

/**
 * Realistic Mihomo log lines. The shape mirrors what the core prints with
 * `log-level: info` — `time="..." level=... msg="..."` — plus the rule-match
 * lines the Logs page parses back into `LogEntry` items.
 */
function mockCoreLogLines(): string[] {
  const stamp = new Date().toISOString().slice(11, 23);
  const tick = coreLogTick;
  coreLogTick += 1;

  if (!state.coreRunning) {
    return [`time="${stamp}" level=warning msg="[Core] mihomo is not running - no log stream"`];
  }

  const groupNames = Object.keys(state.groups).filter(
    (name) => (state.groups[name]?.all?.length ?? 0) > 0,
  );
  const groupName = groupNames[tick % Math.max(groupNames.length, 1)] ?? '🚀 节点选择';
  const nodeName = NODE_NAMES[tick % Math.max(NODE_NAMES.length, 1)] ?? '🇯🇵 日本 01';
  const host = CORE_LOG_HOSTS[tick % CORE_LOG_HOSTS.length];
  const suffix = host.split('.').slice(-2).join('.');
  const sourcePort = 49152 + ((tick * 37) % 15000);
  const fakeIp = `198.18.${(tick % 200) + 1}.${(tick % 250) + 2}`;

  return [
    `time="${stamp}" level=info msg="[TCP] 192.168.1.7:${sourcePort} --> ${host}:443 match DomainSuffix(${suffix}) using ${groupName}[${nodeName}]"`,
    `time="${stamp}" level=debug msg="[DNS] ${host} --> ${fakeIp} (fake-ip)"`,
    `time="${stamp}" level=info msg="[UDP] 192.168.1.7:${sourcePort + 1} --> 1.1.1.1:53 match Match using DIRECT"`,
    `time="${stamp}" level=info msg="[TCP] 192.168.1.7:${sourcePort + 2} --> api.telegram.org:443 match DomainKeyword(telegram) using PROXY[${nodeName}]"`,
    `time="${stamp}" level=info msg="[API] GET http://127.0.0.1:${state.settings.controllerPort}/traffic 200"`,
  ];
}

/**
 * Tail the core's log stream.
 *
 * Returns raw log lines (newest last). A rejected promise means the backend
 * could not reach the core; the caller keeps its previous buffer in that case.
 */
export function getCoreLogs(): Promise<string[]> {
  const android = getAndroidBridge();
  if (android) {
    return (async () => androidCoreLogs(android))();
  }

  return bridge<string[] | { logs?: unknown }>('get_core_logs', {}, async () => {
    await sleep(60);
    return mockCoreLogLines();
  }).then((raw) => {
    const list = Array.isArray(raw)
      ? raw
      : isRecord(raw) && Array.isArray(raw.logs)
        ? (raw.logs as unknown[])
        : [];

    return list
      .map((line) => {
        if (typeof line === 'string') return line;
        if (isRecord(line)) return pickString(line, ['message', 'msg', 'payload']);
        return '';
      })
      .filter((line) => line.trim() !== '');
  });
}

/* ------------------------------------------------------------------------- *
 * Mihomo: proxy / rule providers, fake-IP cache, geo data, memory
 * ------------------------------------------------------------------------- */

/**
 * Normalize one provider's `subscriptionInfo`.
 *
 * Mihomo reports the raw `subscription-userinfo` header as capitalized keys
 * (`Upload` / `Download` / `Total` / `Expire`) under `SubscriptionInfo`, while
 * our own Rust mirror writes the lowercase shape. Accept both, plus the
 * hyphenated header form, and treat all-zero as "no subscription info".
 */
function normalizeSubscriptionInfo(
  provider: LooseObject,
): ProxyProvider['subscriptionInfo'] | undefined {
  const nested =
    provider.subscriptionInfo ??
    provider.SubscriptionInfo ??
    provider['subscription-userinfo'] ??
    provider['subscriptionUserinfo'];

  const source = isRecord(nested) ? nested : provider;

  const upload = pickNumber(source, ['upload', 'Upload']);
  const download = pickNumber(source, ['download', 'Download']);
  const total = pickNumber(source, ['total', 'Total']);
  const expire = pickNumber(source, ['expire', 'Expire']);

  if (upload === 0 && download === 0 && total === 0 && expire === 0) return undefined;

  return { upload, download, total, expire };
}

function normalizeProviderNode(raw: unknown): ProxyNode | null {
  if (!isRecord(raw)) return null;
  const name = pickString(raw, ['name', 'Name']);
  if (!name) return null;
  const node: ProxyNode = { name, type: pickString(raw, ['type', 'Type'], 'Unknown') };
  const server = raw.server ?? raw.Server;
  if (typeof server === 'string') node.server = server;
  const port = raw.port ?? raw.Port;
  if (typeof port === 'number') node.port = port;
  const delay = raw.delay ?? raw.Delay;
  if (typeof delay === 'number') node.delay = delay;
  const alive = raw.alive ?? raw.Alive;
  if (typeof alive === 'boolean') node.alive = alive;
  return node;
}

function normalizeProviderEntry(name: string, raw: unknown): ProxyProvider | null {
  if (!isRecord(raw)) return null;

  const proxies = Array.isArray(raw.proxies)
    ? raw.proxies
    : Array.isArray(raw.Proxies)
      ? (raw.Proxies as unknown[])
      : [];
  const members = proxies
    .map((entry) => normalizeProviderNode(entry))
    .filter((entry): entry is ProxyNode => entry !== null);

  return {
    name: pickString(raw, ['name', 'Name'], name),
    type: pickString(raw, ['type', 'Type'], 'Proxy'),
    vehicleType: pickString(raw, ['vehicleType', 'VehicleType', 'vehicle_type'], 'HTTP'),
    proxies: members,
    updatedAt: pickString(raw, ['updatedAt', 'UpdatedAt', 'updated_at'], isoNow()),
    subscriptionInfo: normalizeSubscriptionInfo(raw),
  };
}

/**
 * Normalize `mihomo_get_proxy_providers` into `ProxyProvidersPayload`.
 *
 * Accepts `{ providers: {...} }`, `{ Providers: {...} }`, an array of provider
 * objects, or a flat `{ name: provider }` map. Always returns a `providers`
 * record, and always a lower-case `subscriptionInfo`.
 */
export function normalizeProxyProviders(raw: unknown): ProxyProvidersPayload {
  const container = isRecord(raw) ? raw : {};
  const nested =
    container.providers ?? container.Providers ?? container['proxy-providers'] ?? container.proxies;

  const providers: Record<string, ProxyProvider> = {};

  const absorb = (entries: LooseObject): void => {
    for (const [key, value] of Object.entries(entries)) {
      const entry = normalizeProviderEntry(key, value);
      if (!entry) continue;
      // A flat map may also carry sibling keys (`msg`, `revision`); a real
      // provider always has a member list or a vehicle type.
      const looksLikeProvider = isRecord(value) && ('proxies' in value || 'Proxies' in value || 'vehicleType' in value || 'VehicleType' in value);
      if (!looksLikeProvider && nested === undefined) continue;
      providers[entry.name || key] = entry;
    }
  };

  if (Array.isArray(nested)) {
    for (const item of nested) {
      if (!isRecord(item)) continue;
      const entry = normalizeProviderEntry(pickString(item, ['name', 'Name']), item);
      if (entry) providers[entry.name] = entry;
    }
  } else if (isRecord(nested)) {
    absorb(nested);
  } else {
    absorb(container);
  }

  return { providers };
}

export function mihomoGetProxyProviders(): Promise<ProxyProvidersPayload> {
  return bridge<unknown>('mihomo_get_proxy_providers', {}, async () => {
    await sleep(180);
    return { providers: clone(state.proxyProviders) };
  }).then((raw) => normalizeProxyProviders(raw));
}

/** `PUT /providers/proxies/{name}` — re-fetch the provider's subscription. */
export function mihomoUpdateProxyProvider(name: string): Promise<boolean> {
  return bridge('mihomo_update_proxy_provider', { name }, async () => {
    await sleep(760);
    const provider = state.proxyProviders[name];
    if (!provider) return false;
    provider.updatedAt = isoNow();
    // A re-fetch refreshes every node's latency history.
    provider.proxies = provider.proxies.map((node) => {
      const delay = 30 + Math.round(Math.random() * 240);
      return {
        ...node,
        delay,
        alive: true,
        history: [...(node.history ?? []), { time: isoNow(), delay }].slice(-20),
      };
    });
    return true;
  });
}

/** `GET /providers/proxies/{name}/healthcheck` — re-probe every member. */
export function mihomoHealthcheckProxyProvider(name: string): Promise<boolean> {
  return bridge('mihomo_healthcheck_proxy_provider', { name }, async () => {
    await sleep(520);
    const provider = state.proxyProviders[name];
    if (!provider) return false;
    provider.proxies = provider.proxies.map((node) => ({
      ...node,
      delay: 25 + Math.round(Math.random() * 260),
      alive: Math.random() > 0.08,
    }));
    return true;
  });
}

export function mihomoGetRuleProviders(): Promise<RuleProvidersPayload> {
  return bridge('mihomo_get_rule_providers', {}, async () => {
    await sleep(170);
    return { providers: clone(state.ruleProviders) };
  });
}

/** `PUT /providers/rules/{name}` — re-fetch one rule set. */
export function mihomoUpdateRuleProvider(name: string): Promise<boolean> {
  return bridge('mihomo_update_rule_provider', { name }, async () => {
    await sleep(640);
    const provider = state.ruleProviders[name];
    if (!provider) return false;
    provider.updatedAt = isoNow();
    provider.ruleCount = Math.max(
      1,
      provider.ruleCount + Math.round((Math.random() - 0.5) * 200),
    );
    return true;
  });
}

/** `POST /cache/fakeip/flush` — drop every cached fake-IP binding. */
export function mihomoFlushFakeIp(): Promise<boolean> {
  return bridge('mihomo_flush_fake_ip', {}, async () => {
    await sleep(240);
    return true;
  });
}

/** `POST /configs/geo` — refresh `geoip.metadb` / `geosite.dat`. */
export function mihomoUpdateGeo(): Promise<boolean> {
  return bridge('mihomo_update_geo', {}, async () => {
    await sleep(1400);
    state.geoUpdatedAt = isoNow();
    return true;
  });
}

/** `GET /memory` — the core's Go runtime memory picture (bytes). */
export function mihomoGetMemory(): Promise<MemorySnapshot> {
  return bridge('mihomo_get_memory', {}, async () => {
    await sleep(60);
    return mockMemory();
  });
}

/* ------------------------------------------------------------------------- *
 * Toolbox: IP info, connectivity matrix, geo data timestamp
 * ------------------------------------------------------------------------- */

/**
 * Look up our egress IP + geo data.
 * @param viaProxy true => query through the local mixed inbound (proxy egress),
 *                 false => direct connection.
 */
export function checkIpInfo(viaProxy: boolean): Promise<IpInfoResult> {
  return bridge('check_ip_info', { viaProxy }, async () => {
    await sleep(520);
    if (!state.coreRunning && viaProxy) {
      return {
        ip: '',
        country: '',
        region: '',
        city: '',
        isp: '',
        latencyMs: 0,
        viaProxy,
        error: '内核未运行，无法通过代理检测出口 IP',
      };
    }
    return mockIpInfo(viaProxy);
  });
}

/** Probe the classic connectivity matrix (Google / GitHub / ... ) concurrently. */
export function checkConnectivity(): Promise<ConnectivityTargetResult[]> {
  return bridge('check_connectivity', {}, async () => {
    await sleep(1800);
    return mockConnectivity();
  });
}

/* ------------------------------------------------------------------------- *
 * Core manager
 * ------------------------------------------------------------------------- */

/** Compare the bundled Mihomo binary against the latest GitHub release. */
export function checkCoreLatestRelease(): Promise<CoreReleaseInfo> {
  return bridge('check_core_latest_release', {}, async () => {
    await sleep(900);
    return mockCoreRelease(mockCoreStatus().version);
  });
}

/** Download + install the latest Mihomo core for this platform. */
export function downloadMihomoCore(): Promise<boolean> {
  return bridge('download_mihomo_core', {}, async () => {
    await sleep(2400);
    return true;
  });
}

/**
 * Open the app data directory (`profiles/`, `cores/`, `logs/`) in the OS file
 * manager. Returns the resolved path so the UI can show it.
 */
export function openDataDir(): Promise<string> {
  return bridge('open_data_dir', {}, async () => {
    await sleep(200);
    return MOCK_DATA_DIR;
  });
}

/**
 * Run `CheckNetIsolation LoopbackExempt` for every UWP package, so UWP apps can
 * reach the local mixed port through TUN. Windows-only; a no-op elsewhere.
 */
export function runUwpLoopbackExempt(): Promise<string> {
  return bridge('run_uwp_loopback_exempt', {}, async () => {
    await sleep(1100);
    return [
      'CheckNetIsolation LoopbackExempt -a -n=Microsoft.WindowsStore_8wekyb3d8bbwe',
      'CheckNetIsolation LoopbackExempt -a -n=Microsoft.XboxApp_8wekyb3d8bbwe',
      'CheckNetIsolation LoopbackExempt -a -n=Microsoft.ZuneMusic_8wekyb3d8bbwe',
      '已豁免 3 个 UWP 应用（mock preview）',
    ].join('\n');
  });
}

/* ------------------------------------------------------------------------- *
 * Elevation
 * ------------------------------------------------------------------------- */

/**
 * Is this process elevated enough for TUN?
 *
 * Windows needs an Administrator token to create the adapter, Linux needs root,
 * and Android always answers `true` (the OS grants `VpnService`). The answer gates
 * "TUN on" and drives the amber relaunch banner in Dashboard/Settings.
 *
 * The mock reports `true` so the browser preview never shows an unbounded banner.
 */
export function isElevated(): Promise<boolean> {
  if (getAndroidBridge()) {
    // `VpnService` is granted by the OS, so Android is never "not elevated".
    return Promise.resolve(true);
  }
  return bridge('is_elevated', {}, async () => true);
}

/**
 * Relaunch through the native Windows UAC prompt (`Start-Process -Verb RunAs`).
 *
 * `true` means the elevated copy started: the caller must stop the core and let
 * this instance exit, because two copies cannot share the mixed port. A declined
 * consent dialog rejects instead.
 */
export function relaunchAsAdmin(): Promise<boolean> {
  return bridge('relaunch_as_admin', {}, async () => true);
}

/* ------------------------------------------------------------------------- *
 * Backup & WebDAV
 * ------------------------------------------------------------------------- */

/** Serialise settings + app rules + user rules + DNS into one JSON document. */
export function exportBackupJson(): Promise<string> {
  return bridge('export_backup_json', {}, async () => {
    await sleep(320);
    const payload = buildBackup();
    state.lastBackupAt = payload.summary.exportedAt;
    return JSON.stringify(payload, null, 2);
  });
}

/**
 * Restore a backup produced by {@link exportBackupJson}.
 * The WebDAV password is never part of the export.
 */
export function importBackupJson(json: string): Promise<BackupSummary> {
  return bridge('import_backup_json', { json }, async () => {
    await sleep(420);

    let payload: Partial<BackupPayload>;
    try {
      payload = JSON.parse(json) as Partial<BackupPayload>;
    } catch {
      throw new Error('备份文件不是合法的 JSON');
    }

    if (payload.settings) state.settings = clone(payload.settings);
    if (payload.appProxy) state.appProxy = clone(payload.appProxy);
    if (payload.userRules) state.userRules = clone(payload.userRules);
    if (payload.dnsConfig) state.dnsConfig = clone(payload.dnsConfig);

    return {
      exportedAt: payload.summary?.exportedAt ?? isoNow(),
      profileCount: state.profiles.length,
      appRuleCount: state.appProxy.rules.length,
      userRuleCount: state.userRules.length,
    };
  });
}

export function getWebDavConfig(): Promise<WebDavConfig> {
  return bridge('get_webdav_config', {}, async () => {
    await sleep(MOCK_LATENCY_MS);
    return clone(state.webdav);
  });
}

export function saveWebDavConfig(config: WebDavConfig): Promise<WebDavConfig> {
  return bridge('save_webdav_config', { config }, async () => {
    await sleep(200);
    state.webdav = clone(config);
    return clone(state.webdav);
  });
}

/** `PUT` the backup document to the configured WebDAV collection. */
export function webdavBackupNow(): Promise<BackupSummary> {
  return bridge('webdav_backup_now', {}, async () => {
    await sleep(1500);
    if (!state.webdav.enabled || !state.webdav.url.trim()) {
      throw new Error('WebDAV 未启用或未填写地址');
    }
    const summary = buildBackup().summary;
    state.lastBackupAt = summary.exportedAt;
    return summary;
  });
}

/** `GET` the remote backup document and apply it. */
export function webdavRestoreNow(): Promise<BackupSummary> {
  return bridge('webdav_restore_now', {}, async () => {
    await sleep(1700);
    if (!state.webdav.enabled || !state.webdav.url.trim()) {
      throw new Error('WebDAV 未启用或未填写地址');
    }
    if (!state.lastBackupAt) {
      throw new Error('远端不存在备份文件，请先执行一次备份');
    }
    return {
      exportedAt: state.lastBackupAt,
      profileCount: state.profiles.length,
      appRuleCount: state.appProxy.rules.length,
      userRuleCount: state.userRules.length,
    };
  });
}

/* ------------------------------------------------------------------------- *
 * Grouped surface
 * ------------------------------------------------------------------------- */

/**
 * Convenience namespace — `import { tauriApi } from '@/services/tauriApi'`.
 * Prefer named imports in hot paths so bundlers can tree-shake.
 */
export const tauriApi = {
  isTauriRuntime,
  isMockMode,
  computeInjectedRules,
  getAndroidBridge,

  getCoreStatus,
  startCore,
  stopCore,
  restartCore,
  prepareAndroidVpnLaunch,
  getCoreLogs,

  getSettings,
  updateSettings,
  setSystemProxy,
  setProxyMode,

  getAppProxyConfig,
  saveAppProxyConfig,
  previewInjectedRules,
  listDiscoveredApps,
  pickExecutableFile,

  listProfiles,
  importProfileUrl,
  importProfileYaml,
  activateProfile,
  deleteProfile,
  updateProfile,
  updateAllProfiles,
  getProfileContent,
  saveProfileContent,
  getRuntimeConfigYaml,
  getGlobalOverrideYaml,
  saveGlobalOverrideYaml,

  getUserRules,
  saveUserRules,
  getDnsConfig,
  saveDnsConfig,

  mihomoGetProxies,
  mihomoSelectProxy,
  mihomoTestDelay,
  mihomoGetRules,
  mihomoGetConnections,
  mihomoCloseConnection,
  mihomoCloseAllConnections,
  mihomoGetTrafficSnapshot,

  mihomoGetProxyProviders,
  mihomoUpdateProxyProvider,
  mihomoHealthcheckProxyProvider,
  mihomoGetRuleProviders,
  mihomoUpdateRuleProvider,
  mihomoFlushFakeIp,
  mihomoUpdateGeo,
  mihomoGetMemory,

  checkIpInfo,
  checkConnectivity,
  checkCoreLatestRelease,
  downloadMihomoCore,
  openDataDir,
  runUwpLoopbackExempt,

  isElevated,
  relaunchAsAdmin,

  exportBackupJson,
  importBackupJson,
  getWebDavConfig,
  saveWebDavConfig,
  webdavBackupNow,
  webdavRestoreNow,
} as const;

export default tauriApi;
