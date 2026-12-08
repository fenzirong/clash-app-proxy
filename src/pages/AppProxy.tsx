/**
 * App Proxy — the flagship page: rule-mode per-application routing.
 *
 * Editing model
 *   The page keeps a local `draft` of `AppProxyConfig`; every control mutates the
 *   draft only, so nothing touches the core until “保存并热重载”. `dirty` is a
 *   structural diff against the saved config, and saving hands the draft to
 *   `saveAppProxyConfig`, which persists it, hot-reloads Mihomo, and emits
 *   `clash-state-changed` so every other view re-syncs.
 *
 * The preview panel shows exactly what will be prepended to `rules:` —
 * `computeInjectedRules` locally for instant feedback, and
 * `previewInjectedRules` (the Rust engine) on demand for an authoritative view.
 */
import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  AlertTriangle,
  Ban,
  Boxes,
  Check,
  ChevronDown,
  Code2,
  Compass,
  Cpu,
  Gamepad2,
  Info,
  Layers,
  ListTree,
  MessageSquare,
  Play,
  Plus,
  RefreshCw,
  RotateCw,
  Save,
  Search,
  Shield,
  ShieldCheck,
  Trash2,
  Undo2,
  Upload,
  X,
} from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { useT } from '../i18n';
import { useShallow } from 'zustand/react/shallow';
import { Switch } from '../components/Layout';
import {
  computeInjectedRules,
  isMockMode,
  pickExecutableFile,
  previewInjectedRules,
} from '../services/tauriApi';
import { useAppStore, selectGroupNames } from '../stores/useAppStore';
import type {
  AppCategory,
  AppProxyConfig,
  AppProxyMode,
  AppProxyRule,
  AppRuleAction,
} from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Constants
 * ------------------------------------------------------------------------- */

const MODE_OPTIONS: Array<{
  value: AppProxyMode;
  labelKey: string;
  descKey: string;
  icon: LucideIcon;
}> = [
  {
    value: 'override',
    labelKey: 'appProxy.mode.override',
    descKey: 'appProxy.mode.overrideDesc',
    icon: Layers,
  },
  {
    value: 'whitelist',
    labelKey: 'appProxy.mode.whitelist',
    descKey: 'appProxy.mode.whitelistDesc',
    icon: ShieldCheck,
  },
  {
    value: 'blacklist',
    labelKey: 'appProxy.mode.blacklist',
    descKey: 'appProxy.mode.blacklistDesc',
    icon: Ban,
  },
];

const POLICY_OPTIONS: Array<{
  value: AppRuleAction;
  labelKey: string;
  icon: LucideIcon;
  tone: string;
}> = [
  { value: 'rule', labelKey: 'appProxy.policy.rule', icon: ListTree, tone: 'text-foreground' },
  { value: 'proxy', labelKey: 'appProxy.policy.proxy', icon: Shield, tone: 'text-proxy' },
  { value: 'direct', labelKey: 'appProxy.policy.direct', icon: Play, tone: 'text-direct' },
  { value: 'reject', labelKey: 'appProxy.policy.reject', icon: Ban, tone: 'text-reject' },
];

/**
 * One-line explanation of what the user has to do next in each mode.
 * `override` (自动) keeps the four-way policy pills, while `whitelist`
 * (自定义通过) and `blacklist` (自定义直连) switch every row to a single
 * one-click checkbox — so each hint names the exact control.
 */
const MODE_HINT_KEYS: Record<AppProxyMode, string> = {
  override: 'appProxy.mode.overrideHint',
  whitelist: 'appProxy.mode.whitelistHint',
  blacklist: 'appProxy.mode.blacklistHint',
};

type FilterKey = 'all' | 'running' | 'browser' | 'dev' | 'chat' | 'game' | 'media';

const FILTERS: Array<{ value: FilterKey; labelKey: string }> = [
  { value: 'all', labelKey: 'appProxy.filter.all' },
  { value: 'browser', labelKey: 'appProxy.filter.browser' },
  { value: 'dev', labelKey: 'appProxy.filter.dev' },
  { value: 'chat', labelKey: 'appProxy.filter.chat' },
  { value: 'game', labelKey: 'appProxy.filter.game' },
  { value: 'media', labelKey: 'appProxy.filter.media' },
  { value: 'running', labelKey: 'appProxy.filter.running' },
];

const CATEGORY_ICONS: Record<string, LucideIcon> = {
  browser: Compass,
  dev: Code2,
  chat: MessageSquare,
  game: Gamepad2,
  system: Cpu,
  custom: Boxes,
};

const CATEGORY_KEYS: AppCategory[] = ['browser', 'dev', 'chat', 'game', 'system', 'custom'];
const MEDIA_PATTERN = /(spotify|vlc|music|video|player|media|netflix|potplayer|iina|媒体|音乐|视频)/i;

/** Placeholder for the path field; kept out of JSX to avoid escape surprises. */
const PATH_PLACEHOLDER = 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe';

/* ------------------------------------------------------------------------- *
 * Helpers
 * ------------------------------------------------------------------------- */

const keyOf = (processName: string) => processName.trim().toLowerCase();

function toCategory(value: string): AppCategory {
  return (CATEGORY_KEYS as string[]).includes(value) ? (value as AppCategory) : 'custom';
}

function slug(value: string): string {
  return value.replace(/[^a-zA-Z0-9]+/g, '-').replace(/^-|-$/g, '').toLowerCase() || 'app';
}

function ruleId(processName: string): string {
  return `app-${slug(processName)}-${Math.random().toString(36).slice(2, 6)}`;
}

/** Deterministic per-app accent so the letter avatars feel intentional. */
function appAccent(name: string): { background: string; color: string } {
  let hash = 0;
  for (let index = 0; index < name.length; index += 1) {
    hash = (hash * 31 + name.charCodeAt(index)) % 360;
  }
  return {
    background: `hsl(${hash} 58% 50% / 0.15)`,
    color: `hsl(${hash} 58% 46%)`,
  };
}

