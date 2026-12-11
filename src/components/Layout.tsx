/**
 * App shell — Clash Verge Rev / Nyanpasu inspired responsive frame.
 *
 *  Desktop (>= md)
 *    A 220px sidebar with the brand mark, a live core-status pill, the full
 *    navigation list, and a proxy-mode quick switcher pinned to the bottom.
 *
 *  Mobile (< md)
 *    A compact top header plus an in-flow bottom navigation bar. Five primary
 *    destinations stay thumb-reachable; the remaining four live behind “更多”,
 *    which opens a safe-area aware bottom sheet.
 *
 *  Also exports the primitives the pages share (`Switch`, `Segmented`,
 *  `formatUptime`, `StatusDot`) so no page has to re-implement them — the
 *  parallel workers own their own page files only.
 */
import { useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import {
  Activity,
  AlertTriangle,
  Boxes,
  CheckCircle2,
  ChevronRight,
  FolderOpen,
  Globe,
  Info,
  LayoutDashboard,
  ListTree,
  Moon,
  MoreHorizontal,
  Power,
  ScrollText,
  Settings as SettingsIcon,
  ShieldCheck,
  Sun,
  Wrench,
  X,
  XCircle,
} from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { useT } from '../i18n';
import { useAppStore, selectActiveRuleCount } from '../stores/useAppStore';
import type { TabKey, ToastTone } from '../stores/useAppStore';
import type { ProxyMode, ThemeMode } from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Navigation model
 * ------------------------------------------------------------------------- */

interface NavDef {
  tab: TabKey;
  icon: LucideIcon;
  labelKey: string;
}

const NAV_ITEMS: NavDef[] = [
  { tab: 'dashboard', icon: LayoutDashboard, labelKey: 'nav.dashboard' },
  { tab: 'appProxy', icon: Boxes, labelKey: 'nav.appProxy' },
  { tab: 'proxies', icon: Globe, labelKey: 'nav.proxies' },
  { tab: 'profiles', icon: FolderOpen, labelKey: 'nav.profiles' },
  { tab: 'rules', icon: ListTree, labelKey: 'nav.rules' },
  { tab: 'connections', icon: Activity, labelKey: 'nav.connections' },
  { tab: 'logs', icon: ScrollText, labelKey: 'nav.logs' },
  { tab: 'tools', icon: Wrench, labelKey: 'nav.tools' },
  { tab: 'settings', icon: SettingsIcon, labelKey: 'nav.settings' },
];

/** Bottom bar slots on mobile — the five destinations that matter most. */
const MOBILE_PRIMARY: TabKey[] = ['dashboard', 'appProxy', 'proxies', 'profiles'];
const MOBILE_OVERFLOW: TabKey[] = ['rules', 'connections', 'logs', 'tools', 'settings'];

const PROXY_MODES: Array<{ value: ProxyMode; labelKey: string }> = [
  { value: 'rule', labelKey: 'mode.ruleShort' },
  { value: 'global', labelKey: 'mode.globalShort' },
  { value: 'direct', labelKey: 'mode.directShort' },
];

/* ------------------------------------------------------------------------- *
 * Shared formatters
 * ------------------------------------------------------------------------- */

/** 3725 -> "1h 2m" / "2m 5s" / "12s". Language-neutral by design. */
export function formatUptime(totalSeconds: number): string {
  const seconds = Math.max(0, Math.floor(totalSeconds));
  if (seconds < 60) return `${seconds}s`;

  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${seconds % 60}s`;

  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h ${minutes % 60}m`;

  const days = Math.floor(hours / 24);
  return `${days}d ${hours % 24}h`;
}

/* ------------------------------------------------------------------------- *
 * Primitives
 * ------------------------------------------------------------------------- */

export interface StatusDotProps {
  running: boolean;
  /** Hide the surrounding halo (dense lists). */
  plain?: boolean;
  className?: string;
}

/** Pulsing liveness dot used by the sidebar pill, hero cards and app rows. */
export function StatusDot({ running, plain = false, className = '' }: StatusDotProps) {
  return (
    <span className={`relative inline-flex ${className}`}>
      {running && !plain && (
        <span className="absolute inset-0 animate-ping rounded-full bg-success/40" />
      )}
      <span
        className={`relative size-2 rounded-full ${
          running ? 'bg-success' : 'bg-muted-foreground/45'
        }`}
      />
    </span>
  );
}

export interface SwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  /** Accessible name; also used as `title`. */
  label: string;
  className?: string;
}

