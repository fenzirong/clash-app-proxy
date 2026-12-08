/**
 * Settings — ports, network, TUN, appearance and core lifecycle.
 *
 * Owned by Worker D. Editing model: load into a draft, show the dirty state,
 * save once. Only `systemProxy` needs a side command (`setSystemProxy`) because
 * it mutates the OS configuration rather than the Mihomo runtime config.
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import {
  AlertCircle,
  Check,
  Cpu,
  Eye,
  EyeOff,
  Globe,
  Loader2,
  Palette,
  Play,
  Power,
  RefreshCw,
  RotateCcw,
  Save,
  Server,
  Shield,
} from 'lucide-react';
import type { LucideIcon } from 'lucide-react';

import { tauriApi } from '../services/tauriApi';
import type {
  AppLanguage,
  AppSettings,
  CoreStatus,
  LogLevel,
  ProxyMode,
  ThemeMode,
  TunStack,
} from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Local helpers
 * ------------------------------------------------------------------------- */

function errorText(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === 'string') return err;
  return '操作失败，请确认 Mihomo 内核正在运行';
}

function formatUptime(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return '—';
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const secs = Math.floor(seconds % 60);
  if (hours > 0) return `${hours} 小时 ${minutes} 分`;
  if (minutes > 0) return `${minutes} 分 ${secs} 秒`;
  return `${secs} 秒`;
}

function applyTheme(theme: ThemeMode): void {
  if (typeof document === 'undefined') return;
  const prefersDark =
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-color-scheme: dark)').matches;
  const dark = theme === 'dark' || (theme === 'system' && prefersDark);
  document.documentElement.classList.toggle('dark', dark);
  document.documentElement.dataset.theme = theme;
}

function validPort(value: number): boolean {
  return Number.isInteger(value) && value >= 1 && value <= 65535;
}

/* ------------------------------------------------------------------------- *
 * Small shared primitives (page-local, no cross-worker imports)
 * ------------------------------------------------------------------------- */

interface ToggleProps {
  checked: boolean;
  onChange: (next: boolean) => void;
  disabled?: boolean;
  label: string;
}

function Toggle({ checked, onChange, disabled, label }: ToggleProps) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={[
        'relative h-6 w-11 shrink-0 rounded-full transition-colors duration-200',
        checked ? 'bg-primary' : 'bg-secondary',
        disabled ? 'opacity-50' : '',
      ].join(' ')}
    >
      <span
        className={[
          'absolute top-0.5 size-5 rounded-full bg-white shadow transition-all duration-200',
          checked ? 'left-[22px]' : 'left-0.5',
        ].join(' ')}
      />
    </button>
  );
}

interface SegmentedProps<T extends string> {
  value: T;
  options: Array<{ value: T; label: string }>;
  onChange: (next: T) => void;
  disabled?: boolean;
}

