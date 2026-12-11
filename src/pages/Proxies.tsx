/**
 * Proxies — 代理节点 / 代理集合 (proxy providers).
 *
 * Clash Verge Rev parity: the page is split into two sub-tabs so the node grid
 * stays uncluttered while subscription-level operations (provider refresh &
 * healthcheck) live next to it instead of in a settings sub-page.
 *
 * Every IPC call goes through `tauriApi` (never `invoke` directly) and every
 * mutation dispatches `clash-state-changed` so the shell store refreshes.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  AlertCircle,
  Boxes,
  Check,
  Clock,
  EyeOff,
  Gauge,
  HeartPulse,
  Layers,
  Loader2,
  RefreshCw,
  Search,
  ServerCrash,
  Zap,
} from 'lucide-react';

import { tauriApi } from '../services/tauriApi';
import type { AppSettings, ProxyEntry, ProxyGroup, ProxyNode, ProxyProvider } from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Constants
 * ------------------------------------------------------------------------- */

const DEFAULT_DELAY_URL = 'https://www.gstatic.com/generate_204';

type TabId = 'nodes' | 'providers';

const TABS: Array<{ id: TabId; label: string }> = [
  { id: 'nodes', label: '代理节点' },
  { id: 'providers', label: '代理集合' },
];

type SortMode = 'default' | 'latency' | 'name';

const SORTS: Array<{ id: SortMode; label: string }> = [
  { id: 'default', label: '默认' },
  { id: 'latency', label: '延迟' },
  { id: 'name', label: '名称' },
];

type ProtocolFilter = 'all' | 'ss' | 'vmess' | 'vless' | 'trojan' | 'hysteria2' | 'wireguard';

const PROTOCOL_FILTERS: Array<{ id: ProtocolFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'ss', label: 'SS' },
  { id: 'vmess', label: 'VMess' },
  { id: 'vless', label: 'VLESS' },
  { id: 'trojan', label: 'Trojan' },
  { id: 'hysteria2', label: 'Hysteria2' },
  { id: 'wireguard', label: 'WireGuard' },
];

/** Mihomo reports `Vmess` / `Vless`; the UI shows the conventional casing. */
const PROTOCOL_LABELS: Record<string, string> = {
  shadowsocks: 'Shadowsocks',
  ss: 'Shadowsocks',
  ssr: 'ShadowsocksR',
  vmess: 'VMess',
  vless: 'VLESS',
  trojan: 'Trojan',
  hysteria: 'Hysteria',
  hysteria2: 'Hysteria2',
  tuic: 'TUIC',
  wireguard: 'WireGuard',
  snell: 'Snell',
  socks5: 'SOCKS5',
  http: 'HTTP',
  direct: 'DIRECT',
  reject: 'REJECT',
  selector: 'Selector',
  urltest: 'URLTest',
  fallback: 'Fallback',
  loadbalance: 'LoadBalance',
  relay: 'Relay',
};

/* ------------------------------------------------------------------------- *
 * Local helpers
 * ------------------------------------------------------------------------- */

function protocolLabel(type: string | undefined): string {
  if (!type) return 'Node';
  return PROTOCOL_LABELS[type.toLowerCase().replace(/[-_\s]/g, '')] ?? type;
}

function matchesProtocol(type: string | undefined, filter: ProtocolFilter): boolean {
  if (filter === 'all') return true;
  const value = (type ?? '').toLowerCase().replace(/[-_\s]/g, '');
  if (filter === 'ss') return value === 'shadowsocks' || value === 'ss';
  return value === filter;
}

function errorText(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === 'string') return err;
  return '操作失败，请确认 Mihomo 内核正在运行';
}

function isGroup(entry: ProxyEntry): entry is ProxyGroup {
  return Array.isArray((entry as ProxyGroup).all);
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  const exponent = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  const value = bytes / 1024 ** exponent;
  return `${value >= 100 || exponent === 0 ? Math.round(value) : value.toFixed(1)} ${units[exponent]}`;
}