/** Accessible, theme-aware toggle. */
export function Switch({ checked, onChange, disabled = false, label, className = '' }: SwitchProps) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      title={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={`relative inline-flex h-[22px] w-[38px] shrink-0 items-center rounded-full border transition-colors duration-200 ease-swift ${
        checked
          ? 'border-primary bg-primary'
          : 'border-input/60 bg-secondary-hover hover:bg-secondary-hover/80'
      } ${disabled ? 'cursor-not-allowed opacity-40' : 'cursor-pointer'} ${className}`}
    >
      <span
        className={`pointer-events-none block size-[16px] rounded-full bg-white shadow-sm transition-transform duration-200 ease-swift ${
          checked ? 'translate-x-[19px]' : 'translate-x-[3px]'
        }`}
      />
    </button>
  );
}

export interface SegmentedOption<T extends string> {
  value: T;
  label: string;
  icon?: LucideIcon;
}

export interface SegmentedProps<T extends string> {
  options: ReadonlyArray<SegmentedOption<T>>;
  value: T;
  onChange: (value: T) => void;
  disabled?: boolean;
  /** `sm` for the sidebar rail, `md` for page-level switchers. */
  size?: 'sm' | 'md';
  className?: string;
}

/** Pill-style segmented control with a sliding highlight. */
export function Segmented<T extends string>({
  options,
  value,
  onChange,
  disabled = false,
  size = 'md',
  className = '',
}: SegmentedProps<T>) {
  const pad = size === 'sm' ? 'px-1.5 py-1 text-[11px]' : 'px-2.5 py-1.5 text-xs';

  return (
    <div role="tablist" className={`flex w-full items-center gap-1 rounded-md bg-secondary p-0.5 ${className}`}>
      {options.map((option) => {
        const active = option.value === value;
        const Icon = option.icon;
        return (
          <button
            key={option.value}
            type="button"
            role="tab"
            aria-selected={active}
            disabled={disabled}
            onClick={() => onChange(option.value)}
            className={`flex flex-1 items-center justify-center gap-1.5 rounded-[7px] font-medium transition-all duration-150 ease-swift ${pad} ${
              active
                ? 'bg-card text-foreground shadow-sm'
                : 'text-muted-foreground hover:text-foreground'
            } ${disabled ? 'cursor-not-allowed opacity-50' : ''}`}
          >
            {Icon && <Icon className={size === 'sm' ? 'size-3' : 'size-3.5'} strokeWidth={2} />}
            <span className="truncate">{option.label}</span>
          </button>
        );
      })}
    </div>
  );
}

/* ------------------------------------------------------------------------- *
 * Shell
 * ------------------------------------------------------------------------- */

export interface LayoutProps {
  children: ReactNode;
}