interface AppRow {
  processName: string;
  displayName: string;
  processPath?: string;
  category: string;
  isRunning: boolean;
  pid?: number;
  iconDataUrl?: string;
  rule?: AppProxyRule;
}

/* ------------------------------------------------------------------------- *
 * Page
 * ------------------------------------------------------------------------- */

export default function AppProxy() {
  const { t } = useT();

  const storeConfig = useAppStore((state) => state.appProxyConfig);
  const settings = useAppStore((state) => state.settings);
  const discoveredApps = useAppStore((state) => state.discoveredApps);
  const appsLoading = useAppStore((state) => state.appsLoading);
  const saving = useAppStore((state) => state.savingAppProxy);
  const switchingMode = useAppStore((state) => state.switchingMode);
  // `selectGroupNames` derives a fresh array, so it must be shallow-compared —
  // zustand v5 feeds the selector straight to useSyncExternalStore, and an
  // unstable snapshot would re-render on every store tick.
  const groupNames = useAppStore(useShallow(selectGroupNames));
  const saveAppProxyConfig = useAppStore((state) => state.saveAppProxyConfig);
  const refreshDiscoveredApps = useAppStore((state) => state.refreshDiscoveredApps);
  const changeProxyMode = useAppStore((state) => state.changeProxyMode);
  const setTunEnabled = useAppStore((state) => state.setTunEnabled);
  const showToast = useAppStore((state) => state.showToast);

  const [draft, setDraft] = useState<AppProxyConfig | null>(null);
  const [search, setSearch] = useState('');
  const [filter, setFilter] = useState<FilterKey>('all');
  const [configuredOnly, setConfiguredOnly] = useState(false);
  const [manualOpen, setManualOpen] = useState(false);
  const [manual, setManual] = useState({
    displayName: '',
    processName: '',
    executablePath: '',
    category: 'custom' as AppCategory,
  });
  const [manualError, setManualError] = useState<string | null>(null);
  const [backendRules, setBackendRules] = useState<string[] | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [previewOpen, setPreviewOpen] = useState(false);

  const mock = isMockMode();

  /* Re-seed the draft whenever the persisted config changes (mount, save, or
     another page's change arriving through 'clash-state-changed'). */
  useEffect(() => {
    if (storeConfig) setDraft(storeConfig);
  }, [storeConfig]);

  const dirty = useMemo(() => {
    if (!draft || !storeConfig) return false;
    return JSON.stringify(draft) !== JSON.stringify(storeConfig);
  }, [draft, storeConfig]);

  const patch = useCallback((updater: (config: AppProxyConfig) => AppProxyConfig) => {
    setDraft((previous) => (previous ? updater(previous) : previous));
  }, []);

  /* ------------------------------------------------------- rule mutations */

  const upsertPolicy = useCallback(
    (row: AppRow, action: AppRuleAction) => {
      patch((config) => {
        const index = config.rules.findIndex(
          (rule) => keyOf(rule.processName) === keyOf(row.processName),
        );
        const rules = [...config.rules];

        if (index >= 0) {
          const current = rules[index];
          rules[index] = {
            ...current,
            action,
            enabled: true,
            targetGroup:
              action === 'proxy'
                ? current.targetGroup || config.defaultProxyGroup
                : current.targetGroup,
          };
        } else {
          rules.push({
            id: ruleId(row.processName),
            processName: row.processName,
            processPath: row.processPath,
            displayName: row.displayName,
            action,
            targetGroup: action === 'proxy' ? config.defaultProxyGroup : undefined,
            enabled: true,
            matchByPath: false,
            category: toCategory(row.category),
          });
        }

        return { ...config, rules };
      });
    },
    [patch],
  );

  const updateRule = useCallback(
    (processName: string, changes: Partial<AppProxyRule>) => {
      patch((config) => ({
        ...config,
        rules: config.rules.map((rule) =>
          keyOf(rule.processName) === keyOf(processName) ? { ...rule, ...changes } : rule,
        ),
      }));
    },
    [patch],
  );

  const removeRule = useCallback(
    (processName: string) => {
      patch((config) => ({
        ...config,
        rules: config.rules.filter((rule) => keyOf(rule.processName) !== keyOf(processName)),
      }));
    },
    [patch],
  );

  /* ------------------------------------------------------------- app rows */

  const rows = useMemo<AppRow[]>(() => {
    const map = new Map<string, AppRow>();

    for (const app of discoveredApps) {
      map.set(keyOf(app.processName), {
        processName: app.processName,
        displayName: app.name,
        processPath: app.executablePath || undefined,
        category: app.category,
        isRunning: app.isRunning,
        pid: app.pid,
        iconDataUrl: app.iconDataUrl,
      });
    }

    for (const rule of draft?.rules ?? []) {
      const key = keyOf(rule.processName);
      const existing = map.get(key);
      if (existing) {
        map.set(key, { ...existing, rule });
      } else {
        map.set(key, {
          processName: rule.processName,
          displayName: rule.displayName,
          processPath: rule.processPath,
          category: rule.category ?? 'custom',
          isRunning: false,
          rule,
        });
      }
    }

    return [...map.values()].sort((a, b) => {
      if (Boolean(b.rule) !== Boolean(a.rule)) {
        return Number(Boolean(b.rule)) - Number(Boolean(a.rule));
      }
      if (a.isRunning !== b.isRunning) return Number(b.isRunning) - Number(a.isRunning);
      return a.displayName.localeCompare(b.displayName);
    });
  }, [discoveredApps, draft]);

  const visibleRows = useMemo(() => {
    const needle = search.trim().toLowerCase();
    return rows.filter((row) => {
      if (configuredOnly && !row.rule) return false;

      if (filter === 'running') {
        if (!row.isRunning) return false;
      } else if (filter === 'media') {
        const isMedia = row.category === 'system' || MEDIA_PATTERN.test(row.displayName);
        if (!isMedia) return false;
      } else if (filter !== 'all' && row.category !== filter) {
        return false;
      }

      if (!needle) return true;
      return (
        row.displayName.toLowerCase().includes(needle) ||
        row.processName.toLowerCase().includes(needle) ||
        Boolean(row.processPath?.toLowerCase().includes(needle))
      );
    });
  }, [rows, search, filter, configuredOnly]);

  const configuredCount = draft?.rules.filter((rule) => rule.enabled).length ?? 0;

  /**
   * How many apps the current mode actually steers: 自定义通过 counts the enabled
   * `proxy` rules, 自定义直连 counts every enabled rule (the engine forces all of
   * them to DIRECT), and 自动 just mirrors the configured count.
   */
  const quickCheckedCount =
    draft?.rules.filter(
      (rule) => rule.enabled && (draft.mode === 'whitelist' ? rule.action === 'proxy' : true),
    ).length ?? 0;

  /* -------------------------------------------------------------- preview */

  const localRules = useMemo(() => (draft ? computeInjectedRules(draft) : []), [draft]);
  const previewLines = backendRules ?? localRules;

  const loadBackendPreview = useCallback(async () => {
    if (!draft) return;
    setPreviewLoading(true);
    try {
      setBackendRules(await previewInjectedRules(draft));
    } catch {
      setBackendRules(null);
    } finally {
      setPreviewLoading(false);
    }
  }, [draft]);

  /** Drop the cached Rust preview as soon as the draft diverges from it. */
  useEffect(() => {
    if (dirty) setBackendRules(null);
  }, [dirty]);

  /* -------------------------------------------------------------- actions */

  const handleSave = async () => {
    if (!draft) return;
    const ok = await saveAppProxyConfig(draft);
    if (ok) await loadBackendPreview();
  };

  const handlePickExecutable = async () => {
    try {
      const picked = await pickExecutableFile();
      if (!picked) return;
      upsertPolicy(
        {
          processName: picked.processName,
          displayName: picked.name,
          processPath: picked.executablePath || undefined,
          category: picked.category,
          isRunning: picked.isRunning,
          pid: picked.pid,
          iconDataUrl: picked.iconDataUrl,
        },
        'proxy',
      );
      showToast({ key: 'toast.pickedExe', vars: { name: picked.name }, tone: 'success' });
    } catch {
      showToast({ key: 'toast.syncFailed', tone: 'error' });
    }
  };

  const handleRefreshApps = async () => {
    await refreshDiscoveredApps(false);
    showToast({ key: 'toast.appsRefreshed', tone: 'info' });
  };

  const handleManualAdd = () => {
    const processName = manual.processName.trim();
    const displayName = manual.displayName.trim() || processName;

    if (!processName) {
      setManualError(t('appProxy.err.processName'));
      return;
    }

    upsertPolicy(
      {
        processName,
        displayName,
        processPath: manual.executablePath.trim() || undefined,
        category: manual.category,
        isRunning: false,
      },
      'proxy',
    );

    setManual({ displayName: '', processName: '', executablePath: '', category: 'custom' });
    setManualError(null);
    setManualOpen(false);
    showToast({ key: 'toast.appRuleUpdated', tone: 'success' });
  };

  const copyPreview = async () => {
    try {
      await navigator.clipboard.writeText(previewLines.join('\n'));
      showToast({ key: 'toast.copied', tone: 'success' });
    } catch {
      showToast({ key: 'toast.copyFailed', tone: 'error' });
    }
  };

  /* --------------------------------------------------------------- render */

  if (!draft || !settings) {
    return (
      <div className="space-y-4">
        <div className="card h-[104px] animate-pulse-soft bg-secondary/40" />
        <div className="card h-[220px] animate-pulse-soft bg-secondary/40" />
        <div className="card h-[280px] animate-pulse-soft bg-secondary/40" />
        <p className="text-center text-xs text-muted-foreground">{t('common.loading')}</p>
      </div>
    );
  }

  const ruleMode = settings.proxyMode === 'rule';
  const currentModeLabel = settings.proxyMode === 'global' ? t('mode.global') : t('mode.direct');

  return (
    <div className="space-y-4">
      {/* ============================================================ header */}
      <header className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-2">
            <h1 className="text-[18px] font-semibold tracking-tight">{t('appProxy.title')}</h1>
            {draft.enabled && (
              <span className="badge bg-primary/10 text-primary">
                {t('appProxy.rulesActive', { count: configuredCount })}
              </span>
            )}
            {mock && (
              <span className="badge bg-secondary text-muted-foreground">{t('dash.mockBadge')}</span>
            )}
            {dirty && (
              <span className="badge bg-warning/10 text-warning">
                <span className="size-1.5 rounded-full bg-warning" />
                {t('appProxy.dirty')}
              </span>
            )}
          </div>
          <p className="mt-0.5 text-xs text-muted-foreground">{t('appProxy.subtitle')}</p>
        </div>

        <div className="flex items-center gap-2">
          {dirty && (
            <button
              type="button"
              onClick={() => storeConfig && setDraft(storeConfig)}
              className="btn btn-ghost h-9 px-2.5 text-[12px]"
            >
              <Undo2 className="size-3.5" />
              {t('common.discard')}
            </button>
          )}
          <button
            type="button"
            onClick={() => void handleSave()}
            disabled={!dirty || saving}
            className="btn btn-primary h-9 px-3.5 text-[13px]"
          >
            {saving ? (
              <RotateCw className="size-4 animate-spin" />
            ) : (
              <Save className="size-4" strokeWidth={2.1} />
            )}
            {saving ? t('appProxy.saving') : t('appProxy.saveAndReload')}
          </button>
        </div>
      </header>

      {/* ============================================================= banner */}
      {!ruleMode ? (
        <section className="flex flex-wrap items-start gap-2.5 rounded-lg border border-warning/40 bg-warning/[0.07] p-3">
          <AlertTriangle className="mt-0.5 size-4 shrink-0 text-warning" strokeWidth={2.1} />
          <div className="min-w-0 flex-1">
            <p className="text-[12.5px] font-medium text-warning">
              {t('appProxy.bannerMismatch', { mode: currentModeLabel })}
            </p>
            <p className="mt-0.5 text-[11.5px] leading-relaxed text-muted-foreground">
              {t('appProxy.bannerMismatchDesc')}
            </p>
          </div>
          <button
            type="button"
            onClick={() => void changeProxyMode('rule')}
            disabled={switchingMode}
            className="btn btn-primary h-8 px-3 text-[12px]"
          >
            {switchingMode ? (
              <RotateCw className="size-3.5 animate-spin" />
            ) : (
              <Check className="size-3.5" />
            )}
            {switchingMode ? t('appProxy.switching') : t('appProxy.switchToRuleMode')}
          </button>
        </section>
      ) : (
        <section className="flex items-start gap-2.5 rounded-lg border border-success/30 bg-success/[0.06] p-3">
          <ShieldCheck className="mt-0.5 size-4 shrink-0 text-success" strokeWidth={2.1} />
          <div className="min-w-0 flex-1">
            <p className="text-[12px] font-medium text-success">{t('appProxy.bannerRuleOn')}</p>
            {!draft.enabled && (
              <p className="mt-0.5 text-[11.5px] text-muted-foreground">
                {t('appProxy.bannerDisabled')}
              </p>
            )}
          </div>
        </section>
      )}

      <div className="grid gap-4 xl:grid-cols-[minmax(0,1fr)_340px]">
        {/* ===================================================== left column */}
        <div className="min-w-0 space-y-4">
          {/* master switch + mode cards */}
          <section className="card p-4">
            <div className="flex items-start justify-between gap-3">
              <div className="min-w-0">
                <h2 className="text-[13.5px] font-semibold">{t('appProxy.masterTitle')}</h2>
                <p className="mt-0.5 text-[11px] leading-relaxed text-muted-foreground">
                  {t('appProxy.masterDesc')}
                </p>
              </div>
              <Switch
                checked={draft.enabled}
                onChange={(enabled) => patch((config) => ({ ...config, enabled }))}
                label={t('appProxy.masterTitle')}
              />
            </div>

            <div className="mt-3.5">
              <div className="mb-1.5 flex items-center justify-between gap-2">
                <span className="text-[10.5px] font-medium uppercase tracking-wide text-muted-foreground">
                  {t('appProxy.modeTitle')}
                </span>
                <span className="truncate text-[10.5px] text-muted-foreground">
                  {t('appProxy.modeDesc')}
                </span>
              </div>

              <div
                className={`grid gap-2 sm:grid-cols-3 ${draft.enabled ? '' : 'opacity-60'}`}
                role="radiogroup"
                aria-label={t('appProxy.modeTitle')}
              >
                {MODE_OPTIONS.map((option) => {
                  const active = draft.mode === option.value;
                  const Icon = option.icon;
                  return (
                    <button
                      key={option.value}
                      type="button"
                      role="radio"
                      aria-checked={active}
                      onClick={() => patch((config) => ({ ...config, mode: option.value }))}
                      className={`relative flex flex-col items-start gap-1 rounded-lg border p-2.5 text-left transition-all duration-150 ease-swift ${
                        active
                          ? 'border-primary/50 bg-primary/[0.06] shadow-sm'
                          : 'border-border bg-secondary/40 hover:border-input hover:bg-secondary/80'
                      }`}
                    >
                      <span className="flex w-full items-center gap-1.5">
                        <Icon
                          className={`size-4 shrink-0 ${
                            active ? 'text-primary' : 'text-muted-foreground'
                          }`}
                          strokeWidth={2}
                        />
                        <span
                          className={`flex-1 truncate text-[12px] font-medium ${
                            active ? 'text-primary' : 'text-foreground'
                          }`}
                        >
                          {t(option.labelKey)}
                        </span>
                        {active && (
                          <span className="grid size-4 shrink-0 place-items-center rounded-full bg-primary text-primary-foreground">
                            <Check className="size-2.5" strokeWidth={3} />
                          </span>
                        )}
                      </span>
                      <span className="text-[10.5px] leading-snug text-muted-foreground">
                        {t(option.descKey)}
                      </span>
                    </button>
                  );
                })}
              </div>

              {/* what to do next, phrased per mode */}
              <p className="mt-1.5 flex items-start gap-1 text-[10.5px] leading-snug text-muted-foreground">
                <Info className="mt-px size-3 shrink-0" />
                <span>{t(MODE_HINT_KEYS[draft.mode])}</span>
              </p>
            </div>
          </section>

          {/* app browser */}
          <section className="card overflow-hidden">
            <div className="border-b border-border p-4 pb-3">
              <div className="flex flex-wrap items-start justify-between gap-2">
                <div className="min-w-0">
                  <h2 className="text-[13.5px] font-semibold">{t('appProxy.browserTitle')}</h2>
                  <p className="mt-0.5 text-[11px] text-muted-foreground">
                    {t('appProxy.browserDesc')}
                  </p>
                </div>
                <div className="flex flex-wrap items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => void handleRefreshApps()}
                    disabled={appsLoading}
                    className="btn btn-secondary h-7 px-2 text-[11.5px]"
                    title={t('appProxy.refreshApps')}
                  >
                    <RefreshCw className={`size-3.5 ${appsLoading ? 'animate-spin' : ''}`} />
                    <span className="hidden sm:inline">{t('appProxy.refreshApps')}</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => void handlePickExecutable()}
                    className="btn btn-secondary h-7 px-2 text-[11.5px]"
                    title={t('appProxy.pickExe')}
                  >
                    <Upload className="size-3.5" />
                    <span className="hidden sm:inline">{t('appProxy.pickExe')}</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setManualOpen((open) => !open)}
                    className="btn btn-primary h-7 px-2 text-[11.5px]"
                  >
                    <Plus className="size-3.5" strokeWidth={2.4} />
                    <span className="hidden sm:inline">{t('appProxy.manualAdd')}</span>
                  </button>
                </div>
              </div>

              {/* search */}
              <div className="relative mt-2.5">
                <Search className="pointer-events-none absolute left-2.5 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground" />
                <input
                  type="search"
                  value={search}
                  onChange={(event) => setSearch(event.target.value)}
                  placeholder={t('appProxy.searchPlaceholder')}
                  className="input h-8 pl-8 pr-8 text-[12.5px]"
                />
                {search && (
                  <button
                    type="button"
                    onClick={() => setSearch('')}
                    aria-label={t('common.reset')}
                    className="absolute right-2 top-1/2 grid size-4 -translate-y-1/2 place-items-center rounded text-muted-foreground hover:text-foreground"
                  >
                    <X className="size-3" />
                  </button>
                )}
              </div>

              {/* filters */}
              <div className="mt-2 flex flex-wrap items-center gap-1">
                {FILTERS.map((option) => {
                  const active = filter === option.value;
                  return (
                    <button
                      key={option.value}
                      type="button"
                      onClick={() => setFilter(option.value)}
                      className={`rounded-full border px-2.5 py-[3px] text-[11px] font-medium transition-colors ${
                        active
                          ? 'border-primary/40 bg-primary/10 text-primary'
                          : 'border-border text-muted-foreground hover:bg-secondary hover:text-foreground'
                      }`}
                    >
                      {t(option.labelKey)}
                    </button>
                  );
                })}

                <span className="mx-1 h-3.5 w-px bg-border" />

                <button
                  type="button"
                  onClick={() => setConfiguredOnly((value) => !value)}
                  className={`rounded-full border px-2.5 py-[3px] text-[11px] font-medium transition-colors ${
                    configuredOnly
                      ? 'border-primary/40 bg-primary/10 text-primary'
                      : 'border-border text-muted-foreground hover:bg-secondary hover:text-foreground'
                  }`}
                >
                  {t('appProxy.configuredOnly')}
                </button>

                <span className="ml-auto text-[10.5px] text-muted-foreground">
                  {t('appProxy.totalApps', { count: visibleRows.length })}
                </span>

                {draft.mode !== 'override' && (
                  <span
                    className={`rounded-full border px-2 py-[2px] text-[10px] font-medium ${
                      draft.mode === 'whitelist'
                        ? 'border-proxy/35 bg-proxy/10 text-proxy'
                        : 'border-direct/35 bg-direct/10 text-direct'
                    }`}
                    title={
                      draft.mode === 'whitelist'
                        ? t('appProxy.quick.passHint')
                        : t('appProxy.quick.directHint')
                    }
                  >
                    {draft.mode === 'whitelist'
                      ? t('appProxy.quick.pass')
                      : t('appProxy.quick.direct')}
                    {' · '}
                    {t('appProxy.quick.count', { count: quickCheckedCount })}
                  </span>
                )}
              </div>
            </div>

            {/* manual add form */}
            {manualOpen && (
              <div className="border-b border-border bg-secondary/40 p-3">
                <div className="mb-2 flex items-start justify-between gap-2">
                  <div>
                    <p className="text-[12px] font-semibold">{t('appProxy.manualTitle')}</p>
                    <p className="text-[10.5px] text-muted-foreground">{t('appProxy.manualDesc')}</p>
                  </div>
                  <button
                    type="button"
                    onClick={() => {
                      setManualOpen(false);
                      setManualError(null);
                    }}
                    aria-label={t('common.close')}
                    className="grid size-6 shrink-0 place-items-center rounded text-muted-foreground hover:bg-secondary-hover"
                  >
                    <X className="size-3.5" />
                  </button>
                </div>

                <div className="grid gap-2 sm:grid-cols-2">
                  <label className="block">
                    <span className="mb-1 block text-[10.5px] font-medium text-muted-foreground">
                      {t('appProxy.field.processName')} *
                    </span>
                    <input
                      value={manual.processName}
                      onChange={(event) => {
                        setManual((state) => ({ ...state, processName: event.target.value }));
                        setManualError(null);
                      }}
                      placeholder={t('appProxy.field.processNameHint')}
                      className="input h-8 font-mono text-[12px]"
                    />
                  </label>

                  <label className="block">
                    <span className="mb-1 block text-[10.5px] font-medium text-muted-foreground">
                      {t('appProxy.field.displayName')}
                    </span>
                    <input
                      value={manual.displayName}
                      onChange={(event) =>
                        setManual((state) => ({ ...state, displayName: event.target.value }))
                      }
                      placeholder="Google Chrome"
                      className="input h-8 text-[12px]"
                    />
                  </label>

                  <label className="block sm:col-span-2">
                    <span className="mb-1 block text-[10.5px] font-medium text-muted-foreground">
                      {t('appProxy.field.executablePath')}{' '}
                      <span className="text-muted-foreground/70">({t('common.optional')})</span>
                    </span>
                    <input
                      value={manual.executablePath}
                      onChange={(event) =>
                        setManual((state) => ({ ...state, executablePath: event.target.value }))
                      }
                      placeholder={PATH_PLACEHOLDER}
                      className="input h-8 font-mono text-[12px]"
                    />
                  </label>

                  <label className="block">
                    <span className="mb-1 block text-[10.5px] font-medium text-muted-foreground">
                      {t('appProxy.field.category')}
                    </span>
                    <select
                      value={manual.category}
                      onChange={(event) =>
                        setManual((state) => ({
                          ...state,
                          category: event.target.value as AppCategory,
                        }))
                      }
                      className="input h-8 text-[12px]"
                    >
                      {CATEGORY_KEYS.map((category) => (
                        <option key={category} value={category}>
                          {t(`appProxy.filter.${category === 'system' ? 'media' : category}`)}
                        </option>
                      ))}
                    </select>
                  </label>

                  <div className="flex items-end justify-end">
                    <button
                      type="button"
                      onClick={handleManualAdd}
                      className="btn btn-primary h-8 px-3 text-[12px]"
                    >
                      <Plus className="size-3.5" strokeWidth={2.4} />
                      {t('appProxy.addProcess')}
                    </button>
                  </div>
                </div>

                {manualError && <p className="mt-1.5 text-[11px] text-danger">{manualError}</p>}

                <p className="mt-1.5 flex items-center gap-1 text-[10.5px] text-muted-foreground">
                  <Info className="size-3 shrink-0" />
                  {t('appProxy.androidHint')}
                </p>
              </div>
            )}

            {/* rows */}
            {appsLoading && rows.length === 0 ? (
              <div className="flex items-center justify-center gap-2 py-10 text-[12px] text-muted-foreground">
                <RotateCw className="size-3.5 animate-spin" />
                {t('appProxy.loadingApps')}
              </div>
            ) : visibleRows.length === 0 ? (
              <div className="flex flex-col items-center justify-center gap-1 px-4 py-10 text-center">
                <Boxes className="size-6 text-muted-foreground/60" strokeWidth={1.6} />
                <p className="text-[12px] font-medium text-foreground">{t('appProxy.empty')}</p>
                <p className="text-[10.5px] text-muted-foreground">{t('appProxy.emptyHint')}</p>
              </div>
            ) : (
              <ul className="divide-y divide-border/70">
                {visibleRows.map((row) => (
                  <AppRowItem
                    key={keyOf(row.processName)}
                    row={row}
                    groupNames={groupNames}
                    dimmed={!draft.enabled}
                    mode={draft.mode}
                    onPolicy={(action) => upsertPolicy(row, action)}
                    onQuickToggle={(checked) => {
                      if (!checked) {
                        removeRule(row.processName);
                        return;
                      }
                      // 自定义通过 = route this app through the proxy;
                      // 自定义直连 = force this app to bypass the proxy.
                      upsertPolicy(row, draft.mode === 'whitelist' ? 'proxy' : 'direct');
                    }}
                    onTargetGroup={(group) =>
                      updateRule(row.processName, {
                        targetGroup: group,
                        action: 'proxy',
                        enabled: true,
                      })
                    }
                    onMatchByPath={(value) => updateRule(row.processName, { matchByPath: value })}
                    onRemove={() => removeRule(row.processName)}
                  />
                ))}
              </ul>
            )}

            {/* mobile save */}
            <div className="border-t border-border p-3 xl:hidden">
              <button
                type="button"
                onClick={() => void handleSave()}
                disabled={!dirty || saving}
                className="btn btn-primary h-9 w-full text-[12.5px]"
              >
                {saving ? (
                  <RotateCw className="size-4 animate-spin" />
                ) : (
                  <Save className="size-4" strokeWidth={2.1} />
                )}
                {saving ? t('appProxy.saving') : t('appProxy.saveAndReload')}
              </button>
            </div>
          </section>
        </div>

        {/* ==================================================== right column */}
        <div className="min-w-0 space-y-4 xl:sticky xl:top-4 xl:self-start">
          {/* defaults */}
          <section className="card p-4">
            <h2 className="text-[13.5px] font-semibold">{t('appProxy.defaultGroup')}</h2>
            <p className="mt-0.5 text-[11px] leading-relaxed text-muted-foreground">
              {t('appProxy.defaultGroupDesc')}
            </p>

            <select
              value={draft.defaultProxyGroup}
              onChange={(event) =>
                patch((config) => ({ ...config, defaultProxyGroup: event.target.value }))
              }
              className="input mt-2 h-8 text-[12.5px]"
            >
              {!groupNames.includes(draft.defaultProxyGroup) && (
                <option value={draft.defaultProxyGroup}>{draft.defaultProxyGroup}</option>
              )}
              {groupNames.map((group) => (
                <option key={group} value={group}>
                  {group}
                </option>
              ))}
            </select>

            <div className="divider my-3" />

            <div className="flex items-start justify-between gap-3">
              <div className="min-w-0">
                <p className="text-[12px] font-medium text-foreground">{t('appProxy.applyToTun')}</p>
                <p className="mt-0.5 text-[10.5px] leading-relaxed text-muted-foreground">
                  {t('appProxy.applyToTunDesc')}
                </p>
              </div>
              <Switch
                checked={draft.applyToTun}
                onChange={(applyToTun) => patch((config) => ({ ...config, applyToTun }))}
                label={t('appProxy.applyToTun')}
              />
            </div>

            {!settings.tunEnabled && (
              <div className="mt-2 flex items-start gap-1.5 rounded-md bg-secondary/70 px-2 py-1.5">
                <Info className="mt-px size-3 shrink-0 text-muted-foreground" />
                <p className="min-w-0 flex-1 text-[10.5px] leading-snug text-muted-foreground">
                  {t('appProxy.applyToTunHint')}
                </p>
                <button
                  type="button"
                  onClick={() => void setTunEnabled(true)}
                  className="shrink-0 text-[10.5px] font-medium text-primary hover:underline"
                >
                  {t('setting.tun')}
                </button>
              </div>
            )}
          </section>

          {/* rule preview */}
          <section className="card overflow-hidden">
            <button
              type="button"
              onClick={() => setPreviewOpen((open) => !open)}
              className="flex w-full items-start justify-between gap-2 p-4 text-left"
            >
              <div className="min-w-0">
                <div className="flex items-center gap-1.5">
                  <Code2 className="size-3.5 text-primary" strokeWidth={2} />
                  <h2 className="text-[13.5px] font-semibold">{t('appProxy.preview.title')}</h2>
                  <span className="badge bg-secondary text-muted-foreground">
                    {previewLines.length}
                  </span>
                </div>
                <p className="mt-0.5 text-[10.5px] text-muted-foreground">
                  {t('appProxy.preview.desc')}
                </p>
              </div>
              <ChevronDown
                className={`size-4 shrink-0 text-muted-foreground transition-transform xl:hidden ${
                  previewOpen ? 'rotate-180' : ''
                }`}
              />
            </button>

            <div className={`${previewOpen ? 'block' : 'hidden'} xl:block`}>
              <div className="flex items-center gap-1.5 border-t border-border px-3 py-2">
                <span className="badge bg-secondary text-muted-foreground">
                  {backendRules
                    ? t('appProxy.preview.backendBadge')
                    : t('appProxy.preview.localBadge')}
                </span>
                <span className="text-[10px] text-muted-foreground">
                  {t('appProxy.preview.count', { count: previewLines.length })}
                </span>
                <div className="ml-auto flex items-center gap-1">
                  <button
                    type="button"
                    onClick={() => void loadBackendPreview()}
                    disabled={previewLoading}
                    className="btn btn-ghost h-6 px-1.5 text-[10.5px]"
                    title={t('appProxy.preview.backend')}
                  >
                    <RefreshCw className={`size-3 ${previewLoading ? 'animate-spin' : ''}`} />
                  </button>
                  <button
                    type="button"
                    onClick={() => void copyPreview()}
                    disabled={previewLines.length === 0}
                    className="btn btn-ghost h-6 px-1.5 text-[10.5px]"
                    title={t('common.copy')}
                  >
                    <Code2 className="size-3" />
                  </button>
                </div>
              </div>

              <div className="max-h-[260px] overflow-y-auto scroll-area-thin bg-secondary/50 px-2 py-2">
                {previewLines.length === 0 ? (
                  <p className="px-1 py-4 text-center text-[11px] text-muted-foreground">
                    {t('appProxy.preview.empty')}
                  </p>
                ) : (
                  <ol className="space-y-px font-mono text-[10.5px] leading-relaxed">
                    {previewLines.map((line, index) => (
                      <PreviewLine key={`${line}-${index}`} line={line} index={index} />
                    ))}
                  </ol>
                )}
              </div>

              <div className="border-t border-border px-3 py-2">
                <p className="flex items-center gap-1 text-[10px] text-muted-foreground">
                  <Check className="size-3 shrink-0 text-success" strokeWidth={2.5} />
                  {t('appProxy.preview.processMode')}
                </p>
                <p className="mt-0.5 text-[10px] text-muted-foreground">
                  {t('appProxy.preview.matchOrder')}
                </p>
              </div>
            </div>
          </section>
        </div>
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------------- *
 * App row
 * ------------------------------------------------------------------------- */

