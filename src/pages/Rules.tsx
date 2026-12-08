/**
 * Rules — the profile rule list, with the injected per-app rules pinned on top.
 *
 * Owned by Worker D. The whole point of this screen is *verification*: a user
 * who configured per-app routing must be able to see, with their own eyes, that
 * `PROCESS-NAME` / `PROCESS-PATH` rules exist ahead of the profile rules.
 */
import { useCallback, useEffect, useMemo, useState } from 'react';
import { AlertCircle, Filter, Loader2, RefreshCw, Search, Workflow } from 'lucide-react';

import { tauriApi } from '../services/tauriApi';
import type { ClashRule } from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Local helpers
 * ------------------------------------------------------------------------- */

const PROCESS_RULE = /^PROCESS-(NAME|PATH)$/i;

function isProcessRule(rule: ClashRule): boolean {
  return PROCESS_RULE.test(rule.type ?? '');
}

function errorText(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === 'string') return err;
  return '读取规则失败，请确认 Mihomo 内核正在运行';
}

function targetClass(proxy: string): string {
  const target = (proxy ?? '').toUpperCase();
  if (target === 'REJECT' || target === 'REJECT-DROP') return 'badge badge-reject';
  if (target === 'DIRECT') return 'badge badge-direct';
  return 'badge badge-proxy';
}

interface RuleRowProps {
  rule: ClashRule;
  position: number;
  highlighted?: boolean;
}

function RuleRow({ rule, position, highlighted }: RuleRowProps) {
  return (
    <div
      className={[
        'flex flex-wrap items-center gap-x-2 gap-y-1 border-b border-border/60 px-3 py-2 transition last:border-b-0',
        highlighted
          ? 'border-l-2 border-l-primary bg-primary/[0.05] hover:bg-primary/[0.08]'
          : 'hover:bg-card-hover',
      ].join(' ')}
    >
      <span className="hidden w-8 shrink-0 text-right font-mono text-[10px] text-muted-foreground sm:block">
        {position}
      </span>
      <span
        className={[
          'shrink-0 rounded px-1.5 py-0.5 font-mono text-[10px] font-medium',
          highlighted ? 'bg-primary/15 text-primary' : 'bg-secondary text-muted-foreground',
        ].join(' ')}
      >
        {rule.type}
      </span>
      <span
        className="min-w-0 flex-1 truncate font-mono text-[11px] text-foreground"
        title={rule.payload || rule.type}
      >
        {rule.payload || '—'}
      </span>
      <span className={targetClass(rule.proxy)}>{rule.proxy || '—'}</span>
      <span className="hidden w-12 shrink-0 text-right font-mono text-[10px] text-muted-foreground sm:block">
        {rule.size ?? 0}
      </span>
    </div>
  );
}

/* ------------------------------------------------------------------------- *
 * Page
 * ------------------------------------------------------------------------- */

