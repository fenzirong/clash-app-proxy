/**
 * Clash App Proxy — global UI state.
 *
 * A single zustand store owns everything the shell needs: navigation, core
 * status, settings, the per-app proxy config (flagship), the app inventory,
 * profiles, and a rolling 40-sample traffic history.
 *
 * Two rules keep the four parallel workers from fighting over state:
 *
 *  1. **No page calls `invoke()`.** Every mutation goes through an action here,
 *     which calls `services/tauriApi` and then updates the store. Pages that
 *     mutate through `tauriApi` directly (e.g. the Profiles page) announce the
 *     change with `emitStateChanged()`; this store listens for
 *     `'clash-state-changed'` and re-syncs, so no view goes stale.
 *  2. **Toasts are i18n keys, not strings.** The store must not import the
 *     dictionary (i18n → store would cycle), so it stores `{ key, vars }` and
 *     `Layout` translates at render time.
 */
import { create } from 'zustand';
import * as api from '../services/tauriApi';
import type {
  AppLanguage,
  AppProxyConfig,
  AppProxyRule,
  AppSettings,
  CoreStatus,
  DiscoveredApp,
  MemorySnapshot,
  ProfileItem,
  ProxyGroup,
  ProxyMode,
  ThemeMode,
  TrafficPoint,
  TrafficSnapshot,
} from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Public types
 * ------------------------------------------------------------------------- */

/** Every navigable view. `App` maps these onto page components. */
export type TabKey =
  | 'dashboard'
  | 'appProxy'
  | 'proxies'
  | 'profiles'
  | 'rules'
  | 'connections'
  | 'logs'
  | 'tools'
  | 'settings';

export type ToastTone = 'info' | 'success' | 'warning' | 'error';

export interface ToastMessage {
  id: number;
  /** i18n key; translated by the layout. */
  key?: string;
  /** Values for `{placeholder}` interpolation in `key`. */
  vars?: Record<string, string | number>;
  /** Raw text, used when there is no key (backend error strings). */
  text?: string;
  tone: ToastTone;
}

export interface TrafficState {
  /** Bytes per second. */
  up: number;
  down: number;
  /** Cumulative bytes. */
  upTotal: number;
  downTotal: number;
}

/** Cross-page change notification channel. */
export const CLASH_STATE_EVENT = 'clash-state-changed';

/**
 * Rust → UI tray heartbeat. The tray menu toggles the core, the proxy mode and
 * the system proxy without the window ever gaining focus, so the shell must
 * re-sync from these events exactly like it does for `CLASH_STATE_EVENT`.
 */
export const TRAY_STATE_EVENT = 'tray-state-changed';

/**
 * Payload the Rust tray emits with `TRAY_STATE_EVENT`.
 *
 * `ok === false` means the tray action failed and `message` carries the
 * user-facing reason; `ok` omitted (or true) with a `message` is a plain
 * informational notice (e.g. "已开启系统代理").
 */
export interface TrayStatePayload {
  /** Which tray menu item fired, e.g. "toggle-core" / "set-mode". */
  action?: string;
  /** `false` marks a failure; anything else is a success / notice. */
  ok?: boolean;
  /** Human-readable, already-localized text from the Rust side. */
  message?: string;
}


/** Rolling window length for the dashboard chart. */
export const MAX_TRAFFIC_SAMPLES = 40;

/** Traffic sampling interval in ms. */
const TRAFFIC_INTERVAL_MS = 1000;

/** Connections are noticeably heavier than a traffic sample — poll them slower. */
const CONNECTIONS_EVERY_TICKS = 3;

/** `/memory` walks the Go heap; keep it to a lazy cadence. */
const MEMORY_EVERY_TICKS = 6;

const EMPTY_TRAFFIC: TrafficState = { up: 0, down: 0, upTotal: 0, downTotal: 0 };

/** Placeholder until the controller reports its first `/memory` payload. */
const EMPTY_MEMORY: MemorySnapshot = { inuse: 0, oslimit: 0 };

/* ------------------------------------------------------------------------- *
 * Change notification
 * ------------------------------------------------------------------------- */

export interface StateChangedDetail {
  /** Who announced the change, e.g. "profiles-page". */
  source?: string;
  /** Optional hint: which slice changed. */
  scope?: 'core' | 'settings' | 'appProxy' | 'profiles' | 'all';
}

