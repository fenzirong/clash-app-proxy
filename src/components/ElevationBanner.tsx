/**
 * Amber "TUN needs Administrator" banner with a one-click UAC relaunch.
 *
 * TUN builds a virtual adapter and rewrites the system routing table, which only
 * an elevated token may do on Windows (root on Linux). Without it the core still
 * spawns and then dies the moment the tunnel comes up, so the UI has to explain
 * *why* instead of leaving the user with a switch that silently does nothing.
 *
 * The component is self-gating: it probes elevation once on mount and renders
 * nothing while the answer is still unknown, when the process is already
 * elevated, when TUN is off, and on Android (`VpnService` needs no root). Both
 * Dashboard and Settings mount it, so the message follows the switch.
 */
import { useCallback, useEffect, useState } from 'react';
import { AlertTriangle, Loader2, ShieldCheck } from 'lucide-react';

import { useT } from '../i18n';
import { tauriApi } from '../services/tauriApi';
import { useAppStore } from '../stores/useAppStore';

/** Three-state probe: an unanswered probe must not fake a warning. */
type ElevationProbe = 'pending' | 'elevated' | 'restricted';

export default function ElevationBanner({ className = '' }: { className?: string }) {
  const { t } = useT();

  const settings = useAppStore((state) => state.settings);
  const coreStatus = useAppStore((state) => state.coreStatus);
  const stopCore = useAppStore((state) => state.stopCore);
  const showToast = useAppStore((state) => state.showToast);

  const [probe, setProbe] = useState<ElevationProbe>('pending');
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let alive = true;
    void tauriApi
      .isElevated()
      .then((elevated) => {
        if (alive) setProbe(elevated ? 'elevated' : 'restricted');
      })
      // A backend that cannot answer (browser preview, IPC hiccup) is treated as
      // "fine": a broken probe must never produce a banner the user cannot clear.
      .catch(() => {
        if (alive) setProbe('elevated');
      });
    return () => {
      alive = false;
    };
  }, []);

  const handleRelaunch = useCallback(async () => {
    setBusy(true);
    try {
      // Stop the core first. The elevated copy would otherwise find the mixed and
      // controller ports still bound by this instance, fail to start, and look
      // like a broken UAC flow.
      await stopCore();
      const launched = await tauriApi.relaunchAsAdmin();
      showToast(
        launched
          ? { key: 'elevate.relaunched', tone: 'success' }
          : { key: 'elevate.declined', tone: 'warning' },
      );
    } catch (error) {
      showToast({
        text: error instanceof Error ? error.message : String(error),
        tone: 'error',
      });
    } finally {
      setBusy(false);
    }
  }, [showToast, stopCore]);

  const degraded = coreStatus?.tunDegraded === true;

  // Degraded mode is reported by the backend and is authoritative: show the
  // banner right away even while the elevation probe is still pending.
  if (!settings?.tunEnabled || (!degraded && probe !== 'restricted')) {
    return null;
  }

  return (
    <div
      role="status"
      className={`flex flex-wrap items-center gap-3 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2.5 ${className}`}
    >
      <AlertTriangle
        className="size-4 shrink-0 text-amber-600 dark:text-amber-400"
        strokeWidth={2.2}
      />

      <div className="min-w-0 flex-1">
        <p className="text-[12.5px] font-medium leading-tight text-amber-800 dark:text-amber-200">
          {t(degraded ? 'elevate.degradedTitle' : 'elevate.title')}
        </p>
        <p className="mt-1 text-[11.5px] leading-relaxed text-amber-700/90 dark:text-amber-300/90">
          {t(degraded ? 'elevate.degradedDesc' : 'elevate.desc')}
        </p>
      </div>

      <button
        type="button"
        onClick={() => void handleRelaunch()}
        disabled={busy}
        className="btn btn-secondary h-8 shrink-0 px-2.5 text-[12px] ring-1 ring-amber-500/40"
      >
        {busy ? (
          <Loader2 className="size-3.5 animate-spin" />
        ) : (
          <ShieldCheck className="size-3.5" strokeWidth={2.2} />
        )}
        {busy ? t('elevate.busy') : t('elevate.action')}
      </button>
    </div>
  );
}
