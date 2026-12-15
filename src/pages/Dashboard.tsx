/**
 * Dashboard — the landing view.
 *
 * Composition (desktop, two columns from `lg`):
 *   1. Hero card  — core start/stop/restart, proxy-mode switcher, system proxy
 *                   and TUN toggles, all against live IPC state.
 *   2. Traffic    — the SVG chart, fed by the store's 1 Hz sampler.
 *   3. App proxy  — the flagship at a glance: mode, active-rule count, quick
 *                   toggles for the top configured apps, jump-off to the page.
 *   4. Profile    — active subscription summary + runtime info.
 */
import {
  Activity,
  AlertTriangle,
  Boxes,
  ChevronRight,
  Copy,
  Cpu,
  Globe,
  ListTree,
  Play,
  RotateCw,
  ShieldCheck,
  Square,
  Wrench,
  Zap,
} from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { useT } from '../i18n';
import { Segmented, Switch, StatusDot, formatUptime } from '../components/Layout';
import { TrafficChart } from '../components/TrafficChart';
import { isMockMode } from '../services/tauriApi';
import ElevationBanner from '../components/ElevationBanner';
import {
  MAX_TRAFFIC_SAMPLES,
  selectActiveRuleCount,
  selectActiveProfile,
  useAppStore,
} from '../stores/useAppStore';
import type { AppProxyMode, ProxyMode } from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Static maps
 * ------------------------------------------------------------------------- */

const MODE_LABEL_KEYS: Record<AppProxyMode, string> = {
  override: 'appProxy.mode.override',
  whitelist: 'appProxy.mode.whitelist',
  blacklist: 'appProxy.mode.blacklist',
};

/** Mirrors the AppProxy cards: 自动 / 自定义通过 / 自定义直连. */
const MODE_DESC_KEYS: Record<AppProxyMode, string> = {
  override: 'appProxy.mode.overrideDesc',
  whitelist: 'appProxy.mode.whitelistDesc',
  blacklist: 'appProxy.mode.blacklistDesc',
};

/** Row badge text: the custom modes say exactly what checking the app does. */
const MODE_QUICK_KEYS: Record<AppProxyMode, string> = {
  override: 'appProxy.policy.label',
  whitelist: 'appProxy.quick.pass',
  blacklist: 'appProxy.quick.direct',
};

const MODE_TONE: Record<AppProxyMode, string> = {
  override: 'bg-primary/10 text-primary',
  whitelist: 'bg-success/10 text-success',
  blacklist: 'bg-warning/10 text-warning',
};

type TFn = (key: string, vars?: Record<string, string | number>) => string;

/** "3 分钟前" — falls back to the never label when the date cannot be parsed. */
function relativeTime(iso: string, t: TFn): string {
  const timestamp = Date.parse(iso);
  if (!Number.isFinite(timestamp)) return t('common.never');

  const minutes = Math.floor((Date.now() - timestamp) / 60_000);
  if (minutes < 1) return t('time.justNow');
  if (minutes < 60) return t('time.minutesAgo', { count: minutes });

  const hours = Math.floor(minutes / 60);
  if (hours < 24) return t('time.hoursAgo', { count: hours });

  const days = Math.floor(hours / 24);
  return t('time.daysAgo', { count: days });
}

/** "https://example.com/api/sub" -> "example.com" */
function hostOf(url?: string): string | null {
  if (!url) return null;
  try {
    return new URL(url).host;
  } catch {
    return url.replace(/^https?:\/\//, '').split('/')[0] || null;
  }
}

/** "1.2 MB" / "812 KB" / "—" — bytes in, compact label out. */
function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '—';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value >= 100 || unit === 0 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

/** Clipboard write with a textarea fallback for older WebViews. */
async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    /* fall through to the shim */
  }
  try {
    const area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.opacity = '0';
    document.body.appendChild(area);
    area.select();
    const ok = document.execCommand('copy');
    document.body.removeChild(area);
    return ok;
  } catch {
    return false;
  }
}

/* ------------------------------------------------------------------------- *
 * Page
 * ------------------------------------------------------------------------- */