/**
 * Announce that backend state changed outside this store.
 *
 * ```ts
 * await tauriApi.activateProfile(id);
 * emitStateChanged({ source: 'profiles', scope: 'profiles' });
 * ```
 */
export function emitStateChanged(detail: StateChangedDetail = {}): void {
  if (typeof window === 'undefined') return;
  window.dispatchEvent(new CustomEvent<StateChangedDetail>(CLASH_STATE_EVENT, { detail }));
}

/* ------------------------------------------------------------------------- *
 * Store contract
 * ------------------------------------------------------------------------- */

interface AppStore {
  /* ---- navigation ---- */
  activeTab: TabKey;

  /* ---- backend mirrors ---- */
  coreStatus: CoreStatus | null;
  settings: AppSettings | null;
  appProxyConfig: AppProxyConfig | null;
  discoveredApps: DiscoveredApp[];
  profiles: ProfileItem[];
  proxyGroups: ProxyGroup[];

  /* ---- live traffic ---- */
  traffic: TrafficState;
  trafficHistory: TrafficPoint[];

  /* ---- live telemetry (memory / connections) ---- */
  /** Core Go-runtime memory, from `GET /memory`. */
  memory: MemorySnapshot;
  /** How many connections the core is holding right now. */
  activeConnectionCount: number;

  /* ---- ui flags ---- */
  initializing: boolean;
  initialized: boolean;
  loading: boolean;
  coreBusy: null | 'start' | 'stop' | 'restart';
  appsLoading: boolean;
  savingAppProxy: boolean;
  switchingMode: boolean;
  appsRunningOnly: boolean;
  toastMessage: ToastMessage | null;

  /* ---- actions: shell ---- */
  initialize: () => Promise<void>;
  dispose: () => void;
  setActiveTab: (tab: TabKey) => void;
  showToast: (toast: Omit<ToastMessage, 'id'>) => void;
  dismissToast: () => void;

  /* ---- actions: sync ---- */
  refreshCoreStatus: () => Promise<CoreStatus | null>;
  refreshSettings: () => Promise<AppSettings | null>;
  refreshAppProxyConfig: () => Promise<AppProxyConfig | null>;
  refreshDiscoveredApps: (runningOnly?: boolean) => Promise<DiscoveredApp[]>;
  refreshProfiles: () => Promise<ProfileItem[]>;
  refreshProxyGroups: () => Promise<ProxyGroup[]>;
  syncFromBackend: () => Promise<void>;

  /* ---- actions: core & settings ---- */
  startCore: () => Promise<void>;
  stopCore: () => Promise<void>;
  restartCore: () => Promise<void>;
  changeProxyMode: (mode: ProxyMode) => Promise<void>;
  setSystemProxyEnabled: (enabled: boolean) => Promise<void>;
  setTunEnabled: (enabled: boolean) => Promise<void>;
  patchSettings: (patch: Partial<AppSettings>) => Promise<void>;
  setLanguage: (language: AppLanguage) => Promise<void>;
  cycleTheme: () => Promise<void>;

  /* ---- actions: per-app proxy (flagship) ---- */
  saveAppProxyConfig: (config: AppProxyConfig) => Promise<boolean>;
  setAppRuleEnabled: (ruleId: string, enabled: boolean) => Promise<void>;
  removeAppRule: (ruleId: string) => Promise<void>;

  /* ---- actions: traffic ---- */
  pushTrafficSnapshot: (snapshot: TrafficSnapshot) => void;
  resetTraffic: () => void;

  /* ---- actions: telemetry ---- */
  /** Pull memory + active connection count once (also runs inside the poller). */
  refreshTelemetry: () => Promise<void>;
}

/* ------------------------------------------------------------------------- *
 * Module-scoped machinery (polling + listener lifecycle)
 * ------------------------------------------------------------------------- */

let toastSeq = 0;
let trafficTimer: ReturnType<typeof setInterval> | null = null;
let trafficInFlight = false;
let telemetryTick = 0;
let listenerAttached = false;
let trayListenerAttached = false;
let trayUnlisten: (() => void) | null = null;
let initPromise: Promise<void> | null = null;
/**
 * One-shot guard: the "TUN degraded to system-proxy fallback" notice is shown
 * at most once per session, so repeated boot/recovery events stay quiet.
 */
let degradedToastShown = false;

const isBrowser = typeof window !== 'undefined';

