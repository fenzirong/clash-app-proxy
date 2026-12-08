/**
 * Connections — live connection list with one-click per-app routing.
 *
 * Owned by Worker D. This screen is where the flagship feature becomes
 * discoverable: every row knows the owning process, so a user can turn
 * "this app → proxy" or "this app → DIRECT" into a persistent PROCESS-NAME rule
 * without ever visiting a rule editor.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  ArrowDown,
  ArrowUp,
  Ban,
  Check,
  Globe,
  Loader2,
  Pause,
  Play,
  Radio,
  RefreshCw,
  X,
} from 'lucide-react';

import { tauriApi } from '../services/tauriApi';
import type { AppProxyRule, ClashConnection } from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Local helpers
 * ------------------------------------------------------------------------- */

const POLL_MS = 2000;

type NoticeTone = 'ok' | 'err';

interface Notice {
  text: string;
  tone: NoticeTone;
}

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

function formatElapsed(start: string): string {
  const stamp = Date.parse(start);
  if (Number.isNaN(stamp)) return '—';
  const seconds = Math.max(0, Math.floor((Date.now() - stamp) / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${seconds % 60}s`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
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

/* ------------------------------------------------------------------------- *
 * Page
 * ------------------------------------------------------------------------- */

export default function Connections() {
  const [connections, setConnections] = useState<ClashConnection[]>([]);
  const [totals, setTotals] = useState<{ up: number; down: number }>({ up: 0, down: 0 });
  const [loaded, setLoaded] = useState(false);
  const [paused, setPaused] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [acting, setActing] = useState<string | null>(null);
  const [closing, setClosing] = useState<string | null>(null);
  const [closeAllArmed, setCloseAllArmed] = useState(false);
  const [notice, setNotice] = useState<Record<string, Notice>>({});

  const inFlight = useRef(false);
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
      setConnections(payload.connections ?? []);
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
              {connections.length} 条活动连接 · 本次 ↑{formatBytes(summary.up)} / ↓
              {formatBytes(summary.down)} · 累计 ↑{formatBytes(totals.up)} / ↓
              {formatBytes(totals.down)}
            </p>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => setPaused((prev) => !prev)}
              title={paused ? '恢复 2 秒轮询' : '暂停轮询'}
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

        {/* hint */}
        <p className="mt-3 rounded-md bg-secondary px-3 py-2 text-[11px] leading-relaxed text-muted-foreground">
          每 {POLL_MS / 1000} 秒自动刷新。对任意连接点「代理此应用 / 直连此应用」即可写入
          PROCESS-NAME 规则并立即热重载——之后该应用的所有流量都按此规则分流。
        </p>

        {/* list */}
        {!loaded ? (
          <div className="mt-3 space-y-2">
            {Array.from({ length: 5 }, (_, index) => (
              <div
                key={index}
                className="h-[86px] animate-pulse-soft rounded-lg border border-border bg-card"
              />
            ))}
          </div>
        ) : connections.length === 0 ? (
          <div className="mt-3 flex flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-border py-14 text-center">
            <Globe className="size-7 text-muted-foreground" strokeWidth={1.6} />
            <p className="text-sm">当前没有活动连接</p>
            <p className="max-w-sm px-4 text-xs text-muted-foreground">
              打开浏览器或任意联网应用，连接会在这里实时出现。
            </p>
          </div>
        ) : (
          <ul className="mt-3 space-y-2">
            {connections.map((connection) => {
              const processName = processOf(connection);
              const host =
                connection.metadata.host ||
                connection.metadata.sniffHost ||
                connection.metadata.remoteDestination ||
                connection.metadata.destinationIP ||
                '未知目标';
              const endpoint = connection.metadata.destinationIP
                ? `${connection.metadata.destinationIP}${
                    connection.metadata.destinationPort
                      ? `:${connection.metadata.destinationPort}`
                      : ''
                  }`
                : '—';
              const itemNotice = notice[connection.id];
              const busyProxy = acting === `${connection.id}:proxy`;
              const busyDirect = acting === `${connection.id}:direct`;
              const busyClose = closing === connection.id;

              return (
                <li key={connection.id} className="card px-3 py-2.5">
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
                        <span className="font-mono">{formatElapsed(connection.start)}</span>
                      </div>

                      {/* quick per-app routing */}
                      <div className="mt-2 flex flex-wrap items-center gap-1.5">
                        <button
                          type="button"
                          className="btn btn-secondary h-7 px-2 text-[11px]"
                          disabled={!processName || busyProxy || busyDirect}
                          onClick={() => void applyAppRule(connection, 'proxy')}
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
                          onClick={() => void applyAppRule(connection, 'direct')}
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

                        <button
                          type="button"
                          className="btn btn-ghost ml-auto size-7 p-0 text-muted-foreground hover:text-danger"
                          title="关闭这条连接"
                          disabled={busyClose}
                          onClick={() => void closeOne(connection)}
                        >
                          {busyClose ? (
                            <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
                          ) : (
                            <X className="size-3.5" strokeWidth={2.2} />
                          )}
                        </button>
                      </div>
                    </div>
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </div>
  );
}
