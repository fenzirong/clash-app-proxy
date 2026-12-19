/**
 * Logs — a live, filterable log stream.
 *
 * Owned by Worker D. Mihomo's `/logs` endpoint is an SSE stream, which a plain
 * `invoke` bridge cannot subscribe to; so this page reconstructs the two streams
 * a Clash user actually cares about from the polling surface:
 *
 *   1. core lifecycle  — `getCoreStatus()` transitions (start / stop / error).
 *   2. rule matching   — new `/connections` entries, rendered in Mihomo's own
 *                        `[TCP] host:port --> PROXY match RULE(payload)` shape.
 *
 * Anything the Rust side wants to forward verbatim can be pushed in with a
 * `window` `clash-log` CustomEvent carrying a `LogEntry` (or a plain string).
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  ArrowDownToLine,
  Bug,
  Info,
  Pause,
  Play,
  Search,
  Trash2,
  TriangleAlert,
} from 'lucide-react';

import { tauriApi } from '../services/tauriApi';
import type { LogEntry } from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Local helpers
 * ------------------------------------------------------------------------- */

const MAX_ENTRIES = 800;
const CONNECTION_POLL_MS = 2000;
const CORE_POLL_MS = 5000;
/** `get_core_logs` is a cheap tail read, so it rides the 2 s cadence too. */
const CORE_LOG_POLL_MS = 2000;
/** Bound the dedupe set so a long-running session cannot leak memory. */
const MAX_SEEN_LINES = 4000;

type CanonicalLevel = 'debug' | 'info' | 'warning' | 'error';
type LevelFilter = 'all' | CanonicalLevel;

const LEVEL_FILTERS: Array<{ id: LevelFilter; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'info', label: 'Info' },
  { id: 'warning', label: 'Warning' },
  { id: 'error', label: 'Error' },
  { id: 'debug', label: 'Debug' },
];

function normalizeLevel(level: string | undefined): CanonicalLevel {
  const value = (level ?? 'info').toLowerCase();
  if (value.startsWith('war') || value === 'warn') return 'warning';
  if (value.startsWith('err') || value === 'fatal') return 'error';
  if (value.startsWith('deb') || value === 'trace') return 'debug';
  return 'info';
}

/**
 * Read `key="value"` or `key=value` out of a `logfmt`-style line.
 * Returns `null` when the key is absent.
 */
function extractField(line: string, key: string): string | null {
  const quoted = new RegExp(`(?:^|\\s)${key}="([^"]*)"`).exec(line);
  if (quoted) return quoted[1];
  const bare = new RegExp(`(?:^|\\s)${key}=(\\S+)`).exec(line);
  return bare ? bare[1] : null;
}

/**
 * Parse one raw core log line into a level + message pair.
 *
 * Understands all three shapes the core can hand us:
 *   1. JSON    — `{"type":"info","payload":"..."}` (Mihomo's `/logs` SSE).
 *   2. logfmt  — `time="17:22:01" level=info msg="[TCP] ... using PROXY"`.
 *   3. plain   — anything else, kept verbatim.
 */
function parseCoreLine(raw: string): { level: CanonicalLevel; message: string } | null {
  const line = raw.trim();
  if (!line) return null;

  if (line.startsWith('{')) {
    try {
      const parsed = JSON.parse(line) as {
        type?: unknown;
        level?: unknown;
        payload?: unknown;
        message?: unknown;
        msg?: unknown;
      };
      const body =
        typeof parsed.payload === 'string'
          ? parsed.payload
          : typeof parsed.message === 'string'
            ? parsed.message
            : typeof parsed.msg === 'string'
              ? parsed.msg
              : '';
      if (!body.trim()) return null;
      return {
        level: normalizeLevel(
          typeof parsed.type === 'string'
            ? parsed.type
            : typeof parsed.level === 'string'
              ? parsed.level
              : 'info',
        ),
        message: body,
      };
    } catch {
      // Not JSON after all — fall through to the logfmt path.
    }
  }

  const level = extractField(line, 'level') ?? extractField(line, 'lvl');
  const message = extractField(line, 'msg') ?? extractField(line, 'message');

  if (!message) return { level: normalizeLevel(level ?? 'info'), message: line };

  return { level: normalizeLevel(level ?? 'info'), message };
}

