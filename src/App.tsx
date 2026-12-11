/**
 * Clash App Proxy — application root.
 *
 * Responsibilities, in order:
 *   1. Boot the store once (`initialize`): settings, core status, per-app
 *      config, profiles, proxy groups, app inventory, traffic polling.
 *   2. Own the theme class on `<html>` — `dark` is toggled here and nowhere
 *      else, so Light / Dark / System stay consistent across every page.
 *   3. Route `activeTab` to a page component inside the responsive `Layout`,
 *      behind an `ErrorBoundary` so one page's runtime error can never take the
 *      whole window down to a white screen.
 *
 * Page components are default exports so the four parallel workers can land
 * their files independently, without touching this router.
 */
import { Component, useEffect, useMemo, useState } from 'react';
import type { ErrorInfo, ReactNode } from 'react';
import { AlertTriangle, LayoutDashboard, RotateCcw } from 'lucide-react';
import Layout from './components/Layout';
import AppProxy from './pages/AppProxy';
import Connections from './pages/Connections';
import Dashboard from './pages/Dashboard';
import Logs from './pages/Logs';
import Profiles from './pages/Profiles';
import Proxies from './pages/Proxies';
import Rules from './pages/Rules';
import Settings from './pages/Settings';
import Tools from './pages/Tools';
import { useAppStore } from './stores/useAppStore';
import type { TabKey } from './stores/useAppStore';
import type { AppLanguage, ThemeMode } from './types/clash';

/** Resolve the effective colour scheme for `theme`, then mirror it on <html>. */
function useDocumentTheme(theme: ThemeMode): void {
  useEffect(() => {
    if (typeof window === 'undefined') return;

    const media = window.matchMedia('(prefers-color-scheme: dark)');

    const apply = () => {
      const dark = theme === 'dark' || (theme === 'system' && media.matches);
      document.documentElement.classList.toggle('dark', dark);
    };

    apply();
    // Listen even for explicit light/dark: switching to "system" later must not
    // leave a stale listener behind.
    media.addEventListener('change', apply);
    return () => media.removeEventListener('change', apply);
  }, [theme]);
}

/** Keep `lang` honest so the WebView picks the right font fallbacks. */
function useDocumentLanguage(language: AppLanguage): void {
  useEffect(() => {
    document.documentElement.lang = language === 'en' ? 'en' : 'zh-CN';
  }, [language]);
}

/** Map a tab key to its page component. */
function renderTab(tab: TabKey) {
  switch (tab) {
    case 'dashboard':
      return <Dashboard />;
    case 'appProxy':
      return <AppProxy />;
    case 'proxies':
      return <Proxies />;
    case 'profiles':
      return <Profiles />;
    case 'rules':
      return <Rules />;
    case 'connections':
      return <Connections />;
    case 'logs':
      return <Logs />;
    case 'tools':
      return <Tools />;
    case 'settings':
      return <Settings />;
  }
}

/* ------------------------------------------------------------------------- *
 * Error boundary
 * ------------------------------------------------------------------------- */

interface ErrorBoundaryProps {
  children: ReactNode;
  /** Called after a successful reset, so the parent can remount the subtree. */
  onRetry?: () => void;
  /** Jump back to the dashboard instead of re-rendering the failing page. */
  onGoDashboard?: () => void;
}

interface ErrorBoundaryState {
  error: Error | null;
}

/**
 * Catches a page's runtime error and renders a recovery card.
 *
 * Without this, one bad payload (a `null` list, a `.map` on the wrong shape)
 * unmounted the whole React tree and left an unrecoverable white window. The
 * boundary is keyed per tab in `App`, so navigating away also clears it.
 */
class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  state: ErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: unknown): ErrorBoundaryState {
    return {
      error: error instanceof Error ? error : new Error(String(error ?? 'Unknown error')),
    };
  }

  componentDidCatch(error: unknown, info: ErrorInfo): void {
    // Keep the full trace in devtools; the UI stays human-friendly.
    console.error('[clash-app-proxy] page error:', error, info.componentStack);
  }

  private handleRetry = (): void => {
    this.setState({ error: null });
    this.props.onRetry?.();
  };

  private handleDashboard = (): void => {
    this.setState({ error: null });
    this.props.onGoDashboard?.();
    this.props.onRetry?.();
  };

  render(): ReactNode {
    const { error } = this.state;
    if (!error) return this.props.children;

    return (
      <div className="flex h-full min-h-0 items-center justify-center p-6">
        <div className="w-full max-w-md rounded-xl border border-border bg-card p-5 shadow-pop">
          <div className="flex items-start gap-3">
            <span className="grid size-9 shrink-0 place-items-center rounded-lg bg-danger/10 text-danger">
              <AlertTriangle className="size-5" strokeWidth={2.1} />
            </span>
            <div className="min-w-0">
              <h2 className="text-[15px] font-semibold leading-tight">页面渲染出错</h2>
              <p className="mt-1 text-xs text-muted-foreground">
                这个页面遇到了意外错误，应用的其他部分仍然可用。
              </p>
            </div>
          </div>

          <pre className="scroll-area-thin mt-3 max-h-40 overflow-auto whitespace-pre-wrap break-words rounded-lg bg-secondary/60 p-2.5 font-mono text-[11px] leading-relaxed text-muted-foreground">
            {error.message || String(error)}
          </pre>

          <div className="mt-4 flex flex-wrap gap-2">
            <button type="button" className="btn btn-primary" onClick={this.handleRetry}>
              <RotateCcw className="size-4" strokeWidth={1.9} />
              重试
            </button>
            <button type="button" className="btn btn-secondary" onClick={this.handleDashboard}>
              <LayoutDashboard className="size-4" strokeWidth={1.9} />
              返回仪表盘
            </button>
          </div>
        </div>
      </div>
    );
  }
}

export default function App() {
  const activeTab = useAppStore((state) => state.activeTab);
  const theme = useAppStore((state) => state.settings?.theme ?? 'system');
  const language = useAppStore((state) => state.settings?.language ?? 'zh');
  const initialize = useAppStore((state) => state.initialize);
  const setActiveTab = useAppStore((state) => state.setActiveTab);

  /* Bumped by the boundary's 重试 button: it remounts the page subtree so a
     failed render is retried from scratch instead of replaying stale state. */
  const [retryNonce, setRetryNonce] = useState(0);

  /* Boot once. `initialize` de-duplicates concurrent calls, which matters under
     React StrictMode's double effect invocation.

     No teardown effect on purpose: `dispose()` detaches the
     'clash-state-changed' listener, and StrictMode's mount → unmount → mount
     replay would unhook cross-page sync after it was attached. The shell lives
     for the whole document, so the sampler and listener die with the page. */
  useEffect(() => {
    void initialize();
  }, [initialize]);

  useDocumentTheme(theme);
  useDocumentLanguage(language);

  const page = useMemo(() => renderTab(activeTab), [activeTab]);

  return (
    <Layout>
      <ErrorBoundary
        key={`${activeTab}-${retryNonce}`}
        onRetry={() => setRetryNonce((nonce) => nonce + 1)}
        onGoDashboard={() => setActiveTab('dashboard')}
      >
        {page}
      </ErrorBoundary>
    </Layout>
  );
}
