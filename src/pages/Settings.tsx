/**
 * Settings centre — four tabs, Clash Verge Rev / Nyanpasu style.
 *
 *   1. 常规与系统   ports, network, TUN, desktop behaviour, delay test, appearance
 *   2. DNS 中心     full `DnsConfig` editor + hot reload + fake-IP flush
 *   3. 内核与 Geo   core lifecycle, release check / upgrade, geo data refresh
 *   4. 备份与同步   local JSON export / import + WebDAV cloud sync
 *
 * Editing model: every source of truth (`AppSettings`, `DnsConfig`,
 * `WebDavConfig`) is loaded into a draft, compared for dirtiness, and saved once.
 * Only `systemProxy` needs a side command because it mutates the OS, not Mihomo.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import {
  AlertCircle,
  CheckCircle2,
  Cloud,
  Cpu,
  Database,
  Download,
  Eraser,
  Eye,
  EyeOff,
  Globe,
  Loader2,
  Monitor,
  Play,
  Power,
  RefreshCw,
  RotateCcw,
  Save,
  Server,
  Shield,
  SlidersHorizontal,
  Timer,
  Upload,
} from 'lucide-react';
import type { LucideIcon } from 'lucide-react';

import { useT } from '../i18n';
import ElevationBanner from '../components/ElevationBanner';
import { tauriApi } from '../services/tauriApi';
import { emitStateChanged, useAppStore } from '../stores/useAppStore';
import type {
  AppLanguage,
  AppSettings,
  BackupSummary,
  CoreReleaseInfo,
  CoreStatus,
  DnsConfig,
  LogLevel,
  ProxyMode,
  ThemeMode,
  TunStack,
  WebDavConfig,
} from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Types & helpers
 * ------------------------------------------------------------------------- */

type SettingsTab = 'general' | 'dns' | 'core' | 'backup';

const TABS: Array<{ id: SettingsTab; labelKey: string; icon: LucideIcon }> = [
  { id: 'general', labelKey: 'settings.tab.general', icon: SlidersHorizontal },
  { id: 'dns', labelKey: 'settings.tab.dns', icon: Globe },
  { id: 'core', labelKey: 'settings.tab.core', icon: Cpu },
  { id: 'backup', labelKey: 'settings.tab.backup', icon: Cloud },
];

function errorText(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === 'string') return err;
  return 'IPC error';
}

/** 3725 -> "1h 2m"; language-neutral by design. */
function formatUptime(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return '—';
  if (seconds < 60) return `${Math.floor(seconds)}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${Math.floor(seconds % 60)}s`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h ${minutes % 60}m`;
  return `${Math.floor(hours / 24)}d ${hours % 24}h`;
}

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

/** ISO-8601 UTC -> local "2026-12-09 15:02". Falls back to the raw string. */
function formatDateTime(iso?: string | null): string {
  if (!iso) return '—';
  const stamp = Date.parse(iso);
  if (!Number.isFinite(stamp)) return iso;
  const date = new Date(stamp);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(
    date.getHours(),
  )}:${pad(date.getMinutes())}`;
}

const toLines = (text: string): string[] =>
  text
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line.length > 0);

const fromLines = (lines: string[] | undefined): string => (lines ?? []).join('\n');

interface DnsText {
  defaultNameserver: string;
  nameserver: string;
  fallback: string;
  fakeIpFilter: string;
}

/** The DNS payload actually sent to the core: the textareas win. */
function normalizeDns(config: DnsConfig, text: DnsText): DnsConfig {
  return {
    ...config,
    defaultNameserver: toLines(text.defaultNameserver),
    nameserver: toLines(text.nameserver),
    fallback: toLines(text.fallback),
    fakeIpFilter: toLines(text.fakeIpFilter),
  };
}

const dnsTextOf = (config: DnsConfig): DnsText => ({
  defaultNameserver: fromLines(config.defaultNameserver),
  nameserver: fromLines(config.nameserver),
  fallback: fromLines(config.fallback),
  fakeIpFilter: fromLines(config.fakeIpFilter),
});

/** Trigger a browser download for an in-memory text blob. */
function downloadTextFile(filename: string, text: string): void {
  const blob = new Blob([text], { type: 'application/json;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement('a');
  anchor.href = url;
  anchor.download = filename;
  anchor.rel = 'noopener';
  anchor.style.display = 'none';
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 1500);
}

function backupFilename(): string {
  const stamp = new Date().toISOString().slice(0, 19).replace(/[:T]/g, '-');
  return `clash-app-proxy-backup-${stamp}.json`;
}

/* ------------------------------------------------------------------------- *
 * Local primitives
 * ------------------------------------------------------------------------- */

function TabButton({
  active,
  icon: Icon,
  label,
  onClick,
}: {
  active: boolean;
  icon: LucideIcon;
  label: string;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      role="tab"
      aria-selected={active}
      onClick={onClick}
      className={`flex min-w-0 flex-1 items-center justify-center gap-1.5 rounded-md px-2 py-1.5 text-[12px] font-medium transition-colors duration-150 md:flex-none md:justify-start md:px-3 ${
        active
          ? 'bg-card text-foreground shadow-sm'
          : 'text-muted-foreground hover:text-foreground'
      }`}
    >
      <Icon className="size-3.5 shrink-0" strokeWidth={active ? 2.2 : 1.9} />
      <span className="truncate">{label}</span>
    </button>
  );
}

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
      <header className="flex items-start gap-2.5 border-b border-border px-3.5 py-2.5">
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
      <div className="divide-y divide-border/70 px-3.5 py-1">{children}</div>
    </section>
  );
}

interface RowProps {
  label: string;
  hint?: string;
  children?: ReactNode;
  stack?: boolean;
}

function Row({ label, hint, children, stack }: RowProps) {
  return (
    <div
      className={`flex gap-3 py-2.5 ${
        stack ? 'flex-col' : 'flex-wrap items-center justify-between'
      }`}
    >
      <div className="min-w-0">
        <p className="text-[12px] font-medium text-foreground">{label}</p>
        {hint && <p className="mt-0.5 text-[11px] leading-snug text-muted-foreground">{hint}</p>}
      </div>
      <div className={stack ? 'w-full' : 'shrink-0'}>{children}</div>
    </div>
  );
}

