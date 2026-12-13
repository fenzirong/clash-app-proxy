/**
 * Profiles — 订阅库、流量配额、原始 YAML 编辑器与运行时配置查看器。
 *
 * Clash Verge Rev / FlClash parity:
 *  - 每个订阅卡片展示 quota 进度条、到期时间、更新间隔与机场后台链接
 *  - 单条「更新订阅」+ 顶部「更新全部订阅」
 *  - 「全局覆写配置 (Global Override YAML)」：合并到每次生成的运行时配置之上，
 *    订阅更新后依然生效
 *
 * 运行时配置查看器是这一屏的信任锚点：它展示 Mihomo 真正加载的合并结果，
 * 包含按应用分流注入的 `PROCESS-NAME` / `PROCESS-PATH` 规则。
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import {
  AlertCircle,
  Check,
  CheckCircle2,
  Clock,
  Copy,
  Download,
  ExternalLink,
  Eye,
  FileCode2,
  FileText,
  Link2,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  SlidersHorizontal,
  Trash2,
  X,
} from 'lucide-react';

import { tauriApi } from '../services/tauriApi';
import type { ProfileItem } from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Local helpers
 * ------------------------------------------------------------------------- */

type ModalKind = 'url' | 'yaml' | 'edit' | 'runtime' | 'override' | null;

const DAY_MS = 86_400_000;

function errorText(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === 'string') return err;
  return '操作失败，请确认 Mihomo 内核正在运行';
}

function formatWhen(iso: string): string {
  const stamp = Date.parse(iso);
  if (Number.isNaN(stamp)) return iso;
  const minutes = Math.round((Date.now() - stamp) / 60_000);
  if (minutes < 1) return '刚刚';
  if (minutes < 60) return `${minutes} 分钟前`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours} 小时前`;
  const days = Math.round(hours / 24);
  if (days < 30) return `${days} 天前`;
  return new Date(stamp).toLocaleDateString('zh-CN');
}

/** Quota values are bytes; the UI speaks GB like every airport dashboard. */
function formatGigabytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 GB';
  const gb = bytes / 1024 ** 3;
  if (gb >= 100) return `${Math.round(gb)} GB`;
  if (gb >= 1) return `${gb.toFixed(1)} GB`;
  const mb = bytes / 1024 ** 2;
  return mb >= 1 ? `${mb.toFixed(0)} MB` : `${Math.max(1, Math.round(bytes / 1024))} KB`;
}

interface TrafficInfo {
  used: number;
  total: number;
  remaining: number;
  percent: number;
  unlimited: boolean;
  barTone: string;
}

function trafficInfo(profile: ProfileItem): TrafficInfo | null {
  const upload = profile.upload ?? 0;
  const download = profile.download ?? 0;
  const total = profile.total ?? 0;
  if (total <= 0 && upload + download <= 0) return null;
  const used = upload + download;
  const unlimited = total <= 0;
  const percent = unlimited ? 0 : Math.min(100, (used / total) * 100);
  return {
    used,
    total,
    remaining: Math.max(0, total - used),
    percent,
    unlimited,
    barTone: percent >= 90 ? 'bg-rose-500' : percent >= 70 ? 'bg-amber-500' : 'bg-primary',
  };
}

interface ExpireInfo {
  label: string;
  className: string;
  days: number;
}

/** `expire` is a Unix epoch in **seconds**; 0 / absent means "never". */
function expireInfo(expire: number | undefined): ExpireInfo | null {
  if (!expire || expire <= 0) return null;
  const stamp = expire * 1000;
  const date = new Date(stamp).toLocaleDateString('zh-CN');
  const days = Math.ceil((stamp - Date.now()) / DAY_MS);
  if (days < 0) {
    return {
      label: `已过期 · ${date}`,
      className: 'bg-rose-500/10 text-rose-600 dark:text-rose-400',
      days,
    };
  }
  if (days <= 7) {
    return {
      label: `${days} 天后到期 · ${date}`,
      className: 'bg-amber-500/10 text-amber-600 dark:text-amber-400',
      days,
    };
  }
  return { label: `${date} 到期`, className: 'bg-secondary text-muted-foreground', days };
}

/**
 * The quick bar also accepts the deep links an airport's “一键导入” button copies
 * (`clash://install-config?url=…`); the backend unwraps them.
 */
function looksLikeSubscriptionInput(value: string): boolean {
  return /^(https?|clash|clash-verge|mihomo):\/\/\S+$/i.test(value.trim());
}

/* ------------------------------------------------------------------------- *
 * Modal shell
 * ------------------------------------------------------------------------- */

interface ModalProps {
  title: string;
  subtitle?: string;
  onClose: () => void;
  children: ReactNode;
  footer?: ReactNode;
  wide?: boolean;
}

