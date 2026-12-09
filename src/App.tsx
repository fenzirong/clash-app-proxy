/**
 * Clash App Proxy — application root.
 *
 * Responsibilities, in order:
 *   1. Boot the store once (`initialize`): settings, core status, per-app
 *      config, profiles, proxy groups, app inventory, traffic polling.
 *   2. Own the theme class on `<html>` — `dark` is toggled here and nowhere
 *      else, so Light / Dark / System stay consistent across every page.
 *   3. Route `activeTab` to a page component inside the responsive `Layout`.
 *
 * Page components are default exports so the four parallel workers can land
 * their files independently, without touching this router.
 */
import { useEffect, useMemo } from 'react';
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

export default function App() {
  const activeTab = useAppStore((state) => state.activeTab);
  const theme = useAppStore((state) => state.settings?.theme ?? 'system');
  const language = useAppStore((state) => state.settings?.language ?? 'zh');
  const initialize = useAppStore((state) => state.initialize);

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

  return <Layout>{page}</Layout>;
}