function Segmented<T extends string>({ value, options, onChange, disabled }: SegmentedProps<T>) {
  return (
    <div className="flex items-center gap-0.5 rounded-md bg-secondary p-0.5">
      {options.map((option) => (
        <button
          key={option.value}
          type="button"
          disabled={disabled}
          onClick={() => onChange(option.value)}
          className={[
            'rounded-[6px] px-2.5 py-1 text-xs transition',
            value === option.value
              ? 'bg-card text-foreground shadow-sm'
              : 'text-muted-foreground hover:text-foreground',
            disabled ? 'cursor-not-allowed opacity-60' : '',
          ].join(' ')}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

interface SectionProps {
  icon: LucideIcon;
  title: string;
  description?: string;
  children: ReactNode;
}

function Section({ icon: Icon, title, description, children }: SectionProps) {
  return (
    <section className="card overflow-hidden">
      <header className="flex items-start gap-2.5 border-b border-border px-3.5 py-2.5">
        <span className="grid size-7 shrink-0 place-items-center rounded-md bg-primary/10 text-primary">
          <Icon className="size-3.5" strokeWidth={2} />
        </span>
        <div className="min-w-0">
          <h2 className="text-xs font-semibold">{title}</h2>
          {description && (
            <p className="mt-0.5 text-[11px] leading-relaxed text-muted-foreground">
              {description}
            </p>
          )}
        </div>
      </header>
      <div className="divide-y divide-border/70 px-3.5">{children}</div>
    </section>
  );
}

interface RowProps {
  label: string;
  hint?: string;
  children: ReactNode;
  stack?: boolean;
}

function Row({ label, hint, children, stack }: RowProps) {
  return (
    <div
      className={[
        'flex gap-3 py-2.5',
        stack ? 'flex-col' : 'flex-wrap items-center justify-between',
      ].join(' ')}
    >
      <div className="min-w-0">
        <p className="text-xs font-medium text-foreground">{label}</p>
        {hint && <p className="mt-0.5 text-[11px] leading-relaxed text-muted-foreground">{hint}</p>}
      </div>
      <div className={stack ? 'w-full' : 'shrink-0'}>{children}</div>
    </div>
  );
}

/* ------------------------------------------------------------------------- *
 * Page
 * ------------------------------------------------------------------------- */

export default function Settings() {
  const [saved, setSaved] = useState<AppSettings | null>(null);
  const [draft, setDraft] = useState<AppSettings | null>(null);
  const [status, setStatus] = useState<CoreStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [coreBusy, setCoreBusy] = useState<'start' | 'stop' | 'restart' | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [showSecret, setShowSecret] = useState(false);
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

  /* ---- load ------------------------------------------------------------ */

  const load = useCallback(async (silent = false) => {
    if (!silent) setLoading(true);
    try {
      const [nextSettings, nextStatus] = await Promise.all([
        tauriApi.getSettings(),
        tauriApi.getCoreStatus(),
      ]);
      setSaved(nextSettings);
      setDraft(nextSettings);
      setStatus(nextStatus);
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

  const patch = useCallback((partial: Partial<AppSettings>) => {
    setDraft((prev) => (prev ? { ...prev, ...partial } : prev));
  }, []);

  const dirty = Boolean(saved && draft && JSON.stringify(saved) !== JSON.stringify(draft));

  /* ---- save ------------------------------------------------------------ */

  const save = useCallback(async () => {
    if (!draft) return;
    if (!validPort(draft.mixedPort) || !validPort(draft.controllerPort)) {
      notify('端口必须是 1-65535 之间的整数', 'err');
      return;
    }
    if (draft.mixedPort === draft.controllerPort) {
      notify('混合端口与控制器端口不能相同', 'err');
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
      applyTheme(next.theme);
      window.dispatchEvent(new Event('clash-state-changed'));
      notify('设置已保存并同步到内核');
    } catch (err) {
      notify(errorText(err), 'err');
    } finally {
      setSaving(false);
    }
  }, [draft, notify, saved]);

  const reset = useCallback(() => {
    if (!saved) return;
    setDraft(saved);
    notify('已撤销未保存的修改');
  }, [notify, saved]);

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
        window.dispatchEvent(new Event('clash-state-changed'));
        notify(
          action === 'start' ? '内核已启动' : action === 'stop' ? '内核已停止' : '内核已重启',
        );
      } catch (err) {
        notify(errorText(err), 'err');
      } finally {
        setCoreBusy(null);
      }
    },
    [notify],
  );

  const refreshStatus = useCallback(async () => {
    try {
      setStatus(await tauriApi.getCoreStatus());
    } catch (err) {
      notify(errorText(err), 'err');
    }
  }, [notify]);

  /* ---- render ---------------------------------------------------------- */

  if (loading && !draft) {
    return (
      <div className="scroll-area h-full">
        <div className="mx-auto w-full max-w-[900px] space-y-3 px-4 py-4 sm:px-6 sm:py-5">
          {Array.from({ length: 4 }, (_, index) => (
            <div
              key={index}
              className="h-[132px] animate-pulse-soft rounded-lg border border-border bg-card"
            />
          ))}
        </div>
      </div>
    );
  }

  if (!draft) {
    return (
      <div className="scroll-area h-full">
        <div className="mx-auto flex h-full max-w-[900px] flex-col items-center justify-center gap-3 px-4 py-10 text-center">
          <AlertCircle className="size-7 text-rose-500" strokeWidth={1.7} />
          <p className="text-sm">无法读取设置</p>
          <p className="max-w-sm text-xs text-muted-foreground">{error ?? '未知错误'}</p>
          <button type="button" className="btn btn-primary" onClick={() => void load()}>
            <RefreshCw className="size-4" strokeWidth={2} /> 重试
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="scroll-area h-full">
      <div className="mx-auto w-full max-w-[900px] px-4 py-4 pb-8 sm:px-6 sm:py-5">
        {/* header */}
        <div className="flex flex-wrap items-start gap-3">
          <div className="mr-auto min-w-0">
            <h1 className="flex items-center gap-2 text-lg leading-tight">
              设置
              {dirty && (
                <span className="badge bg-amber-500/10 text-amber-600 dark:text-amber-400">
                  未保存
                </span>
              )}
            </h1>
            <p className="mt-0.5 text-xs text-muted-foreground">端口、网络、TUN、外观与内核控制</p>
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              className="btn btn-secondary"
              onClick={reset}
              disabled={!dirty || saving}
            >
              <RotateCcw className="size-4" strokeWidth={1.9} />
              撤销
            </button>
            <button
              type="button"
              className="btn btn-primary"
              onClick={() => void save()}
              disabled={!dirty || saving}
            >
              {saving ? (
                <Loader2 className="size-4 animate-spin" strokeWidth={2} />
              ) : (
                <Save className="size-4" strokeWidth={2} />
              )}
              保存
            </button>
          </div>
        </div>

        {error && (
          <div className="mt-3 flex items-start gap-2 rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-600 dark:text-rose-400">
            <AlertCircle className="mt-0.5 size-3.5 shrink-0" strokeWidth={2} />
            <span className="min-w-0 break-words">{error}</span>
          </div>
        )}

        <div className="mt-4 space-y-3">
          {/* ---- proxy ports ---- */}
          <Section
            icon={Server}
            title="代理端口"
            description="混合端口同时接受 HTTP 与 SOCKS5；控制器端口供本应用与第三方面板调用。"
          >
            <Row label="混合端口 (mixed-port)" hint="浏览器与系统代理使用的入口">
              <input
                type="number"
                min={1}
                max={65535}
                className="input w-28 text-right font-mono text-xs"
                value={draft.mixedPort}
                onChange={(event) => {
                  const next = Number.parseInt(event.target.value, 10);
                  patch({ mixedPort: Number.isNaN(next) ? 0 : next });
                }}
              />
            </Row>
            <Row label="控制器端口 (external-controller)" hint="Mihomo RESTful API，本地回环">
              <input
                type="number"
                min={1}
                max={65535}
                className="input w-28 text-right font-mono text-xs"
                value={draft.controllerPort}
                onChange={(event) => {
                  const next = Number.parseInt(event.target.value, 10);
                  patch({ controllerPort: Number.isNaN(next) ? 0 : next });
                }}
              />
            </Row>
            <Row label="控制器密钥 (secret)" hint="留空表示不校验；仅本机可见">
              <div className="relative w-48">
                <input
                  type={showSecret ? 'text' : 'password'}
                  className="input w-full pr-8 font-mono text-xs"
                  value={draft.controllerSecret}
                  onChange={(event) => patch({ controllerSecret: event.target.value })}
                  placeholder="（空）"
                  spellCheck={false}
                />
                <button
                  type="button"
                  aria-label={showSecret ? '隐藏密钥' : '显示密钥'}
                  onClick={() => setShowSecret((prev) => !prev)}
                  className="absolute right-1 top-1/2 -translate-y-1/2 rounded p-1 text-muted-foreground hover:text-foreground"
                >
                  {showSecret ? (
                    <EyeOff className="size-3.5" strokeWidth={2} />
                  ) : (
                    <Eye className="size-3.5" strokeWidth={2} />
                  )}
                </button>
              </div>
            </Row>
            <Row label="代理模式 (mode)" hint="规则 / 全局 / 直连；应用分流仅在规则模式生效">
              <Segmented<ProxyMode>
                value={draft.proxyMode}
                onChange={(value) => patch({ proxyMode: value })}
                options={[
                  { value: 'rule', label: '规则' },
                  { value: 'global', label: '全局' },
                  { value: 'direct', label: '直连' },
                ]}
              />
            </Row>
          </Section>

          {/* ---- network ---- */}
          <Section icon={Globe} title="网络" description="入站监听与系统代理行为。">
            <Row label="允许局域网连接 (allow-lan)" hint="同一网络内的其他设备可经由本机代理">
              <Toggle
                label="允许局域网连接"
                checked={draft.allowLan}
                onChange={(value) => patch({ allowLan: value })}
              />
            </Row>
            <Row label="IPv6" hint="解析并连接 IPv6 目标；部分机场不兼容">
              <Toggle
                label="启用 IPv6"
                checked={draft.ipv6}
                onChange={(value) => patch({ ipv6: value })}
              />
            </Row>
            <Row
              label="系统代理 (system proxy)"
              hint="保存时写入操作系统代理设置（需要相应权限）"
            >
              <Toggle
                label="启用系统代理"
                checked={draft.systemProxy}
                onChange={(value) => patch({ systemProxy: value })}
              />
            </Row>
          </Section>

          {/* ---- tun ---- */}
          <Section
            icon={Shield}
            title="TUN 模式"
            description="虚拟网卡接管全局流量；开启后应用分流可同时写入 include/exclude-process。"
          >
            <Row label="启用 TUN" hint="需要管理员 / root 权限与系统 TUN 驱动">
              <Toggle
                label="启用 TUN"
                checked={draft.tunEnabled}
                onChange={(value) => patch({ tunEnabled: value })}
              />
            </Row>
            <Row label="栈 (stack)" hint="system 兼容性最好，gvisor 性能更稳，mixed 自动选择">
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

          {/* ---- appearance ---- */}
          <Section icon={Palette} title="外观" description="主题与界面语言。">
            <Row label="主题" hint="跟随系统 / 浅色 / 深色">
              <Segmented<ThemeMode>
                value={draft.theme}
                onChange={(value) => patch({ theme: value })}
                options={[
                  { value: 'system', label: '跟随系统' },
                  { value: 'light', label: '浅色' },
                  { value: 'dark', label: '深色' },
                ]}
              />
            </Row>
            <Row label="语言" hint="界面文案语言（默认简体中文）">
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

          {/* ---- core ---- */}
          <Section
            icon={Cpu}
            title="内核"
            description="Mihomo 进程状态与启动行为；内核二进制与 GUI 版本独立升级。"
          >
            <Row stack label="运行状态" hint={status ? `平台 ${status.platform}` : '正在读取…'}>
              <div className="w-full rounded-md border border-border bg-secondary/50 px-3 py-2">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="inline-flex items-center gap-1.5 text-xs font-medium">
                    <span
                      className={[
                        'size-2 rounded-full',
                        status?.running
                          ? 'animate-pulse-soft bg-emerald-500'
                          : 'bg-muted-foreground',
                      ].join(' ')}
                    />
                    {status?.running ? '运行中' : '已停止'}
                  </span>
                  {status?.version && (
                    <span className="badge bg-secondary text-muted-foreground">
                      {status.version}
                    </span>
                  )}
                  {status && !status.coreFound && (
                    <span className="badge badge-reject">未找到内核</span>
                  )}
                  <button
                    type="button"
                    onClick={() => void refreshStatus()}
                    className="ml-auto rounded p-1 text-muted-foreground hover:text-foreground"
                    title="刷新状态"
                  >
                    <RefreshCw className="size-3.5" strokeWidth={2} />
                  </button>
                </div>

                <dl className="mt-2 grid gap-1 text-[11px] text-muted-foreground sm:grid-cols-2">
                  <div className="min-w-0">
                    <dt className="inline">控制器：</dt>
                    <dd className="inline selectable font-mono text-foreground">
                      {status?.controllerUrl || '—'}
                    </dd>
                  </div>
                  <div className="min-w-0">
                    <dt className="inline">运行时长：</dt>
                    <dd className="inline font-mono text-foreground">
                      {status ? formatUptime(status.uptimeSeconds) : '—'}
                    </dd>
                  </div>
                  <div className="min-w-0 sm:col-span-2">
                    <dt className="inline">内核路径：</dt>
                    <dd className="inline selectable break-all font-mono text-foreground">
                      {status?.corePath || '(未配置)'}
                    </dd>
                  </div>
                </dl>

                {status?.lastError && (
                  <p className="mt-2 rounded border border-rose-500/30 bg-rose-500/10 px-2 py-1 text-[11px] text-rose-600 dark:text-rose-400">
                    {status.lastError}
                  </p>
                )}

                <div className="mt-2 flex flex-wrap gap-1.5">
                  <button
                    type="button"
                    className="btn btn-secondary h-7 px-2 text-[11px]"
                    disabled={coreBusy !== null || status?.running === true}
                    onClick={() => void runCore('start')}
                  >
                    {coreBusy === 'start' ? (
                      <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                    ) : (
                      <Play className="size-3" strokeWidth={2.4} />
                    )}
                    启动
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary h-7 px-2 text-[11px]"
                    disabled={coreBusy !== null || status?.running === false}
                    onClick={() => void runCore('stop')}
                  >
                    {coreBusy === 'stop' ? (
                      <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                    ) : (
                      <Power className="size-3" strokeWidth={2.4} />
                    )}
                    停止
                  </button>
                  <button
                    type="button"
                    className="btn btn-secondary h-7 px-2 text-[11px]"
                    disabled={coreBusy !== null}
                    onClick={() => void runCore('restart')}
                  >
                    {coreBusy === 'restart' ? (
                      <Loader2 className="size-3 animate-spin" strokeWidth={2.4} />
                    ) : (
                      <RotateCcw className="size-3" strokeWidth={2.4} />
                    )}
                    重启
                  </button>
                </div>
              </div>
            </Row>

            <Row label="内核日志级别" hint="debug 会显著增加日志量">
              <select
                className="input w-32 py-1 text-xs"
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

            <Row label="随应用启动内核" hint="GUI 打开时自动拉起 Mihomo">
              <Toggle
                label="随应用启动内核"
                checked={draft.autoStartCore}
                onChange={(value) => patch({ autoStartCore: value })}
              />
            </Row>

            <Row
              stack
              label="Mihomo 二进制路径"
              hint="按以下顺序查找，找不到时状态会显示「未找到内核」"
            >
              <ul className="w-full space-y-1 rounded-md bg-secondary/60 px-3 py-2 font-mono text-[11px] leading-relaxed text-muted-foreground">
                <li>1. 应用数据目录 cores/mihomo.exe（Windows）或 cores/mihomo</li>
                <li>2. 打包资源目录 resources/mihomo(.exe)</li>
                <li>3. 环境变量 MIHOMO_PATH 指向的绝对路径</li>
                <li>4. 与 GUI 可执行文件同目录</li>
              </ul>
            </Row>
          </Section>
        </div>

        {/* toast */}
        {toast && (
          <div
            className={[
              'fixed bottom-4 left-1/2 z-[60] flex -translate-x-1/2 items-center gap-1.5 rounded-md border px-3 py-2 text-xs shadow-pop animate-slide-up',
              toast.tone === 'ok'
                ? 'border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300'
                : 'border-rose-500/30 bg-rose-500/10 text-rose-700 dark:text-rose-300',
            ].join(' ')}
          >
            {toast.tone === 'ok' && <Check className="size-3.5" strokeWidth={2.6} />}
            {toast.text}
          </div>
        )}
      </div>
    </div>
  );
}