export default function Rules() {
  const [rules, setRules] = useState<ClashRule[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [typeFilter, setTypeFilter] = useState('ALL');
  const [limit, setLimit] = useState(200);

  const load = useCallback(async (silent = false) => {
    if (!silent) setLoading(true);
    try {
      const list = await tauriApi.mihomoGetRules();
      setRules(list);
      setError(null);
    } catch (err) {
      setError(errorText(err));
    } finally {
      if (!silent) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const processRules = useMemo(() => (rules ?? []).filter(isProcessRule), [rules]);

  const typeCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const rule of rules ?? []) {
      const key = rule.type ?? 'UNKNOWN';
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
    return [...counts.entries()]
      .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
      .slice(0, 12);
  }, [rules]);

  // A new search or filter must not keep an old "show more" window.
  useEffect(() => {
    setLimit(200);
  }, [query, typeFilter]);

  const filtered = useMemo(() => {
    const needle = query.trim().toLowerCase();
    return (rules ?? []).filter((rule) => {
      if (typeFilter !== 'ALL' && (rule.type ?? '') !== typeFilter) return false;
      if (!needle) return true;
      return (
        (rule.type ?? '').toLowerCase().includes(needle) ||
        (rule.payload ?? '').toLowerCase().includes(needle) ||
        (rule.proxy ?? '').toLowerCase().includes(needle)
      );
    });
  }, [rules, query, typeFilter]);

  const visibleProcess = useMemo(() => filtered.filter(isProcessRule), [filtered]);
  const rest = useMemo(() => filtered.filter((rule) => !isProcessRule(rule)), [filtered]);

  const visibleRest = rest.slice(0, limit);
  const hiddenRest = Math.max(0, rest.length - visibleRest.length);
  const filtering = query.trim().length > 0 || typeFilter !== 'ALL';

  return (
    <div className="scroll-area h-full">
      <div className="mx-auto w-full max-w-[1200px] px-4 py-4 sm:px-6 sm:py-5">
        {/* header */}
        <div className="flex flex-wrap items-start gap-3">
          <div className="mr-auto min-w-0">
            <h1 className="text-lg leading-tight">规则</h1>
            <p className="mt-0.5 text-xs text-muted-foreground">
              {rules
                ? `${rules.length} 条规则 · ${processRules.length} 条应用分流`
                : loading
                  ? '正在读取规则…'
                  : '暂无规则'}
            </p>
          </div>
          <div className="flex items-center gap-2">
            {processRules.length > 0 && (
              <span className="badge badge-proxy">
                <Workflow className="size-3" strokeWidth={2.4} /> 应用分流已生效
              </span>
            )}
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
          </div>
        </div>

        {error && (
          <div className="mt-3 flex items-start gap-2 rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-600 dark:text-rose-400">
            <AlertCircle className="mt-0.5 size-3.5 shrink-0" strokeWidth={2} />
            <span className="min-w-0 break-words">{error}</span>
          </div>
        )}

        {/* search + type pills */}
        <div className="mt-4 space-y-2">
          <label className="relative block">
            <Search
              className="pointer-events-none absolute left-2.5 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
              strokeWidth={1.9}
            />
            <input
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder="搜索规则类型、匹配内容或策略组…"
              className="input pl-8"
              spellCheck={false}
            />
          </label>

          <div className="scroll-area-thin -mx-1 flex items-center gap-1.5 overflow-x-auto px-1 pb-1">
            <Filter className="mr-0.5 size-3.5 shrink-0 text-muted-foreground" strokeWidth={2} />
            <button
              type="button"
              onClick={() => setTypeFilter('ALL')}
              className={[
                'shrink-0 rounded-md border px-2.5 py-1 text-xs transition',
                typeFilter === 'ALL'
                  ? 'border-primary/60 bg-primary/10 text-primary'
                  : 'border-border bg-card text-muted-foreground hover:text-foreground',
              ].join(' ')}
            >
              全部 {rules?.length ?? 0}
            </button>
            {typeCounts.map(([type, count]) => {
              const active = typeFilter === type;
              const process = PROCESS_RULE.test(type);
              return (
                <button
                  key={type}
                  type="button"
                  onClick={() => setTypeFilter(active ? 'ALL' : type)}
                  className={[
                    'shrink-0 rounded-md border px-2.5 py-1 font-mono text-[11px] transition',
                    active
                      ? 'border-primary/60 bg-primary/10 text-primary'
                      : process
                        ? 'border-primary/30 bg-primary/[0.06] text-foreground hover:border-primary/50'
                        : 'border-border bg-card text-muted-foreground hover:text-foreground',
                  ].join(' ')}
                >
                  {type} {count}
                </button>
              );
            })}
            {filtering && (
              <button
                type="button"
                onClick={() => {
                  setQuery('');
                  setTypeFilter('ALL');
                }}
                className="shrink-0 rounded-md px-2 py-1 text-[11px] text-muted-foreground underline-offset-2 hover:underline"
              >
                清空筛选
              </button>
            )}
          </div>
        </div>

        {/* ---- per-app rules (pinned, highlighted) ---- */}
        {visibleProcess.length > 0 && (
          <section className="mt-4 overflow-hidden rounded-lg border border-primary/40 bg-primary/[0.04]">
            <header className="flex flex-wrap items-center gap-2 border-b border-primary/25 bg-primary/[0.07] px-3 py-2">
              <Workflow className="size-4 text-primary" strokeWidth={2} />
              <h2 className="text-xs font-semibold text-foreground">应用分流</h2>
              <span className="badge bg-primary/15 text-primary">
                {visibleProcess.length} 条 · 位于规则链最前
              </span>
              <span className="ml-auto hidden text-[11px] text-muted-foreground sm:block">
                PROCESS-NAME / PROCESS-PATH → 按进程名或完整路径匹配
              </span>
            </header>
            <div>
              {visibleProcess.map((rule, index) => (
                <RuleRow
                  key={`process-${rule.index ?? index}-${rule.type}-${rule.payload}`}
                  rule={rule}
                  position={index + 1}
                  highlighted
                />
              ))}
            </div>
          </section>
        )}

        {processRules.length === 0 && !loading && (
          <div className="mt-4 flex items-start gap-2 rounded-lg border border-dashed border-border bg-card px-3 py-2.5 text-xs text-muted-foreground">
            <Workflow className="mt-0.5 size-4 shrink-0 text-primary" strokeWidth={1.9} />
            <div className="min-w-0">
              <p className="font-medium text-foreground">尚无应用分流规则</p>
              <p className="mt-0.5 leading-relaxed">
                在「应用分流」页添加应用，或在「连接」页对任意连接点击「代理此应用 / 直连此应用」——
                规则会被注入到规则链最前并立即热重载。
              </p>
            </div>
          </div>
        )}

        {/* ---- profile rules ---- */}
        <section className="card mt-4 overflow-hidden">
          <header className="flex flex-wrap items-center gap-2 border-b border-border px-3 py-2">
            <h2 className="text-xs font-semibold">配置规则</h2>
            <span className="badge bg-secondary text-muted-foreground">{rest.length}</span>
            {filtering && (
              <span className="ml-auto text-[11px] text-muted-foreground">
                筛选中：显示 {visibleRest.length} 条
              </span>
            )}
          </header>

          {loading && !rules ? (
            <div className="space-y-1.5 p-3">
              {Array.from({ length: 8 }, (_, index) => (
                <div key={index} className="h-6 animate-pulse-soft rounded bg-secondary" />
              ))}
            </div>
          ) : rest.length === 0 ? (
            <p className="px-3 py-8 text-center text-xs text-muted-foreground">
              {filtering ? '没有匹配的规则' : '该配置没有普通规则'}
            </p>
          ) : (
            <>
              <div className="hidden items-center gap-2 border-b border-border bg-secondary/40 px-3 py-1.5 text-[10px] uppercase tracking-wide text-muted-foreground sm:flex">
                <span className="w-8 shrink-0 text-right">#</span>
                <span className="w-24 shrink-0">类型</span>
                <span className="min-w-0 flex-1">匹配内容</span>
                <span className="w-20 shrink-0">策略</span>
                <span className="w-12 shrink-0 text-right">命中</span>
              </div>
              <div>
                {visibleRest.map((rule, index) => (
                  <RuleRow
                    key={`rule-${rule.index ?? index}-${rule.type}-${rule.payload}`}
                    rule={rule}
                    position={(rule.index ?? index) + 1}
                  />
                ))}
              </div>
              {hiddenRest > 0 && (
                <div className="border-t border-border px-3 py-2 text-center">
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={() => setLimit((prev) => prev + 300)}
                  >
                    <Loader2 className="size-3.5" strokeWidth={2} />
                    加载更多（还有 {hiddenRest} 条）
                  </button>
                </div>
              )}
            </>
          )}
        </section>

        <p className="mt-3 text-[11px] leading-relaxed text-muted-foreground">
          规则自上而下匹配，第一条命中即生效。应用分流规则由内核在生成运行时配置时插入到最前，
          因此优先级高于订阅配置里的域名 / IP 规则。
        </p>
      </div>
    </div>
  );
}