export default function Dashboard() {
  const { t } = useT();

  const coreStatus = useAppStore((state) => state.coreStatus);
  const settings = useAppStore((state) => state.settings);
  const appProxyConfig = useAppStore((state) => state.appProxyConfig);
  const traffic = useAppStore((state) => state.traffic);
  const trafficHistory = useAppStore((state) => state.trafficHistory);
  const memory = useAppStore((state) => state.memory);
  const activeConnectionCount = useAppStore((state) => state.activeConnectionCount);
  const showToast = useAppStore((state) => state.showToast);
  const coreBusy = useAppStore((state) => state.coreBusy);
  const switchingMode = useAppStore((state) => state.switchingMode);
  const startCore = useAppStore((state) => state.startCore);
  const stopCore = useAppStore((state) => state.stopCore);
  const restartCore = useAppStore((state) => state.restartCore);
  const changeProxyMode = useAppStore((state) => state.changeProxyMode);
  const setSystemProxyEnabled = useAppStore((state) => state.setSystemProxyEnabled);
  const setTunEnabled = useAppStore((state) => state.setTunEnabled);
  const setAppRuleEnabled = useAppStore((state) => state.setAppRuleEnabled);
  const setActiveTab = useAppStore((state) => state.setActiveTab);
  const activeRuleCount = useAppStore(selectActiveRuleCount);
  const activeProfile = useAppStore(selectActiveProfile);

  const running = Boolean(coreStatus?.running);
  const proxyMode: ProxyMode = settings?.proxyMode ?? 'rule';
  const mock = isMockMode();

  const rules = appProxyConfig?.rules ?? [];
  const quickRules = [...rules]
    .sort((a, b) => Number(b.enabled) - Number(a.enabled))
    .slice(0, 4);

  const modeLabel = appProxyConfig ? t(MODE_LABEL_KEYS[appProxyConfig.mode]) : t('common.none');
  const modeTone = appProxyConfig
    ? MODE_TONE[appProxyConfig.mode]
    : 'bg-secondary text-muted-foreground';

  /** One-click shell bootstrap for the mixed port (PowerShell is the default). */
  const handleCopyProxyCommand = async () => {
    const port = settings?.mixedPort ?? 7890;
    const http = `http://127.0.0.1:${port}`;
    const ok = await copyText(
      `$env:HTTP_PROXY="${http}"; $env:HTTPS_PROXY="${http}"; $env:ALL_PROXY="socks5://127.0.0.1:${port}"`,
    );
    showToast(
      ok
        ? { key: 'dash.copyCommandToast', vars: { shell: 'PowerShell' }, tone: 'success' }
        : { key: 'toast.copyFailed', tone: 'error' },
    );
  };

  /* ------------------------------------------------------------- skeleton */
  if (!settings) {
    return (
      <div className="space-y-4">
        <div className="card h-[168px] animate-pulse-soft bg-secondary/40" />
        <div className="grid gap-4 lg:grid-cols-2">
          <div className="card h-[268px] animate-pulse-soft bg-secondary/40" />
          <div className="card h-[268px] animate-pulse-soft bg-secondary/40" />
        </div>
        <p className="text-center text-xs text-muted-foreground">{t('common.loading')}</p>
      </div>
    );
  }

  return (
    <div className="space-y-4">
      {/* ============================================================== hero */}
      <section className="card relative overflow-hidden">
        <div className="pointer-events-none absolute -right-16 -top-20 size-56 rounded-full bg-primary/10 blur-3xl" />
        <div className="pointer-events-none absolute -bottom-24 left-10 size-48 rounded-full bg-accent/10 blur-3xl" />

        <div className="relative p-4 md:p-5">
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="flex min-w-0 items-start gap-3">
              <span
                className={`grid size-11 shrink-0 place-items-center rounded-lg ${
                  running ? 'bg-success/10 text-success' : 'bg-secondary text-muted-foreground'
                }`}
              >
                <ShieldCheck className="size-[22px]" strokeWidth={2.1} />
              </span>

              <div className="min-w-0">
                <div className="flex flex-wrap items-center gap-2">
                  <h1
                    className={`text-[19px] font-semibold leading-tight tracking-tight ${
                      running ? 'text-foreground' : 'text-muted-foreground'
                    }`}
                  >
                    {running ? t('core.running') : t('core.stopped')}
                  </h1>
                  <StatusDot running={running} />
                  {mock && (
                    <span className="badge bg-secondary text-muted-foreground">
                      {t('dash.mockBadge')}
                    </span>
                  )}
                </div>

                <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11.5px] text-muted-foreground">
                  <span className="font-mono">{coreStatus?.version ?? '—'}</span>
                  <span className="text-muted-foreground/45">·</span>
                  <span>
                    {t('common.uptime')}{' '}
                    <span className="font-mono tabular-nums text-foreground/80">
                      {formatUptime(coreStatus?.uptimeSeconds ?? 0)}
                    </span>
                  </span>
                  <span className="text-muted-foreground/45">·</span>
                  <span className="font-mono">{coreStatus?.controllerUrl ?? '—'}</span>
                </div>

                {!running && (
                  <p className="mt-1.5 max-w-md text-xs leading-relaxed text-muted-foreground">
                    {t('dash.heroStoppedDesc')}
                  </p>
                )}
                {coreStatus?.lastError && (
                  <p className="mt-1.5 flex items-start gap-1.5 text-xs text-danger">
                    <AlertTriangle className="mt-px size-3.5 shrink-0" />
                    <span className="break-all">{coreStatus.lastError}</span>
                  </p>
                )}
              </div>
            </div>

            {/* core controls */}
            <div className="flex flex-wrap items-center gap-2">
              {!running ? (
                <button
                  type="button"
                  onClick={() => void startCore()}
                  disabled={coreBusy !== null}
                  className="btn btn-primary h-9 px-3.5 text-[13px]"
                >
                  {coreBusy === 'start' ? (
                    <RotateCw className="size-4 animate-spin" />
                  ) : (
                    <Play className="size-4" strokeWidth={2.2} />
                  )}
                  {t('core.start')}
                </button>
              ) : (
                <>
                  <button
                    type="button"
                    onClick={() => void restartCore()}
                    disabled={coreBusy !== null}
                    className="btn btn-secondary h-9 px-3 text-[13px]"
                  >
                    <RotateCw
                      className={`size-4 ${coreBusy === 'restart' ? 'animate-spin' : ''}`}
                      strokeWidth={2}
                    />
                    {t('core.restart')}
                  </button>
                  <button
                    type="button"
                    onClick={() => void stopCore()}
                    disabled={coreBusy !== null}
                    className="btn btn-secondary h-9 px-3 text-[13px] text-danger hover:bg-danger/10"
                  >
                    <Square className="size-3.5" strokeWidth={2.2} />
                    {t('core.stop')}
                  </button>
                </>
              )}
            </div>
          </div>

          <div className="divider my-4" />

          {/* proxy mode + switches */}
          <div className="grid gap-3 lg:grid-cols-[minmax(0,1fr)_auto]">
            <div className="min-w-0">
              <div className="mb-1.5 flex items-center gap-1.5 text-[10.5px] font-medium uppercase tracking-wide text-muted-foreground">
                <ListTree className="size-3" strokeWidth={2.2} />
                {t('mode.label')}
              </div>
              <Segmented
                options={[
                  { value: 'rule' as ProxyMode, label: t('mode.rule'), icon: ListTree },
                  { value: 'global' as ProxyMode, label: t('mode.global'), icon: Globe },
                  { value: 'direct' as ProxyMode, label: t('mode.direct'), icon: Zap },
                ]}
                value={proxyMode}
                onChange={(mode) => void changeProxyMode(mode)}
                disabled={switchingMode}
                className="max-w-md"
              />
            </div>

            <div className="flex flex-wrap items-stretch gap-2 lg:justify-end">
              <div className="flex min-w-[152px] flex-1 items-center justify-between gap-3 rounded-md border border-border bg-secondary/50 px-2.5 py-1.5 lg:flex-none">
                <span className="min-w-0">
                  <span className="block truncate text-[12px] font-medium text-foreground">
                    {t('setting.systemProxy')}
                  </span>
                  <span className="block truncate text-[10px] text-muted-foreground">
                    HTTP / SOCKS
                  </span>
                </span>
                <Switch
                  checked={Boolean(settings.systemProxy)}
                  onChange={(checked) => void setSystemProxyEnabled(checked)}
                  label={t('setting.systemProxy')}
                />
              </div>

              <div className="flex min-w-[152px] flex-1 items-center justify-between gap-3 rounded-md border border-border bg-secondary/50 px-2.5 py-1.5 lg:flex-none">
                <span className="min-w-0">
                  <span className="block truncate text-[12px] font-medium text-foreground">
                    {t('setting.tun')}
                  </span>
                  <span className="block truncate text-[10px] text-muted-foreground">
                    {settings.tunStack}
                  </span>
                </span>
                <Switch
                  checked={Boolean(settings.tunEnabled)}
                  onChange={(checked) => void setTunEnabled(checked)}
                  label={t('setting.tun')}
                />
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* ========================================= elevation (TUN needs admin) */}
      <ElevationBanner />

      {/* =========================================== telemetry + quick actions */}
      <section className="grid grid-cols-2 gap-2 md:grid-cols-4">
        <StatCard
          icon={Cpu}
          label={t('dash.memory')}
          value={formatBytes(memory.inuse)}
          hint={t('dash.memoryHint')}
          tone={running ? 'text-primary' : 'text-muted-foreground'}
        />
        <StatCard
          icon={Activity}
          label={t('dash.activeConnections')}
          value={running ? String(activeConnectionCount) : '—'}
          hint={t('dash.activeConnectionsHint')}
          tone={running ? 'text-success' : 'text-muted-foreground'}
        />
        <button
          type="button"
          onClick={() => void handleCopyProxyCommand()}
          className="card card-hover flex items-center gap-2.5 px-3 py-2.5 text-left"
        >
          <span className="grid size-8 shrink-0 place-items-center rounded-md bg-secondary text-foreground/80">
            <Copy className="size-4" strokeWidth={2} />
          </span>
          <span className="min-w-0">
            <span className="block truncate text-[12px] font-medium leading-tight text-foreground">
              {t('dash.copyCommand')}
            </span>
            <span className="block truncate font-mono text-[10px] leading-tight text-muted-foreground">
              127.0.0.1:{settings.mixedPort}
            </span>
          </span>
        </button>
        <button
          type="button"
          onClick={() => setActiveTab('tools')}
          className="card card-hover flex items-center gap-2.5 px-3 py-2.5 text-left"
        >
          <span className="grid size-8 shrink-0 place-items-center rounded-md bg-primary/10 text-primary">
            <Wrench className="size-4" strokeWidth={2} />
          </span>
          <span className="min-w-0">
            <span className="block truncate text-[12px] font-medium leading-tight text-foreground">
              {t('dash.toolbox')}
            </span>
            <span className="block truncate text-[10px] leading-tight text-muted-foreground">
              {t('dash.toolboxHint')}
            </span>
          </span>
        </button>
      </section>

      {/* ==================================================== traffic + apps */}
      <div className="grid gap-4 lg:grid-cols-2">
        {/* traffic */}
        <section className="card p-4 md:p-5">
          <TrafficChart
            history={trafficHistory}
            upTotal={traffic.upTotal}
            downTotal={traffic.downTotal}
            running={running}
            height={170}
          />
          <p className="mt-2 text-[10.5px] text-muted-foreground">
            {t('dash.trafficHint', { count: MAX_TRAFFIC_SAMPLES })}
          </p>
        </section>

        {/* per-app proxy quick card */}
        <section className="card flex flex-col p-4 md:p-5">
          <div className="mb-3 flex items-start justify-between gap-3">
            <div className="flex items-center gap-2.5">
              <span className="grid size-8 place-items-center rounded-md bg-primary/10 text-primary">
                <Boxes className="size-[17px]" strokeWidth={2.1} />
              </span>
              <div>
                <h2 className="text-[13.5px] font-semibold leading-tight">
                  {t('dash.appProxyTitle')}
                </h2>
                <p className="text-[10.5px] leading-tight text-muted-foreground">
                  {t('appProxy.subtitle')}
                </p>
              </div>
            </div>
            <button
              type="button"
              onClick={() => setActiveTab('appProxy')}
              className="btn btn-ghost -mr-1.5 h-7 px-2 text-[11.5px] text-primary"
            >
              {t('dash.appProxyOpen')}
              <ChevronRight className="size-3.5" />
            </button>
          </div>

          {/* state chips */}
          <div className="mb-3 flex flex-wrap items-center gap-1.5">
            <span className={`badge ${modeTone}`}>{modeLabel}</span>
            <span className="badge bg-secondary text-muted-foreground">
              {appProxyConfig?.enabled ? t('common.enabled') : t('dash.appProxyDisabled')}
            </span>
            <span className="badge bg-secondary text-muted-foreground">
              {t('appProxy.rulesActive', { count: activeRuleCount })}
            </span>
          </div>

          {/* what the active mode means — same wording as the App Proxy cards */}
          {appProxyConfig && (
            <p className="-mt-1.5 mb-3 text-[10.5px] leading-snug text-muted-foreground">
              {t(MODE_DESC_KEYS[appProxyConfig.mode])}
            </p>
          )}

          {/* rule-mode guard */}
          {proxyMode !== 'rule' && (
            <div className="mb-3 flex items-start gap-2 rounded-md border border-warning/35 bg-warning/[0.07] px-2.5 py-2">
              <AlertTriangle className="mt-px size-3.5 shrink-0 text-warning" />
              <div className="min-w-0 flex-1">
                <p className="text-[11.5px] font-medium text-warning">
                  {t('dash.appProxyRuleRequired')}
                </p>
                <button
                  type="button"
                  onClick={() => void changeProxyMode('rule')}
                  disabled={switchingMode}
                  className="mt-1 text-[11px] font-medium text-primary underline-offset-2 hover:underline disabled:opacity-50"
                >
                  {t('dash.switchToRule')} →
                </button>
              </div>
            </div>
          )}

          {/* quick toggles */}
          <div className="min-h-0 flex-1">
            {quickRules.length === 0 ? (
              <div className="flex h-full min-h-[104px] flex-col items-center justify-center gap-1 rounded-md border border-dashed border-border px-3 py-4 text-center">
                <p className="text-[12px] font-medium text-foreground">{t('dash.noApps')}</p>
                <p className="text-[10.5px] text-muted-foreground">{t('dash.noAppsHint')}</p>
              </div>
            ) : (
              <ul className="divide-y divide-border/70">
                {quickRules.map((rule) => (
                  <li key={rule.id} className="flex items-center gap-2.5 py-[7px]">
                    <span className="grid size-6 shrink-0 place-items-center rounded bg-secondary font-mono text-[10px] font-semibold uppercase text-muted-foreground">
                      {rule.displayName.slice(0, 1)}
                    </span>
                    <span className="min-w-0 flex-1">
                      <span className="block truncate text-[12px] font-medium text-foreground">
                        {rule.displayName}
                      </span>
                      <span className="block truncate font-mono text-[10px] text-muted-foreground">
                        {rule.processName}
                      </span>
                    </span>
                    <span
                      className={`badge shrink-0 ${
                        appProxyConfig?.mode === 'whitelist'
                          ? 'badge-proxy'
                          : appProxyConfig?.mode === 'blacklist'
                            ? 'badge-direct'
                            : rule.action === 'proxy'
                              ? 'badge-proxy'
                              : rule.action === 'direct'
                                ? 'badge-direct'
                                : rule.action === 'reject'
                                  ? 'badge-reject'
                                  : 'bg-secondary text-muted-foreground'
                      }`}
                    >
                      {appProxyConfig && appProxyConfig.mode !== 'override'
                        ? t(MODE_QUICK_KEYS[appProxyConfig.mode])
                        : t(`appProxy.policy.${rule.action}`)}
                    </span>
                    <Switch
                      checked={rule.enabled}
                      onChange={(checked) => void setAppRuleEnabled(rule.id, checked)}
                      label={`${rule.displayName} ${t('common.enabled')}`}
                    />
                  </li>
                ))}
              </ul>
            )}
          </div>

          <button
            type="button"
            onClick={() => setActiveTab('appProxy')}
            className="btn btn-secondary mt-3 h-8 w-full text-[12px]"
          >
            <Boxes className="size-3.5" />
            {t('dash.appProxyOpen')}
          </button>
        </section>
      </div>

      {/* ================================================ profile + runtime */}
      <div className="grid gap-4 lg:grid-cols-2">
        {/* active profile */}
        <section className="card p-4 md:p-5">
          <div className="mb-3 flex items-center justify-between gap-3">
            <h2 className="text-[13.5px] font-semibold">{t('dash.profileTitle')}</h2>
            <button
              type="button"
              onClick={() => setActiveTab('profiles')}
              className="btn btn-ghost -mr-1.5 h-7 px-2 text-[11.5px] text-primary"
            >
              {t('dash.profileManage')}
              <ChevronRight className="size-3.5" />
            </button>
          </div>

          {activeProfile ? (
            <div className="rounded-lg border border-border bg-secondary/40 p-3">
              <div className="flex items-start justify-between gap-3">
                <div className="min-w-0">
                  <p className="truncate text-[13px] font-medium text-foreground">
                    {activeProfile.name}
                  </p>
                  <p className="truncate font-mono text-[10.5px] text-muted-foreground">
                    {hostOf(activeProfile.url) ?? activeProfile.filePath}
                  </p>
                </div>
                <span className="badge shrink-0 bg-success/10 text-success">
                  {t('common.running')}
                </span>
              </div>

              <div className="mt-2.5 grid grid-cols-3 gap-2">
                <div className="rounded-md bg-card px-2 py-1.5">
                  <p className="font-mono text-[15px] font-semibold leading-tight tabular-nums text-foreground">
                    {activeProfile.nodeCount}
                  </p>
                  <p className="text-[10px] text-muted-foreground">{t('common.nodes')}</p>
                </div>
                <div className="rounded-md bg-card px-2 py-1.5">
                  <p className="font-mono text-[15px] font-semibold leading-tight tabular-nums text-foreground">
                    {activeProfile.ruleCount}
                  </p>
                  <p className="text-[10px] text-muted-foreground">{t('common.rules')}</p>
                </div>
                <div className="rounded-md bg-card px-2 py-1.5">
                  <p className="truncate text-[12px] font-medium leading-tight text-foreground">
                    {relativeTime(activeProfile.updatedAt, t)}
                  </p>
                  <p className="text-[10px] text-muted-foreground">{t('dash.profileUpdated')}</p>
                </div>
              </div>
            </div>
          ) : (
            <div className="flex flex-col items-center justify-center gap-1 rounded-lg border border-dashed border-border px-3 py-8 text-center">
              <p className="text-[12.5px] font-medium text-foreground">{t('dash.profileNone')}</p>
              <p className="text-[11px] text-muted-foreground">{t('dash.profileNoneHint')}</p>
              <button
                type="button"
                onClick={() => setActiveTab('profiles')}
                className="btn btn-primary mt-2 h-8 px-3 text-[12px]"
              >
                {t('dash.profileManage')}
              </button>
            </div>
          )}
        </section>

        {/* runtime info */}
        <section className="card p-4 md:p-5">
          <div className="mb-3 flex items-center gap-2">
            <span className="grid size-7 place-items-center rounded-md bg-secondary text-muted-foreground">
              <Cpu className="size-[15px]" strokeWidth={2} />
            </span>
            <h2 className="text-[13.5px] font-semibold">{t('dash.infoTitle')}</h2>
          </div>

          <dl className="grid grid-cols-2 gap-x-3 gap-y-1.5 text-[11.5px]">
            <InfoRow label={t('setting.mixedPort')} value={String(settings.mixedPort)} mono />
            <InfoRow
              label={t('setting.controllerPort')}
              value={String(settings.controllerPort)}
              mono
            />
            <InfoRow
              label={t('setting.allowLan')}
              value={settings.allowLan ? t('common.on') : t('common.off')}
            />
            <InfoRow
              label={t('setting.ipv6')}
              value={settings.ipv6 ? t('common.on') : t('common.off')}
            />
            <InfoRow label={t('setting.logLevel')} value={settings.logLevel} mono />
            <InfoRow label={t('dash.platform')} value={coreStatus?.platform ?? '—'} mono />
          </dl>

          <div className="mt-3 border-t border-border/70 pt-2">
            <p className="text-[10px] uppercase tracking-wide text-muted-foreground">
              {t('dash.corePath')}
            </p>
            <p className="selectable break-all font-mono text-[10.5px] leading-relaxed text-foreground/75">
              {coreStatus?.corePath ?? '—'}
            </p>
          </div>
        </section>
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------------- *
 * Bits
 * ------------------------------------------------------------------------- */