export default function Layout({ children }: LayoutProps) {
  const { t } = useT();

  const activeTab = useAppStore((state) => state.activeTab);
  const setActiveTab = useAppStore((state) => state.setActiveTab);
  const coreStatus = useAppStore((state) => state.coreStatus);
  const settings = useAppStore((state) => state.settings);
  const changeProxyMode = useAppStore((state) => state.changeProxyMode);
  const switchingMode = useAppStore((state) => state.switchingMode);
  const cycleTheme = useAppStore((state) => state.cycleTheme);
  const setLanguage = useAppStore((state) => state.setLanguage);
  const toastMessage = useAppStore((state) => state.toastMessage);
  const dismissToast = useAppStore((state) => state.dismissToast);
  const activeRuleCount = useAppStore(selectActiveRuleCount);

  const scrollRef = useRef<HTMLElement>(null);
  const [moreOpen, setMoreOpen] = useState(false);

  const running = Boolean(coreStatus?.running);
  const proxyMode: ProxyMode = settings?.proxyMode ?? 'rule';
  const theme: ThemeMode = settings?.theme ?? 'system';
  const language = settings?.language ?? 'zh';
  const activeLabel = t(
    NAV_ITEMS.find((item) => item.tab === activeTab)?.labelKey ?? 'nav.dashboard',
  );

  /* Reset scroll on navigation — the shell owns the only scroll container. */
  useEffect(() => {
    scrollRef.current?.scrollTo({ top: 0 });
    setMoreOpen(false);
  }, [activeTab]);

  /* Toast lifetime. `toastMessage.id` changes on every raise, so a burst of
     toasts each get their own full duration. Errors carry multi-line backend
     diagnostics, so they stay up more than twice as long as a routine notice. */
  useEffect(() => {
    if (!toastMessage) return;
    const duration = toastMessage.tone === 'error' ? 6000 : 2800;
    const timer = window.setTimeout(dismissToast, duration);
    return () => window.clearTimeout(timer);
  }, [toastMessage, dismissToast]);

  const ThemeIcon = theme === 'dark' ? Moon : theme === 'light' ? Sun : Power;

  return (
    <div className="flex h-full min-h-0 w-full overflow-hidden bg-background text-foreground">
      {/* ==================================================== desktop sidebar */}
      <aside className="hidden w-[220px] shrink-0 flex-col border-r border-border bg-card/70 backdrop-blur-xl md:flex">
        {/* brand */}
        <button
          type="button"
          onClick={() => setActiveTab('dashboard')}
          className="flex items-center gap-2.5 px-4 pb-3 pt-4 text-left"
        >
          <span className="grid size-9 shrink-0 place-items-center rounded-lg bg-gradient-to-br from-primary to-accent text-primary-foreground shadow-sm">
            <ShieldCheck className="size-5" strokeWidth={2.1} />
          </span>
          <span className="min-w-0">
            <span className="block truncate text-[13.5px] font-semibold leading-tight tracking-tight">
              {t('app.name')}
            </span>
            <span className="block truncate text-[10.5px] leading-tight text-muted-foreground">
              {t('app.tagline')}
            </span>
          </span>
        </button>

        {/* core status pill */}
        <div className="px-3">
          <button
            type="button"
            onClick={() => setActiveTab('dashboard')}
            className={`flex w-full items-center gap-2 rounded-md border px-2.5 py-1.5 text-left transition-colors ${
              running
                ? 'border-success/25 bg-success/[0.08] hover:bg-success/[0.13]'
                : 'border-border bg-secondary/70 hover:bg-secondary'
            }`}
          >
            <StatusDot running={running} />
            <span className="min-w-0 flex-1">
              <span
                className={`block truncate text-[11.5px] font-medium ${
                  running ? 'text-success' : 'text-muted-foreground'
                }`}
              >
                {running ? t('core.running') : t('core.stopped')}
              </span>
              <span className="block truncate font-mono text-[10px] text-muted-foreground">
                {running
                  ? `${formatUptime(coreStatus?.uptimeSeconds ?? 0)} · ${coreStatus?.version ?? '—'}`
                  : `${t('common.idle')} · ${t('common.version')} —`}
              </span>
            </span>
            {coreStatus?.lastError && (
              <AlertTriangle className="size-3.5 shrink-0 text-warning" strokeWidth={2} />
            )}
          </button>
        </div>

        {/* navigation */}
        <nav className="mt-3 flex-1 overflow-y-auto scroll-area-thin px-2 pb-2">
          <ul className="space-y-0.5">
            {NAV_ITEMS.map((item) => {
              const active = item.tab === activeTab;
              const Icon = item.icon;
              const showBadge = item.tab === 'appProxy' && activeRuleCount > 0;
              return (
                <li key={item.tab}>
                  <button
                    type="button"
                    onClick={() => setActiveTab(item.tab)}
                    aria-current={active ? 'page' : undefined}
                    className={`relative flex w-full items-center gap-2.5 rounded-md px-2.5 py-[7px] text-left text-[13px] transition-colors duration-150 ${
                      active
                        ? 'bg-primary/10 font-medium text-primary'
                        : 'text-foreground/75 hover:bg-secondary hover:text-foreground'
                    }`}
                  >
                    {active && (
                      <span className="absolute left-0 top-1/2 h-4 w-[3px] -translate-y-1/2 rounded-r-full bg-primary" />
                    )}
                    <Icon
                      className={`size-[16px] shrink-0 ${active ? '' : 'text-muted-foreground'}`}
                      strokeWidth={active ? 2.2 : 1.9}
                    />
                    <span className="flex-1 truncate">{t(item.labelKey)}</span>
                    {showBadge && (
                      <span className="rounded-full bg-primary/15 px-1.5 py-px font-mono text-[10px] font-semibold leading-4 text-primary">
                        {activeRuleCount}
                      </span>
                    )}
                  </button>
                </li>
              );
            })}
          </ul>
        </nav>

        {/* proxy mode quick toggle */}
        <div className="border-t border-border px-3 py-2.5">
          <div className="mb-1.5 flex items-center justify-between">
            <span className="text-[10.5px] font-medium uppercase tracking-wide text-muted-foreground">
              {t('mode.label')}
            </span>
            {switchingMode && (
              <span className="size-1.5 animate-pulse-soft rounded-full bg-primary" />
            )}
          </div>
          <Segmented
            size="sm"
            options={PROXY_MODES.map((mode) => ({ value: mode.value, label: t(mode.labelKey) }))}
            value={proxyMode}
            onChange={(mode) => void changeProxyMode(mode)}
            disabled={switchingMode}
          />
        </div>

        {/* footer */}
        <div className="flex items-center gap-1 border-t border-border px-2 py-2">
          <button
            type="button"
            onClick={() => void cycleTheme()}
            title={`${t('setting.theme')}: ${t(`theme.${theme}`)}`}
            className="flex flex-1 items-center gap-1.5 rounded-md px-2 py-1.5 text-[11px] text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground"
          >
            <ThemeIcon className="size-3.5" strokeWidth={1.9} />
            <span className="truncate">{t(`theme.${theme}`)}</span>
          </button>
          <button
            type="button"
            onClick={() => void setLanguage(language === 'zh' ? 'en' : 'zh')}
            title={t('setting.language')}
            className="rounded-md px-2 py-1.5 font-mono text-[11px] uppercase text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground"
          >
            {language === 'zh' ? '中' : 'EN'}
          </button>
        </div>
      </aside>

      {/* ====================================================== main column */}
      <div className="flex min-w-0 flex-1 flex-col">
        {/* mobile header */}
        <header className="flex shrink-0 items-center gap-2.5 border-b border-border bg-background/85 px-3 pb-2 pt-safe backdrop-blur-xl md:hidden">
          <div className="flex h-12 min-w-0 flex-1 items-center gap-2.5">
            <span className="grid size-7 shrink-0 place-items-center rounded-md bg-gradient-to-br from-primary to-accent text-primary-foreground">
              <ShieldCheck className="size-4" strokeWidth={2.2} />
            </span>
            <div className="min-w-0 flex-1">
              <div className="truncate text-[13.5px] font-semibold leading-tight">
                {activeLabel}
              </div>
              <div className="flex items-center gap-1.5 leading-tight">
                <StatusDot running={running} plain />
                <span
                  className={`truncate text-[10.5px] ${
                    running ? 'text-success' : 'text-muted-foreground'
                  }`}
                >
                  {running ? t('core.running') : t('core.stopped')}
                </span>
              </div>
            </div>
          </div>

          <button
            type="button"
            onClick={() => void changeProxyMode(nextMode(proxyMode))}
            disabled={switchingMode}
            className="rounded-full border border-border bg-secondary px-2.5 py-1 text-[11px] font-medium text-foreground transition-colors hover:bg-secondary-hover disabled:opacity-50"
            title={t('mode.label')}
          >
            {t(`mode.${proxyMode}Short`)}
          </button>
          <button
            type="button"
            onClick={() => void cycleTheme()}
            aria-label={t('setting.theme')}
            className="grid size-8 place-items-center rounded-md text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground"
          >
            {theme === 'dark' ? (
              <Moon className="size-4" strokeWidth={1.9} />
            ) : (
              <Sun className="size-4" strokeWidth={1.9} />
            )}
          </button>
        </header>

        {/* routed page */}
        <main
          ref={scrollRef}
          className="flex-1 overflow-y-auto scroll-area px-3 pb-4 pt-3 md:px-6 md:pb-8 md:pt-6"
        >
          <div className="mx-auto w-full max-w-6xl animate-fade-in">{children}</div>
        </main>

        {/* mobile bottom navigation */}
        <nav className="z-30 shrink-0 border-t border-border bg-card/95 pb-safe backdrop-blur-xl md:hidden">
          <ul className="flex items-stretch">
            {MOBILE_PRIMARY.map((tab) => {
              const def = NAV_ITEMS.find((item) => item.tab === tab);
              if (!def) return null;
              const active = activeTab === tab;
              const Icon = def.icon;
              return (
                <li key={tab} className="flex-1">
                  <button
                    type="button"
                    onClick={() => setActiveTab(tab)}
                    aria-current={active ? 'page' : undefined}
                    className={`relative flex h-[60px] w-full flex-col items-center justify-center gap-1 transition-colors ${
                      active ? 'text-primary' : 'text-muted-foreground'
                    }`}
                  >
                    {active && (
                      <span className="absolute top-0 h-[2.5px] w-8 rounded-b-full bg-primary" />
                    )}
                    <Icon className="size-[19px]" strokeWidth={active ? 2.3 : 1.9} />
                    <span className="text-[10px] font-medium leading-none">{t(def.labelKey)}</span>
                  </button>
                </li>
              );
            })}
            <li className="flex-1">
              <button
                type="button"
                onClick={() => setMoreOpen((open) => !open)}
                aria-expanded={moreOpen}
                className={`flex h-[60px] w-full flex-col items-center justify-center gap-1 transition-colors ${
                  MOBILE_OVERFLOW.includes(activeTab) ? 'text-primary' : 'text-muted-foreground'
                }`}
              >
                <MoreHorizontal className="size-[19px]" strokeWidth={2} />
                <span className="text-[10px] font-medium leading-none">{t('nav.more')}</span>
              </button>
            </li>
          </ul>
        </nav>
      </div>

      {/* ======================================================== more sheet */}
      {moreOpen && (
        <div className="fixed inset-0 z-40 md:hidden" role="dialog" aria-modal="true">
          <button
            type="button"
            aria-label={t('common.close')}
            onClick={() => setMoreOpen(false)}
            className="absolute inset-0 bg-black/40 backdrop-blur-sm"
          />
          <div className="absolute inset-x-0 bottom-0 animate-slide-up rounded-t-2xl border-t border-border bg-card pb-safe shadow-pop">
            <div className="flex items-center justify-between px-4 pb-1 pt-3">
              <span className="text-xs font-semibold text-muted-foreground">{t('nav.more')}</span>
              <button
                type="button"
                onClick={() => setMoreOpen(false)}
                className="grid size-7 place-items-center rounded-md text-muted-foreground hover:bg-secondary"
                aria-label={t('common.close')}
              >
                <X className="size-4" />
              </button>
            </div>
            <ul className="grid grid-cols-2 gap-1.5 px-3 pb-4 pt-1">
              {MOBILE_OVERFLOW.map((tab) => {
                const def = NAV_ITEMS.find((item) => item.tab === tab);
                if (!def) return null;
                const Icon = def.icon;
                return (
                  <li key={tab}>
                    <button
                      type="button"
                      onClick={() => {
                        setActiveTab(tab);
                        setMoreOpen(false);
                      }}
                      className={`flex w-full items-center gap-2.5 rounded-lg border px-3 py-2.5 text-left text-[13px] transition-colors ${
                        activeTab === tab
                          ? 'border-primary/30 bg-primary/10 text-primary'
                          : 'border-border bg-secondary/60 text-foreground hover:bg-secondary'
                      }`}
                    >
                      <Icon className="size-4 shrink-0" strokeWidth={1.9} />
                      <span className="flex-1 truncate">{t(def.labelKey)}</span>
                      <ChevronRight className="size-3.5 shrink-0 text-muted-foreground" />
                    </button>
                  </li>
                );
              })}
            </ul>
          </div>
        </div>
      )}

      {/* ============================================================ toast */}
      <ToastViewport message={toastMessage} onDismiss={dismissToast} translate={t} />
    </div>
  );
}

