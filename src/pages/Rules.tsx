/**
 * Rules — 生效规则 / 自定义规则 / 规则集合。
 *
 * Clash Verge Rev / Clash Party parity:
 *  - 生效规则：内核当前实际匹配的规则链，`PROCESS-NAME` / `PROCESS-PATH`
 *    （应用分流）单独置顶高亮，用户肉眼即可确认注入成功。
 *  - 自定义规则：图形化 CRUD 编辑器，落盘后立刻热重载。
 *  - 规则集合：rule-providers 列表 + 单个集合更新。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  ArrowDown,
  ArrowUp,
  Check,
  Filter,
  Layers,
  ListChecks,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  Search,
  Trash2,
  Workflow,
  X,
} from 'lucide-react';

import { tauriApi } from '../services/tauriApi';
import type { ClashRule, RuleProvider, UserRule } from '../types/clash';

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
  return '操作失败，请确认 Mihomo 内核正在运行';
}

function targetClass(proxy: string): string {
  const target = (proxy ?? '').toUpperCase();
  if (target === 'REJECT' || target === 'REJECT-DROP') return 'badge badge-reject';
  if (target === 'DIRECT') return 'badge badge-direct';
  return 'badge badge-proxy';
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

function behaviorLabel(behavior: string | undefined): string {
  switch ((behavior ?? '').toLowerCase()) {
    case 'domain':
      return '域名';
    case 'ipcidr':
      return 'IP CIDR';
    case 'classical':
      return '经典';
    default:
      return behavior || '未知';
  }
}

type TabId = 'active' | 'user' | 'providers';

const TABS: Array<{ id: TabId; label: string }> = [
  { id: 'active', label: '生效规则' },
  { id: 'user', label: '自定义规则' },
  { id: 'providers', label: '规则集合' },
];

/** Rule types offered by the graphical editor (Mihomo-valid). */
const RULE_TYPES = [
  'DOMAIN',
  'DOMAIN-SUFFIX',
  'DOMAIN-KEYWORD',
  'DOMAIN-REGEX',
  'IP-CIDR',
  'IP-CIDR6',
  'GEOIP',
  'GEOSITE',
  'PROCESS-NAME',
  'PROCESS-PATH',
  'SRC-IP-CIDR',
  'DST-PORT',
  'SRC-PORT',
  'NETWORK',
  'MATCH',
];

const BASE_TARGETS = ['PROXY', 'DIRECT', 'REJECT'];

function newRuleId(): string {
  return `rule-${Date.now().toString(36)}${Math.random().toString(36).slice(2, 5)}`;
}

