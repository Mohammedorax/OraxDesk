import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";

export type LocalCursor = "standard" | "dot" | "off";

export type ThemeChoice = "system" | "light" | "dark";
export type LibraryView = "grid" | "list";
/**
 * Where a session is shown.
 *
 * `windows`, the original behaviour: every session gets its own OS window
 * (`session-<id>`), so switching between machines means switching windows.
 * `tabs`: sessions are mounted inside the main window and switched between
 * with a tab strip, the way browser tabs work.
 *
 * `tabs` is the default. A connection manager's whole point is holding many
 * machines at once, and one window with a tab strip shows what is open in a
 * glance where a pile of overlapping OS windows does not. Anyone who prefers
 * the old behaviour flips it in Preferences, and
 * that choice persists; see {@link DEFAULTS}.
 */
export type WindowMode = "windows" | "tabs";

export interface Settings {
  theme: ThemeChoice;
  libraryView: LibraryView;
  compact: boolean;
  showNearby: boolean;
  discoverNearby: boolean;
  wakeBeforeConnect: boolean;
  showRunbooks: boolean;
  showSessionMenu: boolean;
  onboarded: boolean;
  /**
   * Draw the remote machine's own pointer.
   *
   * The remote cursor is composited client-side so it tracks your mouse even
   * when frames are slow. Some people find the two pointers distracting (or
   * the remote one is drawn badly by the server), so it can be turned off, * input is unaffected either way.
   */
  showRemoteCursor: boolean;
  /**
   * How the LOCAL pointer is drawn over a session.
   *
   * "standard" is the system arrow. "dot" is a small ring centred on the
   * hotspot: the arrow covers the pixels under its own tip, which is where
   * the remote pointer sits, so with both drawn they crowd each other. "off"
   * leaves only the remote pointer, which is the closest thing to sitting at
   * the remote machine.
   */
  localCursor: LocalCursor;
  /**
   * Separate windows per session, or tabs inside the main window. Defaults
   * to tabs.
   *
   * Only consulted when a session *starts*: flipping it does not move sessions
   * that are already running, because a live framebuffer lives in the WebGL
   * texture of whichever webview opened it and there is no way to hand that to
   * another one without reconnecting.
   */
  windowMode: WindowMode;
  quickConnectShortcut: "t" | "shift-j";
  sessionToolbarShortcut: "shift-m" | "shift-b";
  /**
   * Addresses reached through QuickConnect, most recent first.
   *
   * These live here rather than in the store's `history` table because that
   * table is keyed by host id, and the whole point of a quick connect is that
   * there is no host record. Kept to {@link MAX_QUICK_CONNECT_HISTORY} entries.
   */
  quickConnectHistory: string[];
}

export const MAX_QUICK_CONNECT_HISTORY = 8;

export const DEFAULTS: Settings = {
  theme: "system",
  libraryView: "grid",
  compact: false,
  showNearby: false,
  discoverNearby: false,
  wakeBeforeConnect: false,
  showRunbooks: false,
  showSessionMenu: false,
  onboarded: false,
  showRemoteCursor: true,
  localCursor: "standard",
  windowMode: "tabs",
  quickConnectShortcut: "t",
  sessionToolbarShortcut: "shift-m",
  quickConnectHistory: [],
};

const STORAGE_KEY = "deskvnc.settings.v1";

interface SettingsContextValue {
  settings: Settings;
  update: (patch: Partial<Settings>) => void;
}

const SettingsContext = createContext<SettingsContextValue | null>(null);

export function loadSettings(): Settings {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return DEFAULTS;
    const merged = { ...DEFAULTS, ...(JSON.parse(raw) as Partial<Settings>) };
    merged.discoverNearby = merged.discoverNearby === true;
    merged.wakeBeforeConnect = merged.wakeBeforeConnect === true;
    merged.showNearby = merged.showNearby === true;
    merged.showRunbooks = merged.showRunbooks === true;
    merged.showSessionMenu = merged.showSessionMenu === true;
    // localStorage is hand-editable, and a history that is not an array would
    // throw on every render of the QuickConnect bar rather than degrade.
    if (!Array.isArray(merged.quickConnectHistory)) merged.quickConnectHistory = [];
    // Same reasoning: an unknown mode would put the shell in a state with no
    // way to open anything at all.
    if (merged.windowMode !== "windows" && merged.windowMode !== "tabs") {
      merged.windowMode = DEFAULTS.windowMode;
    }
    if (merged.quickConnectShortcut !== "shift-j") merged.quickConnectShortcut = DEFAULTS.quickConnectShortcut;
    if (merged.sessionToolbarShortcut !== "shift-b") merged.sessionToolbarShortcut = DEFAULTS.sessionToolbarShortcut;
    // And an unknown theme sets a `data-theme` that matches no rule in the
    // stylesheet, so the window comes up with no colours at all.
    if (merged.theme !== "system" && merged.theme !== "light" && merged.theme !== "dark") {
      merged.theme = DEFAULTS.theme;
    }
    return merged;
  } catch {
    return DEFAULTS;
  }
}

export function SettingsProvider({ children }: { children: ReactNode }): ReactNode {
  const [settings, setSettings] = useState<Settings>(loadSettings);

  const update = useCallback((patch: Partial<Settings>) => {
    setSettings((prev) => ({ ...prev, ...patch }));
    // Write the patch against the CURRENT stored object, not this provider's
    // snapshot. Every window mounts its own SettingsProvider, and a stale
    // snapshot written back by one window silently reverted a setting another
    // window had just changed (theme, cursor, quick-connect history).
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify({ ...loadSettings(), ...patch }));
    } catch {
      /* storage unavailable: the setting lasts until the window closes */
    }
  }, []);

  // Other windows (and devtools) can change the stored object at any time.
  // Re-read on their changes rather than holding a copy that goes stale.
  useEffect(() => {
    const onStorage = (e: StorageEvent): void => {
      if (e.key === STORAGE_KEY || e.key === null) setSettings(loadSettings());
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);

  // Apply theme: Follow System removes the attribute so prefers-color-scheme rules.
  useEffect(() => {
    const root = document.documentElement;
    if (settings.theme === "system") root.removeAttribute("data-theme");
    else root.setAttribute("data-theme", settings.theme);
  }, [settings.theme]);

  const value = useMemo(() => ({ settings, update }), [settings, update]);
  return <SettingsContext.Provider value={value}>{children}</SettingsContext.Provider>;
}

export function useSettings(): SettingsContextValue {
  const ctx = useContext(SettingsContext);
  if (!ctx) throw new Error("useSettings outside SettingsProvider");
  return ctx;
}