function startTrafficPolling(): void {
  if (!isBrowser || trafficTimer !== null) return;

  const tick = async () => {
    if (trafficInFlight) return;
    trafficInFlight = true;
    telemetryTick += 1;
    try {
      const snapshot = await api.mihomoGetTrafficSnapshot();
      useAppStore.getState().pushTrafficSnapshot(snapshot);
    } catch {
      // A controller hiccup must not spam the UI; the next tick retries.
    } finally {
      trafficInFlight = false;
    }

    // Telemetry rides the same 1 Hz heartbeat at a lower cadence, so the
    // dashboard strip stays live without hammering the controller.
    void pollTelemetry(telemetryTick % CONNECTIONS_EVERY_TICKS === 0, telemetryTick % MEMORY_EVERY_TICKS === 0);
  };

  trafficTimer = setInterval(() => void tick(), TRAFFIC_INTERVAL_MS);
  void tick();
}

/**
 * Refresh the memory / connection counters.
 * Each half is optional so the traffic poller can stagger them.
 */
async function pollTelemetry(withConnections: boolean, withMemory: boolean): Promise<void> {
  const jobs: Array<Promise<void>> = [];

  if (withConnections) {
    jobs.push(
      api
        .mihomoGetConnections()
        .then((payload) => {
          const count = Array.isArray(payload?.connections) ? payload.connections.length : 0;
          useAppStore.setState({ activeConnectionCount: count });
        })
        .catch(() => {
          /* keep the previous reading on a single failed poll */
        }),
    );
  }

  if (withMemory) {
    jobs.push(
      api
        .mihomoGetMemory()
        .then((snapshot) => {
          useAppStore.setState({ memory: snapshot });
        })
        .catch(() => {
          /* keep the previous reading on a single failed poll */
        }),
    );
  }

  await Promise.all(jobs);
}
function stopTrafficPolling(): void {
  if (trafficTimer !== null) {
    clearInterval(trafficTimer);
    trafficTimer = null;
  }
}

function detachStateListener(): void {
  if (!isBrowser || !listenerAttached) return;
  window.removeEventListener(CLASH_STATE_EVENT, handleStateChanged);
  listenerAttached = false;
}

function handleStateChanged(): void {
  void useAppStore.getState().syncFromBackend();
}

/**
 * Surface the TUN fallback state as a one-time, non-intrusive warning.
 *
 * The boot pipeline keeps the core running on system proxy when TUN cannot be
 * brought up (missing administrator rights) and reports that through
 * `coreStatus.tunDegraded`. The persistent banner in ElevationBanner explains
 * how to fix it; this notice only makes sure the user notices on boot.
 */
function maybeNotifyTunDegraded(): void {
  if (degradedToastShown) return;
  const state = useAppStore.getState();
  if (state.coreStatus?.tunDegraded !== true) return;

  degradedToastShown = true;
  state.showToast({ key: 'elevate.degradedToast', tone: 'warning' });
}

/**
 * Dispatch one payload received on `TRAY_STATE_EVENT`.
 *
 * Besides tray menu actions, the backend boot pipeline and the core watchdog
 * emit lifecycle events on the same channel:
 *  - `boot`           — the auto-start boot sequence finished;
 *  - `core_recovered` — the watchdog restarted a crashed core;
 *  - `core_crashed`   — the watchdog saw the core exit unexpectedly.
 *
 * Those are state transitions rather than tray failures, so they get their
 * own refresh + toast handling and never fall through to the generic path.
 */
async function handleTrayStateEvent(payload: TrayStatePayload): Promise<void> {
  const state = useAppStore.getState();
  const action = payload.action;

  if (action === 'boot' || action === 'core_recovered') {
    // Refresh the core status first: refreshTelemetry checks `coreStatus.running`
    // and the proxy groups are only meaningful once the controller is up.
    await state.refreshCoreStatus();
    await Promise.allSettled([state.refreshProxyGroups(), state.refreshTelemetry()]);

    if (action === 'core_recovered') {
      state.showToast({ key: 'toast.coreRecovered', tone: 'success' });
    } else {
      // A failed boot carries its reason in `message`; a successful boot is
      // silent unless TUN could not start and the core fell back gracefully.
      if (payload.ok === false && payload.message) {
        state.showToast({ text: payload.message, tone: 'error' });
      }
      maybeNotifyTunDegraded();
    }
    return;
  }

  if (action === 'core_crashed') {
    state.showToast({
      key: 'toast.coreCrashed',
      vars: { message: payload.message ?? '' },
      tone: 'error',
    });
    await state.refreshCoreStatus();
    return;
  }

  // The tray drives the core, proxy mode and system proxy without focus ever
  // landing on the window, so it must also explain what happened: a failed
  // tray action was previously completely silent.
  if (payload.ok === false) {
    state.showToast({
      text:
        payload.message ??
        `托盘操作失败${payload.action ? `（${payload.action}）` : ''}`,
      tone: 'error',
    });
  } else if (payload.message) {
    state.showToast({ text: payload.message, tone: 'info' });
  }

  // Tray toggles change core / settings state out-of-band: re-sync fully.
  // syncFromBackend already re-reads core status, settings, the per-app
  // config, profiles and the proxy groups.
  void state.syncFromBackend();
  void state.refreshTelemetry();
}

