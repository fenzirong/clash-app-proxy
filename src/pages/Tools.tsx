/**
 * Toolbox — the network operations page.
 *
 * Four independent cards, each with its own loading state so a slow probe never
 * blocks the rest of the page:
 *
 *   1. 出口 IP 检测      — direct vs. proxied egress, side by side.
 *   2. 连通性测速        — the streaming / AI unlock matrix.
 *   3. 终端代理命令      — live snippets rendered from `settings.mixedPort`.
 *   4. 运维快捷工具      — fake-IP flush, geo refresh, data dir, UWP exempt.
 *
 * Everything goes through `services/tauriApi`; nothing here talks to Tauri
 * directly, so the browser preview keeps working against the mock backend.
 */
import { useCallback, useEffect, useMemo, useState } from 'react';
import type { ReactNode } from 'react';
import {
  Activity,
  Building2,
  Check,
  Copy,
  Database,
  Eraser,
  FolderOpen,
  Gauge,
  Globe,
  Loader2,
  MapPin,
  Play,
  Radar,
  RefreshCw,
  ShieldCheck,
  Terminal,
  Zap,
} from 'lucide-react';
import type { LucideIcon } from 'lucide-react';

import { useT } from '../i18n';
import { tauriApi } from '../services/tauriApi';
import { useAppStore } from '../stores/useAppStore';
import type { ConnectivityTargetResult, IpInfoResult } from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Helpers
 * ------------------------------------------------------------------------- */

function errorText(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === 'string') return err;
  return 'IPC error';
}