function Modal({ title, subtitle, onClose, children, footer, wide }: ModalProps) {
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [onClose]);

  return (
    <div
      role="presentation"
      className="fixed inset-0 z-50 flex items-end justify-center bg-black/45 p-0 backdrop-blur-sm sm:items-center sm:p-6"
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label={title}
        className={[
          'card flex max-h-[88vh] w-full flex-col overflow-hidden animate-slide-up',
          wide ? 'sm:max-w-3xl' : 'sm:max-w-lg',
        ].join(' ')}
      >
        <div className="flex items-start gap-3 border-b border-border px-4 py-3">
          <div className="mr-auto min-w-0">
            <h2 className="truncate text-sm font-semibold leading-tight">{title}</h2>
            {subtitle && (
              <p className="mt-0.5 truncate text-[11px] text-muted-foreground">{subtitle}</p>
            )}
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭"
            className="btn btn-ghost -mr-1 -mt-1 size-7 p-0"
          >
            <X className="size-4" strokeWidth={2} />
          </button>
        </div>

        <div className="scroll-area scroll-area-thin flex-1 overflow-auto px-4 py-4">{children}</div>

        {footer && (
          <div className="flex flex-wrap items-center justify-end gap-2 border-t border-border px-4 py-3">
            {footer}
          </div>
        )}
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------------- *
 * Page
 * ------------------------------------------------------------------------- */

export default function Profiles() {
  const [profiles, setProfiles] = useState<ProfileItem[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [modal, setModal] = useState<ModalKind>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [confirmId, setConfirmId] = useState<string | null>(null);

  const [urlName, setUrlName] = useState('');
  const [urlValue, setUrlValue] = useState('');
  const [urlProxy, setUrlProxy] = useState('');
  const [yamlName, setYamlName] = useState('');
  const [yamlValue, setYamlValue] = useState('');
  const [submitting, setSubmitting] = useState(false);
  /** Full backend diagnostics for the last failed URL import (never truncated). */
  const [urlError, setUrlError] = useState<string | null>(null);

  const [editId, setEditId] = useState<string | null>(null);
  const [editName, setEditName] = useState('');
  const [editContent, setEditContent] = useState('');
  const [editLoading, setEditLoading] = useState(false);
  const [editSaving, setEditSaving] = useState(false);

  const [runtimeYaml, setRuntimeYaml] = useState('');
  const [runtimeLoading, setRuntimeLoading] = useState(false);

  const [updatingId, setUpdatingId] = useState<string | null>(null);
  const [updatingAll, setUpdatingAll] = useState(false);

  const [overrideYaml, setOverrideYaml] = useState('');
  const [overrideLoading, setOverrideLoading] = useState(false);
  const [overrideSaving, setOverrideSaving] = useState(false);

  const [toast, setToast] = useState<{ text: string; tone: 'ok' | 'err' } | null>(null);
  const toastTimer = useRef<number | null>(null);

  /* ---- quick subscribe bar (paste & go) -------------------------------- */

  const [quickUrl, setQuickUrl] = useState('');
  const [quickName, setQuickName] = useState('');
  const [quickProxy, setQuickProxy] = useState('');
  const [quickAdvanced, setQuickAdvanced] = useState(false);
  const [quickBusy, setQuickBusy] = useState(false);
  const [quickError, setQuickError] = useState<string | null>(null);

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

  // A stale import error must never greet the next attempt.
  useEffect(() => {
    if (modal !== 'url') setUrlError(null);
  }, [modal]);

  /* ---- data ------------------------------------------------------------ */

  const load = useCallback(async (silent = false) => {
    if (!silent) setLoading(true);
    try {
      const list = await tauriApi.listProfiles();
      setProfiles(list);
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

  const active = profiles?.find((profile) => profile.active) ?? null;
  const urlProfiles = (profiles ?? []).filter((profile) => Boolean(profile.url));

  /* ---- mutations ------------------------------------------------------- */

  const closeModal = useCallback(() => {
    setModal(null);
    setSubmitting(false);
    setUrlError(null);
    setEditId(null);
    setEditLoading(false);
    setEditSaving(false);
    setOverrideLoading(false);
    setOverrideSaving(false);
  }, []);

  /**
   * Best-effort "ready to use": after activating a profile, start the core when
   * it is installed but idle. Never throws — a core that refuses to start must
   * not turn a successful import into an error.
   */
  const ensureCoreReady = useCallback(async () => {
    try {
      const status = await tauriApi.getCoreStatus();
      if (!status.running && status.coreFound) {
        await tauriApi.startCore().catch(() => {});
      }
    } catch {
      // Status probe unavailable; the imported profile is still saved.
    }
  }, []);

  const submitUrl = useCallback(async () => {
    if (!looksLikeSubscriptionInput(urlValue)) {
      setUrlError('请填写以 http:// 或 https:// 开头的订阅链接（也支持 clash:// 一键导入链接）');
      return;
    }
    setSubmitting(true);
    setUrlError(null);
    try {
      const created = await tauriApi.importProfileUrl(
        urlName.trim() || '新建订阅',
        urlValue.trim(),
        urlProxy.trim() || undefined,
      );
      // A subscription the user just added is the one they want to use: activate
      // it and make sure the core is up, exactly like the quick bar does.
      await tauriApi.activateProfile(created.id);
      await ensureCoreReady();
      window.dispatchEvent(new Event('clash-state-changed'));
      await load(true);
      notify(`已导入并激活「${created.name}」（${created.nodeCount} 个节点）`);
      setUrlName('');
      setUrlValue('');
      closeModal();
    } catch (err) {
      // Keep the full diagnostics inside the modal only; firing a bottom toast
      // here would overlap the modal footer buttons.
      setUrlError(errorText(err));
    } finally {
      setSubmitting(false);
    }
  }, [closeModal, ensureCoreReady, load, notify, urlName, urlProxy, urlValue]);

  /** Import → activate → make sure the core runs, all from one paste. */
  const submitQuick = useCallback(async () => {
    const url = quickUrl.trim();
    if (!url) {
      setQuickError('请先粘贴订阅链接');
      return;
    }
    if (!looksLikeSubscriptionInput(url)) {
      setQuickError('订阅链接需以 http://、https:// 或 clash:// 开头');
      return;
    }

    setQuickBusy(true);
    setQuickError(null);
    try {
      const created = await tauriApi.importProfileUrl(
        quickName.trim(),
        url,
        quickProxy.trim() || undefined,
      );
      await tauriApi.activateProfile(created.id);
      await ensureCoreReady();

      window.dispatchEvent(new Event('clash-state-changed'));
      await load(true);
      setQuickUrl('');
      setQuickName('');
      setQuickProxy('');
      notify(`已一键导入并激活「${created.name}」（${created.nodeCount} 个节点）`);
    } catch (err) {
      // Full diagnostics belong in the scrollable box under the bar — a giant
      // toast would cover the very buttons the user needs next.
      setQuickError(errorText(err));
    } finally {
      setQuickBusy(false);
    }
  }, [ensureCoreReady, load, notify, quickName, quickProxy, quickUrl]);

  const submitYaml = useCallback(async () => {
    if (yamlValue.trim().length < 16) {
      notify('YAML 内容过短，请粘贴完整的 Clash 配置', 'err');
      return;
    }
    setSubmitting(true);
    try {
      const created = await tauriApi.importProfileYaml(yamlName.trim() || '本地配置', yamlValue);
      window.dispatchEvent(new Event('clash-state-changed'));
      await load(true);
      notify(`已导入「${created.name}」· ${created.nodeCount} 节点 / ${created.ruleCount} 规则`);
      setYamlName('');
      setYamlValue('');
      closeModal();
    } catch (err) {
      notify(errorText(err), 'err');
    } finally {
      setSubmitting(false);
    }
  }, [closeModal, load, notify, yamlName, yamlValue]);

  const activate = useCallback(
    async (profile: ProfileItem) => {
      if (profile.active) return;
      setBusyId(profile.id);
      try {
        await tauriApi.activateProfile(profile.id);
        window.dispatchEvent(new Event('clash-state-changed'));
        await load(true);
        notify(`已切换到「${profile.name}」`);
      } catch (err) {
        notify(errorText(err), 'err');
      } finally {
        setBusyId(null);
      }
    },
    [load, notify],
  );

  const remove = useCallback(
    async (profile: ProfileItem) => {
      if (confirmId !== profile.id) {
        setConfirmId(profile.id);
        window.setTimeout(
          () => setConfirmId((prev) => (prev === profile.id ? null : prev)),
          3500,
        );
        return;
      }
      setConfirmId(null);
      setBusyId(profile.id);
      try {
        const removed = await tauriApi.deleteProfile(profile.id);
        if (removed !== true) {
          // The backend refused (file locked, profile already gone, active
          // profile protected). Never report a success that did not happen.
          notify(`未能删除「${profile.name}」：配置文件仍被占用或不存在`, 'err');
          window.dispatchEvent(new Event('clash-state-changed'));
          await load(true);
          return;
        }
        window.dispatchEvent(new Event('clash-state-changed'));
        await load(true);
        notify(`已删除「${profile.name}」`);
      } catch (err) {
        notify(errorText(err), 'err');
      } finally {
        setBusyId(null);
      }
    },
    [confirmId, load, notify],
  );

  const refreshOne = useCallback(
    async (profile: ProfileItem) => {
      setUpdatingId(profile.id);
      try {
        const updated = await tauriApi.updateProfile(profile.id);
        window.dispatchEvent(new Event('clash-state-changed'));
        await load(true);
        notify(`已更新「${updated.name}」· ${updated.nodeCount} 节点 / ${updated.ruleCount} 规则`);
      } catch (err) {
        notify(errorText(err), 'err');
      } finally {
        setUpdatingId(null);
      }
    },
    [load, notify],
  );

  const refreshAll = useCallback(async () => {
    setUpdatingAll(true);
    try {
      const list = await tauriApi.updateAllProfiles();
      setProfiles(list);
      window.dispatchEvent(new Event('clash-state-changed'));
      await load(true);
      notify(`已更新 ${list.filter((profile) => Boolean(profile.url)).length} 个订阅`);
    } catch (err) {
      notify(errorText(err), 'err');
    } finally {
      setUpdatingAll(false);
    }
  }, [load, notify]);

  const openEditor = useCallback(
    async (profile: ProfileItem) => {
      setModal('edit');
      setEditId(profile.id);
      setEditName(profile.name);
      setEditContent('');
      setEditLoading(true);
      try {
        const content = await tauriApi.getProfileContent(profile.id);
        setEditContent(content);
      } catch (err) {
        notify(errorText(err), 'err');
        setModal(null);
      } finally {
        setEditLoading(false);
      }
    },
    [notify],
  );

  const saveEditor = useCallback(async () => {
    if (!editId) return;
    setEditSaving(true);
    try {
      await tauriApi.saveProfileContent(editId, editContent);
      window.dispatchEvent(new Event('clash-state-changed'));
      await load(true);
      notify('YAML 已保存，重新激活配置后生效');
      closeModal();
    } catch (err) {
      notify(errorText(err), 'err');
    } finally {
      setEditSaving(false);
    }
  }, [closeModal, editContent, editId, load, notify]);

  const openRuntime = useCallback(async () => {
    setModal('runtime');
    setRuntimeLoading(true);
    try {
      const yaml = await tauriApi.getRuntimeConfigYaml();
      setRuntimeYaml(yaml);
    } catch (err) {
      notify(errorText(err), 'err');
      setModal(null);
    } finally {
      setRuntimeLoading(false);
    }
  }, [notify]);

  const copyRuntime = useCallback(async () => {
    try {
      await navigator.clipboard.writeText(runtimeYaml);
      notify('运行时配置已复制到剪贴板');
    } catch {
      notify('剪贴板不可用，请手动选择文本复制', 'err');
    }
  }, [notify, runtimeYaml]);

  const openOverride = useCallback(async () => {
    setModal('override');
    setOverrideLoading(true);
    try {
      const yaml = await tauriApi.getGlobalOverrideYaml();
      setOverrideYaml(yaml);
    } catch (err) {
      notify(errorText(err), 'err');
      setModal(null);
    } finally {
      setOverrideLoading(false);
    }
  }, [notify]);

  const saveOverride = useCallback(async () => {
    setOverrideSaving(true);
    try {
      await tauriApi.saveGlobalOverrideYaml(overrideYaml);
      window.dispatchEvent(new Event('clash-state-changed'));
      notify('全局覆写配置已保存，下次应用内核配置时合并');
      closeModal();
    } catch (err) {
      notify(errorText(err), 'err');
    } finally {
      setOverrideSaving(false);
    }
  }, [closeModal, notify, overrideYaml]);

  /* ---- render ---------------------------------------------------------- */

  return (
    <div className="scroll-area h-full">
      <div className="mx-auto w-full max-w-[1100px] px-4 py-4 sm:px-6 sm:py-5">
        {/* header */}
        <div className="flex flex-wrap items-start gap-3">
          <div className="mr-auto min-w-0">
            <h1 className="text-lg leading-tight">配置</h1>
            <p className="mt-0.5 text-xs text-muted-foreground">
              {active ? `当前生效：${active.name}` : '尚未激活任何配置'}
              {urlProfiles.length > 0 ? ` · ${urlProfiles.length} 个订阅可更新` : ''}
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => void load()}
              disabled={loading}
            >
              <RefreshCw className={loading ? 'size-4 animate-spin' : 'size-4'} strokeWidth={1.9} />
              刷新
            </button>
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => void refreshAll()}
              disabled={updatingAll || urlProfiles.length === 0}
              title="逐个重新拉取带链接的订阅"
            >
              {updatingAll ? (
                <Loader2 className="size-4 animate-spin" strokeWidth={1.9} />
              ) : (
                <Download className="size-4" strokeWidth={1.9} />
              )}
              更新全部订阅
            </button>
            <button type="button" className="btn btn-secondary" onClick={() => setModal('yaml')}>
              <FileCode2 className="size-4" strokeWidth={1.9} />
              粘贴 YAML
            </button>
            <button type="button" className="btn btn-primary" onClick={() => setModal('url')}>
              <Link2 className="size-4" strokeWidth={1.9} />
              订阅导入
            </button>
          </div>
        </div>

        {/* quick subscribe bar — paste the link, hit 确定, done */}
        <form
          className="card mt-4 px-3 py-3 sm:px-4"
          onSubmit={(event) => {
            event.preventDefault();
            void submitQuick();
          }}
        >
          <div className="flex items-center gap-2">
            <span className="hidden size-8 shrink-0 place-items-center rounded-md bg-primary/10 text-primary sm:grid">
              <Link2 className="size-4" strokeWidth={1.9} />
            </span>
            <input
              className="input min-w-0 flex-1 font-mono text-xs"
              value={quickUrl}
              onChange={(event) => {
                setQuickUrl(event.target.value);
                if (quickError) setQuickError(null);
              }}
              placeholder="粘贴订阅链接（https://... 或 clash://...），按回车或点确定即可一键导入并激活"
              spellCheck={false}
              autoComplete="off"
              autoCapitalize="off"
              aria-label="订阅链接"
            />
            <button type="submit" className="btn btn-primary shrink-0" disabled={quickBusy}>
              {quickBusy ? (
                <Loader2 className="size-4 animate-spin" strokeWidth={2.2} />
              ) : (
                <Check className="size-4" strokeWidth={2.4} />
              )}
              确定
            </button>
            <button
              type="button"
              className="btn btn-secondary shrink-0"
              onClick={() => setQuickAdvanced((prev) => !prev)}
              aria-expanded={quickAdvanced}
              title="名称 / 下载代理"
            >
              <SlidersHorizontal className="size-4" strokeWidth={1.9} />
              高级
            </button>
          </div>

          {quickAdvanced && (
            <div className="mt-2 grid grid-cols-1 gap-2 sm:grid-cols-2">
              <input
                className="input text-xs"
                value={quickName}
                onChange={(event) => setQuickName(event.target.value)}
                placeholder="名称（可选）"
                aria-label="名称（可选）"
              />
              <input
                className="input font-mono text-xs"
                value={quickProxy}
                onChange={(event) => setQuickProxy(event.target.value)}
                placeholder="下载代理（可选）如 http://127.0.0.1:7897"
                spellCheck={false}
                aria-label="下载代理（可选）"
              />
            </div>
          )}
        </form>

        {quickError && (
          <div className="mt-2 flex items-start gap-2 rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-600 dark:text-rose-400">
            <AlertCircle className="mt-0.5 size-3.5 shrink-0" strokeWidth={2} />
            <div className="scroll-area scroll-area-thin max-h-44 min-w-0 flex-1 overflow-y-auto">
              <p className="whitespace-pre-wrap break-words font-mono leading-relaxed">
                {quickError}
              </p>
            </div>
            <button
              type="button"
              onClick={() => setQuickError(null)}
              aria-label="关闭错误提示"
              className="btn btn-ghost -mr-1 -mt-1 size-6 shrink-0 p-0"
            >
              <X className="size-3.5" strokeWidth={2.2} />
            </button>
          </div>
        )}

        {/* runtime config + global override entries */}
        <div className="mt-4 grid grid-cols-1 gap-2 sm:grid-cols-2">
          <button
            type="button"
            onClick={() => void openRuntime()}
            className="card card-hover flex w-full items-center gap-3 px-3 py-2.5 text-left"
          >
            <span className="grid size-8 shrink-0 place-items-center rounded-md bg-primary/10 text-primary">
              <Eye className="size-4" strokeWidth={1.9} />
            </span>
            <span className="min-w-0 flex-1">
              <span className="block text-sm font-medium">查看合并后运行时配置</span>
              <span className="mt-0.5 block truncate text-[11px] text-muted-foreground">
                含应用分流规则（PROCESS-NAME / PROCESS-PATH）、端口与 TUN 设置
              </span>
            </span>
            <span className="badge badge-proxy shrink-0">含应用分流</span>
          </button>

          <button
            type="button"
            onClick={() => void openOverride()}
            className="card card-hover flex w-full items-center gap-3 px-3 py-2.5 text-left"
          >
            <span className="grid size-8 shrink-0 place-items-center rounded-md bg-secondary text-foreground">
              <SlidersHorizontal className="size-4" strokeWidth={1.9} />
            </span>
            <span className="min-w-0 flex-1">
              <span className="block text-sm font-medium">全局覆写配置</span>
              <span className="mt-0.5 block truncate text-[11px] text-muted-foreground">
                Global Override YAML · 订阅更新后依然生效
              </span>
            </span>
            <span className="badge bg-secondary text-muted-foreground shrink-0">持久覆写</span>
          </button>
        </div>

        {error && (
          <div className="mt-3 flex items-start gap-2 rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-600 dark:text-rose-400">
            <AlertCircle className="mt-0.5 size-3.5 shrink-0" strokeWidth={2} />
            <span className="min-w-0 break-words">{error}</span>
          </div>
        )}

        {/* list */}
        {loading && !profiles ? (
          <div className="mt-4 space-y-2">
            {Array.from({ length: 3 }, (_, index) => (
              <div
                key={index}
                className="h-[132px] animate-pulse-soft rounded-lg border border-border bg-card"
              />
            ))}
          </div>
        ) : !profiles || profiles.length === 0 ? (
          <div className="mt-4 flex flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-border py-14 text-center">
            <FileText className="size-7 text-muted-foreground" strokeWidth={1.6} />
            <p className="text-sm">还没有任何配置</p>
            <p className="max-w-sm px-4 text-xs text-muted-foreground">
              用「订阅导入」从机场链接拉取，或直接粘贴一段 Clash YAML 开始。
            </p>
            <div className="mt-1 flex gap-2">
              <button type="button" className="btn btn-primary" onClick={() => setModal('url')}>
                <Plus className="size-4" strokeWidth={2} /> 订阅导入
              </button>
              <button type="button" className="btn btn-secondary" onClick={() => setModal('yaml')}>
                <FileCode2 className="size-4" strokeWidth={2} /> 粘贴 YAML
              </button>
            </div>
          </div>
        ) : (
          <ul className="mt-4 space-y-2">
            {profiles.map((profile) => {
              const busy = busyId === profile.id;
              const arming = confirmId === profile.id;
              const updating = updatingId === profile.id;
              const traffic = trafficInfo(profile);
              const expire = expireInfo(profile.expire);

              return (
                <li
                  key={profile.id}
                  className={[
                    'card px-3 py-3 transition sm:px-4',
                    profile.active ? 'ring-1 ring-primary/40' : '',
                  ].join(' ')}
                >
                  <div className="flex flex-wrap items-start gap-3">
                    <span
                      className={[
                        'grid size-9 shrink-0 place-items-center rounded-md',
                        profile.active
                          ? 'bg-primary/10 text-primary'
                          : 'bg-secondary text-muted-foreground',
                      ].join(' ')}
                    >
                      <FileText className="size-4" strokeWidth={1.9} />
                    </span>

                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <h3 className="truncate text-sm font-semibold">{profile.name}</h3>
                        {profile.active && (
                          <span className="badge badge-proxy">
                            <Check className="size-3" strokeWidth={3} /> 使用中
                          </span>
                        )}
                        <span className="badge bg-secondary text-muted-foreground">
                          {profile.url ? '订阅' : '本地'}
                        </span>
                        {profile.updateIntervalHours > 0 && (
                          <span className="badge bg-secondary text-muted-foreground">
                            每 {profile.updateIntervalHours}h 更新
                          </span>
                        )}
                        {expire && (
                          <span className={['badge', expire.className].join(' ')}>{expire.label}</span>
                        )}
                      </div>

                      {profile.url && (
                        <p
                          className="mt-0.5 truncate font-mono text-[11px] text-muted-foreground"
                          title={profile.url}
                        >
                          {profile.url}
                        </p>
                      )}

                      {/* 订阅流量进度条 */}
                      {traffic && (
                        <div className="mt-2 max-w-md">
                          <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                            <span>
                              流量{' '}
                              <span className="font-mono text-foreground">
                                {formatGigabytes(traffic.used)}
                              </span>
                              {traffic.unlimited
                                ? ' · 不限量'
                                : ` / ${formatGigabytes(traffic.total)}`}
                            </span>
                            <span className="font-mono">
                              {traffic.unlimited ? '—' : `${traffic.percent.toFixed(1)}%`}
                            </span>
                          </div>
                          <div className="mt-1 h-1.5 overflow-hidden rounded-full bg-secondary">
                            <div
                              className={['h-full rounded-full transition-all', traffic.barTone].join(
                                ' ',
                              )}
                              style={{
                                width: `${traffic.unlimited ? 0 : Math.max(1.5, traffic.percent)}%`,
                              }}
                            />
                          </div>
                          <div className="mt-1 flex flex-wrap gap-x-3 text-[10px] text-muted-foreground">
                            <span>↑ {formatGigabytes(profile.upload)}</span>
                            <span>↓ {formatGigabytes(profile.download)}</span>
                            {!traffic.unlimited && (
                              <span>剩余 {formatGigabytes(traffic.remaining)}</span>
                            )}
                          </div>
                        </div>
                      )}

                      <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-muted-foreground">
                        <span className="inline-flex items-center gap-1">
                          <span className="font-mono text-foreground">{profile.nodeCount}</span> 节点
                        </span>
                        <span className="inline-flex items-center gap-1">
                          <span className="font-mono text-foreground">{profile.ruleCount}</span> 规则
                        </span>
                        <span className="inline-flex items-center gap-1">
                          <Clock className="size-3" strokeWidth={2} />
                          {formatWhen(profile.updatedAt)}
                        </span>
                        {profile.homeUrl && (
                          <a
                            href={profile.homeUrl}
                            target="_blank"
                            rel="noreferrer noopener"
                            className="inline-flex items-center gap-1 text-primary underline-offset-2 hover:underline"
                            title={profile.homeUrl}
                          >
                            <ExternalLink className="size-3" strokeWidth={2} />
                            机场后台
                          </a>
                        )}
                      </div>
                    </div>

                    {/* actions */}
                    <div className="flex shrink-0 flex-wrap items-center justify-end gap-1.5">
                      <button
                        type="button"
                        className={profile.active ? 'btn btn-secondary' : 'btn btn-primary'}
                        disabled={profile.active || busy}
                        onClick={() => void activate(profile)}
                      >
                        {busy && !arming ? (
                          <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
                        ) : (
                          <CheckCircle2 className="size-3.5" strokeWidth={2} />
                        )}
                        {profile.active ? '已激活' : '激活'}
                      </button>
                      {profile.url && (
                        <button
                          type="button"
                          className="btn btn-secondary"
                          title="重新拉取该订阅并刷新流量信息"
                          disabled={updating || busy || updatingAll}
                          onClick={() => void refreshOne(profile)}
                        >
                          {updating ? (
                            <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
                          ) : (
                            <RefreshCw className="size-3.5" strokeWidth={2} />
                          )}
                          更新订阅
                        </button>
                      )}
                      <button
                        type="button"
                        className="btn btn-ghost"
                        title="编辑原始 YAML"
                        disabled={busy}
                        onClick={() => void openEditor(profile)}
                      >
                        <Pencil className="size-3.5" strokeWidth={2} />
                        <span className="hidden sm:inline">编辑</span>
                      </button>
                      <button
                        type="button"
                        className={arming ? 'btn btn-danger' : 'btn btn-ghost'}
                        disabled={busy}
                        onClick={() => void remove(profile)}
                      >
                        {busy && arming ? (
                          <Loader2 className="size-3.5 animate-spin" strokeWidth={2.2} />
                        ) : (
                          <Trash2 className="size-3.5" strokeWidth={2} />
                        )}
                        <span className="hidden sm:inline">{arming ? '确认删除' : '删除'}</span>
                      </button>
                    </div>
                  </div>

                  <p
                    className="mt-2 truncate border-t border-border pt-2 font-mono text-[10px] text-muted-foreground/80"
                    title={profile.filePath}
                  >
                    {profile.filePath}
                  </p>
                </li>
              );
            })}
          </ul>
        )}

        {/* toast */}
        {toast && (
          <div
            className={[
              'fixed bottom-4 left-1/2 z-[60] max-h-28 max-w-md -translate-x-1/2 overflow-y-auto break-words rounded-md border px-3 py-2 text-xs shadow-pop animate-slide-up',
              toast.tone === 'ok'
                ? 'border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300'
                : 'border-rose-500/30 bg-rose-500/10 text-rose-700 dark:text-rose-300',
            ].join(' ')}
          >
            {toast.text}
          </div>
        )}

        {/* ---- import from URL ---- */}
        {modal === 'url' && (
          <Modal
            title="从订阅链接导入"
            subtitle="支持 Clash / Mihomo 订阅（YAML 或 base64 节点列表）"
            onClose={closeModal}
            footer={
              <>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={closeModal}
                  disabled={submitting}
                >
                  取消
                </button>
                <button
                  type="button"
                  className="btn btn-primary"
                  onClick={() => void submitUrl()}
                  disabled={submitting}
                >
                  {submitting && <Loader2 className="size-4 animate-spin" strokeWidth={2.2} />}
                  导入
                </button>
              </>
            }
          >
            <div className="space-y-3">
              <label className="block">
                <span className="mb-1 block text-xs font-medium text-muted-foreground">
                  名称（可选）
                </span>
                <input
                  className="input"
                  value={urlName}
                  onChange={(event) => setUrlName(event.target.value)}
                  placeholder="例如：机场 A"
                />
              </label>
              <label className="block">
                <span className="mb-1 block text-xs font-medium text-muted-foreground">
                  订阅链接
                </span>
                <input
                  className="input font-mono text-xs"
                  value={urlValue}
                  onChange={(event) => {
                    setUrlValue(event.target.value);
                    if (urlError) setUrlError(null);
                  }}
                  placeholder="https://example.com/api/v1/client/subscribe?token=…"
                  spellCheck={false}
                  autoFocus
                />
              </label>
              <label className="block">
                <span className="mb-1 block text-xs font-medium text-muted-foreground">
                  下载代理（可选，订阅直连被阻断时填写）
                </span>
                <input
                  className="input font-mono text-xs"
                  value={urlProxy}
                  onChange={(event) => {
                    setUrlProxy(event.target.value);
                    if (urlError) setUrlError(null);
                  }}
                  placeholder="例如：http://127.0.0.1:7897 或 socks5://127.0.0.1:10808"
                  spellCheck={false}
                />
              </label>
              {urlError && (
                <div className="scroll-area scroll-area-thin flex max-h-48 items-start gap-2 overflow-y-auto rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs leading-relaxed text-rose-600 dark:text-rose-400">
                  <AlertCircle className="mt-0.5 size-3.5 shrink-0" strokeWidth={2} />
                  <span className="min-w-0 break-words whitespace-pre-wrap font-mono">
                    {urlError}
                  </span>
                </div>
              )}
              <p className="rounded-md bg-secondary px-3 py-2 text-[11px] leading-relaxed text-muted-foreground">
                导入后配置写入应用数据目录，激活后才会生成运行时配置。订阅链接中的 token 只保存在本机。
              </p>
            </div>
          </Modal>
        )}

        {/* ---- paste YAML ---- */}
        {modal === 'yaml' && (
          <Modal
            title="粘贴 YAML 导入"
            subtitle="适合手动维护的本地配置"
            onClose={closeModal}
            wide
            footer={
              <>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={closeModal}
                  disabled={submitting}
                >
                  取消
                </button>
                <button
                  type="button"
                  className="btn btn-primary"
                  onClick={() => void submitYaml()}
                  disabled={submitting}
                >
                  {submitting && <Loader2 className="size-4 animate-spin" strokeWidth={2.2} />}
                  保存配置
                </button>
              </>
            }
          >
            <div className="space-y-3">
              <label className="block">
                <span className="mb-1 block text-xs font-medium text-muted-foreground">名称</span>
                <input
                  className="input"
                  value={yamlName}
                  onChange={(event) => setYamlName(event.target.value)}
                  placeholder="例如：本地规则集"
                />
              </label>
              <label className="block">
                <span className="mb-1 block text-xs font-medium text-muted-foreground">
                  Clash YAML
                </span>
                <textarea
                  className="input h-64 resize-y font-mono text-[11px] leading-relaxed"
                  value={yamlValue}
                  onChange={(event) => setYamlValue(event.target.value)}
                  placeholder={'mixed-port: 7890\nproxies: []\nproxy-groups: []\nrules:\n  - MATCH,DIRECT'}
                  spellCheck={false}
                />
              </label>
            </div>
          </Modal>
        )}

        {/* ---- edit YAML ---- */}
        {modal === 'edit' && (
          <Modal
            title={`编辑原始配置${editName ? ` · ${editName}` : ''}`}
            subtitle="保存后需要重新激活该配置才会应用到内核"
            onClose={closeModal}
            wide
            footer={
              <>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={closeModal}
                  disabled={editSaving}
                >
                  取消
                </button>
                <button
                  type="button"
                  className="btn btn-primary"
                  onClick={() => void saveEditor()}
                  disabled={editSaving || editLoading || !editContent.trim()}
                >
                  {editSaving ? (
                    <Loader2 className="size-4 animate-spin" strokeWidth={2.2} />
                  ) : (
                    <Check className="size-4" strokeWidth={2.2} />
                  )}
                  保存
                </button>
              </>
            }
          >
            {editLoading ? (
              <div className="flex h-64 items-center justify-center gap-2 text-xs text-muted-foreground">
                <Loader2 className="size-4 animate-spin" strokeWidth={2} /> 读取配置内容…
              </div>
            ) : (
              <textarea
                className="input h-[52vh] resize-y font-mono text-[11px] leading-relaxed"
                value={editContent}
                onChange={(event) => setEditContent(event.target.value)}
                spellCheck={false}
              />
            )}
          </Modal>
        )}

        {/* ---- global override ---- */}
        {modal === 'override' && (
          <Modal
            title="全局覆写配置 (Global Override YAML)"
            subtitle="合并到每次生成的运行时配置之上 · 订阅更新后依然生效"
            onClose={closeModal}
            wide
            footer={
              <>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() => void openOverride()}
                  disabled={overrideLoading || overrideSaving}
                >
                  <RefreshCw
                    className={overrideLoading ? 'size-4 animate-spin' : 'size-4'}
                    strokeWidth={2}
                  />
                  重新读取
                </button>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={closeModal}
                  disabled={overrideSaving}
                >
                  取消
                </button>
                <button
                  type="button"
                  className="btn btn-primary"
                  onClick={() => void saveOverride()}
                  disabled={overrideSaving || overrideLoading}
                >
                  {overrideSaving ? (
                    <Loader2 className="size-4 animate-spin" strokeWidth={2.2} />
                  ) : (
                    <Check className="size-4" strokeWidth={2.2} />
                  )}
                  保存覆写
                </button>
              </>
            }
          >
            {overrideLoading ? (
              <div className="flex h-56 items-center justify-center gap-2 text-xs text-muted-foreground">
                <Loader2 className="size-4 animate-spin" strokeWidth={2} /> 读取全局覆写配置…
              </div>
            ) : (
              <div className="space-y-2">
                <p className="rounded-md bg-secondary px-3 py-2 text-[11px] leading-relaxed text-muted-foreground">
                  这里写的内容不会被订阅覆盖：rules 会插在订阅规则之前，proxy-groups 与订阅同名组合并，
                  其它 Mihomo 顶层键以后者为准。保存后在下一次应用内核配置时生效。
                </p>
                <textarea
                  className="input h-[46vh] resize-y font-mono text-[11px] leading-relaxed"
                  value={overrideYaml}
                  onChange={(event) => setOverrideYaml(event.target.value)}
                  placeholder={'prepend-rules:\n  - DOMAIN-SUFFIX,openai.com,PROXY\nappend-rules:\n  - GEOIP,LAN,DIRECT,no-resolve'}
                  spellCheck={false}
                />
              </div>
            )}
          </Modal>
        )}

        {/* ---- runtime config viewer ---- */}
        {modal === 'runtime' && (
          <Modal
            title="合并后运行时配置"
            subtitle="Mihomo 实际加载的内容 · 顶部为应用分流注入规则"
            onClose={closeModal}
            wide
            footer={
              <>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() => void openRuntime()}
                  disabled={runtimeLoading}
                >
                  <RefreshCw
                    className={runtimeLoading ? 'size-4 animate-spin' : 'size-4'}
                    strokeWidth={2}
                  />
                  重新读取
                </button>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() => void copyRuntime()}
                  disabled={!runtimeYaml}
                >
                  <Copy className="size-4" strokeWidth={2} />
                  复制
                </button>
                <button type="button" className="btn btn-primary" onClick={closeModal}>
                  关闭
                </button>
              </>
            }
          >
            {runtimeLoading ? (
              <div className="flex h-64 items-center justify-center gap-2 text-xs text-muted-foreground">
                <Loader2 className="size-4 animate-spin" strokeWidth={2} /> 生成运行时配置…
              </div>
            ) : (
              <div className="space-y-2">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="badge badge-proxy">含应用分流规则</span>
                  <span className="badge bg-secondary text-muted-foreground">
                    {runtimeYaml.split('\n').length} 行
                  </span>
                </div>
                <pre className="scroll-area scroll-area-thin max-h-[52vh] selectable overflow-auto rounded-md border border-border bg-secondary/60 p-3 font-mono text-[11px] leading-relaxed text-foreground">
                  <code>{runtimeYaml || '（空）'}</code>
                </pre>
              </div>
            )}
          </Modal>
        )}
      </div>
    </div>
  );
}