/* ------------------------------------------------------------------------- *
 * Active-rule row
 * ------------------------------------------------------------------------- */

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
  const [tab, setTab] = useState<TabId>('active');

  /* ---- active rules ---------------------------------------------------- */

  const [rules, setRules] = useState<ClashRule[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [typeFilter, setTypeFilter] = useState('ALL');
  const [limit, setLimit] = useState(200);

  /* ---- user rules editor ----------------------------------------------- */

  const [userRules, setUserRules] = useState<UserRule[] | null>(null);
  const [userLoading, setUserLoading] = useState(false);
  const [userSaving, setUserSaving] = useState(false);
  const [userDirty, setUserDirty] = useState(false);

  /* ---- rule providers -------------------------------------------------- */

  const [providers, setProviders] = useState<RuleProvider[] | null>(null);
  const [providersLoading, setProvidersLoading] = useState(false);
  const [providerBusy, setProviderBusy] = useState<Record<string, boolean>>({});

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

  /* ---- loads ------------------------------------------------------------ */

  const load = useCallback(async (silent = false) => {
    if (!silent) setLoading(true);
    try {
      const list = await tauriApi.mihomoGetRules();
      // Defence in depth: a malformed backend payload must never reach render.
      setRules(Array.isArray(list) ? list : []);
      setError(null);
    } catch (err) {
      setError(errorText(err));
      setRules((prev) => prev ?? []);
    } finally {
      if (!silent) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const loadUserRules = useCallback(async () => {
    setUserLoading(true);
    try {
      const list = await tauriApi.getUserRules();
      setUserRules(list);
      setUserDirty(false);
      setError(null);
    } catch (err) {
      notify(errorText(err), 'err');
    } finally {
      setUserLoading(false);
    }
  }, [notify]);

  useEffect(() => {
    if (tab !== 'user' || userRules !== null) return;
    void loadUserRules();
    // Only the first visit needs a fetch; the draft is edited locally afterwards.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab]);

  const loadProviders = useCallback(async (silent = false) => {
    if (!silent) setProvidersLoading(true);
    try {
      const payload = await tauriApi.mihomoGetRuleProviders();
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
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab]);

  /* ---- cross-page sync -------------------------------------------------- *
   * AppProxy edits, user-rule saves and profile switches all rebuild the
   * runtime rule list. Without this listener the tab silently kept a stale
   * snapshot until the user navigated away and back.
   * ---------------------------------------------------------------------- */

  const reloadTimer = useRef<number | null>(null);
  const userRulesDirty = useRef(false);
  userRulesDirty.current = userDirty;

  useEffect(() => {
    const handler = () => {
      if (reloadTimer.current) window.clearTimeout(reloadTimer.current);
      reloadTimer.current = window.setTimeout(() => {
        reloadTimer.current = null;
        void load(true);
        // Never clobber an in-progress local draft of the user rule list.
        if (tab === 'user' && !userRulesDirty.current) void loadUserRules();
        if (tab === 'providers') void loadProviders(true);
      }, 250);
    };

    window.addEventListener('clash-state-changed', handler);
    return () => {
      window.removeEventListener('clash-state-changed', handler);
      if (reloadTimer.current) {
        window.clearTimeout(reloadTimer.current);
        reloadTimer.current = null;
      }
    };
  }, [load, loadProviders, loadUserRules, tab]);

  /* ---- derived --------------------------------------------------------- */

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

  const targetOptions = useMemo(() => {
    const set = new Set<string>(BASE_TARGETS);
    for (const rule of rules ?? []) {
      const target = (rule.proxy ?? '').trim();
      if (target) set.add(target);
    }
    return [...set];
  }, [rules]);

  const enabledUserRules = (userRules ?? []).filter((rule) => rule.enabled).length;

  /* ---- user-rule mutations --------------------------------------------- */

  const patchRule = useCallback((id: string, patch: Partial<UserRule>) => {
    setUserRules((prev) =>
      prev ? prev.map((rule) => (rule.id === id ? { ...rule, ...patch } : rule)) : prev,
    );
    setUserDirty(true);
  }, []);

  const addRule = useCallback(() => {
    const draft: UserRule = {
      id: newRuleId(),
      ruleType: 'DOMAIN-SUFFIX',
      payload: '',
      target: 'PROXY',
      enabled: true,
      comment: '',
    };
    setUserRules((prev) => (prev ? [...prev, draft] : [draft]));
    setUserDirty(true);
  }, []);

  const removeRule = useCallback((id: string) => {
    setUserRules((prev) => (prev ? prev.filter((rule) => rule.id !== id) : prev));
    setUserDirty(true);
  }, []);

  const moveRule = useCallback((id: string, direction: -1 | 1) => {
    setUserRules((prev) => {
      if (!prev) return prev;
      const index = prev.findIndex((rule) => rule.id === id);
      if (index < 0) return prev;
      const next = index + direction;
      if (next < 0 || next >= prev.length) return prev;
      const list = [...prev];
      const [moved] = list.splice(index, 1);
      list.splice(next, 0, moved);
      return list;
    });
    setUserDirty(true);
  }, []);

  const persistUserRules = useCallback(async () => {
    if (!userRules) return;
    setUserSaving(true);
    try {
      const saved = await tauriApi.saveUserRules(userRules);
      setUserRules(saved);
      setUserDirty(false);
      window.dispatchEvent(new Event('clash-state-changed'));
      notify('自定义规则已保存，Mihomo 已热重载');
      await load(true);
    } catch (err) {
      notify(errorText(err), 'err');
    } finally {
      setUserSaving(false);
    }
  }, [load, notify, userRules]);

  /* ---- provider mutations ---------------------------------------------- */

  const updateProvider = useCallback(
    async (provider: RuleProvider) => {
      setProviderBusy((prev) => ({ ...prev, [provider.name]: true }));
      try {
        const ok = await tauriApi.mihomoUpdateRuleProvider(provider.name);
        if (!ok) throw new Error(`规则集合「${provider.name}」未响应`);
        await loadProviders(true);
        window.dispatchEvent(new Event('clash-state-changed'));
        notify(`已更新规则集合「${provider.name}」`);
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

  const refreshing =
    tab === 'active' ? loading : tab === 'user' ? userLoading : providersLoading;

  return (
    <div className="scroll-area h-full">
      <div className="mx-auto w-full max-w-[1200px] px-4 py-4 sm:px-6 sm:py-5">
        {/* header */}
        <div className="flex flex-wrap items-start gap-3">
          <div className="mr-auto min-w-0">
            <h1 className="text-lg leading-tight">规则</h1>
            <p className="mt-0.5 text-xs text-muted-foreground">
              {tab === 'active'
                ? rules
                  ? `${rules.length} 条生效规则 · ${processRules.length} 条应用分流`
                  : loading
                    ? '正在读取规则…'
                    : '暂无规则'
                : tab === 'user'
                  ? userRules
                    ? `${userRules.length} 条自定义规则 · ${enabledUserRules} 条启用${
                        userDirty ? ' · 有未保存改动' : ''
                      }`
                    : userLoading
                      ? '正在读取自定义规则…'
                      : '尚未读取'
                  : providers
                    ? `${providers.length} 个规则集合 · ${providers.reduce(
                        (total, item) => total + (item.ruleCount ?? 0),
                        0,
                      )} 条规则`
                    : providersLoading
                      ? '正在读取规则集合…'
                      : '暂无规则集合'}
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {tab === 'active' && processRules.length > 0 && (
              <span className="badge badge-proxy">
                <Workflow className="size-3" strokeWidth={2.4} /> 应用分流已生效
              </span>
            )}
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() =>
                tab === 'active'
                  ? void load()
                  : tab === 'user'
                    ? void loadUserRules()
                    : void loadProviders()
              }
              disabled={refreshing}
            >
              <RefreshCw className={refreshing ? 'size-4 animate-spin' : 'size-4'} strokeWidth={1.9} />
              刷新
            </button>
            {tab === 'user' && (
              <button
                type="button"
                className="btn btn-primary"
                onClick={() => void persistUserRules()}
                disabled={userSaving || !userDirty || !userRules}
              >
                {userSaving ? (
                  <Loader2 className="size-4 animate-spin" strokeWidth={1.9} />
                ) : (
                  <Save className="size-4" strokeWidth={1.9} />
                )}
                保存并热重载
              </button>
            )}
          </div>
        </div>

        {/* sub-tab switcher */}
        <div className="mt-3 flex flex-wrap items-center gap-2">
          <div className="flex items-center gap-0.5 rounded-md bg-secondary p-0.5">
            {TABS.map((item) => {
              const activeTab = tab === item.id;
              const Icon = item.id === 'active' ? ListChecks : item.id === 'user' ? Pencil : Layers;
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
                  <Icon className="size-3.5" strokeWidth={2.1} />
                  {item.label}
                </button>
              );
            })}
          </div>
          {tab === 'user' && userDirty && (
            <span className="badge bg-amber-500/10 text-amber-600 dark:text-amber-400">
              草稿未保存
            </span>
          )}
        </div>

        {error && (
          <div className="mt-3 flex items-start gap-2 rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-600 dark:text-rose-400">
            <AlertCircle className="mt-0.5 size-3.5 shrink-0" strokeWidth={2} />
            <span className="min-w-0 break-words">{error}</span>
          </div>
        )}

        {/* ---------------- 生效规则 ---------------- */}
        {tab === 'active' && (
          <>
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
                  const activeType = typeFilter === type;
                  const process = PROCESS_RULE.test(type);
                  return (
                    <button
                      key={type}
                      type="button"
                      onClick={() => setTypeFilter(activeType ? 'ALL' : type)}
                      className={[
                        'shrink-0 rounded-md border px-2.5 py-1 font-mono text-[11px] transition',
                        activeType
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
          </>
        )}

        {/* ---------------- 自定义规则 ---------------- */}
        {tab === 'user' && (
          <>
            <div className="mt-4 flex flex-wrap items-center gap-2">
              <button type="button" className="btn btn-primary" onClick={addRule}>
                <Plus className="size-4" strokeWidth={2} />
                新增规则
              </button>
              <button
                type="button"
                className="btn btn-secondary"
                onClick={() => void loadUserRules()}
                disabled={userLoading || userSaving}
                title="放弃本地草稿并重新读取已保存的规则"
              >
                <RotateCcw
                  className={userLoading ? 'size-4 animate-spin' : 'size-4'}
                  strokeWidth={2}
                />
                重新读取
              </button>
              <span className="ml-auto text-[11px] text-muted-foreground">
                规则自上而下匹配，保存后立刻写入内核并热重载
              </span>
            </div>

            {userLoading && !userRules ? (
              <div className="mt-3 space-y-1.5">
                {Array.from({ length: 4 }, (_, index) => (
                  <div
                    key={index}
                    className="h-[46px] animate-pulse-soft rounded-md border border-border bg-card"
                  />
                ))}
              </div>
            ) : !userRules || userRules.length === 0 ? (
              <div className="mt-3 flex flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-border py-14 text-center">
                <ListChecks className="size-7 text-muted-foreground" strokeWidth={1.6} />
                <p className="text-sm">还没有自定义规则</p>
                <p className="max-w-sm px-4 text-xs text-muted-foreground">
                  自建规则会插到订阅规则之前，用来覆盖机场的分流策略，例如把某个域名固定走某个节点组。
                </p>
                <button type="button" className="btn btn-primary mt-1" onClick={addRule}>
                  <Plus className="size-4" strokeWidth={2} /> 新增第一条规则
                </button>
              </div>
            ) : (
              <ul className="mt-3 space-y-1.5">
                {userRules.map((rule, index) => {
                  const options = targetOptions.includes(rule.target)
                    ? targetOptions
                    : [rule.target, ...targetOptions];
                  const needsPayload = rule.ruleType !== 'MATCH';
                  return (
                    <li
                      key={rule.id}
                      className={[
                        'card flex flex-wrap items-center gap-1.5 px-2 py-2 transition',
                        rule.enabled ? '' : 'opacity-60',
                      ].join(' ')}
                    >
                      <span className="w-6 shrink-0 text-center font-mono text-[10px] text-muted-foreground">
                        {index + 1}
                      </span>

                      <button
                        type="button"
                        onClick={() => patchRule(rule.id, { enabled: !rule.enabled })}
                        aria-pressed={rule.enabled}
                        title={rule.enabled ? '点击停用该规则' : '点击启用该规则'}
                        className={[
                          'grid size-6 shrink-0 place-items-center rounded-md border transition',
                          rule.enabled
                            ? 'border-primary bg-primary text-primary-foreground'
                            : 'border-input text-muted-foreground',
                        ].join(' ')}
                      >
                        {rule.enabled ? (
                          <Check className="size-3.5" strokeWidth={3} />
                        ) : (
                          <X className="size-3.5" strokeWidth={2.6} />
                        )}
                      </button>

                      <select
                        className="input h-8 w-[142px] shrink-0 py-0 font-mono text-[11px]"
                        value={rule.ruleType}
                        onChange={(event) => patchRule(rule.id, { ruleType: event.target.value })}
                      >
                        {RULE_TYPES.map((type) => (
                          <option key={type} value={type}>
                            {type}
                          </option>
                        ))}
                        {!RULE_TYPES.includes(rule.ruleType) && (
                          <option value={rule.ruleType}>{rule.ruleType}</option>
                        )}
                      </select>

                      <input
                        className="input h-8 min-w-[140px] flex-1 py-0 font-mono text-[11px]"
                        value={rule.payload}
                        placeholder={needsPayload ? '匹配内容，如 openai.com' : 'MATCH 无需匹配内容'}
                        disabled={!needsPayload}
                        spellCheck={false}
                        onChange={(event) => patchRule(rule.id, { payload: event.target.value })}
                      />

                      <select
                        className="input h-8 w-[124px] shrink-0 py-0 font-mono text-[11px]"
                        value={rule.target}
                        onChange={(event) => patchRule(rule.id, { target: event.target.value })}
                      >
                        {options.map((target) => (
                          <option key={target} value={target}>
                            {target}
                          </option>
                        ))}
                      </select>

                      <input
                        className="input hidden h-8 w-[160px] shrink-0 py-0 text-[11px] lg:block"
                        value={rule.comment ?? ''}
                        placeholder="备注（可选）"
                        onChange={(event) => patchRule(rule.id, { comment: event.target.value })}
                      />

                      <div className="ml-auto flex shrink-0 items-center gap-0.5">
                        <button
                          type="button"
                          className="btn btn-ghost size-7 p-0"
                          title="上移（优先级更高）"
                          disabled={index === 0}
                          onClick={() => moveRule(rule.id, -1)}
                        >
                          <ArrowUp className="size-3.5" strokeWidth={2.2} />
                        </button>
                        <button
                          type="button"
                          className="btn btn-ghost size-7 p-0"
                          title="下移（优先级更低）"
                          disabled={index === userRules.length - 1}
                          onClick={() => moveRule(rule.id, 1)}
                        >
                          <ArrowDown className="size-3.5" strokeWidth={2.2} />
                        </button>
                        <button
                          type="button"
                          className="btn btn-ghost size-7 p-0 text-muted-foreground hover:text-danger"
                          title="删除规则"
                          onClick={() => removeRule(rule.id)}
                        >
                          <Trash2 className="size-3.5" strokeWidth={2.2} />
                        </button>
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}

            <div className="mt-3 flex flex-wrap items-center gap-2 rounded-md bg-secondary px-3 py-2 text-[11px] leading-relaxed text-muted-foreground">
              <span className="min-w-0 flex-1">
                支持 DOMAIN / DOMAIN-SUFFIX / DOMAIN-KEYWORD / IP-CIDR / GEOIP / GEOSITE / PROCESS-NAME
                等类型；目标可以是 PROXY、DIRECT、REJECT 或任意策略组名。停用的规则会保留但不写入内核。
              </span>
              <button
                type="button"
                className="btn btn-primary shrink-0"
                onClick={() => void persistUserRules()}
                disabled={userSaving || !userDirty || !userRules}
              >
                {userSaving ? (
                  <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
                ) : (
                  <Save className="size-3.5" strokeWidth={2.2} />
                )}
                保存并热重载
              </button>
            </div>
          </>
        )}

        {/* ---------------- 规则集合 ---------------- */}
        {tab === 'providers' && (
          <>
            {providersLoading && !providers ? (
              <div className="mt-4 space-y-2">
                {Array.from({ length: 3 }, (_, index) => (
                  <div
                    key={index}
                    className="h-[74px] animate-pulse-soft rounded-lg border border-border bg-card"
                  />
                ))}
              </div>
            ) : !providers || providers.length === 0 ? (
              <div className="mt-4 flex flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-border py-14 text-center">
                <Layers className="size-7 text-muted-foreground" strokeWidth={1.6} />
                <p className="text-sm">当前配置没有 rule-providers</p>
                <p className="max-w-sm px-4 text-xs text-muted-foreground">
                  使用 RULE-SET + rule-providers 的订阅会在这里列出；内联规则不会产生规则集合。
                </p>
              </div>
            ) : (
              <ul className="mt-4 space-y-2">
                {providers.map((provider) => {
                  const busy = Boolean(providerBusy[provider.name]);
                  return (
                    <li key={provider.name} className="card px-3 py-2.5 sm:px-4">
                      <div className="flex flex-wrap items-center gap-3">
                        <span className="grid size-8 shrink-0 place-items-center rounded-md bg-secondary text-muted-foreground">
                          <Layers className="size-4" strokeWidth={1.9} />
                        </span>

                        <div className="min-w-0 flex-1">
                          <div className="flex flex-wrap items-center gap-2">
                            <h3 className="truncate text-sm font-semibold">{provider.name}</h3>
                            <span className="badge bg-secondary text-muted-foreground">
                              {behaviorLabel(provider.behavior)}
                            </span>
                            <span className="badge bg-secondary text-muted-foreground">
                              {vehicleLabel(provider.vehicleType)}
                            </span>
                            <span className="badge badge-proxy">
                              {provider.ruleCount ?? 0} 条规则
                            </span>
                          </div>
                          <p className="mt-0.5 text-[11px] text-muted-foreground">
                            更新于 {formatWhen(provider.updatedAt)}
                          </p>
                        </div>

                        <button
                          type="button"
                          className="btn btn-primary shrink-0"
                          disabled={busy}
                          onClick={() => void updateProvider(provider)}
                        >
                          {busy ? (
                            <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
                          ) : (
                            <RefreshCw className="size-3.5" strokeWidth={2} />
                          )}
                          更新集合
                        </button>
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}

            <p className="mt-3 text-[11px] leading-relaxed text-muted-foreground">
              「更新集合」会重新拉取该 rule-provider 的内容并让 Mihomo 立即热重载；
              RULE-SET 引用的规则无需重启内核即可生效。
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