/** Clipboard write with a legacy fallback for WebViews without the async API. */
async function writeClipboard(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    /* fall through to the textarea shim */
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

/** "1.2 MB" / "812 KB" / "—" — language-neutral, bytes in. */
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

/* ------------------------------------------------------------------------- *
 * Local primitives
 * ------------------------------------------------------------------------- */

interface SectionProps {
  icon: LucideIcon;
  title: string;
  description?: string;
  action?: ReactNode;
  children: ReactNode;
}

function Section({ icon: Icon, title, description, action, children }: SectionProps) {
  return (
    <section className="card overflow-hidden">
      <header className="flex items-start gap-2.5 border-b border-border px-3.5 py-2.5 md:px-4">
        <span className="grid size-7 shrink-0 place-items-center rounded-md bg-primary/10 text-primary">
          <Icon className="size-3.5" strokeWidth={2.1} />
        </span>
        <div className="min-w-0 flex-1">
          <h2 className="text-[13px] font-semibold leading-tight">{title}</h2>
          {description && (
            <p className="mt-0.5 text-[11px] leading-snug text-muted-foreground">{description}</p>
          )}
        </div>
        {action && <div className="shrink-0">{action}</div>}
      </header>
      <div className="p-3.5 md:p-4">{children}</div>
    </section>
  );
}

function Field({ label, value, mono = true }: { label: string; value: string; mono?: boolean }) {
  return (
    <div className="flex items-baseline justify-between gap-2 border-b border-border/50 py-1 last:border-b-0">
      <span className="shrink-0 text-[10.5px] text-muted-foreground">{label}</span>
      <span
        className={`min-w-0 truncate text-right text-[11.5px] font-medium text-foreground/85 ${
          mono ? 'font-mono tabular-nums' : ''
        }`}
      >
        {value}
      </span>
    </div>
  );
}

/* ------------------------------------------------------------------------- *
 * Command generation
 * ------------------------------------------------------------------------- */

interface ShellCommand {
  id: string;
  /** Proper nouns — never translated. */
  label: string;
  command: string;
}

function buildCommands(port: number): ShellCommand[] {
  const http = `http://127.0.0.1:${port}`;
  const socks = `socks5://127.0.0.1:${port}`;

  return [
    {
      id: 'powershell',
      label: 'PowerShell',
      command: `$env:HTTP_PROXY="${http}"; $env:HTTPS_PROXY="${http}"; $env:ALL_PROXY="${socks}"`,
    },
    {
      id: 'cmd',
      label: 'CMD',
      command: `set HTTP_PROXY=${http} && set HTTPS_PROXY=${http} && set ALL_PROXY=${socks}`,
    },
    {
      id: 'bash',
      label: 'Bash / Zsh',
      command: `export http_proxy=${http}\nexport https_proxy=${http}\nexport all_proxy=${socks}`,
    },
    {
      id: 'git',
      label: 'Git',
      command: `git config --global http.proxy ${http}\ngit config --global https.proxy ${http}`,
    },
    {
      id: 'curl',
      label: 'curl',
      command: `curl -x ${http} -I https://www.gstatic.com/generate_204`,
    },
  ];
}

/* ------------------------------------------------------------------------- *
 * Page
 * ------------------------------------------------------------------------- */

export default function Tools() {
  const { t } = useT();

  const settings = useAppStore((state) => state.settings);
  const coreStatus = useAppStore((state) => state.coreStatus);
  const memory = useAppStore((state) => state.memory);
  const showToast = useAppStore((state) => state.showToast);

  const port = settings?.mixedPort ?? 7890;
  const running = Boolean(coreStatus?.running);

  /* ---- egress IP ------------------------------------------------------- */

  const [direct, setDirect] = useState<IpInfoResult | null>(null);
  const [proxied, setProxied] = useState<IpInfoResult | null>(null);
  const [ipBusy, setIpBusy] = useState(false);

  const runIpCheck = useCallback(async () => {
    if (ipBusy) return;
    setIpBusy(true);
    try {
      // Both probes are independent: one failing must not hide the other.
      const [directResult, proxyResult] = await Promise.allSettled([
        tauriApi.checkIpInfo(false),
        tauriApi.checkIpInfo(true),
      ]);
      if (directResult.status === 'fulfilled') setDirect(directResult.value);
      else
        setDirect({
          ip: '',
          country: '',
          region: '',
          city: '',
          isp: '',
          latencyMs: 0,
          viaProxy: false,
          error: errorText(directResult.reason),
        });
      if (proxyResult.status === 'fulfilled') setProxied(proxyResult.value);
      else
        setProxied({
          ip: '',
          country: '',
          region: '',
          city: '',
          isp: '',
          latencyMs: 0,
          viaProxy: true,
          error: errorText(proxyResult.reason),
        });
    } finally {
      setIpBusy(false);
    }
  }, [ipBusy]);

  /* ---- connectivity matrix -------------------------------------------- */

  const [matrix, setMatrix] = useState<ConnectivityTargetResult[] | null>(null);
  const [matrixBusy, setMatrixBusy] = useState(false);

  const runConnectivity = useCallback(async () => {
    if (matrixBusy) return;
    setMatrixBusy(true);
    try {
      const results = await tauriApi.checkConnectivity();
      setMatrix(results);
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    } finally {
      setMatrixBusy(false);
    }
  }, [matrixBusy, showToast]);

  const matrixOk = useMemo(
    () => (matrix ? matrix.filter((entry) => entry.ok).length : 0),
    [matrix],
  );

  /* ---- terminal commands ---------------------------------------------- */

  const commands = useMemo(() => buildCommands(port), [port]);
  const [copiedId, setCopiedId] = useState<string | null>(null);

  useEffect(() => {
    if (!copiedId) return;
    const timer = window.setTimeout(() => setCopiedId(null), 1600);
    return () => window.clearTimeout(timer);
  }, [copiedId]);

  const copyCommand = useCallback(
    async (entry: ShellCommand) => {
      const ok = await writeClipboard(entry.command);
      if (ok) {
        setCopiedId(entry.id);
        showToast({ key: 'toast.commandCopied', vars: { shell: entry.label }, tone: 'success' });
      } else {
        showToast({ key: 'toast.copyFailed', tone: 'error' });
      }
    },
    [showToast],
  );

  /** Copy every shell at once — handy when setting up several environments. */
  const copyAll = useCallback(async () => {
    const blob = commands.map((entry) => `# ${entry.label}\n${entry.command}`).join('\n\n');
    const ok = await writeClipboard(blob);
    showToast(
      ok ? { key: 'toast.copied', tone: 'success' } : { key: 'toast.copyFailed', tone: 'error' },
    );
  }, [commands, showToast]);

  /* ---- maintenance ---------------------------------------------------- */

  type MaintenanceId = 'fakeIp' | 'geo' | 'dataDir' | 'uwp';
  const [busy, setBusy] = useState<MaintenanceId | null>(null);
  const [report, setReport] = useState<string | null>(null);

  const runMaintenance = useCallback(
    async (id: MaintenanceId) => {
      if (busy) return;
      setBusy(id);
      setReport(null);
      try {
        if (id === 'fakeIp') {
          await tauriApi.mihomoFlushFakeIp();
          showToast({ key: 'dns.flushed', tone: 'success' });
        } else if (id === 'geo') {
          await tauriApi.mihomoUpdateGeo();
          showToast({ key: 'geo.updated', tone: 'success' });
        } else if (id === 'dataDir') {
          const path = await tauriApi.openDataDir();
          setReport(path);
          showToast({ key: 'toast.dataDirOpened', vars: { path }, tone: 'info' });
        } else {
          const output = await tauriApi.runUwpLoopbackExempt();
          setReport(output);
          showToast({ key: 'toast.uwpDone', tone: 'success' });
        }
      } catch (err) {
        showToast({ text: errorText(err), tone: 'error' });
      } finally {
        setBusy(null);
      }
    },
    [busy, showToast],
  );

  const maintenanceItems: Array<{
    id: MaintenanceId;
    icon: LucideIcon;
    titleKey: string;
    descKey: string;
    disabled: boolean;
  }> = [
    {
      id: 'fakeIp',
      icon: Eraser,
      titleKey: 'tools.maintenance.flushFakeIp',
      descKey: 'tools.maintenance.flushFakeIpDesc',
      disabled: !running,
    },
    {
      id: 'geo',
      icon: Database,
      titleKey: 'tools.maintenance.updateGeo',
      descKey: 'tools.maintenance.updateGeoDesc',
      disabled: !running,
    },
    {
      id: 'dataDir',
      icon: FolderOpen,
      titleKey: 'tools.maintenance.openDataDir',
      descKey: 'tools.maintenance.openDataDirDesc',
      disabled: false,
    },
    {
      id: 'uwp',
      icon: ShieldCheck,
      titleKey: 'tools.maintenance.uwp',
      descKey: 'tools.maintenance.uwpDesc',
      disabled: false,
    },
  ];

  /* ---- render --------------------------------------------------------- */

  const renderIpPanel = (result: IpInfoResult | null, badgeKey: string, tone: string) => {
    const failed = Boolean(result?.error);
    return (
      <div className="rounded-lg border border-border bg-secondary/40 p-3">
        <div className="mb-2 flex items-center justify-between gap-2">
          <span className={`badge ${tone}`}>{t(badgeKey)}</span>
          <span className="font-mono text-[10.5px] text-muted-foreground">
            {result && !failed ? `${result.latencyMs} ms` : ''}
          </span>
        </div>

        {!result ? (
          <p className="py-3 text-center text-[11.5px] text-muted-foreground">{t('tools.ip.idle')}</p>
        ) : failed ? (
          <p className="break-words py-3 text-center text-[11.5px] text-danger">
            {t('tools.ip.failed')} · {result.error}
          </p>
        ) : (
          <>
            <p className="selectable break-all text-center font-mono text-[15px] font-semibold leading-tight text-foreground">
              {result.ip}
            </p>
            <div className="mt-2">
              <Field
                label={t('tools.ip.country')}
                value={[result.country, result.region].filter(Boolean).join(' · ') || '—'}
                mono={false}
              />
              <Field label={t('tools.ip.city')} value={result.city || '—'} mono={false} />
              <Field label={t('tools.ip.isp')} value={result.isp || '—'} mono={false} />
              <Field label={t('tools.ip.latency')} value={`${result.latencyMs} ms`} />
            </div>
          </>
        )}
      </div>
    );
  };

  return (
    <div className="space-y-4">
      {/* =============================================================== head */}
      <div className="flex flex-wrap items-start gap-3">
        <div className="mr-auto min-w-0">
          <h1 className="flex items-center gap-2 text-[17px] leading-tight">
            <Terminal className="size-[18px] text-primary" strokeWidth={2.1} />
            {t('tools.title')}
          </h1>
          <p className="mt-0.5 text-[11.5px] leading-snug text-muted-foreground">
            {t('tools.subtitle')}
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          <span className="badge bg-secondary text-muted-foreground">
            {t('setting.mixedPort')} {port}
          </span>
          <span
            className={`badge ${
              running ? 'bg-success/10 text-success' : 'bg-secondary text-muted-foreground'
            }`}
          >
            {running ? t('core.running') : t('core.stopped')}
          </span>
          <span className="badge bg-secondary text-muted-foreground">
            {t('coreTab.memory')} {formatBytes(memory.inuse)}
          </span>
        </div>
      </div>

      {/* ========================================================= egress IP */}
      <Section
        icon={Radar}
        title={t('tools.ip.title')}
        description={t('tools.ip.desc')}
        action={
          <button
            type="button"
            onClick={() => void runIpCheck()}
            disabled={ipBusy}
            className="btn btn-primary h-7 px-2.5 text-[11.5px]"
          >
            {ipBusy ? (
              <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
            ) : (
              <RefreshCw className="size-3.5" strokeWidth={2.2} />
            )}
            {ipBusy ? t('tools.ip.checking') : direct ? t('tools.ip.recheck') : t('tools.ip.check')}
          </button>
        }
      >
        <div className="grid gap-2.5 sm:grid-cols-2">
          {renderIpPanel(direct, 'tools.ip.directBadge', 'bg-secondary text-muted-foreground')}
          {renderIpPanel(proxied, 'tools.ip.proxyBadge', 'bg-primary/10 text-primary')}
        </div>

        {!direct && !proxied && (
          <p className="mt-2 text-center text-[10.5px] leading-snug text-muted-foreground">
            {t('tools.ip.idleHint')}
          </p>
        )}
      </Section>

      {/* ===================================================== connectivity */}
      <Section
        icon={Gauge}
        title={t('tools.connectivity.title')}
        description={t('tools.connectivity.desc')}
        action={
          <button
            type="button"
            onClick={() => void runConnectivity()}
            disabled={matrixBusy}
            className="btn btn-primary h-7 px-2.5 text-[11.5px]"
          >
            {matrixBusy ? (
              <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
            ) : (
              <Play className="size-3.5" strokeWidth={2.2} />
            )}
            {matrixBusy ? t('tools.connectivity.running') : t('tools.connectivity.run')}
          </button>
        }
      >
        {matrix === null ? (
          <div className="rounded-md border border-dashed border-border px-3 py-5 text-center">
            <p className="text-[11.5px] font-medium text-foreground">
              {t('tools.connectivity.idle')}
            </p>
            <p className="mt-0.5 text-[10.5px] leading-snug text-muted-foreground">
              {t('tools.connectivity.idleHint')}
            </p>
          </div>
        ) : (
          <>
            <div className="mb-2 flex items-center gap-2">
              <span className="text-[11px] font-medium text-foreground">
                {t('tools.connectivity.summary', { ok: matrixOk, total: matrix.length })}
              </span>
              <div className="h-1.5 min-w-0 flex-1 overflow-hidden rounded-full bg-secondary">
                <div
                  className={`h-full rounded-full transition-all duration-500 ease-swift ${
                    matrix.length > 0 && matrixOk === matrix.length ? 'bg-success' : 'bg-primary'
                  }`}
                  style={{
                    width: `${matrix.length > 0 ? Math.round((matrixOk / matrix.length) * 100) : 0}%`,
                  }}
                />
              </div>
            </div>

            <ul className="grid gap-1.5 sm:grid-cols-2">
              {matrix.map((entry) => (
                <li
                  key={`${entry.name}-${entry.url}`}
                  className={`flex items-center gap-2 rounded-md border px-2.5 py-2 ${
                    entry.ok
                      ? 'border-success/30 bg-success/[0.06]'
                      : 'border-danger/30 bg-danger/[0.06]'
                  }`}
                >
                  <span
                    className={`grid size-6 shrink-0 place-items-center rounded ${
                      entry.ok ? 'bg-success/15 text-success' : 'bg-danger/15 text-danger'
                    }`}
                  >
                    {entry.ok ? (
                      <Check className="size-3.5" strokeWidth={2.6} />
                    ) : (
                      <Activity className="size-3.5" strokeWidth={2.2} />
                    )}
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-[12px] font-medium leading-tight text-foreground">
                      {entry.name}
                    </span>
                    <span className="block truncate text-[10px] leading-tight text-muted-foreground">
                      {entry.detail}
                    </span>
                  </span>
                  <span
                    className={`badge shrink-0 ${
                      entry.ok ? 'bg-success/15 text-success' : 'bg-danger/15 text-danger'
                    }`}
                  >
                    {entry.ok ? t('tools.connectivity.ok') : t('tools.connectivity.fail')}
                  </span>
                  <span className="w-12 shrink-0 text-right font-mono text-[10.5px] tabular-nums text-muted-foreground">
                    {entry.ok ? `${entry.latencyMs}ms` : '—'}
                  </span>
                </li>
              ))}
            </ul>
          </>
        )}
      </Section>

      {/* ================================================= terminal commands */}
      <Section
        icon={Zap}
        title={t('tools.term.title')}
        description={t('tools.term.desc', { port })}
        action={
          <button
            type="button"
            onClick={() => void copyAll()}
            className="btn btn-secondary h-7 px-2.5 text-[11.5px]"
          >
            <Copy className="size-3.5" strokeWidth={2.1} />
            {t('common.all')}
          </button>
        }
      >
        <ul className="space-y-1.5">
          {commands.map((entry) => {
            const copied = copiedId === entry.id;
            return (
              <li
                key={entry.id}
                className="overflow-hidden rounded-md border border-border bg-secondary/40"
              >
                <div className="flex items-center gap-2 border-b border-border/70 px-2.5 py-1">
                  <span className="font-mono text-[10.5px] font-semibold uppercase tracking-wide text-muted-foreground">
                    {entry.label}
                  </span>
                  <button
                    type="button"
                    onClick={() => void copyCommand(entry)}
                    className={`ml-auto inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10.5px] font-medium transition-colors ${
                      copied
                        ? 'text-success'
                        : 'text-muted-foreground hover:bg-secondary hover:text-foreground'
                    }`}
                  >
                    {copied ? (
                      <Check className="size-3" strokeWidth={2.6} />
                    ) : (
                      <Copy className="size-3" strokeWidth={2.1} />
                    )}
                    {copied ? t('common.copied') : t('common.copy')}
                  </button>
                </div>
                <pre className="selectable overflow-x-auto px-2.5 py-2 font-mono text-[11px] leading-relaxed text-foreground/85">
                  {entry.command}
                </pre>
              </li>
            );
          })}
        </ul>

        <div className="mt-2 space-y-0.5">
          <p className="text-[10.5px] leading-snug text-muted-foreground">{t('tools.term.hint')}</p>
          <p className="text-[10.5px] leading-snug text-muted-foreground">
            {t('tools.term.clearHint')}
          </p>
        </div>
      </Section>

      {/* ======================================================= maintenance */}
      <Section
        icon={ShieldCheck}
        title={t('tools.maintenance.title')}
        description={t('tools.maintenance.desc')}
      >
        <div className="grid gap-1.5 sm:grid-cols-2">
          {maintenanceItems.map((item) => {
            const Icon = item.icon;
            const itemBusy = busy === item.id;
            return (
              <button
                key={item.id}
                type="button"
                onClick={() => void runMaintenance(item.id)}
                disabled={item.disabled || busy !== null}
                className="flex items-start gap-2.5 rounded-md border border-border bg-secondary/40 px-2.5 py-2 text-left transition-colors hover:bg-secondary disabled:cursor-not-allowed disabled:opacity-50"
              >
                <span className="mt-px grid size-7 shrink-0 place-items-center rounded-md bg-card text-primary">
                  {itemBusy ? (
                    <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
                  ) : (
                    <Icon className="size-3.5" strokeWidth={2} />
                  )}
                </span>
                <span className="min-w-0">
                  <span className="block truncate text-[12px] font-medium leading-tight text-foreground">
                    {t(item.titleKey)}
                  </span>
                  <span className="mt-0.5 block text-[10.5px] leading-snug text-muted-foreground">
                    {itemBusy ? t('tools.maintenance.running') : t(item.descKey)}
                  </span>
                </span>
              </button>
            );
          })}
        </div>

        {report && (
          <pre className="selectable mt-2 max-h-40 overflow-auto rounded-md bg-secondary/60 px-2.5 py-2 font-mono text-[10.5px] leading-relaxed text-muted-foreground">
            {report}
          </pre>
        )}

        {!running && (
          <p className="mt-2 flex items-center gap-1.5 text-[10.5px] text-warning">
            <Globe className="size-3" strokeWidth={2.1} />
            {t('core.offline')}
          </p>
        )}

        <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[10px] text-muted-foreground">
          <span className="inline-flex items-center gap-1">
            <MapPin className="size-3" strokeWidth={2} />
            geoip.metadb
          </span>
          <span className="inline-flex items-center gap-1">
            <Building2 className="size-3" strokeWidth={2} />
            geosite.dat
          </span>
          <span className="inline-flex items-center gap-1">
            <Activity className="size-3" strokeWidth={2} />
            {coreStatus?.controllerUrl ?? '—'}
          </span>
        </div>
      </Section>
    </div>
  );
}