function Toggle({
  checked,
  onChange,
  disabled,
  label,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  disabled?: boolean;
  label: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      title={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={`relative h-[22px] w-[38px] shrink-0 rounded-full border transition-colors duration-200 ${
        checked ? 'border-primary bg-primary' : 'border-input/60 bg-secondary-hover'
      } ${disabled ? 'cursor-not-allowed opacity-40' : 'cursor-pointer'}`}
    >
      <span
        className={`pointer-events-none block size-[16px] rounded-full bg-white shadow-sm transition-transform duration-200 ${
          checked ? 'translate-x-[19px]' : 'translate-x-[3px]'
        }`}
      />
    </button>
  );
}

function Segmented<T extends string>({
  value,
  options,
  onChange,
  disabled,
}: {
  value: T;
  options: Array<{ value: T; label: string }>;
  onChange: (next: T) => void;
  disabled?: boolean;
}) {
  return (
    <div className="flex items-center gap-0.5 rounded-md bg-secondary p-0.5">
      {options.map((option) => (
        <button
          key={option.value}
          type="button"
          disabled={disabled}
          onClick={() => onChange(option.value)}
          className={`rounded-[6px] px-2.5 py-1 text-[11.5px] transition-colors ${
            value === option.value
              ? 'bg-card text-foreground shadow-sm'
              : 'text-muted-foreground hover:text-foreground'
          } ${disabled ? 'cursor-not-allowed opacity-50' : ''}`}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

function TextField({
  value,
  onChange,
  type = 'text',
  width = 'w-28',
  mono = true,
  placeholder,
  ariaLabel,
}: {
  value: string;
  onChange: (next: string) => void;
  type?: 'text' | 'password' | 'number';
  width?: string;
  mono?: boolean;
  placeholder?: string;
  ariaLabel: string;
}) {
  return (
    <input
      type={type}
      aria-label={ariaLabel}
      className={`input h-7 py-0 text-[11.5px] ${width} ${mono ? 'font-mono' : ''}`}
      value={value}
      placeholder={placeholder}
      spellCheck={false}
      onChange={(event) => onChange(event.target.value)}
    />
  );
}

function TextAreaField({
  label,
  hint,
  value,
  onChange,
  rows = 3,
  placeholder,
}: {
  label: string;
  hint?: string;
  value: string;
  onChange: (next: string) => void;
  rows?: number;
  placeholder?: string;
}) {
  return (
    <div className="py-2.5">
      <div className="mb-1 flex flex-wrap items-baseline justify-between gap-x-2">
        <p className="font-mono text-[11.5px] font-medium text-foreground">{label}</p>
        {hint && <p className="text-[10.5px] text-muted-foreground">{hint}</p>}
      </div>
      <textarea
        className="input selectable w-full resize-y py-1.5 font-mono text-[11.5px] leading-relaxed"
        rows={rows}
        value={value}
        placeholder={placeholder}
        spellCheck={false}
        onChange={(event) => onChange(event.target.value)}
      />
    </div>
  );
}

function SummaryTile({ label, value }: { label: string; value: string }) {
  return (
    <div className="rounded-md bg-secondary/60 px-2 py-1.5">
      <p className="truncate font-mono text-[12px] font-semibold leading-tight tabular-nums text-foreground">
        {value}
      </p>
      <p className="truncate text-[10px] leading-tight text-muted-foreground">{label}</p>
    </div>
  );
}

/* ------------------------------------------------------------------------- *
 * Page
 * ------------------------------------------------------------------------- */

export default function Settings() {
  const { t } = useT();

  const storeMemory = useAppStore((state) => state.memory);
  const showToast = useAppStore((state) => state.showToast);

  const [tab, setTab] = useState<SettingsTab>('general');

  /* ---- settings draft --------------------------------------------------- */
  const [saved, setSaved] = useState<AppSettings | null>(null);
  const [draft, setDraft] = useState<AppSettings | null>(null);
  const [saving, setSaving] = useState(false);
  const [showSecret, setShowSecret] = useState(false);

  /* ---- core ------------------------------------------------------------ */
  const [status, setStatus] = useState<CoreStatus | null>(null);
  const [coreBusy, setCoreBusy] = useState<'start' | 'stop' | 'restart' | null>(null);
  const [release, setRelease] = useState<CoreReleaseInfo | null>(null);
  const [releaseBusy, setReleaseBusy] = useState(false);
  const [downloading, setDownloading] = useState(false);
  const [geoBusy, setGeoBusy] = useState(false);

  /* ---- dns ------------------------------------------------------------- */
  const [dnsSaved, setDnsSaved] = useState<DnsConfig | null>(null);
  const [dnsDraft, setDnsDraft] = useState<DnsConfig | null>(null);
  const [dnsText, setDnsText] = useState<DnsText | null>(null);
  const [dnsSaving, setDnsSaving] = useState(false);
  const [flushing, setFlushing] = useState(false);

  /* ---- backup / webdav ------------------------------------------------- */
  const [webdavSaved, setWebdavSaved] = useState<WebDavConfig | null>(null);
  const [webdavDraft, setWebdavDraft] = useState<WebDavConfig | null>(null);
  const [showDavPassword, setShowDavPassword] = useState(false);
  const [webdavSaving, setWebdavSaving] = useState(false);
  const [webdavBusy, setWebdavBusy] = useState<'backup' | 'restore' | null>(null);
  const [exporting, setExporting] = useState(false);
  const [importing, setImporting] = useState(false);
  const [lastBackup, setLastBackup] = useState<BackupSummary | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  /* ---- load ------------------------------------------------------------ */

  const loadSettings = useCallback(async () => {
    try {
      const [nextSettings, nextStatus] = await Promise.all([
        tauriApi.getSettings(),
        tauriApi.getCoreStatus(),
      ]);
      setSaved(nextSettings);
      setDraft(nextSettings);
      setStatus(nextStatus);
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    }
  }, [showToast]);

  const loadDns = useCallback(async () => {
    try {
      const config = await tauriApi.getDnsConfig();
      setDnsSaved(config);
      setDnsDraft(config);
      setDnsText(dnsTextOf(config));
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    }
  }, [showToast]);

  const loadWebdav = useCallback(async () => {
    try {
      const config = await tauriApi.getWebDavConfig();
      setWebdavSaved(config);
      setWebdavDraft(config);
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    }
  }, [showToast]);

  useEffect(() => {
    void loadSettings();
    void loadDns();
    void loadWebdav();
  }, [loadSettings, loadDns, loadWebdav]);

  const patch = useCallback((partial: Partial<AppSettings>) => {
    setDraft((prev) => (prev ? { ...prev, ...partial } : prev));
  }, []);

  const settingsDirty = Boolean(saved && draft && JSON.stringify(saved) !== JSON.stringify(draft));

  const dnsDirty = useMemo(() => {
    if (!dnsSaved || !dnsDraft || !dnsText) return false;
    return (
      JSON.stringify(normalizeDns(dnsDraft, dnsText)) !==
      JSON.stringify(normalizeDns(dnsSaved, dnsTextOf(dnsSaved)))
    );
  }, [dnsSaved, dnsDraft, dnsText]);

  const webdavDirty = Boolean(
    webdavSaved && webdavDraft && JSON.stringify(webdavSaved) !== JSON.stringify(webdavDraft),
  );

  const dirty = settingsDirty || dnsDirty || webdavDirty;

  /* ---- save settings --------------------------------------------------- */

  const saveSettings = useCallback(async () => {
    if (!draft) return;
    const validPort = (value: number) => Number.isInteger(value) && value >= 1 && value <= 65535;
    if (!validPort(draft.mixedPort) || !validPort(draft.controllerPort)) {
      showToast({ text: '1-65535', tone: 'error' });
      return;
    }
    if (draft.mixedPort === draft.controllerPort) {
      showToast({ text: 'mixed-port = external-controller', tone: 'error' });
      return;
    }

    setSaving(true);
    try {
      if (saved && saved.systemProxy !== draft.systemProxy) {
        await tauriApi.setSystemProxy(draft.systemProxy);
      }
      const next = await tauriApi.updateSettings(draft);
      setSaved(next);
      setDraft(next);
      emitStateChanged({ source: 'settings-page', scope: 'settings' });
      showToast({ key: 'toast.saved', tone: 'success' });
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    } finally {
      setSaving(false);
    }
  }, [draft, saved, showToast]);

  const discardAll = useCallback(() => {
    if (saved) setDraft(saved);
    if (dnsSaved) {
      setDnsDraft(dnsSaved);
      setDnsText(dnsTextOf(dnsSaved));
    }
    if (webdavSaved) setWebdavDraft(webdavSaved);
    showToast({ key: 'common.discard', tone: 'info' });
  }, [dnsSaved, saved, showToast, webdavSaved]);

  /* ---- dns ------------------------------------------------------------- */

  const saveDns = useCallback(async () => {
    if (!dnsDraft || !dnsText) return;
    setDnsSaving(true);
    try {
      const payload = normalizeDns(dnsDraft, dnsText);
      const next = await tauriApi.saveDnsConfig(payload);
      setDnsSaved(next);
      setDnsDraft(next);
      setDnsText(dnsTextOf(next));
      emitStateChanged({ source: 'settings-page', scope: 'all' });
      showToast({ key: 'dns.saved', tone: 'success' });
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    } finally {
      setDnsSaving(false);
    }
  }, [dnsDraft, dnsText, showToast]);

  const flushFakeIp = useCallback(async () => {
    setFlushing(true);
    try {
      await tauriApi.mihomoFlushFakeIp();
      showToast({ key: 'dns.flushed', tone: 'success' });
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    } finally {
      setFlushing(false);
    }
  }, [showToast]);

  /* ---- core ------------------------------------------------------------ */

  const runCore = useCallback(
    async (action: 'start' | 'stop' | 'restart') => {
      setCoreBusy(action);
      try {
        const next =
          action === 'start'
            ? await tauriApi.startCore()
            : action === 'stop'
              ? await tauriApi.stopCore()
              : await tauriApi.restartCore();
        setStatus(next);
        emitStateChanged({ source: 'settings-page', scope: 'core' });
        showToast({
          key:
            action === 'start'
              ? 'toast.coreStarted'
              : action === 'stop'
                ? 'toast.coreStopped'
                : 'toast.coreRestarted',
          tone: action === 'stop' ? 'info' : 'success',
        });
      } catch (err) {
        showToast({ text: errorText(err), tone: 'error' });
        // Re-read the status so the persistent `lastError` banner explains this
        // failure instead of showing a stale, unrelated message.
        try {
          setStatus(await tauriApi.getCoreStatus());
        } catch {
          // Keep the previous status when the re-read itself fails.
        }
        emitStateChanged({ source: 'settings-page', scope: 'core' });
      } finally {
        setCoreBusy(null);
      }
    },
    [showToast],
  );

  const refreshStatus = useCallback(async () => {
    try {
      setStatus(await tauriApi.getCoreStatus());
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    }
  }, [showToast]);

  const checkRelease = useCallback(async () => {
    setReleaseBusy(true);
    try {
      setRelease(await tauriApi.checkCoreLatestRelease());
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    } finally {
      setReleaseBusy(false);
    }
  }, [showToast]);

  const upgradeCore = useCallback(async () => {
    setDownloading(true);
    try {
      await tauriApi.downloadMihomoCore();
      showToast({ key: 'coreTab.releaseDownloaded', tone: 'success' });
      setStatus(await tauriApi.getCoreStatus());
      emitStateChanged({ source: 'settings-page', scope: 'core' });
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    } finally {
      setDownloading(false);
    }
  }, [showToast]);

  const updateGeo = useCallback(async () => {
    setGeoBusy(true);
    try {
      await tauriApi.mihomoUpdateGeo();
      showToast({ key: 'geo.updated', tone: 'success' });
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    } finally {
      setGeoBusy(false);
    }
  }, [showToast]);

  /* ---- backup ---------------------------------------------------------- */

  const exportBackup = useCallback(async () => {
    setExporting(true);
    try {
      const json = await tauriApi.exportBackupJson();
      downloadTextFile(backupFilename(), json);
      setLastBackup({
        exportedAt: new Date().toISOString(),
        profileCount: 0,
        appRuleCount: 0,
        userRuleCount: 0,
      });
      showToast({ key: 'backup.exported', tone: 'success' });
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    } finally {
      setExporting(false);
    }
  }, [showToast]);

  const handleImportFile = useCallback(
    async (file: File | null) => {
      if (!file) return;
      if (!window.confirm(t('backup.confirmImport'))) return;
      setImporting(true);
      try {
        const text = await file.text();
        const summary = await tauriApi.importBackupJson(text);
        setLastBackup(summary);
        await Promise.all([loadSettings(), loadDns(), loadWebdav()]);
        emitStateChanged({ source: 'settings-page', scope: 'all' });
        showToast({ key: 'backup.imported', tone: 'success' });
      } catch (err) {
        showToast({ text: errorText(err), tone: 'error' });
      } finally {
        setImporting(false);
        if (fileInputRef.current) fileInputRef.current.value = '';
      }
    },
    [loadDns, loadSettings, loadWebdav, showToast, t],
  );

  const saveWebdav = useCallback(async () => {
    if (!webdavDraft) return;
    setWebdavSaving(true);
    try {
      const next = await tauriApi.saveWebDavConfig(webdavDraft);
      setWebdavSaved(next);
      setWebdavDraft(next);
      showToast({ key: 'webdav.saved', tone: 'success' });
    } catch (err) {
      showToast({ text: errorText(err), tone: 'error' });
    } finally {
      setWebdavSaving(false);
    }
  }, [webdavDraft, showToast]);

  const webdavAction = useCallback(
    async (action: 'backup' | 'restore') => {
      if (action === 'restore' && !window.confirm(t('webdav.confirmRestore'))) return;
      setWebdavBusy(action);
      try {
        const summary =
          action === 'backup'
            ? await tauriApi.webdavBackupNow()
            : await tauriApi.webdavRestoreNow();
        setLastBackup(summary);
        if (action === 'restore') {
          await Promise.all([loadSettings(), loadDns(), loadWebdav()]);
          emitStateChanged({ source: 'settings-page', scope: 'all' });
        }
        showToast({
          key: action === 'backup' ? 'webdav.backedUp' : 'webdav.restored',
          tone: 'success',
        });
      } catch (err) {
        showToast({ text: errorText(err), tone: 'error' });
      } finally {
        setWebdavBusy(null);
      }
    },
    [loadDns, loadSettings, loadWebdav, showToast, t],
  );

  /* ---- render ---------------------------------------------------------- */

  if (!draft) {
    return (
      <div className="space-y-3">
        {Array.from({ length: 4 }, (_, index) => (
          <div key={index} className="card h-[124px] animate-pulse-soft bg-secondary/40" />
        ))}
        <p className="text-center text-xs text-muted-foreground">{t('common.loading')}</p>
      </div>
    );
  }

  const running = Boolean(status?.running);

  return (
    <div className="space-y-3">
      {/* ============================================================= header */}
      <div className="flex flex-wrap items-start gap-3">
        <div className="mr-auto min-w-0">
          <h1 className="flex items-center gap-2 text-[17px] leading-tight">
            {t('settings.title')}
            {dirty && (
              <span className="badge bg-warning/10 text-warning">{t('settings.dirty')}</span>
            )}
          </h1>
          <p className="mt-0.5 text-[11.5px] leading-snug text-muted-foreground">
            {t('settings.subtitle')}
          </p>
        </div>
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            className="btn btn-secondary h-8 px-2.5 text-[12px]"
            onClick={discardAll}
            disabled={!dirty}
          >
            <RotateCcw className="size-3.5" strokeWidth={2} />
            {t('common.discard')}
          </button>
          <button
            type="button"
            className="btn btn-primary h-8 px-3 text-[12px]"
            onClick={() => void saveSettings()}
            disabled={!settingsDirty || saving}
          >
            {saving ? (
              <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
            ) : (
              <Save className="size-3.5" strokeWidth={2.1} />
            )}
            {t('common.save')}
          </button>
        </div>
      </div>

      {/* =============================================================== tabs */}
      <div
        role="tablist"
        className="flex w-full items-center gap-0.5 rounded-lg bg-secondary p-0.5"
      >
        {TABS.map((item) => (
          <TabButton
            key={item.id}
            active={tab === item.id}
            icon={item.icon}
            label={t(item.labelKey)}
            onClick={() => setTab(item.id)}
          />
        ))}
      </div>

      {/* ============================================================ general */}
      {tab === 'general' && (
        <div className="space-y-3">
          <Section
            icon={Server}
            title={t('settings.general.portsTitle')}
            description={t('settings.general.portsDesc')}
          >
            <Row label={t('setting.mixedPort')} hint={t('setting.mixedPortDesc')}>
              <TextField
                ariaLabel={t('setting.mixedPort')}
                type="number"
                value={String(draft.mixedPort)}
                onChange={(next) => patch({ mixedPort: Number.parseInt(next, 10) || 0 })}
              />
            </Row>
            <Row label={t('setting.controllerPort')} hint={t('setting.controllerPortDesc')}>
              <TextField
                ariaLabel={t('setting.controllerPort')}
                type="number"
                value={String(draft.controllerPort)}
                onChange={(next) => patch({ controllerPort: Number.parseInt(next, 10) || 0 })}
              />
            </Row>
            <Row label={t('setting.controllerSecret')} hint={t('setting.controllerSecretDesc')}>
              <div className="relative w-40">
                <input
                  type={showSecret ? 'text' : 'password'}
                  aria-label={t('setting.controllerSecret')}
                  className="input h-7 w-full py-0 pr-7 font-mono text-[11.5px]"
                  value={draft.controllerSecret}
                  onChange={(event) => patch({ controllerSecret: event.target.value })}
                  spellCheck={false}
                />
                <button
                  type="button"
                  aria-label={t('setting.controllerSecret')}
                  onClick={() => setShowSecret((prev) => !prev)}
                  className="absolute right-0.5 top-1/2 -translate-y-1/2 rounded p-1 text-muted-foreground hover:text-foreground"
                >
                  {showSecret ? (
                    <EyeOff className="size-3.5" strokeWidth={2} />
                  ) : (
                    <Eye className="size-3.5" strokeWidth={2} />
                  )}
                </button>
              </div>
            </Row>
            <Row label={t('mode.label')} hint={t('setting.proxyModeDesc')}>
              <Segmented<ProxyMode>
                value={draft.proxyMode}
                onChange={(value) => patch({ proxyMode: value })}
                options={[
                  { value: 'rule', label: t('mode.ruleShort') },
                  { value: 'global', label: t('mode.globalShort') },
                  { value: 'direct', label: t('mode.directShort') },
                ]}
              />
            </Row>
          </Section>

          <Section
            icon={Globe}
            title={t('settings.general.networkTitle')}
            description={t('settings.general.networkDesc')}
          >
            <Row label={t('setting.allowLan')} hint={t('setting.allowLanDesc')}>
              <Toggle
                label={t('setting.allowLan')}
                checked={draft.allowLan}
                onChange={(value) => patch({ allowLan: value })}
              />
            </Row>
            <Row label={t('setting.ipv6')} hint={t('setting.ipv6Desc')}>
              <Toggle
                label={t('setting.ipv6')}
                checked={draft.ipv6}
                onChange={(value) => patch({ ipv6: value })}
              />
            </Row>
            <Row label={t('setting.systemProxy')} hint={t('setting.systemProxyDesc')}>
              <Toggle
                label={t('setting.systemProxy')}
                checked={draft.systemProxy}
                onChange={(value) => patch({ systemProxy: value })}
              />
            </Row>
          </Section>

          <Section
            icon={Shield}
            title={t('settings.general.tunTitle')}
            description={t('settings.general.tunDesc')}
          >
            <Row label={t('setting.tun')} hint={t('setting.tunEnabledDesc')}>
              <Toggle
                label={t('setting.tun')}
                checked={draft.tunEnabled}
                onChange={(value) => patch({ tunEnabled: value })}
              />
            </Row>
            {/* Only renders while TUN is on and the process is not elevated: the
                switch stays usable, the banner explains the consequence and offers
                the one-click UAC relaunch. */}
            <ElevationBanner className="mb-2" />
            <Row label={t('setting.tunStackLabel')} hint={t('setting.tunStackDesc')}>
              <Segmented<TunStack>
                value={draft.tunStack}
                onChange={(value) => patch({ tunStack: value })}
                disabled={!draft.tunEnabled}
                options={[
                  { value: 'system', label: 'System' },
                  { value: 'gvisor', label: 'gVisor' },
                  { value: 'mixed', label: 'Mixed' },
                ]}
              />
            </Row>
          </Section>

          <Section
            icon={Monitor}
            title={t('settings.general.desktopTitle')}
            description={t('settings.general.desktopDesc')}
          >
            <Row label={t('setting.closeToTray')} hint={t('setting.closeToTrayDesc')}>
              <Toggle
                label={t('setting.closeToTray')}
                checked={draft.closeToTray}
                onChange={(value) => patch({ closeToTray: value })}
              />
            </Row>
            <Row label={t('setting.silentStart')} hint={t('setting.silentStartDesc')}>
              <Toggle
                label={t('setting.silentStart')}
                checked={draft.silentStart}
                onChange={(value) => patch({ silentStart: value })}
              />
            </Row>
            <Row label={t('setting.autoLaunch')} hint={t('setting.autoLaunchDesc')}>
              <Toggle
                label={t('setting.autoLaunch')}
                checked={draft.autoLaunch}
                onChange={(value) => patch({ autoLaunch: value })}
              />
            </Row>
          </Section>

          <Section
            icon={Timer}
            title={t('settings.general.delayTitle')}
            description={t('settings.general.delayDesc')}
          >
            <Row stack label={t('setting.delayTestUrl')} hint={t('setting.delayTestUrlDesc')}>
              <TextField
                ariaLabel={t('setting.delayTestUrl')}
                width="w-full"
                value={draft.delayTestUrl}
                onChange={(next) => patch({ delayTestUrl: next })}
                placeholder="https://www.gstatic.com/generate_204"
              />
            </Row>
            <Row label={t('setting.delayTestTimeout')} hint={t('setting.delayTestTimeoutDesc')}>
              <TextField
                ariaLabel={t('setting.delayTestTimeout')}
                type="number"
                value={String(draft.delayTestTimeoutMs)}
                onChange={(next) => patch({ delayTestTimeoutMs: Number.parseInt(next, 10) || 0 })}
              />
            </Row>
          </Section>

          <Section
            icon={SlidersHorizontal}
            title={t('settings.general.appearanceTitle')}
            description={t('settings.general.appearanceDesc')}
          >
            <Row label={t('setting.theme')} hint={t('setting.themeDesc')}>
              <Segmented<ThemeMode>
                value={draft.theme}
                onChange={(value) => patch({ theme: value })}
                options={[
                  { value: 'system', label: t('theme.system') },
                  { value: 'light', label: t('theme.light') },
                  { value: 'dark', label: t('theme.dark') },
                ]}
              />
            </Row>
            <Row label={t('setting.language')} hint={t('setting.languageDesc')}>
              <Segmented<AppLanguage>
                value={draft.language}
                onChange={(value) => patch({ language: value })}
                options={[
                  { value: 'zh', label: '简体中文' },
                  { value: 'en', label: 'English' },
                ]}
              />
            </Row>
          </Section>
        </div>
      )}

      {/* ================================================================ dns */}
      {tab === 'dns' && dnsDraft && dnsText && (
        <div className="space-y-3">
          <Section
            icon={Globe}
            title={t('dns.title')}
            description={t('dns.desc')}
            action={
              <div className="flex flex-wrap items-center gap-1.5">
                <button
                  type="button"
                  onClick={() => void flushFakeIp()}
                  disabled={flushing || !running}
                  className="btn btn-secondary h-7 px-2 text-[11.5px]"
                >
                  {flushing ? (
                    <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                  ) : (
                    <Eraser className="size-3" strokeWidth={2.2} />
                  )}
                  {t('dns.flushFakeIp')}
                </button>
                <button
                  type="button"
                  onClick={() => void saveDns()}
                  disabled={!dnsDirty || dnsSaving}
                  className="btn btn-primary h-7 px-2.5 text-[11.5px]"
                >
                  {dnsSaving ? (
                    <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                  ) : (
                    <Save className="size-3" strokeWidth={2.2} />
                  )}
                  {t('common.saveAndReload')}
                </button>
              </div>
            }
          >
            <Row label={t('dns.enable')} hint={t('dns.enableDesc')}>
              <Toggle
                label={t('dns.enable')}
                checked={dnsDraft.enable}
                onChange={(value) => setDnsDraft({ ...dnsDraft, enable: value })}
              />
            </Row>
            <Row label={t('dns.enhancedMode')} hint={t('dns.enhancedModeDesc')}>
              <Segmented<string>
                value={dnsDraft.enhancedMode}
                onChange={(value) => setDnsDraft({ ...dnsDraft, enhancedMode: value })}
                disabled={!dnsDraft.enable}
                options={[
                  { value: 'fake-ip', label: t('dns.mode.fakeIp') },
                  { value: 'redir-host', label: t('dns.mode.redirHost') },
                ]}
              />
            </Row>
            <Row label={t('dns.fakeIpRange')} hint={t('dns.fakeIpRangeDesc')}>
              <TextField
                ariaLabel={t('dns.fakeIpRange')}
                width="w-40"
                value={dnsDraft.fakeIpRange}
                onChange={(next) => setDnsDraft({ ...dnsDraft, fakeIpRange: next })}
                placeholder="198.18.0.1/16"
              />
            </Row>
            <Row label={t('dns.respectRules')} hint={t('dns.respectRulesDesc')}>
              <Toggle
                label={t('dns.respectRules')}
                checked={dnsDraft.respectRules}
                onChange={(value) => setDnsDraft({ ...dnsDraft, respectRules: value })}
              />
            </Row>
            <Row label={t('dns.preferH3')} hint={t('dns.preferH3Desc')}>
              <Toggle
                label={t('dns.preferH3')}
                checked={dnsDraft.preferH3}
                onChange={(value) => setDnsDraft({ ...dnsDraft, preferH3: value })}
              />
            </Row>
            <TextAreaField
              label="default-nameserver"
              hint={t('dns.defaultNameserverDesc')}
              value={dnsText.defaultNameserver}
              onChange={(next) => setDnsText({ ...dnsText, defaultNameserver: next })}
              rows={2}
              placeholder="223.5.5.5"
            />
            <TextAreaField
              label="nameserver"
              hint={t('dns.nameserverDesc')}
              value={dnsText.nameserver}
              onChange={(next) => setDnsText({ ...dnsText, nameserver: next })}
              rows={3}
              placeholder="https://doh.pub/dns-query"
            />
            <TextAreaField
              label="fallback"
              hint={t('dns.fallbackDesc')}
              value={dnsText.fallback}
              onChange={(next) => setDnsText({ ...dnsText, fallback: next })}
              rows={3}
              placeholder="https://1.1.1.1/dns-query"
            />
            <TextAreaField
              label="fake-ip-filter"
              hint={t('dns.fakeIpFilterDesc')}
              value={dnsText.fakeIpFilter}
              onChange={(next) => setDnsText({ ...dnsText, fakeIpFilter: next })}
              rows={4}
              placeholder="*.lan"
            />
          </Section>

          <p className="px-1 text-[10.5px] leading-snug text-muted-foreground">
            {t('dns.multilineHint')} · {t('dns.hotReloadHint')}
          </p>
        </div>
      )}

      {/* =============================================================== core */}
      {tab === 'core' && (
        <div className="space-y-3">
          <Section
            icon={Cpu}
            title={t('coreTab.title')}
            description={t('coreTab.desc')}
            action={
              <button
                type="button"
                onClick={() => void refreshStatus()}
                className="rounded p-1 text-muted-foreground hover:bg-secondary hover:text-foreground"
                aria-label={t('common.refresh')}
                title={t('common.refresh')}
              >
                <RefreshCw className="size-3.5" strokeWidth={2} />
              </button>
            }
          >
            <Row stack label={t('core.title')} hint={status ? status.platform : t('common.loading')}>
              <div className="w-full rounded-md border border-border bg-secondary/50 px-3 py-2">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="inline-flex items-center gap-1.5 text-[12px] font-medium">
                    <span
                      className={`size-2 rounded-full ${
                        running ? 'animate-pulse-soft bg-success' : 'bg-muted-foreground/45'
                      }`}
                    />
                    {running ? t('core.running') : t('core.stopped')}
                  </span>
                  {status?.version && (
                    <span className="badge bg-secondary text-muted-foreground">
                      {status.version}
                    </span>
                  )}
                  {status && !status.coreFound && (
                    <span className="badge badge-reject">{t('core.notFound')}</span>
                  )}
                  <span className="ml-auto badge bg-secondary text-muted-foreground">
                    {t('common.uptime')} {formatUptime(status?.uptimeSeconds ?? 0)}
                  </span>
                </div>

                <dl className="mt-2 space-y-1 text-[11px] text-muted-foreground">
                  <div className="flex gap-1">
                    <dt className="shrink-0">{t('core.controller')}:</dt>
                    <dd className="selectable min-w-0 break-all font-mono text-foreground">
                      {status?.controllerUrl || '—'}
                    </dd>
                  </div>
                  <div className="flex gap-1">
                    <dt className="shrink-0">{t('coreTab.memory')}:</dt>
                    <dd className="font-mono text-foreground">
                      {formatBytes(storeMemory.inuse)}
                      {storeMemory.oslimit > 0 ? ` / ${formatBytes(storeMemory.oslimit)}` : ''}
                    </dd>
                  </div>
                  <div className="flex gap-1">
                    <dt className="shrink-0">{t('dash.corePath')}:</dt>
                    <dd className="selectable min-w-0 break-all font-mono text-foreground">
                      {status?.corePath || '—'}
                    </dd>
                  </div>
                </dl>

                {status?.lastError && (
                  <p className="mt-2 rounded border border-danger/30 bg-danger/10 px-2 py-1 text-[11px] text-danger">
                    {status.lastError}
                  </p>
                )}

                <div className="mt-2 flex flex-wrap gap-1.5">
                  <button
                    type="button"
                    className="btn btn-secondary h-7 px-2 text-[11.5px]"
                    disabled={coreBusy !== null || running}
                    onClick={() => void runCore('start')}
                  >
                    {coreBusy === 'start' ? (
                      <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                    ) : (
                      <Play className="size-3" strokeWidth={2.4} />
                    )}
                    {t('core.start')}
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary h-7 px-2 text-[11.5px]"
                    disabled={coreBusy !== null || !running}
                    onClick={() => void runCore('stop')}
                  >
                    {coreBusy === 'stop' ? (
                      <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                    ) : (
                      <Power className="size-3" strokeWidth={2.4} />
                    )}
                    {t('core.stop')}
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary h-7 px-2 text-[11.5px]"
                    disabled={coreBusy !== null}
                    onClick={() => void runCore('restart')}
                  >
                    {coreBusy === 'restart' ? (
                      <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                    ) : (
                      <RotateCcw className="size-3" strokeWidth={2.4} />
                    )}
                    {t('core.restart')}
                  </button>
                </div>
              </div>
            </Row>

            <Row label={t('setting.logLevel')} hint={t('setting.coreLogLevelDesc')}>
              <select
                aria-label={t('setting.logLevel')}
                className="input h-7 w-28 py-0 text-[11.5px]"
                value={draft.logLevel}
                onChange={(event) => patch({ logLevel: event.target.value as LogLevel })}
              >
                <option value="silent">silent</option>
                <option value="error">error</option>
                <option value="warning">warning</option>
                <option value="info">info</option>
                <option value="debug">debug</option>
              </select>
            </Row>
            <Row label={t('setting.autoStartCore')} hint={t('setting.autoStartCoreDesc')}>
              <Toggle
                label={t('setting.autoStartCore')}
                checked={draft.autoStartCore}
                onChange={(value) => patch({ autoStartCore: value })}
              />
            </Row>
          </Section>

          <Section
            icon={Download}
            title={t('coreTab.releaseCheck')}
            description={t('coreTab.desc')}
            action={
              <button
                type="button"
                onClick={() => void checkRelease()}
                disabled={releaseBusy}
                className="btn btn-secondary h-7 px-2 text-[11.5px]"
              >
                {releaseBusy ? (
                  <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                ) : (
                  <RefreshCw className="size-3" strokeWidth={2.2} />
                )}
                {releaseBusy ? t('coreTab.releaseChecking') : t('common.refresh')}
              </button>
            }
          >
            <Row
              stack
              label={t('coreTab.releaseCurrent')}
              hint={
                release
                  ? release.hasUpdate
                    ? t('coreTab.releaseAvailable', { version: release.latestVersion })
                    : t('coreTab.releaseUpToDate')
                  : t('coreTab.releaseCheck')
              }
            >
              <div className="w-full rounded-md border border-border bg-secondary/50 px-3 py-2">
                <div className="flex flex-wrap items-center gap-x-4 gap-y-1 font-mono text-[11.5px]">
                  <span className="text-muted-foreground">
                    {t('coreTab.releaseCurrent')}{' '}
                    <span className="text-foreground">
                      {release?.currentVersion ?? status?.version ?? '—'}
                    </span>
                  </span>
                  <span className="text-muted-foreground">
                    {t('coreTab.releaseLatest')}{' '}
                    <span className="text-foreground">{release?.latestVersion ?? '—'}</span>
                  </span>
                  {release && (
                    <span
                      className={`badge ${
                        release.hasUpdate
                          ? 'bg-warning/10 text-warning'
                          : 'bg-success/10 text-success'
                      }`}
                    >
                      {release.hasUpdate
                        ? t('coreTab.releaseAvailable', { version: release.latestVersion })
                        : t('coreTab.releaseUpToDate')}
                    </span>
                  )}
                </div>
                {release && (
                  <p className="mt-1 selectable break-all font-mono text-[10.5px] text-muted-foreground">
                    {release.assetName} · {formatDateTime(release.publishedAt)}
                  </p>
                )}
                <button
                  type="button"
                  onClick={() => void upgradeCore()}
                  disabled={downloading || coreBusy !== null}
                  className="btn btn-primary mt-2 h-7 px-2.5 text-[11.5px]"
                >
                  {downloading ? (
                    <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                  ) : (
                    <Download className="size-3" strokeWidth={2.2} />
                  )}
                  {downloading ? t('coreTab.releaseDownloading') : t('coreTab.releaseDownload')}
                </button>
              </div>
            </Row>

            <Row stack label={t('coreTab.binaryPath')} hint={t('dash.corePath')}>
              <ul className="w-full space-y-0.5 rounded-md bg-secondary/60 px-3 py-2 font-mono text-[10.5px] leading-relaxed text-muted-foreground">
                <li>1. cores/mihomo(.exe)</li>
                <li>2. resources/mihomo(.exe)</li>
                <li>3. $MIHOMO_PATH</li>
                <li>4. ./mihomo(.exe)</li>
              </ul>
            </Row>
          </Section>

          <Section
            icon={Database}
            title={t('geo.title')}
            description={t('geo.desc')}
            action={
              <button
                type="button"
                onClick={() => void updateGeo()}
                disabled={geoBusy || !running}
                className="btn btn-primary h-7 px-2.5 text-[11.5px]"
              >
                {geoBusy ? (
                  <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                ) : (
                  <Database className="size-3" strokeWidth={2.2} />
                )}
                {t('geo.updateNow')}
              </button>
            }
          >
            <Row label={t('geo.autoUpdate')} hint={t('geo.autoUpdateDesc')}>
              <Toggle
                label={t('geo.autoUpdate')}
                checked={draft.geoAutoUpdate}
                onChange={(value) => patch({ geoAutoUpdate: value })}
              />
            </Row>
            <Row label={t('geo.interval')} hint={t('geo.intervalDesc')}>
              <TextField
                ariaLabel={t('geo.interval')}
                type="number"
                value={String(draft.geoUpdateIntervalHours)}
                onChange={(next) =>
                  patch({ geoUpdateIntervalHours: Number.parseInt(next, 10) || 0 })
                }
              />
            </Row>
          </Section>

          {settingsDirty && <p className="px-1 text-[10.5px] text-warning">{t('settings.dirty')}</p>}
        </div>
      )}

      {/* ============================================================= backup */}
      {tab === 'backup' && (
        <div className="space-y-3">
          <Section icon={Save} title={t('backup.title')} description={t('backup.desc')}>
            <Row label={t('backup.export')} hint={t('backup.exportDesc')}>
              <button
                type="button"
                onClick={() => void exportBackup()}
                disabled={exporting}
                className="btn btn-primary h-7 px-2.5 text-[11.5px]"
              >
                {exporting ? (
                  <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                ) : (
                  <Download className="size-3" strokeWidth={2.2} />
                )}
                {t('backup.export')}
              </button>
            </Row>
            <Row label={t('backup.import')} hint={t('backup.importDesc')}>
              <div className="flex items-center gap-1.5">
                <input
                  ref={fileInputRef}
                  type="file"
                  accept="application/json,.json"
                  className="hidden"
                  onChange={(event) => void handleImportFile(event.target.files?.[0] ?? null)}
                />
                <button
                  type="button"
                  onClick={() => fileInputRef.current?.click()}
                  disabled={importing}
                  className="btn btn-secondary h-7 px-2.5 text-[11.5px]"
                >
                  {importing ? (
                    <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                  ) : (
                    <Upload className="size-3" strokeWidth={2.2} />
                  )}
                  {t('backup.import')}
                </button>
              </div>
            </Row>

            <Row stack label={t('backup.summaryTitle')}>
              {lastBackup ? (
                <div className="grid w-full grid-cols-2 gap-1.5 sm:grid-cols-4">
                  <SummaryTile
                    label={t('backup.exportedAt')}
                    value={formatDateTime(lastBackup.exportedAt)}
                  />
                  <SummaryTile
                    label={t('backup.profileCount')}
                    value={String(lastBackup.profileCount)}
                  />
                  <SummaryTile
                    label={t('backup.appRuleCount')}
                    value={String(lastBackup.appRuleCount)}
                  />
                  <SummaryTile
                    label={t('backup.userRuleCount')}
                    value={String(lastBackup.userRuleCount)}
                  />
                </div>
              ) : (
                <p className="w-full rounded-md border border-dashed border-border px-3 py-2 text-center text-[11px] text-muted-foreground">
                  {t('backup.none')}
                </p>
              )}
            </Row>
          </Section>

          <Section
            icon={Cloud}
            title={t('webdav.title')}
            description={t('webdav.desc')}
            action={
              <button
                type="button"
                onClick={() => void saveWebdav()}
                disabled={!webdavDirty || webdavSaving}
                className="btn btn-primary h-7 px-2.5 text-[11.5px]"
              >
                {webdavSaving ? (
                  <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                ) : (
                  <Save className="size-3" strokeWidth={2.2} />
                )}
                {t('common.save')}
              </button>
            }
          >
            {webdavDraft && (
              <>
                <Row label={t('webdav.enable')} hint={t('webdav.enableDesc')}>
                  <Toggle
                    label={t('webdav.enable')}
                    checked={webdavDraft.enabled}
                    onChange={(value) => setWebdavDraft({ ...webdavDraft, enabled: value })}
                  />
                </Row>
                <Row stack label={t('webdav.url')} hint={t('webdav.urlDesc')}>
                  <TextField
                    ariaLabel={t('webdav.url')}
                    width="w-full"
                    value={webdavDraft.url}
                    onChange={(next) => setWebdavDraft({ ...webdavDraft, url: next })}
                    placeholder="https://dav.example.com/remote.php/dav/files/user"
                  />
                </Row>
                <Row label={t('webdav.username')}>
                  <TextField
                    ariaLabel={t('webdav.username')}
                    width="w-40"
                    mono={false}
                    value={webdavDraft.username}
                    onChange={(next) => setWebdavDraft({ ...webdavDraft, username: next })}
                  />
                </Row>
                <Row label={t('webdav.password')} hint={t('webdav.passwordDesc')}>
                  <div className="relative w-40">
                    <input
                      type={showDavPassword ? 'text' : 'password'}
                      aria-label={t('webdav.password')}
                      className="input h-7 w-full py-0 pr-7 font-mono text-[11.5px]"
                      value={webdavDraft.password}
                      onChange={(event) =>
                        setWebdavDraft({ ...webdavDraft, password: event.target.value })
                      }
                      spellCheck={false}
                    />
                    <button
                      type="button"
                      aria-label={t('webdav.password')}
                      onClick={() => setShowDavPassword((prev) => !prev)}
                      className="absolute right-0.5 top-1/2 -translate-y-1/2 rounded p-1 text-muted-foreground hover:text-foreground"
                    >
                      {showDavPassword ? (
                        <EyeOff className="size-3.5" strokeWidth={2} />
                      ) : (
                        <Eye className="size-3.5" strokeWidth={2} />
                      )}
                    </button>
                  </div>
                </Row>
                <Row label={t('webdav.remotePath')} hint={t('webdav.remotePathDesc')}>
                  <TextField
                    ariaLabel={t('webdav.remotePath')}
                    width="w-56"
                    value={webdavDraft.remotePath}
                    onChange={(next) => setWebdavDraft({ ...webdavDraft, remotePath: next })}
                    placeholder="clash-app-proxy-backup.json"
                  />
                </Row>

                <Row stack label={t('webdav.title')}>
                  <div className="flex flex-wrap gap-1.5">
                    <button
                      type="button"
                      onClick={() => void webdavAction('backup')}
                      disabled={webdavBusy !== null || !webdavDraft.enabled}
                      className="btn btn-secondary h-7 px-2.5 text-[11.5px]"
                    >
                      {webdavBusy === 'backup' ? (
                        <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                      ) : (
                        <Upload className="size-3" strokeWidth={2.2} />
                      )}
                      {webdavBusy === 'backup' ? t('webdav.backupRunning') : t('webdav.backupNow')}
                    </button>
                    <button
                      type="button"
                      onClick={() => void webdavAction('restore')}
                      disabled={webdavBusy !== null || !webdavDraft.enabled}
                      className="btn btn-secondary h-7 px-2.5 text-[11.5px]"
                    >
                      {webdavBusy === 'restore' ? (
                        <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                      ) : (
                        <Download className="size-3" strokeWidth={2.2} />
                      )}
                      {webdavBusy === 'restore' ? t('webdav.restoreRunning') : t('webdav.restore')}
                    </button>
                  </div>
                </Row>
              </>
            )}
          </Section>

          <div className="flex items-start gap-2 rounded-md border border-border bg-secondary/40 px-3 py-2">
            <CheckCircle2 className="mt-px size-3.5 shrink-0 text-success" strokeWidth={2} />
            <p className="text-[10.5px] leading-snug text-muted-foreground">{t('backup.desc')}</p>
          </div>

          <div className="flex items-start gap-2 rounded-md border border-warning/30 bg-warning/[0.06] px-3 py-2">
            <AlertCircle className="mt-px size-3.5 shrink-0 text-warning" strokeWidth={2} />
            <p className="text-[10.5px] leading-snug text-muted-foreground">
              {t('backup.confirmImport')}
            </p>
          </div>
        </div>
      )}
    </div>
  );
}