function formatClock(iso: string): string {
  const stamp = Date.parse(iso);
  if (Number.isNaN(stamp)) return iso.slice(11, 23);
  const date = new Date(stamp);
  const pad = (value: number, width = 2) => String(value).padStart(width, '0');
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}.${pad(
    date.getMilliseconds(),
    3,
  )}`;
}

interface LevelVisual {
  row: string;
  tag: string;
  icon: typeof Info;
}

const LEVEL_VISUALS: Record<CanonicalLevel, LevelVisual> = {
  debug: {
    row: 'text-muted-foreground',
    tag: 'bg-secondary text-muted-foreground',
    icon: Bug,
  },
  info: {
    row: 'text-foreground',
    tag: 'bg-sky-500/10 text-sky-600 dark:text-sky-400',
    icon: Info,
  },
  warning: {
    row: 'text-amber-700 dark:text-amber-300',
    tag: 'bg-amber-500/10 text-amber-600 dark:text-amber-400',
    icon: TriangleAlert,
  },
  error: {
    row: 'text-rose-700 dark:text-rose-300',
    tag: 'bg-rose-500/10 text-rose-600 dark:text-rose-400',
    icon: AlertCircle,
  },
};

/* ------------------------------------------------------------------------- *
 * Page
 * ------------------------------------------------------------------------- */

export default function Logs() {
  const [logs, setLogs] = useState<LogEntry[]>([]);
  const [levelFilter, setLevelFilter] = useState<LevelFilter>('all');
  const [query, setQuery] = useState('');
  const [autoScroll, setAutoScroll] = useState(true);
  const [streaming, setStreaming] = useState(true);

  const listRef = useRef<HTMLDivElement | null>(null);
  const sequence = useRef(0);
  const streamPaused = useRef(false);
  const seenConnections = useRef<Set<string>>(new Set());
  const seenCoreLines = useRef<Set<string>>(new Set());
  const coreRunning = useRef<boolean | null>(null);

  useEffect(() => {
    streamPaused.current = !streaming;
  }, [streaming]);

  const makeEntry = useCallback(
    (level: CanonicalLevel, message: string, source = 'mihomo'): LogEntry => {
      sequence.current += 1;
      return {
        id: `log-${sequence.current}`,
        time: new Date().toISOString(),
        level,
        message,
        source,
      };
    },
    [],
  );

  const push = useCallback((entries: LogEntry[]) => {
    if (streamPaused.current || entries.length === 0) return;
    setLogs((prev) => {
      const next = [...prev, ...entries];
      return next.length > MAX_ENTRIES ? next.slice(next.length - MAX_ENTRIES) : next;
    });
  }, []);

  /* ---- source 1: forwarded log events ---------------------------------- */

  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<unknown>).detail;
      if (!detail) return;
      if (typeof detail === 'string') {
        push([makeEntry('info', detail, 'app')]);
        return;
      }
      if (typeof detail === 'object') {
        const candidate = detail as Partial<LogEntry>;
        if (typeof candidate.message !== 'string') return;
        sequence.current += 1;
        push([
          {
            id: candidate.id ?? `log-${sequence.current}`,
            time: candidate.time ?? new Date().toISOString(),
            level: candidate.level ?? 'info',
            message: candidate.message,
            source: candidate.source ?? 'mihomo',
          },
        ]);
      }
    };

    window.addEventListener('clash-log', handler as EventListener);
    return () => window.removeEventListener('clash-log', handler as EventListener);
  }, [makeEntry, push]);

  /* ---- source 2: connection diff -> rule matching lines ---------------- */

  useEffect(() => {
    let cancelled = false;

    const poll = async () => {
      try {
        const payload = await tauriApi.mihomoGetConnections();
        if (cancelled) return;
        const current = new Map((payload.connections ?? []).map((item) => [item.id, item]));
        const lines: LogEntry[] = [];

        for (const [id, connection] of current) {
          if (seenConnections.current.has(id)) continue;
          seenConnections.current.add(id);

          const target =
            connection.metadata.host ||
            connection.metadata.sniffHost ||
            connection.metadata.destinationIP ||
            'unknown';
          const port = connection.metadata.destinationPort
            ? `:${connection.metadata.destinationPort}`
            : '';
          const chain = (connection.chains ?? []).join(' --> ');
          const matched = `${connection.rule}${
            connection.rulePayload ? `(${connection.rulePayload})` : ''
          }`;
          lines.push(
            makeEntry(
              'info',
              `[${(connection.metadata.network ?? 'tcp').toUpperCase()}] ${target}${port} --> ${
                chain || 'DIRECT'
              } match ${matched}`,
            ),
          );
        }

        for (const id of [...seenConnections.current]) {
          if (current.has(id)) continue;
          seenConnections.current.delete(id);
          lines.push(makeEntry('debug', `[CLOSED] ${id.slice(0, 12)} 连接已关闭`));
        }

        push(lines);
      } catch (err) {
        if (!cancelled) {
          push([
            makeEntry(
              'warning',
              `读取连接失败：${err instanceof Error ? err.message : String(err)}`,
              'controller',
            ),
          ]);
        }
      }
    };

    void poll();
    const timer = window.setInterval(() => void poll(), CONNECTION_POLL_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [makeEntry, push]);

  /* ---- source 3: core lifecycle ---------------------------------------- */

  useEffect(() => {
    let cancelled = false;

    const check = async () => {
      try {
        const status = await tauriApi.getCoreStatus();
        if (cancelled) return;

        if (coreRunning.current === null) {
          push([
            makeEntry(
              'info',
              `已连接内核 ${status.version || 'unknown'} · ${status.controllerUrl}${
                tauriApi.isMockMode() ? ' · 浏览器预览（mock 数据）' : ''
              }`,
              'app',
            ),
          ]);
          if (!status.coreFound) {
            push([
              makeEntry(
                'warning',
                `未找到 Mihomo 可执行文件：${status.corePath || '(未配置)'} — 请参见设置页的路径提示`,
                'app',
              ),
            ]);
          }
        } else if (coreRunning.current !== status.running) {
          push([
            makeEntry(
              status.running ? 'info' : 'warning',
              status.running
                ? `内核已启动 ${status.version || ''} · uptime ${status.uptimeSeconds}s`
                : `内核已停止${status.lastError ? `：${status.lastError}` : ''}`,
              'app',
            ),
          ]);
        }

        coreRunning.current = status.running;
      } catch {
        /* the controller may be starting; the next tick will retry */
      }
    };

    void check();
    const timer = window.setInterval(() => void check(), CORE_POLL_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [makeEntry, push]);

  /* ---- source 4: the core's own log stream ----------------------------- *
   * `get_core_logs` tails whatever the core wrote to its log file / stdout.
   * Lines are parsed into level + message, deduplicated against everything we
   * already displayed, and appended alongside the connection/status events.
   * ---------------------------------------------------------------------- */

  useEffect(() => {
    let cancelled = false;

    const poll = async () => {
      // Paused means paused: don't even burn the IPC round-trip.
      if (streamPaused.current) return;

      try {
        const lines = await tauriApi.getCoreLogs();
        if (cancelled || !Array.isArray(lines)) return;

        const fresh: LogEntry[] = [];

        for (const raw of lines) {
          if (typeof raw !== 'string') continue;
          const parsed = parseCoreLine(raw);
          if (!parsed || !parsed.message.trim()) continue;

          // Fingerprint on level + message: the core re-emits its tail on every
          // read, and the leading `time=` stamp changes per line.
          const fingerprint = `${parsed.level}\u0000${parsed.message}`;
          if (seenCoreLines.current.has(fingerprint)) continue;

          if (seenCoreLines.current.size >= MAX_SEEN_LINES) {
            // Drop the oldest half rather than clearing outright, so recent
            // duplicates stay suppressed.
            const keep = [...seenCoreLines.current].slice(-Math.floor(MAX_SEEN_LINES / 2));
            seenCoreLines.current = new Set(keep);
          }
          seenCoreLines.current.add(fingerprint);

          fresh.push(makeEntry(parsed.level, parsed.message, 'mihomo'));
        }

        push(fresh);
      } catch {
        // The core may be restarting; the next tick retries silently.
      }
    };

    void poll();
    const timer = window.setInterval(() => void poll(), CORE_LOG_POLL_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [makeEntry, push]);

  /* ---- derived --------------------------------------------------------- */

  const normalized = useMemo(
    () => logs.map((entry) => ({ entry, level: normalizeLevel(entry.level) })),
    [logs],
  );

  const counts = useMemo(() => {
    const result: Record<LevelFilter, number> = {
      all: logs.length,
      debug: 0,
      info: 0,
      warning: 0,
      error: 0,
    };
    for (const item of normalized) result[item.level] += 1;
    return result;
  }, [logs.length, normalized]);

  const visible = useMemo(() => {
    const needle = query.trim().toLowerCase();
    return normalized.filter((item) => {
      if (levelFilter !== 'all' && item.level !== levelFilter) return false;
      if (!needle) return true;
      return (
        item.entry.message.toLowerCase().includes(needle) ||
        (item.entry.source ?? '').toLowerCase().includes(needle) ||
        item.level.includes(needle)
      );
    });
  }, [levelFilter, normalized, query]);

  useEffect(() => {
    if (!autoScroll) return;
    const node = listRef.current;
    if (!node) return;
    node.scrollTop = node.scrollHeight;
  }, [autoScroll, visible.length]);

  const clear = useCallback(() => {
    setLogs([]);
    seenConnections.current.clear();
    seenCoreLines.current.clear();
  }, []);

  /* ---- render ---------------------------------------------------------- */

  return (
    <div className="flex flex-col">
      {/* header */}
      <div className="flex flex-wrap items-start gap-3 px-4 pt-4 sm:px-6 sm:pt-5">
        <div className="mr-auto min-w-0">
          <h1 className="flex items-center gap-2 text-lg leading-tight">
            日志
            <span
              className={[
                'inline-flex items-center gap-1 rounded-full px-1.5 py-0.5 text-[10px] font-medium',
                streaming
                  ? 'bg-emerald-500/10 text-emerald-600 dark:text-emerald-400'
                  : 'bg-secondary text-muted-foreground',
              ].join(' ')}
            >
              <span
                className={[
                  'size-1.5 rounded-full',
                  streaming ? 'animate-pulse-soft bg-emerald-500' : 'bg-muted-foreground',
                ].join(' ')}
              />
              {streaming ? 'LIVE' : '已冻结'}
            </span>
          </h1>
          <p className="mt-0.5 text-xs text-muted-foreground">
            {logs.length} 条 · 内核事件与规则命中 · 最多保留 {MAX_ENTRIES} 条
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            className="btn btn-secondary"
            onClick={() => setStreaming((prev) => !prev)}
            title={streaming ? '冻结日志输出' : '恢复日志输出'}
          >
            {streaming ? (
              <Pause className="size-4" strokeWidth={1.9} />
            ) : (
              <Play className="size-4" strokeWidth={1.9} />
            )}
            {streaming ? '暂停' : '继续'}
          </button>
          <button
            type="button"
            className="btn btn-secondary"
            onClick={() => setAutoScroll((prev) => !prev)}
            title="自动滚动到最新一行"
          >
            <ArrowDownToLine
              className={autoScroll ? 'size-4 text-primary' : 'size-4'}
              strokeWidth={1.9}
            />
            {autoScroll ? '自动滚动' : '滚动已关'}
          </button>
          <button
            type="button"
            className="btn btn-secondary"
            onClick={clear}
            disabled={logs.length === 0}
          >
            <Trash2 className="size-4" strokeWidth={1.9} />
            清空
          </button>
        </div>
      </div>

      {/* filters */}
      <div className="mt-3 flex flex-wrap items-center gap-2 px-4 sm:px-6">
        <div className="scroll-area-thin flex items-center gap-1 overflow-x-auto">
          {LEVEL_FILTERS.map((option) => {
            const active = levelFilter === option.id;
            const total = counts[option.id];
            return (
              <button
                key={option.id}
                type="button"
                onClick={() => setLevelFilter(option.id)}
                className={[
                  'shrink-0 rounded-md border px-2.5 py-1 text-xs transition',
                  active
                    ? 'border-primary/60 bg-primary/10 text-primary'
                    : 'border-border bg-card text-muted-foreground hover:text-foreground',
                ].join(' ')}
              >
                {option.label}
                <span
                  className={active ? 'ml-1 text-primary/70' : 'ml-1 text-muted-foreground/70'}
                >
                  {total}
                </span>
              </button>
            );
          })}
        </div>

        <label className="relative ml-auto min-w-[160px] flex-1 sm:max-w-xs">
          <Search
            className="pointer-events-none absolute left-2.5 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
            strokeWidth={1.9}
          />
          <input
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder="搜索日志内容…"
            className="input h-8 py-1 pl-8 text-xs"
            spellCheck={false}
          />
        </label>
      </div>

      {/* stream */}
      <div
        ref={listRef}
        className="scroll-area scroll-area-thin mx-4 mb-4 mt-3 h-[calc(100vh-230px)] min-h-[320px] overflow-auto rounded-lg border border-border bg-card font-mono text-[11px] leading-relaxed sm:mx-6 sm:mb-5"
      >
        {visible.length === 0 ? (
          <div className="flex h-full min-h-[220px] flex-col items-center justify-center gap-2 font-sans text-center">
            <Info className="size-6 text-muted-foreground" strokeWidth={1.6} />
            <p className="text-xs text-muted-foreground">
              {logs.length === 0 ? '等待内核日志…' : '没有符合筛选条件的日志'}
            </p>
            {logs.length === 0 && (
              <p className="max-w-sm px-4 text-[11px] text-muted-foreground/80">
                打开任意联网应用即可看到规则命中记录；内核启停事件也会记录在这里。
              </p>
            )}
          </div>
        ) : (
          <div className="divide-y divide-border/50">
            {visible.map(({ entry, level }) => {
              const visual = LEVEL_VISUALS[level];
              const Icon = visual.icon;
              return (
                <div
                  key={entry.id ?? `${entry.time}-${entry.message.slice(0, 24)}`}
                  className={['flex items-start gap-2 px-2.5 py-1.5', visual.row].join(' ')}
                >
                  <span className="shrink-0 select-text pt-[1px] text-muted-foreground/70">
                    {formatClock(entry.time)}
                  </span>
                  <span
                    className={[
                      'inline-flex shrink-0 items-center gap-1 rounded px-1 py-[1px] text-[10px] font-medium uppercase',
                      visual.tag,
                    ].join(' ')}
                  >
                    <Icon className="size-2.5" strokeWidth={2.6} />
                    {level}
                  </span>
                  {entry.source && (
                    <span className="hidden shrink-0 text-[10px] text-muted-foreground/70 sm:inline">
                      {entry.source}
                    </span>
                  )}
                  <span className="selectable min-w-0 flex-1 whitespace-pre-wrap break-words">
                    {entry.message}
                  </span>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}