function formatWhen(iso: string): string {
  const stamp = Date.parse(iso);
  if (Number.isNaN(stamp)) return iso || '—';
  const minutes = Math.round((Date.now() - stamp) / 60_000);
  if (minutes < 1) return '刚刚';
  if (minutes < 60) return `${minutes} 分钟前`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours} 小时前`;
  const days = Math.round(hours / 24);
  if (days < 30) return `${days} 天前`;
  return new Date(stamp).toLocaleDateString('zh-CN');
}

function vehicleLabel(vehicleType: string | undefined): string {
  switch ((vehicleType ?? '').toLowerCase()) {
    case 'http':
      return 'HTTP 订阅';
    case 'file':
      return '本地文件';
    case 'inline':
      return '内联';
    default:
      return vehicleType || '未知来源';
  }
}

interface Tone {
  label: string;
  text: string;
  bg: string;
  ring: string;
}

/** <150ms emerald · <350ms amber · everything else (and 0) rose. */
function delayTone(delay: number | undefined): Tone {
  if (!delay || delay <= 0) {
    return {
      label: '超时',
      text: 'text-rose-600 dark:text-rose-400',
      bg: 'bg-rose-500/10',
      ring: 'ring-rose-500/20',
    };
  }
  if (delay < 150) {
    return {
      label: `${delay} ms`,
      text: 'text-emerald-600 dark:text-emerald-400',
      bg: 'bg-emerald-500/10',
      ring: 'ring-emerald-500/20',
    };
  }
  if (delay < 350) {
    return {
      label: `${delay} ms`,
      text: 'text-amber-600 dark:text-amber-400',
      bg: 'bg-amber-500/10',
      ring: 'ring-amber-500/20',
    };
  }
  return {
    label: `${delay} ms`,
    text: 'text-rose-600 dark:text-rose-400',
    bg: 'bg-rose-500/10',
    ring: 'ring-rose-500/20',
  };
}

interface MemberView {
  name: string;
  isGroupMember: boolean;
  protocol: string;
  rawType: string;
  delay?: number;
  alive: boolean;
  server?: string;
  port?: number;
  selected: boolean;
}

interface ProviderTraffic {
  used: number;
  total: number;
  percent: number;
  upload: number;
  download: number;
  expire: number;
}

function providerTraffic(provider: ProxyProvider): ProviderTraffic | null {
  const info = provider.subscriptionInfo;
  if (!info) return null;
  const upload = info.upload ?? 0;
  const download = info.download ?? 0;
  const used = upload + download;
  const total = info.total ?? 0;
  return {
    used,
    total,
    percent: total > 0 ? Math.min(100, (used / total) * 100) : 0,
    upload,
    download,
    expire: info.expire ?? 0,
  };
}

/* ------------------------------------------------------------------------- *
 * Page
 * ------------------------------------------------------------------------- */

export default function Proxies() {
  const [tab, setTab] = useState<TabId>('nodes');

  /* ---- nodes ----------------------------------------------------------- */

  const [proxies, setProxies] = useState<Record<string, ProxyEntry> | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [activeGroup, setActiveGroup] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [sort, setSort] = useState<SortMode>('default');
  const [hideUnavailable, setHideUnavailable] = useState(false);
  const [protocol, setProtocol] = useState<ProtocolFilter>('all');
  const [probing, setProbing] = useState<Record<string, boolean>>({});
  const [testingAll, setTestingAll] = useState(false);
  const [selecting, setSelecting] = useState<string | null>(null);

  /* ---- delay test URL -------------------------------------------------- */

  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [delayUrl, setDelayUrl] = useState(DEFAULT_DELAY_URL);
  const [delayDraft, setDelayDraft] = useState(DEFAULT_DELAY_URL);
  const [delayOpen, setDelayOpen] = useState(false);

  /* ---- providers ------------------------------------------------------- */

  const [providers, setProviders] = useState<ProxyProvider[] | null>(null);
  const [providersLoading, setProvidersLoading] = useState(false);
  const [providerBusy, setProviderBusy] = useState<Record<string, 'update' | 'health'>>({});

  /* ---- toast ----------------------------------------------------------- */

  const [toast, setToast] = useState<{ text: string; tone: 'ok' | 'err' } | null>(null);
  const toastTimer = useRef<number | null>(null);

  const notify = useCallback((text: string, tone: 'ok' | 'err' = 'ok') => {
    setToast({ text, tone });
    if (toastTimer.current) window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(null), 3200);
  }, []);

  useEffect(
    () => () => {
      if (toastTimer.current) window.clearTimeout(toastTimer.current);
    },
    [],
  );

  /* ---- data ------------------------------------------------------------ */

  const load = useCallback(async (silent = false) => {
    if (!silent) setLoading(true);
    try {
      const payload = await tauriApi.mihomoGetProxies();
      setProxies(payload.proxies);
      setError(null);
      setActiveGroup((prev) => {
        const names = Object.values(payload.proxies)
          .filter(
            (entry): entry is ProxyGroup =>
              isGroup(entry) &&
              entry.all.length > 0 &&
              !/^(direct|reject)$/i.test(String(entry.type)),
          )
          .map((entry) => entry.name);
        if (prev && names.includes(prev)) return prev;
        const preferred = names.find((name) => /^(proxy|global|节点选择)$/i.test(name));
        return preferred ?? names[0] ?? null;
      });
    } catch (err) {
      setError(errorText(err));
    } finally {
      if (!silent) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  // Pre-fill the inline 测速 URL from persisted settings.
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const stored = await tauriApi.getSettings();
        if (cancelled) return;
        const url = stored.delayTestUrl?.trim() || DEFAULT_DELAY_URL;
        setSettings(stored);
        setDelayUrl(url);
        setDelayDraft(url);
      } catch {
        // Settings are optional on this screen; keep the Clash default URL.
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  const loadProviders = useCallback(async (silent = false) => {
    if (!silent) setProvidersLoading(true);
    try {
      const payload = await tauriApi.mihomoGetProxyProviders();
      setProviders(Object.values(payload.providers ?? {}));
      setError(null);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setProvidersLoading(false);
    }
  }, []);

  useEffect(() => {
    if (tab !== 'providers') return;
    void loadProviders(providers !== null);
    // Keyed on the tab only: switching back silently refreshes the list.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab]);

  /* Cross-page changes (profile switch, AppProxy edits, tray actions) rebuild
     the controller's proxy tree — reload so this list is never stale. */
  useEffect(() => {
    let timer: number | null = null;

    const handler = () => {
      if (timer) window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        timer = null;
        void load(true);
        if (tab === 'providers') void loadProviders(true);
      }, 250);
    };

    window.addEventListener('clash-state-changed', handler);
    return () => {
      window.removeEventListener('clash-state-changed', handler);
      if (timer) window.clearTimeout(timer);
    };
  }, [load, loadProviders, tab]);

  const groups = useMemo<ProxyGroup[]>(() => {
    if (!proxies) return [];
    return Object.values(proxies).filter(
      (entry): entry is ProxyGroup =>
        isGroup(entry) && entry.all.length > 0 && !/^(direct|reject)$/i.test(String(entry.type)),
    );
  }, [proxies]);

  const group = useMemo<ProxyGroup | null>(
    () => groups.find((item) => item.name === activeGroup) ?? groups[0] ?? null,
    [groups, activeGroup],
  );

  const members = useMemo<MemberView[]>(() => {
    if (!group || !proxies) return [];
    return group.all.map((name) => {
      const entry = proxies[name];
      const nested = entry ? isGroup(entry) : false;
      const node = entry && !nested ? (entry as ProxyNode) : null;
      return {
        name,
        isGroupMember: nested,
        protocol: protocolLabel(entry?.type),
        rawType: entry?.type ?? '',
        delay: entry?.delay,
        alive: entry?.alive ?? true,
        server: node?.server,
        port: node?.port,
        selected: group.now === name,
      };
    });
  }, [group, proxies]);

  const visible = useMemo(() => {
    const needle = query.trim().toLowerCase();
    let list = members.filter(
      (member) =>
        !needle ||
        member.name.toLowerCase().includes(needle) ||
        member.protocol.toLowerCase().includes(needle) ||
        member.rawType.toLowerCase().includes(needle),
    );
    if (protocol !== 'all') {
      list = list.filter(
        (member) => member.isGroupMember || matchesProtocol(member.rawType, protocol),
      );
    }
    if (hideUnavailable) {
      list = list.filter((member) => member.isGroupMember || member.alive);
    }
    if (sort === 'latency') {
      return [...list].sort((a, b) => {
        const left = a.delay && a.delay > 0 ? a.delay : Number.MAX_SAFE_INTEGER;
        const right = b.delay && b.delay > 0 ? b.delay : Number.MAX_SAFE_INTEGER;
        return left - right;
      });
    }
    if (sort === 'name') {
      return [...list].sort((a, b) => a.name.localeCompare(b.name, 'zh-Hans-CN'));
    }
    return list;
  }, [hideUnavailable, members, protocol, query, sort]);

  const unavailableCount = useMemo(
    () => members.filter((member) => !member.isGroupMember && !member.alive).length,
    [members],
  );

  const delayTimeoutMs =
    settings && settings.delayTestTimeoutMs > 0 ? settings.delayTestTimeoutMs : 5000;

  /* ---- mutations ------------------------------------------------------- */

  const probe = useCallback(
    async (name: string) => {
      setProbing((prev) => ({ ...prev, [name]: true }));
      try {
        const delay = await tauriApi.mihomoTestDelay(
          name,
          delayUrl.trim() || undefined,
          delayTimeoutMs,
        );
        setProxies((prev) => {
          if (!prev) return prev;
          const entry = prev[name];
          if (!entry) return prev;
          return { ...prev, [name]: { ...entry, delay, alive: delay > 0 } as ProxyEntry };
        });
      } catch {
        setProxies((prev) => {
          if (!prev) return prev;
          const entry = prev[name];
          if (!entry) return prev;
          return { ...prev, [name]: { ...entry, delay: 0, alive: false } as ProxyEntry };
        });
      } finally {
        setProbing((prev) => {
          const next = { ...prev };
          delete next[name];
          return next;
        });
      }
    },
    [delayTimeoutMs, delayUrl],
  );

  const testAll = useCallback(async () => {
    if (!group) return;
    const names = group.all.filter((name) => proxies?.[name]);
    if (names.length === 0) return;
    setTestingAll(true);
    try {
      const queue = [...names];
      const worker = async (): Promise<void> => {
        for (;;) {
          const name = queue.shift();
          if (!name) return;
          await probe(name);
        }
      };
      await Promise.all(Array.from({ length: Math.min(5, names.length) }, () => worker()));
      window.dispatchEvent(new Event('clash-state-changed'));
    } finally {
      setTestingAll(false);
    }
  }, [group, probe, proxies]);

  const selectMember = useCallback(
    async (name: string) => {
      if (!group) return;
      setSelecting(name);
      try {
        const ok = await tauriApi.mihomoSelectProxy(group.name, name);
        if (!ok) throw new Error(`「${group.name}」不接受节点 ${name}`);
        setProxies((prev) => {
          if (!prev) return prev;
          const entry = prev[group.name];
          if (!entry) return prev;
          return { ...prev, [group.name]: { ...entry, now: name } as ProxyEntry };
        });
        setError(null);
        window.dispatchEvent(new Event('clash-state-changed'));
      } catch (err) {
        setError(errorText(err));
      } finally {
        setSelecting(null);
      }
    },
    [group],
  );

  const applyDelayUrl = useCallback(async () => {
    const next = delayDraft.trim() || DEFAULT_DELAY_URL;
    setDelayUrl(next);
    setDelayDraft(next);
    setDelayOpen(false);

    // Re-read before writing: the Settings page may have saved other fields
    // since this tab mounted, and spreading a stale snapshot would silently
    // roll those changes back.
    let latest = settings;
    try {
      latest = await tauriApi.getSettings();
    } catch {
      // Fall back to the snapshot already in memory.
    }

    if (!latest) {
      notify('测速 URL 已更新（本次会话内生效）');
      return;
    }

    try {
      const saved = await tauriApi.updateSettings({ ...latest, delayTestUrl: next });
      setSettings(saved);
      window.dispatchEvent(new Event('clash-state-changed'));
      notify('测速 URL 已保存');
    } catch (err) {
      notify(errorText(err), 'err');
    }
  }, [delayDraft, notify, settings]);

  const runProvider = useCallback(
    async (provider: ProxyProvider, action: 'update' | 'health'): Promise<void> => {
      setProviderBusy((prev) => ({ ...prev, [provider.name]: action }));
      try {
        const ok =
          action === 'update'
            ? await tauriApi.mihomoUpdateProxyProvider(provider.name)
            : await tauriApi.mihomoHealthcheckProxyProvider(provider.name);
        if (!ok) throw new Error(`集合「${provider.name}」未响应`);
        await loadProviders(true);
        window.dispatchEvent(new Event('clash-state-changed'));
        notify(
          action === 'update'
            ? `已更新集合「${provider.name}」`
            : `已完成「${provider.name}」健康检查`,
        );
      } catch (err) {
        notify(errorText(err), 'err');
      } finally {
        setProviderBusy((prev) => {
          const next = { ...prev };
          delete next[provider.name];
          return next;
        });
      }
    },
    [loadProviders, notify],
  );

  /* ---- render ---------------------------------------------------------- */

  const pendingCount = Object.keys(probing).length;
  const refreshing = tab === 'nodes' ? loading : providersLoading;

  return (
    <div className="scroll-area h-full">
      <div className="mx-auto w-full max-w-[1440px] px-4 py-4 sm:px-6 sm:py-5">
        {/* header */}
        <div className="flex flex-wrap items-start gap-3">
          <div className="mr-auto min-w-0">
            <h1 className="text-lg leading-tight">代理</h1>
            <p className="mt-0.5 text-xs text-muted-foreground">
              {tab === 'nodes'
                ? group
                  ? `${group.name} · ${protocolLabel(String(group.type))} · ${members.length} 个节点${
                      group.now ? ` · 当前 ${group.now}` : ''
                    }`
                  : loading
                    ? '正在读取代理组…'
                    : '没有可用的代理组'
                : providers
                  ? `${providers.length} 个代理集合 · ${providers.reduce(
                      (total, item) => total + (item.proxies?.length ?? 0),
                      0,
                    )} 个节点`
                  : '正在读取代理集合…'}
            </p>
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => (tab === 'nodes' ? void load() : void loadProviders())}
              disabled={refreshing}
            >
              <RefreshCw
                className={refreshing ? 'size-4 animate-spin' : 'size-4'}
                strokeWidth={1.9}
              />
              刷新
            </button>
            {tab === 'nodes' && (
              <button
                type="button"
                className="btn btn-primary"
                onClick={() => void testAll()}
                disabled={testingAll || !group || members.length === 0}
              >
                {testingAll ? (
                  <Loader2 className="size-4 animate-spin" strokeWidth={1.9} />
                ) : (
                  <Zap className="size-4" strokeWidth={1.9} />
                )}
                {testingAll ? `测速中 ${pendingCount}` : '测速全部'}
              </button>
            )}
          </div>
        </div>

        {/* sub-tab switcher */}
        <div className="mt-3 flex flex-wrap items-center gap-2">
          <div className="flex items-center gap-0.5 rounded-md bg-secondary p-0.5">
            {TABS.map((item) => {
              const active = tab === item.id;
              return (
                <button
                  key={item.id}
                  type="button"
                  onClick={() => setTab(item.id)}
                  aria-pressed={active}
                  className={[
                    'inline-flex items-center gap-1.5 rounded-[6px] px-3 py-1 text-xs font-medium transition',
                    active
                      ? 'bg-card text-foreground shadow-sm'
                      : 'text-muted-foreground hover:text-foreground',
                  ].join(' ')}
                >
                  {item.id === 'nodes' ? (
                    <Layers className="size-3.5" strokeWidth={2.1} />
                  ) : (
                    <Boxes className="size-3.5" strokeWidth={2.1} />
                  )}
                  {item.label}
                </button>
              );
            })}
          </div>
          {tab === 'nodes' && group?.testUrl && (
            <span className="hidden text-[11px] text-muted-foreground md:inline">
              策略组测速地址：<span className="font-mono">{group.testUrl}</span>
            </span>
          )}
        </div>

        {/* error */}
        {error && (
          <div className="mt-3 flex items-start gap-2 rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-600 dark:text-rose-400">
            <AlertCircle className="mt-0.5 size-3.5 shrink-0" strokeWidth={2} />
            <span className="min-w-0 break-words">{error}</span>
            <button
              type="button"
              className="ml-auto shrink-0 text-[11px] underline-offset-2 hover:underline"
              onClick={() => setError(null)}
            >
              忽略
            </button>
          </div>
        )}

        {tab === 'nodes' ? (
          <>
            {/* group tabs */}
            {groups.length > 0 && (
              <div className="scroll-area-thin -mx-1 mt-3 flex gap-2 overflow-x-auto px-1 pb-1">
                {groups.map((item) => {
                  const active = item.name === group?.name;
                  const tone = delayTone(item.delay);
                  return (
                    <button
                      key={item.name}
                      type="button"
                      onClick={() => setActiveGroup(item.name)}
                      className={[
                        'flex shrink-0 items-center gap-2 rounded-md border px-3 py-1.5 text-xs transition',
                        active
                          ? 'border-primary/60 bg-primary/10 text-primary'
                          : 'border-border bg-card text-foreground hover:bg-card-hover',
                      ].join(' ')}
                    >
                      <span className="font-medium">{item.name}</span>
                      <span className={active ? 'text-primary/70' : 'text-muted-foreground'}>
                        {protocolLabel(String(item.type))}
                      </span>
                      {typeof item.delay === 'number' && item.delay > 0 ? (
                        <span className={['font-mono', tone.text].join(' ')}>{item.delay}ms</span>
                      ) : null}
                    </button>
                  );
                })}
              </div>
            )}

            {/* toolbar */}
            <div className="mt-3 flex flex-wrap items-center gap-2">
              <label className="relative min-w-[180px] flex-1 sm:max-w-xs">
                <Search
                  className="pointer-events-none absolute left-2.5 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
                  strokeWidth={1.9}
                />
                <input
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                  placeholder="搜索节点名称或协议…"
                  className="input pl-8"
                  spellCheck={false}
                />
              </label>

              <div className="flex items-center gap-0.5 rounded-md bg-secondary p-0.5">
                {SORTS.map((option) => (
                  <button
                    key={option.id}
                    type="button"
                    onClick={() => setSort(option.id)}
                    className={[
                      'rounded-[6px] px-2.5 py-1 text-xs transition',
                      sort === option.id
                        ? 'bg-card text-foreground shadow-sm'
                        : 'text-muted-foreground hover:text-foreground',
                    ].join(' ')}
                  >
                    {option.label}
                  </button>
                ))}
              </div>

              {/* 隐藏不可用节点 */}
              <button
                type="button"
                onClick={() => setHideUnavailable((prev) => !prev)}
                aria-pressed={hideUnavailable}
                title={
                  unavailableCount > 0
                    ? `${unavailableCount} 个节点当前不可用`
                    : '按最近一次探测结果过滤'
                }
                className={[
                  'inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1 text-xs transition',
                  hideUnavailable
                    ? 'border-primary/60 bg-primary/10 text-primary'
                    : 'border-border bg-card text-muted-foreground hover:text-foreground',
                ].join(' ')}
              >
                <EyeOff className="size-3.5" strokeWidth={2.1} />
                隐藏不可用节点
                {unavailableCount > 0 && (
                  <span
                    className={[
                      'rounded-full px-1.5 font-mono text-[10px]',
                      hideUnavailable ? 'bg-primary/15' : 'bg-secondary',
                    ].join(' ')}
                  >
                    {unavailableCount}
                  </span>
                )}
              </button>

              {/* 测速 URL 内联弹层 */}
              <div className="relative">
                <button
                  type="button"
                  onClick={() => {
                    setDelayDraft(delayUrl);
                    setDelayOpen((prev) => !prev);
                  }}
                  aria-expanded={delayOpen}
                  title={delayUrl}
                  className={[
                    'inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1 text-xs transition',
                    delayOpen
                      ? 'border-primary/60 bg-primary/10 text-primary'
                      : 'border-border bg-card text-muted-foreground hover:text-foreground',
                  ].join(' ')}
                >
                  <Gauge className="size-3.5" strokeWidth={2.1} />
                  测速 URL
                </button>
                {delayOpen && (
                  <div className="card absolute right-0 top-full z-30 mt-1 w-[min(90vw,22rem)] animate-slide-up p-3">
                    <p className="text-xs font-medium">测速 URL</p>
                    <p className="mt-0.5 text-[11px] leading-relaxed text-muted-foreground">
                      节点测速会请求该地址，建议使用返回 204 的地址，例如
                      <span className="font-mono"> gstatic.com/generate_204</span>。
                    </p>
                    <input
                      className="input mt-2 font-mono text-[11px]"
                      value={delayDraft}
                      onChange={(event) => setDelayDraft(event.target.value)}
                      placeholder={DEFAULT_DELAY_URL}
                      spellCheck={false}
                      autoFocus
                    />
                    <div className="mt-2 flex items-center justify-end gap-2">
                      <button
                        type="button"
                        className="btn btn-ghost text-[11px]"
                        onClick={() => setDelayDraft(DEFAULT_DELAY_URL)}
                      >
                        恢复默认
                      </button>
                      <button
                        type="button"
                        className="btn btn-secondary text-[11px]"
                        onClick={() => setDelayOpen(false)}
                      >
                        取消
                      </button>
                      <button
                        type="button"
                        className="btn btn-primary text-[11px]"
                        onClick={() => void applyDelayUrl()}
                      >
                        保存
                      </button>
                    </div>
                  </div>
                )}
              </div>

              <span className="ml-auto text-xs text-muted-foreground">
                {visible.length} / {members.length} 个节点
              </span>
            </div>

            {/* protocol pills */}
            <div className="scroll-area-thin -mx-1 mt-2 flex items-center gap-1.5 overflow-x-auto px-1 pb-1">
              {PROTOCOL_FILTERS.map((option) => {
                const active = protocol === option.id;
                return (
                  <button
                    key={option.id}
                    type="button"
                    onClick={() => setProtocol(option.id)}
                    aria-pressed={active}
                    className={[
                      'shrink-0 rounded-full border px-2.5 py-0.5 text-[11px] transition',
                      active
                        ? 'border-primary/60 bg-primary/10 text-primary'
                        : 'border-border bg-card text-muted-foreground hover:text-foreground',
                    ].join(' ')}
                  >
                    {option.label}
                  </button>
                );
              })}
            </div>

            {/* node grid */}
            {loading && !proxies ? (
              <div className="mt-4 grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4">
                {Array.from({ length: 8 }, (_, index) => (
                  <div
                    key={index}
                    className="h-[86px] animate-pulse-soft rounded-md border border-border bg-card"
                  />
                ))}
              </div>
            ) : visible.length === 0 ? (
              <div className="mt-4 flex flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-border py-14 text-center">
                <ServerCrash className="size-7 text-muted-foreground" strokeWidth={1.6} />
                <p className="text-sm text-foreground">
                  {members.length === 0 ? '当前策略组没有节点' : '没有匹配的节点'}
                </p>
                <p className="max-w-sm px-4 text-xs text-muted-foreground">
                  {members.length === 0
                    ? '请先在「配置」页激活一个包含节点的订阅，然后刷新本页。'
                    : '试试清除筛选条件，或关闭「隐藏不可用节点」。'}
                </p>
              </div>
            ) : (
              <div className="mt-3 grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4">
                {visible.map((member) => {
                  const tone = delayTone(member.delay);
                  const busy = Boolean(probing[member.name]);
                  return (
                    <div
                      key={member.name}
                      role="button"
                      tabIndex={0}
                      aria-pressed={member.selected}
                      onClick={() => void selectMember(member.name)}
                      onKeyDown={(event) => {
                        if (event.key === 'Enter' || event.key === ' ') {
                          event.preventDefault();
                          void selectMember(member.name);
                        }
                      }}
                      className={[
                        'group relative flex cursor-pointer flex-col gap-2.5 rounded-md border p-3 text-left transition',
                        member.selected
                          ? 'border-primary/60 bg-primary/[0.07] shadow-glow'
                          : 'border-border bg-card hover:border-input hover:bg-card-hover',
                      ].join(' ')}
                    >
                      <div className="flex items-start gap-2">
                        <span
                          className={[
                            'mt-[3px] grid size-3.5 shrink-0 place-items-center rounded-full border transition',
                            member.selected
                              ? 'border-primary bg-primary text-primary-foreground'
                              : 'border-input text-transparent',
                          ].join(' ')}
                        >
                          <Check className="size-2.5" strokeWidth={3.2} />
                        </span>
                        <div className="min-w-0 flex-1">
                          <p className="truncate text-sm font-medium leading-snug" title={member.name}>
                            {member.name}
                          </p>
                          <p className="mt-0.5 truncate font-mono text-[11px] text-muted-foreground">
                            {member.server
                              ? `${member.server}${member.port ? `:${member.port}` : ''}`
                              : member.isGroupMember
                                ? '策略组'
                                : member.alive
                                  ? '内置策略'
                                  : '不可用'}
                          </p>
                        </div>
                        {selecting === member.name && (
                          <Loader2
                            className="size-3.5 shrink-0 animate-spin text-primary"
                            strokeWidth={2.2}
                          />
                        )}
                      </div>

                      <div className="flex items-center justify-between gap-2">
                        <span className="badge bg-secondary text-muted-foreground">
                          {member.protocol}
                        </span>
                        <button
                          type="button"
                          title="点击重新测速"
                          onClick={(event) => {
                            event.stopPropagation();
                            void probe(member.name);
                          }}
                          className={[
                            'badge ring-1 transition hover:brightness-110',
                            tone.bg,
                            tone.text,
                            tone.ring,
                          ].join(' ')}
                        >
                          {busy ? (
                            <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                          ) : (
                            <Activity className="size-3" strokeWidth={2.2} />
                          )}
                          {busy ? '测速…' : tone.label}
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </>
        ) : (
          /* ---- providers ------------------------------------------------- */
          <>
            {providersLoading && !providers ? (
              <div className="mt-4 space-y-2">
                {Array.from({ length: 2 }, (_, index) => (
                  <div
                    key={index}
                    className="h-[124px] animate-pulse-soft rounded-lg border border-border bg-card"
                  />
                ))}
              </div>
            ) : !providers || providers.length === 0 ? (
              <div className="mt-4 flex flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-border py-14 text-center">
                <Boxes className="size-7 text-muted-foreground" strokeWidth={1.6} />
                <p className="text-sm">当前配置没有 proxy-providers</p>
                <p className="max-w-sm px-4 text-xs text-muted-foreground">
                  直接内联 proxies 的订阅不产生代理集合；使用 proxy-providers 的配置会出现在这里。
                </p>
              </div>
            ) : (
              <ul className="mt-4 space-y-2">
                {providers.map((provider) => {
                  const traffic = providerTraffic(provider);
                  const busy = providerBusy[provider.name];
                  const proxyCount = (provider.proxies ?? []).length;
                  const aliveCount = (provider.proxies ?? []).filter(
                    (node) => node.alive !== false,
                  ).length;
                  const barTone =
                    traffic === null
                      ? 'bg-primary'
                      : traffic.percent >= 90
                        ? 'bg-rose-500'
                        : traffic.percent >= 70
                          ? 'bg-amber-500'
                          : 'bg-primary';
                  return (
                    <li key={provider.name} className="card px-3 py-3 sm:px-4">
                      <div className="flex flex-wrap items-start gap-3">
                        <span className="grid size-9 shrink-0 place-items-center rounded-md bg-primary/10 text-primary">
                          <Boxes className="size-4" strokeWidth={1.9} />
                        </span>

                        <div className="min-w-0 flex-1">
                          <div className="flex flex-wrap items-center gap-2">
                            <h3 className="truncate text-sm font-semibold">{provider.name}</h3>
                            <span className="badge bg-secondary text-muted-foreground">
                              {vehicleLabel(provider.vehicleType)}
                            </span>
                            <span className="badge bg-secondary text-muted-foreground">
                              {proxyCount} 节点
                            </span>
                            {aliveCount < proxyCount && (
                              <span className="badge badge-reject">
                                {proxyCount - aliveCount} 不可用
                              </span>
                            )}
                          </div>

                          {traffic && (
                            <div className="mt-2 max-w-md">
                              <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                                <span>
                                  已用{' '}
                                  <span className="font-mono text-foreground">
                                    {formatBytes(traffic.used)}
                                  </span>
                                  {traffic.total > 0
                                    ? ` / ${formatBytes(traffic.total)}`
                                    : ' · 不限量'}
                                </span>
                                {traffic.total > 0 && (
                                  <span className="font-mono">{traffic.percent.toFixed(1)}%</span>
                                )}
                              </div>
                              {traffic.total > 0 && (
                                <div className="mt-1 h-1.5 overflow-hidden rounded-full bg-secondary">
                                  <div
                                    className={['h-full rounded-full transition-all', barTone].join(
                                      ' ',
                                    )}
                                    style={{ width: `${Math.max(1.5, traffic.percent)}%` }}
                                  />
                                </div>
                              )}
                              <div className="mt-1 flex flex-wrap gap-x-3 text-[10px] text-muted-foreground">
                                <span>↑ {formatBytes(traffic.upload)}</span>
                                <span>↓ {formatBytes(traffic.download)}</span>
                                {traffic.expire > 0 && (
                                  <span>
                                    {new Date(traffic.expire * 1000).toLocaleDateString('zh-CN')} 到期
                                  </span>
                                )}
                              </div>
                            </div>
                          )}

                          <p className="mt-1.5 inline-flex items-center gap-1 text-[11px] text-muted-foreground">
                            <Clock className="size-3" strokeWidth={2} />
                            更新于 {formatWhen(provider.updatedAt)}
                          </p>
                        </div>

                        <div className="flex shrink-0 flex-wrap items-center justify-end gap-1.5">
                          <button
                            type="button"
                            className="btn btn-primary"
                            disabled={Boolean(busy)}
                            onClick={() => void runProvider(provider, 'update')}
                          >
                            {busy === 'update' ? (
                              <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
                            ) : (
                              <RefreshCw className="size-3.5" strokeWidth={2} />
                            )}
                            更新集合
                          </button>
                          <button
                            type="button"
                            className="btn btn-secondary"
                            disabled={Boolean(busy)}
                            onClick={() => void runProvider(provider, 'health')}
                          >
                            {busy === 'health' ? (
                              <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
                            ) : (
                              <HeartPulse className="size-3.5" strokeWidth={2} />
                            )}
                            健康检查
                          </button>
                        </div>
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}

            <p className="mt-3 text-[11px] leading-relaxed text-muted-foreground">
              「更新集合」会重新拉取该 proxy-provider 的订阅内容；「健康检查」只对已加载的节点重新测速，
              不会重新下载。两者都会让 Mihomo 立即热更新，无需重启内核。
            </p>
          </>
        )}

        {/* toast */}
        {toast && (
          <div
            className={[
              'fixed bottom-4 left-1/2 z-[60] -translate-x-1/2 rounded-md border px-3 py-2 text-xs shadow-pop animate-slide-up',
              toast.tone === 'ok'
                ? 'border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300'
                : 'border-rose-500/30 bg-rose-500/10 text-rose-700 dark:text-rose-300',
            ].join(' ')}
          >
            {toast.text}
          </div>
        )}
      </div>
    </div>
  );
}