function InfoRow({ label, value, mono = false }: { label: string; value: string; mono?: boolean }) {
  return (
    <div className="flex items-baseline justify-between gap-2 border-b border-border/50 pb-1">
      <dt className="shrink-0 text-muted-foreground">{label}</dt>
      <dd
        className={`truncate text-right font-medium text-foreground/85 ${
          mono ? 'font-mono tabular-nums' : ''
        }`}
      >
        {value}
      </dd>
    </div>
  );
}

interface StatCardProps {
  icon: LucideIcon;
  label: string;
  value: string;
  hint: string;
  tone: string;
}

/** Compact telemetry tile — memory / connections live here. */
function StatCard({ icon: Icon, label, value, hint, tone }: StatCardProps) {
  return (
    <div className="card flex items-center gap-2.5 px-3 py-2.5">
      <span className={`grid size-8 shrink-0 place-items-center rounded-md bg-secondary ${tone}`}>
        <Icon className="size-4" strokeWidth={2} />
      </span>
      <span className="min-w-0">
        <span className="block truncate font-mono text-[14px] font-semibold leading-tight tabular-nums text-foreground">
          {value}
        </span>
        <span className="block truncate text-[10px] leading-tight text-muted-foreground">
          {label}
        </span>
        <span className="sr-only">{hint}</span>
      </span>
    </div>
  );
}
