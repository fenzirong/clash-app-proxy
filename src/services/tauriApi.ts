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
  AppProxyConfig,
  AppSettings,
  ClashConnection,
  ClashRule,
  ConnectionsPayload,
  CoreStatus,
  DiscoveredApp,
  MihomoProxiesPayload,
  ProfileItem,
  ProxyEntry,
  ProxyGroup,
  ProxyMode,
  ProxyNode,
  TrafficSnapshot,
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
 * @returns rule lines in match order (highest priority first).
 */
export function computeInjectedRules(config: AppProxyConfig): string[] {
  if (!config.enabled) return [];

  const fallbackGroup = config.defaultProxyGroup?.trim() || 'PROXY';
  const lines: string[] = [];
  const seen = new Set<string>();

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
    if (seen.has(line)) continue;
    seen.add(line);
    lines.push(line);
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
    },
    {
      id: 'profile-local',
      name: '本地规则集',
      filePath: 'C:\\Users\\Public\\AppData\\Roaming\\clash-app-proxy\\profiles\\profile-local.yaml',
      updatedAt: '2026-11-28T03:05:00.000Z',
      nodeCount: 6,
      ruleCount: 57,
      active: false,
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

  const tunInclude =
    appProxy.enabled && appProxy.applyToTun && s.tunEnabled && appProxy.mode === 'whitelist'
      ? appProxy.rules
          .filter((rule) => rule.enabled && rule.action !== 'direct')
          .map((rule) => rule.processName)
      : [];

  const tunExclude =
    appProxy.enabled && appProxy.applyToTun && s.tunEnabled && appProxy.mode === 'blacklist'
      ? appProxy.rules.filter((rule) => rule.enabled).map((rule) => rule.processName)
      : [];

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
    `  include-process:${listBlock(tunInclude)}`,
    `  exclude-process:${listBlock(tunExclude)}`,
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
  return bridge('get_core_status', {}, async () => {
    await sleep(MOCK_LATENCY_MS);
    return mockCoreStatus();
  });
}

export function startCore(): Promise<CoreStatus> {
  return bridge('start_core', {}, async () => {
    await sleep(420);
    state.coreRunning = true;
    state.coreStartedAt = Date.now();
    return mockCoreStatus();
  });
}

export function stopCore(): Promise<CoreStatus> {
  return bridge('stop_core', {}, async () => {
    await sleep(320);
    state.coreRunning = false;
    state.coreStartedAt = null;
    return mockCoreStatus();
  });
}

export function restartCore(): Promise<CoreStatus> {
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

export function importProfileUrl(name: string, url: string): Promise<ProfileItem> {
  return bridge('import_profile_url', { name, url }, async () => {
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

export function mihomoGetRules(): Promise<ClashRule[]> {
  return bridge('mihomo_get_rules', {}, async () => {
    await sleep(MOCK_LATENCY_MS);
    return clone(state.rules);
  });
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

  getCoreStatus,
  startCore,
  stopCore,
  restartCore,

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
  getProfileContent,
  saveProfileContent,
  getRuntimeConfigYaml,

  mihomoGetProxies,
  mihomoSelectProxy,
  mihomoTestDelay,
  mihomoGetRules,
  mihomoGetConnections,
  mihomoCloseConnection,
  mihomoCloseAllConnections,
  mihomoGetTrafficSnapshot,
} as const;

export default tauriApi;