/**
 * Subscribe to the Rust tray channel.
 *
 * The Tauri API module is imported lazily so a plain browser preview (`pnpm dev`
 * without `?mock`) never pulls in the IPC bridge, and the listener is only
 * registered when we really run inside a Tauri webview.
 */
async function attachTrayListener(): Promise<void> {
  if (!isBrowser || trayListenerAttached) return;
  if (!api.isTauriRuntime()) return;

  trayListenerAttached = true;
  try {
    const { listen } = await import('@tauri-apps/api/event');
    trayUnlisten = await listen(TRAY_STATE_EVENT, (event) => {
      const payload = (event?.payload ?? {}) as TrayStatePayload;
      void handleTrayStateEvent(payload);
    });
  } catch {
    // Older shells may not expose the event plugin; the app still works.
    trayListenerAttached = false;
    trayUnlisten = null;
  }
}

function detachTrayListener(): void {
  trayUnlisten?.();
  trayUnlisten = null;
  trayListenerAttached = false;
}

/* ------------------------------------------------------------------------- *
 * Store
 * ------------------------------------------------------------------------- */

export const useAppStore = create<AppStore>()((set, get) => ({
  activeTab: 'dashboard',

  coreStatus: null,
  settings: null,
  appProxyConfig: null,
  discoveredApps: [],
  profiles: [],
  proxyGroups: [],

  traffic: EMPTY_TRAFFIC,
  trafficHistory: [],

  memory: EMPTY_MEMORY,
  activeConnectionCount: 0,

  initializing: false,
  initialized: false,
  loading: false,
  coreBusy: null,
  appsLoading: false,
  savingAppProxy: false,
  switchingMode: false,
  appsRunningOnly: false,
  toastMessage: null,

  /* ------------------------------------------------------------------ shell */

  initialize: async () => {
    if (initPromise) return initPromise;

    initPromise = (async () => {
      set({ initializing: true, loading: true });

      if (isBrowser && !listenerAttached) {
        window.addEventListener(CLASH_STATE_EVENT, handleStateChanged);
        listenerAttached = true;
      }

      // Attach the Rust event listener BEFORE the first snapshot. The backend
      // boot pipeline may emit `boot` / `core_recovered` / `core_crashed` while
      // the requests below are still in flight; a listener registered after
      // them would miss those events for good. `attachTrayListener` never
      // rejects, so an older shell without the event plugin still boots.
      await attachTrayListener();

      await Promise.allSettled([
        get().refreshSettings(),
        get().refreshCoreStatus(),
        get().refreshAppProxyConfig(),
        get().refreshProfiles(),
        get().refreshProxyGroups(),
        get().refreshDiscoveredApps(false),
      ]);

      set({ initializing: false, loading: false, initialized: true });

      // Covers the case where the backend booted the core before this webview
      // existed: the `boot` event is gone, but the first status snapshot still
      // carries `tunDegraded`. The module-level guard keeps it to one toast.
      maybeNotifyTunDegraded();

      if (get().coreStatus?.running) {
        startTrafficPolling();
        void get().refreshTelemetry();
      }
    })();

    try {
      await initPromise;
    } finally {
      initPromise = null;
    }
  },

  dispose: () => {
    stopTrafficPolling();
    detachStateListener();
    detachTrayListener();
  },

  setActiveTab: (tab) => {
    if (get().activeTab === tab) return;
    set({ activeTab: tab });
    // Another page may have changed core/settings through `tauriApi` directly.
    void get().syncFromBackend();
  },

  showToast: (toast) => {
    toastSeq += 1;
    set({ toastMessage: { ...toast, id: toastSeq } });
  },

  dismissToast: () => set({ toastMessage: null }),

  /* ------------------------------------------------------------------- sync */

  refreshCoreStatus: async () => {
    try {
      const status = await api.getCoreStatus();
      set({ coreStatus: status });
      if (status.running) {
        startTrafficPolling();
      } else {
        stopTrafficPolling();
        set({
          traffic: { ...get().traffic, up: 0, down: 0 },
          memory: EMPTY_MEMORY,
          activeConnectionCount: 0,
        });
      }
      return status;
    } catch {
      return null;
    }
  },

  refreshSettings: async () => {
    try {
      const settings = await api.getSettings();
      set({ settings });
      return settings;
    } catch {
      return null;
    }
  },

  refreshAppProxyConfig: async () => {
    try {
      const config = await api.getAppProxyConfig();
      set({ appProxyConfig: config });
      return config;
    } catch {
      return null;
    }
  },

  refreshDiscoveredApps: async (runningOnly = get().appsRunningOnly) => {
    set({ appsLoading: true, appsRunningOnly: runningOnly });
    try {
      const apps = await api.listDiscoveredApps(runningOnly);
      set({ discoveredApps: apps });
      return apps;
    } catch {
      set({ discoveredApps: [] });
      return [];
    } finally {
      set({ appsLoading: false });
    }
  },

  refreshProfiles: async () => {
    try {
      const profiles = await api.listProfiles();
      set({ profiles });
      return profiles;
    } catch {
      return [];
    }
  },

  refreshProxyGroups: async () => {
    try {
      const payload = await api.mihomoGetProxies();
      const groups: ProxyGroup[] = [];
      for (const entry of Object.values(payload.proxies ?? {})) {
        // Groups are the only entries that expose a member list.
        if (Array.isArray((entry as ProxyGroup).all)) groups.push(entry as ProxyGroup);
      }
      groups.sort((a, b) => {
        if (a.name === 'PROXY') return -1;
        if (b.name === 'PROXY') return 1;
        return a.name.localeCompare(b.name);
      });
      set({ proxyGroups: groups });
      return groups;
    } catch {
      return [];
    }
  },

  syncFromBackend: async () => {
    set({ loading: true });
    try {
      await Promise.allSettled([
        get().refreshCoreStatus(),
        get().refreshSettings(),
        get().refreshAppProxyConfig(),
        get().refreshProfiles(),
        // The active profile decides which proxy groups the controller reports.
        // Without this, switching subscriptions left AppProxy/Proxies listing
        // the previous profile's groups (a stale "PROXY" instead of e.g.
        // "🚀 节点选择").
        get().refreshProxyGroups(),
      ]);
    } finally {
      set({ loading: false });
    }
  },

  /* ------------------------------------------------------- core & settings */

  startCore: async () => {
    if (get().coreBusy) return;
    set({ coreBusy: 'start' });
    try {
      const status = await api.startCore();
      set({ coreStatus: status });
      startTrafficPolling();
      get().showToast({ key: 'toast.coreStarted', tone: 'success' });
      void get().refreshProxyGroups();
    } catch (error) {
      get().showToast({ text: describeError(error), tone: 'error' });
      // Re-read the status so `coreStatus.lastError` lands immediately and the
      // persistent red banner in Dashboard / Settings explains the failure.
      api
        .getCoreStatus()
        .then((status) => set({ coreStatus: status }))
        .catch(() => {
          /* the banner keeps its previous message */
        });
    } finally {
      set({ coreBusy: null });
    }
  },

  stopCore: async () => {
    if (get().coreBusy) return;
    set({ coreBusy: 'stop' });
    try {
      const status = await api.stopCore();
      stopTrafficPolling();
      set({
        coreStatus: status,
        traffic: { ...get().traffic, up: 0, down: 0 },
        memory: EMPTY_MEMORY,
        activeConnectionCount: 0,
      });
      get().showToast({ key: 'toast.coreStopped', tone: 'info' });
    } catch (error) {
      get().showToast({ text: describeError(error), tone: 'error' });
    } finally {
      set({ coreBusy: null });
    }
  },

  restartCore: async () => {
    if (get().coreBusy) return;
    set({ coreBusy: 'restart' });
    try {
      const status = await api.restartCore();
      set({ coreStatus: status });
      startTrafficPolling();
      get().showToast({ key: 'toast.coreRestarted', tone: 'success' });
      // A restart reloads the active profile, so the group set may be new.
      void get().refreshProxyGroups();
    } catch (error) {
      get().showToast({ text: describeError(error), tone: 'error' });
      // Refresh immediately so the persistent banner shows this failure
      // instead of the previous, unrelated one.
      api
        .getCoreStatus()
        .then((status) => set({ coreStatus: status }))
        .catch(() => {
          /* keep the previous status on a failed re-read */
        });
    } finally {
      set({ coreBusy: null });
    }
  },

  changeProxyMode: async (mode) => {
    if (get().switchingMode) return;
    const previous = get().settings;
    set((state) => ({
      switchingMode: true,
      settings: state.settings ? { ...state.settings, proxyMode: mode } : state.settings,
    }));
    try {
      await api.setProxyMode(mode);
      get().showToast({ key: MODE_TOAST_KEYS[mode], tone: 'success' });
      emitStateChanged({ source: 'store', scope: 'settings' });
    } catch (error) {
      set({ settings: previous });
      get().showToast({ text: describeError(error), tone: 'error' });
    } finally {
      set({ switchingMode: false });
    }
  },

  setSystemProxyEnabled: async (enabled) => {
    const previous = get().settings;
    set((state) => ({
      settings: state.settings ? { ...state.settings, systemProxy: enabled } : state.settings,
    }));
    try {
      await api.setSystemProxy(enabled);
      get().showToast({
        key: enabled ? 'toast.systemProxyOn' : 'toast.systemProxyOff',
        tone: enabled ? 'success' : 'info',
      });
      emitStateChanged({ source: 'store', scope: 'settings' });
    } catch (error) {
      set({ settings: previous });
      get().showToast({ text: describeError(error), tone: 'error' });
    }
  },

  setTunEnabled: async (enabled) => {
    const previous = get().settings;
    if (!previous) return;
    const next: AppSettings = { ...previous, tunEnabled: enabled };
    set({ settings: next });
    try {
      const saved = await api.updateSettings(next);
      set({ settings: saved });
      get().showToast({
        key: enabled ? 'toast.tunOn' : 'toast.tunOff',
        tone: enabled ? 'success' : 'info',
      });
      emitStateChanged({ source: 'store', scope: 'settings' });
    } catch (error) {
      set({ settings: previous });
      get().showToast({ text: describeError(error), tone: 'error' });
    }
  },

  patchSettings: async (patch) => {
    const previous = get().settings;
    if (!previous) return;
    const next: AppSettings = { ...previous, ...patch };
    set({ settings: next });
    try {
      const saved = await api.updateSettings(next);
      set({ settings: saved });
      emitStateChanged({ source: 'store', scope: 'settings' });
    } catch (error) {
      set({ settings: previous });
      get().showToast({ text: describeError(error), tone: 'error' });
    }
  },

  setLanguage: async (language) => {
    if (get().settings?.language === language) return;
    await get().patchSettings({ language });
    get().showToast({ key: 'toast.languageChanged', tone: 'info' });
  },

  cycleTheme: async () => {
    const current = get().settings?.theme ?? 'system';
    const order: ThemeMode[] = ['system', 'light', 'dark'];
    const next = order[(order.indexOf(current) + 1) % order.length];
    await get().patchSettings({ theme: next });
    get().showToast({ key: THEME_TOAST_KEYS[next], tone: 'info' });
  },

  /* ------------------------------------------------- per-app proxy (flagship) */

  saveAppProxyConfig: async (config) => {
    set({ savingAppProxy: true });
    try {
      const saved = await api.saveAppProxyConfig(config);
      set({ appProxyConfig: saved });
      get().showToast({ key: 'toast.saved', tone: 'success' });
      emitStateChanged({ source: 'store', scope: 'appProxy' });
      return true;
    } catch (error) {
      get().showToast({ text: describeError(error), tone: 'error' });
      return false;
    } finally {
      set({ savingAppProxy: false });
    }
  },

  setAppRuleEnabled: async (ruleId, enabled) => {
    const config = get().appProxyConfig;
    if (!config) return;
    const next: AppProxyConfig = {
      ...config,
      rules: config.rules.map((rule) => (rule.id === ruleId ? { ...rule, enabled } : rule)),
    };
    // Optimistic: the switch must react instantly, the save confirms it.
    set({ appProxyConfig: next });
    try {
      const saved = await api.saveAppProxyConfig(next);
      set({ appProxyConfig: saved });
      get().showToast({ key: 'toast.appRuleUpdated', tone: 'success' });
      emitStateChanged({ source: 'store', scope: 'appProxy' });
    } catch (error) {
      set({ appProxyConfig: config });
      get().showToast({ text: describeError(error), tone: 'error' });
    }
  },

  removeAppRule: async (ruleId) => {
    const config = get().appProxyConfig;
    if (!config) return;
    const next: AppProxyConfig = {
      ...config,
      rules: config.rules.filter((rule) => rule.id !== ruleId),
    };
    set({ appProxyConfig: next });
    try {
      const saved = await api.saveAppProxyConfig(next);
      set({ appProxyConfig: saved });
      get().showToast({ key: 'toast.appRuleRemoved', tone: 'info' });
      emitStateChanged({ source: 'store', scope: 'appProxy' });
    } catch (error) {
      set({ appProxyConfig: config });
      get().showToast({ text: describeError(error), tone: 'error' });
    }
  },

  /* ---------------------------------------------------------------- traffic */

  pushTrafficSnapshot: (snapshot) => {
    const point: TrafficPoint = { time: Date.now(), up: snapshot.up, down: snapshot.down };
    set((state) => ({
      traffic: {
        up: snapshot.up,
        down: snapshot.down,
        upTotal: snapshot.upTotal,
        downTotal: snapshot.downTotal,
      },
      trafficHistory: [...state.trafficHistory, point].slice(-MAX_TRAFFIC_SAMPLES),
    }));
  },

  resetTraffic: () => set({ traffic: EMPTY_TRAFFIC, trafficHistory: [] }),

  /* -------------------------------------------------------------- telemetry */

  refreshTelemetry: async () => {
    if (!get().coreStatus?.running) {
      set({ memory: EMPTY_MEMORY, activeConnectionCount: 0 });
      return;
    }
    await pollTelemetry(true, true);
  },
}));

