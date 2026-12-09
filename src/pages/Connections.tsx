/**
 * Connections — 活跃 / 已关闭连接，排序搜索与详情抽屉。
 *
 * Clash Party / MetaCubeXD parity: 每行都带进程名，所以这一屏是旗舰功能
 * （按应用分流）最容易被发现的地方——点一下就把它变成持久的
 * `PROCESS-NAME` 规则，不用去规则编辑器。
 *
 * 已关闭连接是在内存里「快照差分」得到的：某条连接从活跃列表消失时，
 * 连同关闭时刻一起推入本地列表（上限 200 条），便于回看刚断开的目标。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  ArrowDown,
  ArrowUp,
  Ban,
  Check,
  ChevronRight,
  Clock,
  Globe,
  Loader2,
  Pause,
  Play,
  Radio,
  RefreshCw,
  Search,
  Trash2,
  X,
} from 'lucide-react';

import { tauriApi } from '../services/tauriApi';
import type { AppProxyRule, ClashConnection } from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Local helpers
 * ------------------------------------------------------------------------- */

const POLL_MS = 2000;
const CLOSED_LIMIT = 200;

type NoticeTone = 'ok' | 'err';

interface Notice {
  text: string;
  tone: NoticeTone;
}

type TabId = 'active' | 'closed';

const TABS: Array<{ id: TabId; label: string }> = [
  { id: 'active', label: '活跃连接' },
  { id: 'closed', label: '已关闭连接' },
];

type SortMode = 'speed' | 'traffic' | 'time';

const SORTS: Array<{ id: SortMode; label: string }> = [
  { id: 'speed', label: '按速度' },
  { id: 'traffic', label: '按总流量' },
  { id: 'time', label: '按时间' },
];

/** Active rows have no `closedAt`; rows moved into the closed list do. */
type ConnectionRow = ClashConnection & { closedAt?: number };

function errorText(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === 'string') return err;
  return '操作失败，请确认 Mihomo 内核正在运行';
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  const exponent = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  const value = bytes / 1024 ** exponent;
  return `${value >= 100 || exponent === 0 ? Math.round(value) : value.toFixed(1)} ${units[exponent]}`;
}

function totalBytes(connection: ClashConnection): number {
  return (connection.upload ?? 0) + (connection.download ?? 0);
}

function durationSeconds(connection: ConnectionRow, endMs?: number): number {
  const start = Date.parse(connection.start);
  if (Number.isNaN(start)) return 0;
  const end = endMs ?? Date.now();
  return Math.max(1, (end - start) / 1000);
}

/** Approximate throughput: cumulative bytes over the connection's lifetime. */
function speedOf(connection: ConnectionRow): number {
  const seconds = durationSeconds(connection, connection.closedAt);
  return seconds > 0 ? totalBytes(connection) / seconds : 0;
}

function formatRate(bytesPerSecond: number): string {
  if (!Number.isFinite(bytesPerSecond) || bytesPerSecond <= 0) return '0 B/s';
  return `${formatBytes(bytesPerSecond)}/s`;
}