/** rule → global → direct → rule, used by the mobile header chip. */
function nextMode(mode: ProxyMode): ProxyMode {
  if (mode === 'rule') return 'global';
  if (mode === 'global') return 'direct';
  return 'rule';
}

/* ------------------------------------------------------------------------- *
 * Toast
 * ------------------------------------------------------------------------- */

const TONE_STYLES: Record<ToastTone, { icon: LucideIcon; ring: string; text: string }> = {
  success: { icon: CheckCircle2, ring: 'border-success/35', text: 'text-success' },
  info: { icon: Info, ring: 'border-info/35', text: 'text-info' },
  warning: { icon: AlertTriangle, ring: 'border-warning/35', text: 'text-warning' },
  error: { icon: XCircle, ring: 'border-danger/35', text: 'text-danger' },
};

interface ToastViewportProps {
  message: ReturnType<typeof useAppStore.getState>['toastMessage'];
  onDismiss: () => void;
  translate: (key: string, vars?: Record<string, string | number>) => string;
}

function ToastViewport({ message, onDismiss, translate }: ToastViewportProps) {
  if (!message) return null;

  const tone = TONE_STYLES[message.tone] ?? TONE_STYLES.info;
  const Icon = tone.icon;
  const label = message.key ? translate(message.key, message.vars) : (message.text ?? '');

  return (
    <div
      role="status"
      aria-live="polite"
      className="pointer-events-none fixed inset-x-0 bottom-[calc(var(--bottom-nav-h)+0.9rem)] z-50 flex justify-center px-3 md:bottom-6"
    >
      <div
        key={message.id}
        className={`pointer-events-auto flex max-w-md animate-slide-up items-start gap-2 rounded-lg border bg-card px-3 py-2 shadow-pop ${tone.ring}`}
      >
        <Icon className={`mt-0.5 size-4 shrink-0 ${tone.text}`} strokeWidth={2.1} />
        <span className="min-w-0 flex-1 break-words whitespace-pre-wrap text-[12.5px] font-medium leading-snug text-foreground">
          {label}
        </span>
        <button
          type="button"
          onClick={onDismiss}
          aria-label="dismiss"
          className="ml-1 grid size-5 shrink-0 place-items-center rounded text-muted-foreground hover:bg-secondary"
        >
          <X className="size-3.5" />
        </button>
      </div>
    </div>
  );
}