interface AppRowItemProps {
  row: AppRow;
  groupNames: string[];
  dimmed: boolean;
  mode: AppProxyMode;
  onPolicy: (action: AppRuleAction) => void;
  onQuickToggle: (checked: boolean) => void;
  onTargetGroup: (group: string) => void;
  onMatchByPath: (value: boolean) => void;
  onRemove: () => void;
}

function AppRowItem({
  row,
  groupNames,
  dimmed,
  mode,
  onPolicy,
  onQuickToggle,
  onTargetGroup,
  onMatchByPath,
  onRemove,
}: AppRowItemProps) {
  const { t } = useT();
  const rule = row.rule;
  const CategoryIcon = CATEGORY_ICONS[row.category] ?? Boxes;
  const accent = appAccent(row.displayName);

  /**
   * 自动 keeps the four-way policy pills; the two custom modes collapse to one
   * checkbox per row, because their whole point is a single yes/no decision:
   * 「通过代理」for the whitelist, 「强制直连」for the blacklist.
   */
  const quickMode = mode !== 'override';
  const quickChecked = Boolean(
    rule?.enabled && (mode === 'whitelist' ? rule.action === 'proxy' : true),
  );
  const quickLabel = mode === 'whitelist' ? t('appProxy.quick.pass') : t('appProxy.quick.direct');
  const quickHint = mode === 'whitelist' ? t('appProxy.quick.passHint') : t('appProxy.quick.directHint');
  const quickTone =
    mode === 'whitelist'
      ? {
          on: 'border-proxy/45 bg-proxy/10 text-proxy',
          knob: 'border-proxy bg-proxy',
        }
      : {
          on: 'border-direct/45 bg-direct/10 text-direct',
          knob: 'border-direct bg-direct',
        };

  return (
    <li
      className={`px-3 py-2.5 transition-colors hover:bg-card-hover ${
        dimmed ? 'opacity-70' : ''
      }`}
    >
      <div className="flex flex-wrap items-center gap-x-2.5 gap-y-2">
        {/* badge / icon */}
        {row.iconDataUrl ? (
          <img src={row.iconDataUrl} alt="" className="size-8 shrink-0 rounded-md object-contain" />
        ) : (
          <span
            className="grid size-8 shrink-0 place-items-center rounded-md font-mono text-[12px] font-semibold uppercase"
            style={accent}
          >
            {row.displayName.slice(0, 1)}
          </span>
        )}

        {/* name / process */}
        <div className="min-w-0 flex-1 basis-[140px]">
          <div className="flex items-center gap-1.5">
            <span className="truncate text-[12.5px] font-medium text-foreground">
              {row.displayName}
            </span>
            <CategoryIcon className="size-3 shrink-0 text-muted-foreground/70" strokeWidth={1.9} />
          </div>
          <div className="flex items-center gap-1.5">
            {row.isRunning && (
              <>
                <span className="size-1.5 shrink-0 animate-pulse-soft rounded-full bg-success" />
                {row.pid !== undefined && (
                  <span className="shrink-0 font-mono text-[9.5px] text-success/90">
                    PID {row.pid}
                  </span>
                )}
              </>
            )}
            <span className="truncate font-mono text-[10px] text-muted-foreground">
              {row.processName}
            </span>
          </div>
        </div>

        {/* 自动 → 4-way policy pills · 自定义通过 / 自定义直连 → one-click checkbox */}
        {quickMode ? (
          <button
            type="button"
            role="switch"
            aria-checked={quickChecked}
            aria-label={`${row.displayName} ${quickLabel}`}
            title={quickHint}
            onClick={() => onQuickToggle(!quickChecked)}
            className={`flex shrink-0 items-center gap-1.5 rounded-md border px-2 py-[5px] text-[11px] font-medium transition-colors ${
              quickChecked
                ? quickTone.on
                : 'border-border bg-secondary/50 text-muted-foreground hover:border-input hover:text-foreground'
            }`}
          >
            <span
              className={`relative inline-flex h-[15px] w-[26px] shrink-0 items-center rounded-full border transition-colors ${
                quickChecked ? quickTone.knob : 'border-input/60 bg-secondary-hover'
              }`}
            >
              <span
                className={`pointer-events-none block size-[11px] rounded-full bg-white shadow-sm transition-transform duration-200 ease-swift ${
                  quickChecked ? 'translate-x-[12px]' : 'translate-x-[2px]'
                }`}
              />
            </span>
            {quickLabel}
          </button>
        ) : (
          <div className="flex items-center gap-0.5 rounded-md bg-secondary p-0.5">
            {POLICY_OPTIONS.map((option) => {
              const active = rule?.action === option.value;
              const Icon = option.icon;
              return (
                <button
                  key={option.value}
                  type="button"
                  onClick={() => onPolicy(option.value)}
                  title={t(option.labelKey)}
                  className={`flex items-center gap-1 rounded-[5px] px-1.5 py-[3px] text-[10.5px] font-medium transition-colors ${
                    active
                      ? `bg-card shadow-sm ${option.tone}`
                      : 'text-muted-foreground hover:text-foreground'
                  }`}
                >
                  <Icon className="size-2.5" strokeWidth={2.2} />
                  <span className="hidden sm:inline">{t(option.labelKey)}</span>
                </button>
              );
            })}
          </div>
        )}

        {/* per-app target group */}
        {rule?.action === 'proxy' && (
          <select
            value={rule.targetGroup ?? ''}
            onChange={(event) => onTargetGroup(event.target.value)}
            title={t('appProxy.targetGroup')}
            className="h-6 max-w-[104px] rounded-md border border-border bg-card px-1 font-mono text-[10.5px] text-foreground"
          >
            <option value="">{t('appProxy.targetGroup')}</option>
            {groupNames.map((group) => (
              <option key={group} value={group}>
                {group}
              </option>
            ))}
          </select>
        )}

        {/* exact path match */}
        {rule && (
          <button
            type="button"
            onClick={() => onMatchByPath(!rule.matchByPath)}
            disabled={!row.processPath}
            title={row.processPath ? t('appProxy.matchByPathHint') : t('appProxy.noPathHint')}
            className={`rounded-md border px-1.5 py-[3px] text-[10px] font-medium transition-colors ${
              rule.matchByPath
                ? 'border-primary/40 bg-primary/10 text-primary'
                : 'border-border text-muted-foreground hover:bg-secondary'
            } ${row.processPath ? '' : 'cursor-not-allowed opacity-40'}`}
          >
            {t('appProxy.matchByPath')}
          </button>
        )}

        {/* remove */}
        {rule && (
          <button
            type="button"
            onClick={onRemove}
            title={t('appProxy.remove')}
            aria-label={t('appProxy.remove')}
            className="grid size-6 shrink-0 place-items-center rounded text-muted-foreground transition-colors hover:bg-danger/10 hover:text-danger"
          >
            <Trash2 className="size-3.5" strokeWidth={1.9} />
          </button>
        )}
      </div>
    </li>
  );
}