/* ------------------------------------------------------------------------- *
 * Helpers
 * ------------------------------------------------------------------------- */

const MODE_TOAST_KEYS: Record<ProxyMode, string> = {
  rule: 'toast.modeRule',
  global: 'toast.modeGlobal',
  direct: 'toast.modeDirect',
};

const THEME_TOAST_KEYS: Record<ThemeMode, string> = {
  light: 'toast.themeLight',
  dark: 'toast.themeDark',
  system: 'toast.themeSystem',
};

/** Normalise an unknown thrown value into a displayable string. */
function describeError(error: unknown): string {
  if (typeof error === 'string') return error;
  if (error instanceof Error) return error.message;
  return 'IPC error';
}

/* ------------------------------------------------------------------------- *
 * Selectors — narrow subscriptions keep re-renders cheap.
 * ------------------------------------------------------------------------- */

export const selectActiveProfile = (state: AppStore): ProfileItem | null =>
  state.profiles.find((profile) => profile.active) ?? null;

/** Rules that are enabled in the saved config. */
export const selectEnabledRules = (state: AppStore): AppProxyRule[] =>
  state.appProxyConfig?.rules.filter((rule) => rule.enabled) ?? [];

/** Count shown on the sidebar badge; 0 when the feature is off. */
export const selectActiveRuleCount = (state: AppStore): number => {
  const config = state.appProxyConfig;
  if (!config || !config.enabled) return 0;
  return config.rules.filter((rule) => rule.enabled).length;
};

/** True when per-app routing is genuinely in effect. */
export const selectAppProxyActive = (state: AppStore): boolean =>
  Boolean(
    state.appProxyConfig?.enabled &&
      state.settings?.proxyMode === 'rule' &&
      state.coreStatus?.running,
  );

/** Proxy-group candidate names for pickers (deduplicated, PROXY first). */
export const selectGroupNames = (state: AppStore): string[] => {
  const names = new Set<string>();
  for (const group of state.proxyGroups) names.add(group.name);
  names.add('PROXY');
  names.add('AUTO');
  names.add('DIRECT');
  names.add('REJECT');
  return [...names];
};

/** The proxy mode currently in effect, tolerant of a missing settings payload. */
export const selectProxyMode = (state: AppStore): ProxyMode => state.settings?.proxyMode ?? 'rule';

export const selectTheme = (state: AppStore): ThemeMode => state.settings?.theme ?? 'system';

export const selectLanguage = (state: AppStore): AppLanguage => state.settings?.language ?? 'zh';

export type { AppStore };
export default useAppStore;