function formatElapsed(start: string, endMs?: number): string {
  const stamp = Date.parse(start);
  if (Number.isNaN(stamp)) return '—';
  const seconds = Math.max(0, Math.floor(((endMs ?? Date.now()) - stamp) / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${seconds % 60}s`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}

function formatClock(iso: string): string {
  const stamp = Date.parse(iso);
  if (Number.isNaN(stamp)) return iso || '—';
  return new Date(stamp).toLocaleString('zh-CN', { hour12: false });
}

/** `C:\...\chrome.exe` -> `chrome.exe`; already-bare names pass through. */
function processOf(connection: ClashConnection): string {
  const explicit = (connection.metadata.process ?? '').trim();
  if (explicit) return explicit;
  const path = (connection.metadata.processPath ?? '').trim();
  if (!path) return '';
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] ?? '';
}

function displayNameOf(processName: string): string {
  const base = processName.replace(/\.(exe|app|bin|sh)$/i, '');
  return base.length > 0 ? base : processName;
}

function ruleIdFor(processName: string): string {
  return `app-${processName
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')}`;
}

function hostOf(connection: ClashConnection): string {
  return (
    connection.metadata.host ||
    connection.metadata.sniffHost ||
    connection.metadata.remoteDestination ||
    connection.metadata.destinationIP ||
    '未知目标'
  );
}

function endpointOf(connection: ClashConnection): string {
  const ip = connection.metadata.destinationIP;
  if (!ip) return '—';
  return connection.metadata.destinationPort ? `${ip}:${connection.metadata.destinationPort}` : ip;
}

function sourceOf(connection: ClashConnection): string {
  const ip = connection.metadata.sourceIP;
  if (!ip) return '—';
  return connection.metadata.sourcePort ? `${ip}:${connection.metadata.sourcePort}` : ip;
}

/* ------------------------------------------------------------------------- *
 * Detail drawer primitives
 * ------------------------------------------------------------------------- */

function MetaRow({ label, value, mono = true }: { label: string; value: string; mono?: boolean }) {
  return (
    <div className="flex items-start gap-2 border-b border-border/60 py-1.5 last:border-b-0">
      <span className="w-[86px] shrink-0 text-[11px] text-muted-foreground">{label}</span>
      <span
        className={[
          'selectable min-w-0 flex-1 break-all text-[11px] text-foreground',
          mono ? 'font-mono' : '',
        ].join(' ')}
      >
        {value || '—'}
      </span>
    </div>
  );
}

/* ------------------------------------------------------------------------- *
 * Page
 * ------------------------------------------------------------------------- */

export default function Connections() {
  const [connections, setConnections] = useState<ClashConnection[]>([]);
  const [closed, setClosed] = useState<ConnectionRow[]>([]);
  const [totals, setTotals] = useState<{ up: number; down: number }>({ up: 0, down: 0 });
  const [loaded, setLoaded] = useState(false);
  const [paused, setPaused] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [acting, setActing] = useState<string | null>(null);
  const [closing, setClosing] = useState<string | null>(null);
  const [closeAllArmed, setCloseAllArmed] = useState(false);
  const [notice, setNotice] = useState<Record<string, Notice>>({});

  const [tab, setTab] = useState<TabId>('active');
  const [sort, setSort] = useState<SortMode>('speed');
  const [query, setQuery] = useState('');
  const [detailId, setDetailId] = useState<string | null>(null);

  const inFlight = useRef(false);
  const prevSnapshot = useRef<ClashConnection[] | null>(null);
  const noticeTimers = useRef<Record<string, number>>({});
  const closeAllTimer = useRef<number | null>(null);

  const showNotice = useCallback((key: string, text: string, tone: NoticeTone = 'ok') => {
    setNotice((prev) => ({ ...prev, [key]: { text, tone } }));
    const existing = noticeTimers.current[key];
    if (existing) window.clearTimeout(existing);
    noticeTimers.current[key] = window.setTimeout(() => {
      setNotice((prev) => {
        const next = { ...prev };
        delete next[key];
        return next;
      });
      delete noticeTimers.current[key];
    }, 4500);
  }, []);

  useEffect(
    () => () => {
      for (const timer of Object.values(noticeTimers.current)) window.clearTimeout(timer);
      if (closeAllTimer.current) window.clearTimeout(closeAllTimer.current);
    },
    [],
  );

  /* ---- polling --------------------------------------------------------- */

  const refresh = useCallback(async () => {
    if (inFlight.current) return;
    inFlight.current = true;
    try {
      const payload = await tauriApi.mihomoGetConnections();
      const next = payload.connections ?? [];

      // Snapshot diff: anything that vanished from the live list is "closed".
      const previous = prevSnapshot.current;
      if (previous && previous.length > 0) {
        const liveIds = new Set(next.map((connection) => connection.id));
        const gone = previous.filter((connection) => !liveIds.has(connection.id));
        if (gone.length > 0) {
          const stamp = Date.now();
          setClosed((prev) =>
            [...gone.map((connection) => ({ ...connection, closedAt: stamp })), ...prev].slice(
              0,
              CLOSED_LIMIT,
            ),
          );
        }
      }

      prevSnapshot.current = next;
      setConnections(next);
      setTotals({ up: payload.uploadTotal ?? 0, down: payload.downloadTotal ?? 0 });
      setError(null);
      setLoaded(true);
    } catch (err) {
      setError(errorText(err));
    } finally {
      inFlight.current = false;
    }
  }, []);

  useEffect(() => {
    let cancelled = false;

    const tick = async () => {
      if (cancelled) return;
      await refresh();
    };

    void tick();

    if (paused) {
      return () => {
        cancelled = true;
      };
    }

    const timer = window.setInterval(() => void tick(), POLL_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [paused, refresh]);

  /* ---- mutations ------------------------------------------------------- */

  const applyAppRule = useCallback(
    async (connection: ClashConnection, action: 'proxy' | 'direct') => {
      const processName = processOf(connection);
      if (!processName) {
        showNotice(connection.id, '该连接没有上报进程名（可能是系统服务）', 'err');
        return;
      }

      const key = `${connection.id}:${action}`;
      setActing(key);
      try {
        const config = await tauriApi.getAppProxyConfig();
        const existing =
          config.rules.find(
            (rule) => rule.processName.toLowerCase() === processName.toLowerCase(),
          ) ?? null;

        const base: AppProxyRule = existing ?? {
          id: ruleIdFor(processName),
          processName,
          processPath: connection.metadata.processPath,
          displayName: displayNameOf(processName),
          action: 'rule',
          enabled: true,
          matchByPath: false,
          category: 'custom',
        };

        const updated: AppProxyRule =
          action === 'proxy'
            ? {
                ...base,
                action: 'proxy',
                targetGroup:
                  base.targetGroup?.trim() || config.defaultProxyGroup?.trim() || 'PROXY',
                enabled: true,
              }
            : { ...base, action: 'direct', enabled: true };

        const nextRules = existing
          ? config.rules.map((rule) => (rule.id === existing.id ? updated : rule))
          : [...config.rules, updated];

        await tauriApi.saveAppProxyConfig({
          ...config,
          enabled: true,
          rules: nextRules,
        });

        window.dispatchEvent(new Event('clash-state-changed'));
        showNotice(
          connection.id,
          action === 'proxy'
            ? `${processName} → ${updated.targetGroup ?? 'PROXY'}（已启用应用分流）`
            : `${processName} → DIRECT（已启用应用分流）`,
        );
      } catch (err) {
        showNotice(connection.id, errorText(err), 'err');
      } finally {
        setActing(null);
      }
    },
    [showNotice],
  );

  const closeOne = useCallback(
    async (connection: ClashConnection) => {
      setClosing(connection.id);
      try {
        await tauriApi.mihomoCloseConnection(connection.id);
        setConnections((prev) => prev.filter((item) => item.id !== connection.id));
        window.dispatchEvent(new Event('clash-state-changed'));
      } catch (err) {
        showNotice(connection.id, errorText(err), 'err');
      } finally {
        setClosing(null);
      }
    },
    [showNotice],
  );

  const closeAll = useCallback(async () => {
    if (!closeAllArmed) {
      setCloseAllArmed(true);
      closeAllTimer.current = window.setTimeout(() => setCloseAllArmed(false), 3500);
      return;
    }
    if (closeAllTimer.current) window.clearTimeout(closeAllTimer.current);
    setCloseAllArmed(false);
    try {
      await tauriApi.mihomoCloseAllConnections();
      setConnections([]);
      window.dispatchEvent(new Event('clash-state-changed'));
    } catch (err) {
      setError(errorText(err));
    }
  }, [closeAllArmed]);

  /* ---- derived --------------------------------------------------------- */

  const summary = useMemo(() => {
    let up = 0;
    let down = 0;
    for (const connection of connections) {
      up += connection.upload ?? 0;
      down += connection.download ?? 0;
    }
    return { up, down };
  }, [connections]);

  const source = useMemo<ConnectionRow[]>(
    () => (tab === 'active' ? connections : closed),
    [closed, connections, tab],
  );

  const visible = useMemo(() => {
    const needle = query.trim().toLowerCase();
    const list = source.filter((connection) => {
      if (!needle) return true;
      const haystack = [
        connection.metadata.host,
        connection.metadata.sniffHost,
        connection.metadata.remoteDestination,
        connection.metadata.destinationIP,
        connection.metadata.sourceIP,
        connection.metadata.process,
        connection.metadata.processPath,
        connection.rule,
        connection.rulePayload,
        (connection.chains ?? []).join(' '),
      ]
        .filter(Boolean)
        .join(' ')
        .toLowerCase();
      return haystack.includes(needle);
    });

    const sorted = [...list];
    if (sort === 'speed') {
      sorted.sort((a, b) => speedOf(b) - speedOf(a));
    } else if (sort === 'traffic') {
      sorted.sort((a, b) => totalBytes(b) - totalBytes(a));
    } else {
      sorted.sort((a, b) => (Date.parse(b.start) || 0) - (Date.parse(a.start) || 0));
    }
    return sorted;
  }, [query, sort, source]);

  const detail = useMemo<ConnectionRow | null>(() => {
    if (!detailId) return null;
    return (
      connections.find((connection) => connection.id === detailId) ??
      closed.find((connection) => connection.id === detailId) ??
      null
    );
  }, [closed, connections, detailId]);

  // Keep the drawer honest when its row leaves the closed list.
  useEffect(() => {
    if (detailId && !detail) setDetailId(null);
  }, [detail, detailId]);

  const busyId = acting?.split(':')[0] ?? null;
  const detailProcess = detail ? processOf(detail) : '';

  /* ---- render ---------------------------------------------------------- */

  return (
    <div className="scroll-area h-full">
      <div className="mx-auto w-full max-w-[1240px] px-4 py-4 sm:px-6 sm:py-5">
        {/* header */}
        <div className="flex flex-wrap items-start gap-3">
          <div className="mr-auto min-w-0">
            <h1 className="flex items-center gap-2 text-lg leading-tight">
              连接
              <span
                className={[
                  'inline-flex items-center gap-1 rounded-full px-1.5 py-0.5 text-[10px] font-medium',
                  paused
                    ? 'bg-secondary text-muted-foreground'
                    : 'bg-emerald-500/10 text-emerald-600 dark:text-emerald-400',
                ].join(' ')}
              >
                <Radio
                  className={paused ? 'size-2.5' : 'size-2.5 animate-pulse-soft'}
                  strokeWidth={2.6}
                />
                {paused ? '已暂停' : '实时'}
              </span>
            </h1>
            <p className="mt-0.5 text-xs text-muted-foreground">
              {connections.length} 条活动连接 · {closed.length} 条已关闭 · 本次 ↑
              {formatBytes(summary.up)} / ↓{formatBytes(summary.down)} · 累计 ↑
              {formatBytes(totals.up)} / ↓{formatBytes(totals.down)}
            </p>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => setPaused((prev) => !prev)}
              title={paused ? `恢复 ${POLL_MS / 1000} 秒轮询` : '暂停轮询'}
            >
              {paused ? (
                <Play className="size-4" strokeWidth={1.9} />
              ) : (
                <Pause className="size-4" strokeWidth={1.9} />
              )}
              {paused ? '继续' : '暂停'}
            </button>
            <button type="button" className="btn btn-secondary" onClick={() => void refresh()}>
              <RefreshCw className="size-4" strokeWidth={1.9} />
              刷新
            </button>
            <button
              type="button"
              className={closeAllArmed ? 'btn btn-danger' : 'btn btn-secondary'}
              onClick={() => void closeAll()}
              disabled={connections.length === 0}
            >
              <Ban className="size-4" strokeWidth={1.9} />
              {closeAllArmed ? '确认全部断开' : '关闭全部连接'}
            </button>
          </div>
        </div>

        {error && (
          <div className="mt-3 flex items-start gap-2 rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-600 dark:text-rose-400">
            <AlertCircle className="mt-0.5 size-3.5 shrink-0" strokeWidth={2} />
            <span className="min-w-0 break-words">{error}</span>
            <button
              type="button"
              className="ml-auto shrink-0 text-[11px] hover:underline"
              onClick={() => setError(null)}
            >
              忽略
            </button>
          </div>
        )}

        {/* sub-tabs */}
        <div className="mt-3 flex flex-wrap items-center gap-2">
          <div className="flex items-center gap-0.5 rounded-md bg-secondary p-0.5">
            {TABS.map((item) => {
              const activeTab = tab === item.id;
              const count = item.id === 'active' ? connections.length : closed.length;
              return (
                <button
                  key={item.id}
                  type="button"
                  onClick={() => setTab(item.id)}
                  aria-pressed={activeTab}
                  className={[
                    'inline-flex items-center gap-1.5 rounded-[6px] px-3 py-1 text-xs font-medium transition',
                    activeTab
                      ? 'bg-card text-foreground shadow-sm'
                      : 'text-muted-foreground hover:text-foreground',
                  ].join(' ')}
                >
                  {item.label}
                  <span className="badge bg-secondary px-1.5 py-0 text-[10px] text-muted-foreground">
                    {count}
                  </span>
                </button>
              );
            })}
          </div>

          {tab === 'closed' && closed.length > 0 && (
            <button
              type="button"
              className="btn btn-ghost text-[11px]"
              onClick={() => setClosed([])}
              title="清空内存中记录的已关闭连接"
            >
              <Trash2 className="size-3.5" strokeWidth={2} />
              清空已关闭
            </button>
          )}

          <span className="ml-auto text-[11px] text-muted-foreground">
            {visible.length} / {source.length} 条
          </span>
        </div>

        {/* search + sort */}
        <div className="mt-2 flex flex-wrap items-center gap-2">
          <label className="relative min-w-[200px] flex-1 sm:max-w-sm">
            <Search
              className="pointer-events-none absolute left-2.5 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
              strokeWidth={1.9}
            />
            <input
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder="搜索域名 / 进程 / 规则 / 代理链路…"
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
                aria-pressed={sort === option.id}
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
        </div>

        {/* hint */}
        <p className="mt-2 rounded-md bg-secondary px-3 py-2 text-[11px] leading-relaxed text-muted-foreground">
          每 {POLL_MS / 1000} 秒自动刷新。对任意连接点「代理此应用 / 直连此应用」即可写入 PROCESS-NAME
          规则并立即热重载；点整行可查看连接详情。
        </p>

        {/* list */}
        {tab === 'active' && !loaded ? (
          <div className="mt-3 space-y-2">
            {Array.from({ length: 5 }, (_, index) => (
              <div
                key={index}
                className="h-[86px] animate-pulse-soft rounded-lg border border-border bg-card"
              />
            ))}
          </div>
        ) : visible.length === 0 ? (
          <div className="mt-3 flex flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-border py-14 text-center">
            <Globe className="size-7 text-muted-foreground" strokeWidth={1.6} />
            <p className="text-sm">
              {tab === 'active'
                ? query.trim()
                  ? '没有匹配的连接'
                  : '当前没有活动连接'
                : query.trim()
                  ? '没有匹配的已关闭连接'
                  : '还没有已关闭的连接'}
            </p>
            <p className="max-w-sm px-4 text-xs text-muted-foreground">
              {tab === 'active'
                ? query.trim()
                  ? '换个关键词试试，或清空搜索框。'
                  : '打开浏览器或任意联网应用，连接会在这里实时出现。'
                : '连接断开后会自动落到这里，最多保留最近 200 条。'}
            </p>
          </div>
        ) : (
          <ul className="mt-3 space-y-2">
            {visible.map((connection) => {
              const processName = processOf(connection);
              const host = hostOf(connection);
              const endpoint = endpointOf(connection);
              const itemNotice = notice[connection.id];
              const busyProxy = acting === `${connection.id}:proxy`;
              const busyDirect = acting === `${connection.id}:direct`;
              const busyClose = closing === connection.id;
              const isClosed = typeof connection.closedAt === 'number';
              const speed = speedOf(connection);

              return (
                <li
                  key={connection.id}
                  role="button"
                  tabIndex={0}
                  onClick={() => setDetailId(connection.id)}
                  onKeyDown={(event) => {
                    if (
                      event.target === event.currentTarget &&
                      (event.key === 'Enter' || event.key === ' ')
                    ) {
                      event.preventDefault();
                      setDetailId(connection.id);
                    }
                  }}
                  className={[
                    'card cursor-pointer px-3 py-2.5 transition hover:bg-card-hover',
                    isClosed ? 'opacity-90' : '',
                  ].join(' ')}
                >
                  <div className="flex items-start gap-2.5">
                    <span className="grid size-8 shrink-0 place-items-center rounded-md bg-secondary font-mono text-[10px] uppercase text-muted-foreground">
                      {(connection.metadata.network ?? 'tcp').slice(0, 3)}
                    </span>

                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
                        <span
                          className="truncate text-sm font-medium"
                          title={processName || '未知进程'}
                        >
                          {processName || '未知进程'}
                        </span>
                        <span className="badge bg-secondary text-muted-foreground">
                          {connection.metadata.type ?? connection.metadata.network ?? 'TCP'}
                        </span>
                        <span className="truncate font-mono text-[11px] text-foreground" title={host}>
                          {host}
                        </span>
                        <span className="truncate font-mono text-[10px] text-muted-foreground">
                          {endpoint}
                        </span>
                        {isClosed && (
                          <span className="badge badge-direct">
                            已关闭 ·{' '}
                            {formatElapsed(new Date(connection.closedAt ?? 0).toISOString())}
                          </span>
                        )}
                      </div>

                      <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-muted-foreground">
                        <span>
                          规则{' '}
                          <span className="font-mono text-foreground">
                            {connection.rule}
                            {connection.rulePayload ? `, ${connection.rulePayload}` : ''}
                          </span>
                        </span>
                        <span className="inline-flex items-center gap-1">
                          链路{' '}
                          <span className="font-mono text-foreground">
                            {(connection.chains ?? []).length > 0
                              ? connection.chains.join(' › ')
                              : '—'}
                          </span>
                        </span>
                        <span className="inline-flex items-center gap-0.5 font-mono">
                          <ArrowUp
                            className="size-3 text-emerald-600 dark:text-emerald-400"
                            strokeWidth={2.4}
                          />
                          {formatBytes(connection.upload)}
                          <ArrowDown
                            className="ml-1 size-3 text-sky-600 dark:text-sky-400"
                            strokeWidth={2.4}
                          />
                          {formatBytes(connection.download)}
                        </span>
                        <span className="font-mono">{formatRate(speed)}</span>
                        <span className="inline-flex items-center gap-0.5 font-mono">
                          <Clock className="size-3" strokeWidth={2.2} />
                          {formatElapsed(connection.start, connection.closedAt)}
                        </span>
                      </div>

                      {/* quick per-app routing */}
                      <div className="mt-2 flex flex-wrap items-center gap-1.5">
                        <button
                          type="button"
                          className="btn btn-secondary h-7 px-2 text-[11px]"
                          disabled={!processName || busyProxy || busyDirect}
                          onClick={(event) => {
                            event.stopPropagation();
                            void applyAppRule(connection, 'proxy');
                          }}
                          title={
                            processName
                              ? `把 ${processName} 的流量固定走代理组`
                              : '该连接未上报进程名'
                          }
                        >
                          {busyProxy ? (
                            <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                          ) : (
                            <Globe className="size-3" strokeWidth={2.2} />
                          )}
                          代理此应用
                        </button>
                        <button
                          type="button"
                          className="btn btn-secondary h-7 px-2 text-[11px]"
                          disabled={!processName || busyProxy || busyDirect}
                          onClick={(event) => {
                            event.stopPropagation();
                            void applyAppRule(connection, 'direct');
                          }}
                        >
                          {busyDirect ? (
                            <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                          ) : (
                            <Ban className="size-3" strokeWidth={2.2} />
                          )}
                          直连此应用
                        </button>

                        {itemNotice && (
                          <span
                            className={[
                              'badge animate-fade-in',
                              itemNotice.tone === 'ok' ? 'badge-proxy' : 'badge-reject',
                            ].join(' ')}
                          >
                            {itemNotice.tone === 'ok' ? (
                              <Check className="size-3" strokeWidth={3} />
                            ) : (
                              <AlertCircle className="size-3" strokeWidth={2.4} />
                            )}
                            {itemNotice.text}
                          </span>
                        )}

                        <div className="ml-auto flex items-center gap-0.5">
                          {!isClosed && (
                            <button
                              type="button"
                              className="btn btn-ghost size-7 p-0 text-muted-foreground hover:text-danger"
                              title="关闭这条连接"
                              disabled={busyClose}
                              onClick={(event) => {
                                event.stopPropagation();
                                void closeOne(connection);
                              }}
                            >
                              {busyClose ? (
                                <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
                              ) : (
                                <X className="size-3.5" strokeWidth={2.2} />
                              )}
                            </button>
                          )}
                          <span
                            className="grid size-7 place-items-center text-muted-foreground"
                            title="查看连接详情"
                          >
                            <ChevronRight className="size-3.5" strokeWidth={2.2} />
                          </span>
                        </div>
                      </div>
                    </div>
                  </div>
                </li>
              );
            })}
          </ul>
        )}

        {/* ---- detail drawer ---- */}
        {detail && (
          <div className="fixed inset-0 z-50 flex justify-end">
            <div
              role="presentation"
              onClick={() => setDetailId(null)}
              className="absolute inset-0 bg-black/40 backdrop-blur-sm"
            />
            <aside
              role="dialog"
              aria-modal="true"
              aria-label="连接详情"
              className="relative z-10 flex h-full w-full max-w-md flex-col border-l border-border bg-card shadow-pop animate-slide-up"
            >
              <div className="flex items-start gap-3 border-b border-border px-4 py-3">
                <div className="mr-auto min-w-0">
                  <h2 className="truncate text-sm font-semibold leading-tight">{hostOf(detail)}</h2>
                  <p className="mt-0.5 truncate text-[11px] text-muted-foreground">
                    {processOf(detail) || '未知进程'} ·{' '}
                    {detail.metadata.type ?? detail.metadata.network ?? 'TCP'}
                    {typeof detail.closedAt === 'number' ? ' · 已关闭' : ' · 进行中'}
                  </p>
                </div>
                <button
                  type="button"
                  onClick={() => setDetailId(null)}
                  aria-label="关闭"
                  className="btn btn-ghost -mr-1 -mt-1 size-7 p-0"
                >
                  <X className="size-4" strokeWidth={2} />
                </button>
              </div>

              <div className="scroll-area scroll-area-thin flex-1 overflow-auto px-4 py-3">
                <div className="flex flex-wrap items-center gap-2">
                  <span
                    className={[
                      'badge',
                      (detail.chains ?? []).some((chain) => /reject/i.test(chain))
                        ? 'badge-reject'
                        : /direct/i.test((detail.chains ?? []).join(' '))
                          ? 'badge-direct'
                          : 'badge-proxy',
                    ].join(' ')}
                  >
                    {(detail.chains ?? []).length > 0 ? detail.chains.join(' › ') : '未经过代理'}
                  </span>
                  <span className="badge bg-secondary text-muted-foreground">
                    {formatBytes(detail.upload)} ↑ / {formatBytes(detail.download)} ↓
                  </span>
                  <span className="badge bg-secondary text-muted-foreground">
                    {formatRate(speedOf(detail))}
                  </span>
                </div>

                <section className="mt-3">
                  <h3 className="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">
                    连接
                  </h3>
                  <MetaRow label="ID" value={detail.id} />
                  <MetaRow label="进程" value={processOf(detail) || '—'} />
                  <MetaRow label="进程路径" value={detail.metadata.processPath ?? '—'} />
                  <MetaRow label="目标主机" value={hostOf(detail)} />
                  <MetaRow label="目标地址" value={endpointOf(detail)} />
                  <MetaRow label="源地址" value={sourceOf(detail)} />
                  <MetaRow
                    label="网络 / 类型"
                    value={`${detail.metadata.network ?? '—'} / ${
                      detail.metadata.type ?? detail.metadata.network ?? '—'
                    }`}
                  />
                  <MetaRow label="DNS 模式" value={detail.metadata.dnsMode ?? '—'} />
                </section>

                <section className="mt-3">
                  <h3 className="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">
                    路由
                  </h3>
                  <MetaRow
                    label="命中规则"
                    value={`${detail.rule || '—'}${
                      detail.rulePayload ? `, ${detail.rulePayload}` : ''
                    }`}
                  />
                  <MetaRow
                    label="代理链路"
                    value={
                      (detail.chains ?? []).length > 0 ? detail.chains.join(' › ') : 'DIRECT'
                    }
                  />
                  <MetaRow label="特殊代理" value={detail.metadata.specialProxy ?? '—'} />
                  <MetaRow label="特殊规则" value={detail.metadata.specialRules ?? '—'} />
                  <MetaRow label="嗅探主机" value={detail.metadata.sniffHost ?? '—'} />
                </section>

                <section className="mt-3">
                  <h3 className="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">
                    流量与时间
                  </h3>
                  <MetaRow label="上传" value={formatBytes(detail.upload)} />
                  <MetaRow label="下载" value={formatBytes(detail.download)} />
                  <MetaRow label="总流量" value={formatBytes(totalBytes(detail))} />
                  <MetaRow label="平均速率" value={formatRate(speedOf(detail))} />
                  <MetaRow label="开始时间" value={formatClock(detail.start)} />
                  <MetaRow
                    label={typeof detail.closedAt === 'number' ? '存活时长' : '已持续'}
                    value={formatElapsed(detail.start, detail.closedAt)}
                  />
                  {typeof detail.closedAt === 'number' && (
                    <MetaRow
                      label="关闭时间"
                      value={formatClock(new Date(detail.closedAt).toISOString())}
                    />
                  )}
                </section>
              </div>

              <div className="flex flex-wrap items-center gap-1.5 border-t border-border px-4 py-3">
                <button
                  type="button"
                  className="btn btn-secondary"
                  disabled={!detailProcess || Boolean(busyId)}
                  onClick={() => void applyAppRule(detail, 'proxy')}
                >
                  <Globe className="size-3.5" strokeWidth={2.2} />
                  代理此应用
                </button>
                <button
                  type="button"
                  className="btn btn-secondary"
                  disabled={!detailProcess || Boolean(busyId)}
                  onClick={() => void applyAppRule(detail, 'direct')}
                >
                  <Ban className="size-3.5" strokeWidth={2.2} />
                  直连此应用
                </button>
                {typeof detail.closedAt !== 'number' && (
                  <button
                    type="button"
                    className="btn btn-danger ml-auto"
                    disabled={closing === detail.id}
                    onClick={() => void closeOne(detail)}
                  >
                    {closing === detail.id ? (
                      <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
                    ) : (
                      <X className="size-3.5" strokeWidth={2.2} />
                    )}
                    关闭连接
                  </button>
                )}
              </div>
            </aside>
          </div>
        )}
      </div>
    </div>
  );
}