/* ------------------------------------------------------------------------- *
 * Preview line
 * ------------------------------------------------------------------------- */

function PreviewLine({ line, index }: { line: string; index: number }) {
  const parts = line.split(',');
  const field = parts[0];
  // `MATCH,DIRECT` carries no payload, so the target is simply the last field.
  const target = parts.length >= 2 ? parts[parts.length - 1] : '';
  const isPath = field === 'PROCESS-PATH';
  const isFallback = field === 'MATCH';

  const targetTone =
    target === 'DIRECT' ? 'text-direct' : target === 'REJECT' ? 'text-reject' : 'text-proxy';
  const fieldTone = isPath ? 'text-warning' : isFallback ? 'text-muted-foreground' : 'text-info';

  return (
    <li className="flex items-start gap-1.5 rounded px-1 hover:bg-card/70">
      <span className="w-4 shrink-0 select-none text-right text-muted-foreground/60">
        {index + 1}
      </span>
      <span className={`shrink-0 ${fieldTone}`}>{field}</span>
      <span className="shrink-0 text-muted-foreground/50">,</span>
      {!isFallback && (
        <>
          <span className="min-w-0 flex-1 break-all text-foreground/85">
            {parts.slice(1, -1).join(',')}
          </span>
          <span className="shrink-0 text-muted-foreground/50">,</span>
        </>
      )}
      <span className={`shrink-0 font-medium ${targetTone}`}>{target}</span>
    </li>
  );
}
