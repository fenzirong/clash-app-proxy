/**
 * Proxies — proxy groups, searchable node grid and latency probes.
 *
 * Owned by Worker D (`ui-clash-pages-and-ci`). Every IPC call goes through
 * `tauriApi` (never `invoke` directly) and every mutation dispatches
 * `clash-state-changed` so the shell store can refresh its status badges.
 *
 * Visual language: Clash Verge Rev / Clash Nyanpasu — flat cards, one accent
 * colour, latency chips are the only saturated element in the grid.
 */
import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Activity,
  AlertCircle,
  Check,
  Loader2,
  RefreshCw,
  Search,
  ServerCrash,
  Zap,
} from 'lucide-react';

import { tauriApi } from '../services/tauriApi';
import type { ProxyEntry, ProxyGroup, ProxyNode } from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Local helpers
 * ------------------------------------------------------------------------- */

type SortMode = 'default' | 'latency' | 'name';

const SORTS: Array<{ id: SortMode; label: string }> = [
  { id: 'default', label: '默认' },
  { id: 'latency', label: '延迟' },
  { id: 'name', label: '名称' },
];

/** Mihomo reports `Vmess` / `Vless`; the UI shows the conventional casing. */
const PROTOCOL_LABELS: Record<string, string> = {
  shadowsocks: 'Shadowsocks',
  ss: 'Shadowsocks',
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

function protocolLabel(type: string | undefined): string {
  if (!type) return 'Node';
  return PROTOCOL_LABELS[type.toLowerCase().replace(/[-_\s]/g, '')] ?? type;
}

function errorText(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === 'string') return err;
  return '操作失败，请确认 Mihomo 内核正在运行';
}

function isGroup(entry: ProxyEntry): entry is ProxyGroup {
  return Array.isArray((entry as ProxyGroup).all);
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
  delay?: number;
  alive: boolean;
  server?: string;
  port?: number;
  selected: boolean;
}

/* ------------------------------------------------------------------------- *
 * Page
 * ------------------------------------------------------------------------- */

export default function Proxies() {
  const [proxies, setProxies] = useState<Record<string, ProxyEntry> | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [activeGroup, setActiveGroup] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [sort, setSort] = useState<SortMode>('default');
  const [probing, setProbing] = useState<Record<string, boolean>>({});
  const [testingAll, setTestingAll] = useState(false);
  const [selecting, setSelecting] = useState<string | null>(null);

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
    const list = members.filter(
      (member) =>
        !needle ||
        member.name.toLowerCase().includes(needle) ||
        member.protocol.toLowerCase().includes(needle),
    );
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
  }, [members, query, sort]);

  /* ---- mutations ------------------------------------------------------- */

  const probe = useCallback(async (name: string) => {
    setProbing((prev) => ({ ...prev, [name]: true }));
    try {
      const delay = await tauriApi.mihomoTestDelay(name);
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
  }, []);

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

  /* ---- render ---------------------------------------------------------- */

  const pendingCount = Object.keys(probing).length;

  return (
    <div className="scroll-area h-full">
      <div className="mx-auto w-full max-w-[1440px] px-4 py-4 sm:px-6 sm:py-5">
        {/* header */}
        <div className="flex flex-wrap items-start gap-3">
          <div className="mr-auto min-w-0">
            <h1 className="text-lg leading-tight">代理</h1>
            <p className="mt-0.5 text-xs text-muted-foreground">
              {group
                ? `${group.name} · ${protocolLabel(String(group.type))} · ${members.length} 个节点${
                    group.now ? ` · 当前 ${group.now}` : ''
                  }`
                : loading
                  ? '正在读取代理组…'
                  : '没有可用的代理组'}
            </p>
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => void load()}
              disabled={loading}
            >
              <RefreshCw
                className={loading ? 'size-4 animate-spin' : 'size-4'}
                strokeWidth={1.9}
              />
              刷新
            </button>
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
          </div>
        </div>

        {/* group tabs */}
        {groups.length > 0 && (
          <div className="scroll-area-thin -mx-1 mt-4 flex gap-2 overflow-x-auto px-1 pb-1">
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
        <div className="mt-4 flex flex-wrap items-center gap-2">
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

          <span className="ml-auto text-xs text-muted-foreground">
            {visible.length} / {members.length} 个节点
          </span>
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

        {/* node grid */}
        {loading && !proxies ? (
          <div className="mt-6 grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4">
            {Array.from({ length: 8 }, (_, index) => (
              <div
                key={index}
                className="h-[86px] animate-pulse-soft rounded-md border border-border bg-card"
              />
            ))}
          </div>
        ) : visible.length === 0 ? (
          <div className="mt-6 flex flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-border py-14 text-center">
            <ServerCrash className="size-7 text-muted-foreground" strokeWidth={1.6} />
            <p className="text-sm text-foreground">
              {members.length === 0 ? '当前策略组没有节点' : '没有匹配的节点'}
            </p>
            <p className="max-w-sm px-4 text-xs text-muted-foreground">
              {members.length === 0
                ? '请先在「配置」页激活一个包含节点的订阅，然后刷新本页。'
                : `换个关键词试试，当前过滤词：${query.trim() || '（空）'}`}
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
      </div>
    </div>
  );
}
