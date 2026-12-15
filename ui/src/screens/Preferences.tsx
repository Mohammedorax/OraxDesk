/** Preferences: sidebar-tabbed, every setting with a one-line description (PRD/11 §3.4). */
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { LanguageSwitch } from "../components/LanguageSwitch";
import {
  IconActivity, IconAgent, IconClipboard, IconEye, IconGear, IconKeyboard, IconLock,
  IconMonitor, IconMore, IconSearch, IconZap,
} from "../components/icons";
import { UnlockVaultPrompt } from "../components/UnlockVaultPrompt";
import { credentialBackendKey } from "../lib/credentials";
import { AgentSettings } from "../components/AgentConnect";
import { useSettings, type LocalCursor, type ThemeChoice } from "../state/SettingsContext";
import { quickConnectShortcutLabel, toolbarShortcutLabel } from "../lib/connectionShortcuts";
import { support, useSupport } from "../lib/support";
import { ProxyCheck } from "../components/ProxyCheck";
import { RegistryCheck } from "../components/RegistryCheck";
import { ALLOW_MULTIPLE_SESSIONS_KEY, inTauri, mustInvoke, safeInvoke } from "../lib/tauri";
import {
  PREF_CLIPBOARD_AUTO,
  PREF_CLIPBOARD_ON_FOCUS,
  PREF_CLIPBOARD_ON_PASTE,
  PREF_EDGE_PAN,
  PREF_FORWARD_INSERTED_TEXT,
  PREF_TYPE_LOCAL_PASTE,
  PREF_HIDE_AGENT_STATUS,
  PREF_HIDE_TOOLBAR,
  PREF_AUTO_HIDE_TOOLBAR,
  PREF_MATCH_LOCAL_LAYOUT,
  PREF_NATURAL_SCROLL,
  PREF_ZOOM_LOCKED,
  hasBoolPref,
  readBoolPref,
  readToolbarHidden,
  writeBoolPref,
} from "../lib/prefs";
import { defaultMatchLocalLayout, detectKeyboardLayout } from "../lib/keyboardLayout";
import { useAgentActivity } from "../state/AgentActivityContext";
import { planeStatusLine } from "../lib/agentActivity";
import { useT, useLang, type MessageKey } from "../lib/i18n";
import { Wordmark } from "../components/Wordmark";
import { readViewDefaults, writeViewDefaults, type ViewPrefs } from "../lib/viewPrefs";
import type { QualityPreset, ScalingMode } from "../lib/types";
import type { RdpResolution } from "../lib/rdp";
import { RDP_FIXED_SIZES } from "../lib/rdp";
import {
  decodeResolution,
  encodeResolution,
  RDP_DEFAULT_KEYS,
  setRdpDefault,
} from "../lib/rdpDefaults";
import { classNames, describeError } from "../lib/util";
import { radioMove } from "../lib/radioGroup";
import { Dialog, Select } from "../components/primitives";
import { useToasts } from "../state/ToastContext";
import { findPreferences } from "../lib/preferencesSearch";

const TABS = [
  "General", "Appearance", "Connections", "Network", "Session", "Input", "Clipboard", "Security", "Agents", "Other",
] as const;
type Tab = (typeof TABS)[number];
const TAB_ICONS = {
  General: IconGear, Appearance: IconEye, Connections: IconZap, Network: IconActivity,
  Session: IconMonitor, Input: IconKeyboard, Clipboard: IconClipboard, Security: IconLock,
  Agents: IconAgent, Other: IconMore,
} satisfies Record<Tab, typeof IconGear>;

/**
 * The name of each tab, in the app's language.
 *
 * The tab ids stay English because they are compared, never read: what a
 * person sees comes from the catalogue, so a tab is named in Arabic in an
 * Arabic app and in English in an English one.
 */
const TAB_LABELS: Record<Tab, MessageKey> = {
  General: "prefs.tabGeneral",
  Appearance: "prefs.tabAppearance",
  Connections: "prefs.tabConnections",
  Session: "prefs.tabSession",
  Input: "prefs.tabInput",
  Clipboard: "prefs.tabClipboard",
  Security: "prefs.tabSecurity",
  Network: "prefs.tabNetwork",
  Agents: "prefs.tabAgents",
  Other: "prefs.tabOther",
};

/**
 * Every tab, always.
 *
 * "Agents" used to disappear when the plane was off, and the way back in was a
 * sidebar row in the library. That meant the switch that turns the feature on
 * lived behind the feature itself, and the row put agent chrome on the screen
 * where a person looks at their machines. Settings is now the only home, so
 * the tab is always listed: a person who turned the plane off has to be able
 * to find the switch that turns it back on.
 */
function tabsFor(): readonly Tab[] {
  return TABS;
}

/**
 * localStorage-backed preference (until the backend settings store lands).
 *
 * Storage goes through `lib/prefs`, which is also what the code acting on
 * these preferences reads. Anything that writes a key here by hand is a
 * preference nothing can consult.
 */
function usePref(key: string, initial: boolean): [boolean, (v: boolean) => void] {
  const [v, setV] = useState<boolean>(() => readBoolPref(key, initial));
  const set = useCallback((next: boolean) => {
    setV(next);
    writeBoolPref(key, next);
  }, [key]);
  return [v, set];
}


/**
 * The starting point for a computer nothing has been adjusted on.
 *
 * These are not live settings: changing one here reaches the computers you
 * have never touched these options on, and leaves alone the ones you have,
 * because a choice made while looking at a particular desktop is about that
 * desktop. See `lib/viewPrefs`.
 */
function useViewDefaults(): [ViewPrefs, (patch: Partial<ViewPrefs>) => void] {
  const [value, setValue] = useState<ViewPrefs>(readViewDefaults);
  const set = useCallback((patch: Partial<ViewPrefs>) => {
    setValue(writeViewDefaults(patch));
  }, []);
  return [value, set];
}

const settingWork = new Map<string, Promise<void>>();

function queueSettingWork(key: string, work: () => Promise<void>) {
  const next = (settingWork.get(key) ?? Promise.resolve()).then(work, work);
  settingWork.set(key, next);
  const release = () => {
    if (settingWork.get(key) === next) settingWork.delete(key);
  };
  void next.then(release, release);
}

/** Serialize changes for each key, including when Preferences is reopened. */
function useAppSettingString(key: string, initial: string, onConfirmed?: (value: string) => void): [string, (next: string) => void] {
  const [value, setValue] = useState(initial);
  const confirmed = useRef(initial);
  const onConfirmedRef = useRef(onConfirmed);
  onConfirmedRef.current = onConfirmed;
  const revision = useRef(0);
  const { push } = useToasts();
  const t = useT();

  useEffect(() => {
    let alive = true;
    const started = revision.current;
    queueSettingWork(key, async () => {
      const saved = await safeInvoke<string | null>("get_app_setting", { key }, null);
      if (!alive || typeof saved !== "string") return;
      confirmed.current = saved;
      onConfirmedRef.current?.(saved);
      if (revision.current === started) setValue(saved);
    });
    return () => { alive = false; };
  }, [key]);

  function set(next: string) {
    const id = ++revision.current;
    setValue(next);
    if (!inTauri()) {
      onConfirmedRef.current?.(next);
      return;
    }
    queueSettingWork(key, async () => {
      if (revision.current !== id) return;
      try {
        await mustInvoke("set_app_setting", { key, value: next });
        confirmed.current = next;
        onConfirmedRef.current?.(next);
      } catch (error) {
        if (revision.current === id) {
          setValue(confirmed.current);
          push("danger", t("prefs.saveFailed", { reason: describeError(error) }));
        }
      }
    });
  }
  return [value, set];
}

function useAppSetting(key: string, initial: boolean, onConfirmed?: (value: boolean) => void): [boolean, (next: boolean) => void] {
  const [value, set] = useAppSettingString(key, initial ? "true" : "false", (raw) => onConfirmed?.(raw !== "false"));
  return [value !== "false", (next) => set(next ? "true" : "false")];
}

function useRdpResolutionDefault(): [RdpResolution, (next: RdpResolution) => void] {
  const [value, set] = useAppSettingString(RDP_DEFAULT_KEYS.resolution, "window-at-connect", (raw) => {
    const resolution = decodeResolution(raw);
    if (resolution) setRdpDefault("resolution", resolution);
  });
  return [decodeResolution(value) ?? { mode: "window-at-connect" }, (next) => set(encodeResolution(next))];
}

export function Preferences({
  onClose,
  onOpenAbout,
}: {
  onClose: () => void;
  /** Opens the About dialog. App.tsx owns it, and closes this window first: two modals at once would both answer one Escape. */
  onOpenAbout: () => void;
}): ReactNode {
  const [tab, setTab] = useState<Tab>("General");
  const [query, setQuery] = useState("");
  const [destination, setDestination] = useState<string | null>(null);
  const panel = useRef<HTMLDivElement>(null);
  const { settings, update } = useSettings();
  const [credBackend, setCredBackend] = useState<string | null>();
  const [vaultPrompt, setVaultPrompt] = useState(false);

  const [naturalScroll, setNaturalScroll] = usePref(PREF_NATURAL_SCROLL, true);
  const [matchLocalLayout, setMatchLocalLayout] = usePref(
    PREF_MATCH_LOCAL_LAYOUT,
    defaultMatchLocalLayout(),
  );
  // `getLayoutMap()` is asynchronous. Adopt its result only when the person has
  // never chosen for themselves, so a late detection cannot overwrite an
  // explicit answer. Adopting writes the key, which makes the choice stable.
  useEffect(() => {
    void detectKeyboardLayout().then(() => {
      if (!hasBoolPref(PREF_MATCH_LOCAL_LAYOUT)) {
        setMatchLocalLayout(defaultMatchLocalLayout());
      }
    });
  }, [setMatchLocalLayout]);
  // Store-backed (not localStorage): Rust reads these at connect time.
  const [losslessRefresh, setLosslessRefresh] = useAppSetting("lossless_refresh", true);
  const [deepNames, setDeepNames] = useAppSetting("probe_other_services", true);
  const [probeRdp, setProbeRdp] = useAppSetting("probe_rdp", true);
  // Defaults for NEW Remote Desktop hosts. They live in the Rust key-value
  // table rather than the webview so the connect path can read them later
  // without a round trip through JS.
  const [rdpResolution, setRdpResolution] = useRdpResolutionDefault();
  const [rdpAudio, setRdpAudio] = useAppSetting(RDP_DEFAULT_KEYS.audio, true, (on) =>
    setRdpDefault("audio", on ? "play-locally" : "leave-at-server"),
  );
  const [rdpClipboard, setRdpClipboard] = useAppSetting(RDP_DEFAULT_KEYS.clipboard, true, (on) =>
    setRdpDefault("clipboard", on),
  );
  const [multipleSessions, setMultipleSessions] = useAppSetting(ALLOW_MULTIPLE_SESSIONS_KEY, false);
  // The SOCKS5 proxy, read by the shell when a session opens. Fields exist
  // only while the switch is on: an unused proxy should not leave two empty
  // boxes on screen looking like something forgotten.
  const [proxyOn, setProxyOn] = useAppSetting("proxy_enabled", false);
  const [proxyHost, setProxyHost] = useAppSettingString("proxy_host", "");
  const [proxyPort, setProxyPort] = useAppSettingString("proxy_port", "1080");
  const [clipboardAuto, setClipboardAuto] = usePref(PREF_CLIPBOARD_AUTO, true);
  const [clipboardOnFocus, setClipboardOnFocus] = usePref(PREF_CLIPBOARD_ON_FOCUS, true);
  const [clipboardOnPaste, setClipboardOnPaste] = usePref(PREF_CLIPBOARD_ON_PASTE, true);
  const [forwardInsertedText, setForwardInsertedText] = usePref(PREF_FORWARD_INSERTED_TEXT, true);
  const [typeLocalPaste, setTypeLocalPaste] = usePref(PREF_TYPE_LOCAL_PASTE, true);
  // `readToolbarHidden` rather than the key's plain default: the switch has to
  // show what the session window will actually do, which for an install that
  // lost its toolbar to the old "hide it for good" behaviour is "shown".
  const [hideToolbar, setHideToolbar] = usePref(PREF_HIDE_TOOLBAR, readToolbarHidden());
  const [autoHideToolbar, setAutoHideToolbar] = usePref(PREF_AUTO_HIDE_TOOLBAR, true);
  const [zoomLocked, setZoomLocked] = usePref(PREF_ZOOM_LOCKED, false);
  const [edgePan, setEdgePan] = usePref(PREF_EDGE_PAN, true);
  const [hideAgentStatus, setHideAgentStatus] = usePref(PREF_HIDE_AGENT_STATUS, false);
  const [viewDefaults, setViewDefaults] = useViewDefaults();
  // The plane, read for two things only: whether the Agents tab exists at all,
  // and the live line the toggle below is about.
  const { plane } = useAgentActivity();
  const t = useT();
  const tabs = tabsFor();
  const receiving = useSupport()?.unattended;
  const windowsStartup = inTauri() && /Windows/i.test(navigator.userAgent) &&
    receiving?.autostartAvailable !== false;
  const results = query.trim() ? findPreferences(query, t, windowsStartup) : [];

  useEffect(() => {
    const section = panel.current;
    if (!section || query.trim()) return;
    section.scrollTop = 0;
    if (!destination) return;
    const row = Array.from(section.querySelectorAll<HTMLElement>("[data-pref-label]"))
      .find((element) => element.dataset.prefLabel === destination);
    const control = row?.querySelector<HTMLElement>('button[tabindex="0"]:not(:disabled)') ??
      row?.querySelector<HTMLElement>('input:not(:disabled), select:not(:disabled), button:not(:disabled)');
    (control && !control.matches(":disabled") ? control : section).focus();
    row?.scrollIntoView?.({ block: "nearest" });
  }, [destination, query, tab]);

  useEffect(() => {
    if (tab !== "Security") return;
    let active = true;
    setCredBackend(undefined);
    void safeInvoke<string | null>("credential_backend", undefined, null).then((backend) => {
      if (active) setCredBackend(backend);
    });
    return () => { active = false; };
  }, [tab]);

  function openResult(section: Tab, label: string) {
    setDestination(label);
    setTab(section);
    setQuery("");
  }

  return (
    <>
      {!vaultPrompt && (
      <Dialog title={t("prefs.title")} width={940} onClose={onClose} initialFocusSelector="#prefs-search"
        headerContent={(
          <label className="relative block w-full">
            <span className="sr-only">{t("prefs.search")}</span>
            <IconSearch size={16} className="pointer-events-none absolute start-2.5 top-1/2 -translate-y-1/2 text-tertiary" />
            <input id="prefs-search" type="search" className="field preferences-search" value={query}
              placeholder={t("prefs.search")}
              onChange={(event) => { setQuery(event.target.value); setDestination(null); }}
              onKeyDown={(event) => {
                if (event.key === "Enter" && results[0]) {
                  event.preventDefault();
                  openResult(results[0].tab, results[0].label);
                }
              }} />
          </label>
        )}>
        {query.trim() ? (
          <div className="settings-results space-y-2 overflow-y-auto">
            <p role="status" className="text-xs text-secondary">
              {results.length ? t("prefs.searchResults", { count: results.length }) : t("prefs.searchEmpty")}
            </p>
            {results.length > 0 && (
              <ul className="space-y-1">
                {results.map(({ tab: section, label }) => (
                  <li key={section + label}>
                    <button type="button" className="w-full rounded-md border border-subtle px-3 py-2 text-start hover:border-strong hover:bg-inset"
                      onClick={() => openResult(section, label)}>
                      <span className="block text-sm font-medium">{label}</span>
                      <span className="text-xs text-secondary">{t(TAB_LABELS[section])}</span>
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </div>
        ) : (
        <div className="settings-layout">
        <nav className="settings-nav" aria-label={t("prefs.sectionsAria")}>
          <div className="min-[480px]:hidden">
            <Select aria-label={t("prefs.sectionsAria")} value={tab} onChange={(event) => {
              const next = tabs.find((id) => id === event.target.value);
              if (next) { setTab(next); setDestination(null); }
            }}>
              {tabs.map((id) => <option key={id} value={id}>{t(TAB_LABELS[id])}</option>)}
            </Select>
          </div>
          <div className="settings-sections hidden gap-1 min-[480px]:flex">
          {tabs.map((id) => {
            const Icon = TAB_ICONS[id];
            return (
            <button
              key={id}
              type="button"
              aria-current={tab === id ? "true" : undefined}
              className={classNames(
                "flex items-center gap-2.5 rounded-md px-2.5 py-2 text-start text-sm",
                tab === id ? "bg-accent/10 font-semibold text-primary" : "text-secondary hover:bg-inset",
              )}
              onClick={() => { setTab(id); setDestination(null); }}
            >
              <Icon size={16} className="shrink-0" />
              {t(TAB_LABELS[id])}
            </button>
            );
          })}
          </div>
        </nav>
        <div ref={panel} tabIndex={-1} role="region" aria-label={t(TAB_LABELS[tab])}
          className="settings-panel min-w-0 space-y-3 overflow-y-auto outline-none">
            <h3 className="text-lg font-semibold">{t(TAB_LABELS[tab])}</h3>
            {tab === "General" ? (
              <>
                {/*
                  The brand and the About entry point, which used to lead the
                  library's top bar. The label is the same sentence the old
                  button carried, so nothing is reworded on the way in, and
                  the About dialog itself is opened by App.tsx, unchanged.
                */}
                <div data-pref-label={t("library.aboutAndHelp")} className="settings-about flex flex-wrap items-center gap-3 rounded-md border border-subtle p-3">
                  <img
                    src="/brand/icon-64.png"
                    alt=""
                    aria-hidden="true"
                    className="size-10 rounded-md"
                  />
                  <div className="min-w-0">
                    <p role="img" aria-label="OraxDesk" dir="ltr" className="text-xl font-medium text-primary">
                      <Wordmark />
                    </p>
                    <p className="text-xs text-tertiary">{t("brand.tagline")}</p>
                  </div>
                  <button
                    type="button"
                    className="btn-secondary ms-auto shrink-0"
                    onClick={onOpenAbout}
                  >
                    {t("library.aboutAndHelp")}
                  </button>
                </div>
                <dl className="settings-summary">
                  <div>
                    <dt>{t("prefs.theme")}</dt>
                    <dd>{t(settings.theme === "system" ? "prefs.themeSystem" : settings.theme === "light" ? "prefs.themeLight" : "prefs.themeDark")}</dd>
                  </div>
                  <div>
                    <dt>{t("library.viewMode")}</dt>
                    <dd>{t(settings.libraryView === "list" ? "library.listView" : "library.gridView")}</dd>
                  </div>
                  <div>
                    <dt>{t("prefs.quickConnectShortcut")}</dt>
                    <dd><kbd dir="ltr">{quickConnectShortcutLabel(settings.quickConnectShortcut)}</kbd></dd>
                  </div>
                </dl>
              </>
            ) : null}
            {tab === "Appearance" ? (
              <>
                <Choice<ThemeChoice>
                  label={t("prefs.theme")}
                  description={t("prefs.themeHint")}
                  value={settings.theme}
                  options={[["system", t("prefs.themeSystem")], ["light", t("prefs.themeLight")], ["dark", t("prefs.themeDark")]]}
                  onChange={(theme) => update({ theme })}
                />
                <LanguageSwitch />
                {inTauri() && <PersonalNumberSettings />}
              <label className="block text-sm text-primary">
                {t("prefs.deviceName")}
                <input dir="auto" maxLength={40} className="mt-1 block w-full rounded-md border border-subtle bg-raised px-3 py-2"
                  value={settings.deviceName ?? ""} onChange={(e) => update({ deviceName: e.currentTarget.value })} />
              </label>
                <Toggle
                  label={t("prefs.compactDensity")}
                  description={t("prefs.compactDensityHint")}
                  value={settings.compact}
                  onChange={(v) => update({ compact: v })}
                />
                <SectionHeading>{t("prefs.sessionImage")}</SectionHeading>
                <Choice
                  label={t("host.scaling")}
                  description={t("prefs.scalingHint")}
                  value={viewDefaults.scalingMode}
                  options={
                    [
                      ["aspect-fit", t("host.scalingAspectFit")],
                      ["fit", t("host.scalingFit")],
                      ["actual", t("host.scalingActual")],
                      ["remote-resize", t("host.scalingRemoteResize")],
                    ] as [ScalingMode, string][]
                  }
                  onChange={(scalingMode) => setViewDefaults({ scalingMode })}
                />
                <Choice
                  label={t("host.quality")}
                  description={t("prefs.qualityHint")}
                  value={viewDefaults.quality}
                  options={
                    [
                      ["auto", t("host.auto")],
                      ["high", t("prefs.qualityHigh")],
                      ["medium", t("prefs.qualityMedium")],
                      ["low", t("prefs.qualityLow")],
                      ["bw", t("host.qualityBw")],
                    ] as [QualityPreset, string][]
                  }
                  onChange={(quality) => setViewDefaults({ quality })}
                />
                {viewDefaults.quality === "bw" ? (
                  <Choice
                    label={t("session.grayLevels")}
                    description={t("prefs.grayLevelsHint")}
                    value={String(viewDefaults.bwLevels)}
                    options={[
                      ["256", "256"],
                      ["16", "16"],
                      ["8", "8"],
                      ["4", "4"],
                      ["2", "2"],
                      ["1", t("session.oneBit")],
                    ]}
                    onChange={(v) => setViewDefaults({ bwLevels: Number(v) })}
                  />
                ) : null}
                <Toggle
                  label={t("prefs.sharpenOnStop")}
                  description={t("prefs.sharpenOnStopHint")}
                  value={losslessRefresh}
                  onChange={setLosslessRefresh}
                />
              </>
            ) : null}
            {tab === "Connections" ? (
              <>
                <Toggle
                  label={t("prefs.tabsInOneWindow")}
                  description={t("prefs.tabsInOneWindowHint")}
                  value={settings.windowMode === "tabs"}
                  onChange={(v) => update({ windowMode: v ? "tabs" : "windows" })}
                />
                <Toggle
                  label={
                    settings.windowMode === "tabs"
                      ? t("prefs.multipleTabs")
                      : t("prefs.multipleWindows")
                  }
                  description={
                    settings.windowMode === "tabs"
                      ? t("prefs.multipleTabsHint")
                      : t("prefs.multipleWindowsHint")
                  }
                  value={multipleSessions}
                  onChange={setMultipleSessions}
                />
                {/*
                  Defaults for new Remote Desktop hosts, not a switch that
                  reaches into existing ones. There is deliberately nothing
                  here about network level authentication or legacy TLS: those
                  are per host, off by default, and a global switch would let
                  one bad server quietly lower the bar for every other one.
                */}
                <SectionHeading>{t("prefs.rdpDefaults")}</SectionHeading>
                <label data-pref-label={t("prefs.resolutionForNew")} className="preference-row block">
                  <span className="text-sm font-medium text-primary">{t("prefs.resolutionForNew")}</span>
                  <span className="mt-0.5 block text-xs text-tertiary">
                    {t("prefs.resolutionForNewHint")}
                  </span>
                  <Select
                    className="mt-1.5"
                    value={encodeResolution(rdpResolution)}
                    onChange={(e) => {
                      const next = decodeResolution(e.target.value);
                      if (next) setRdpResolution(next);
                    }}
                  >
                    <option value="window-at-connect">{t("host.resolutionAtConnect")}</option>
                    <option value="follow-window">{t("host.resolutionFollow")}</option>
                    {RDP_FIXED_SIZES.map(([w, h]) => (
                      <option key={`${w}x${h}`} value={`${w}x${h}`}>
                        {w} x {h}
                      </option>
                    ))}
                  </Select>
                </label>
                <Toggle
                  label={t("prefs.playRemoteSound")}
                  description={t("prefs.playRemoteSoundHint")}
                  value={rdpAudio}
                  onChange={setRdpAudio}
                />
                <Toggle
                  label={t("prefs.shareClipboardRdp")}
                  description={t("prefs.shareClipboardRdpHint")}
                  value={rdpClipboard}
                  onChange={setRdpClipboard}
                />
              </>
            ) : null}
            {tab === "Session" ? (
              <>
                <Toggle
                  label={t("prefs.hideToolbar")}
                  description={t("prefs.hideToolbarHint")}
                  value={hideToolbar}
                  onChange={setHideToolbar}
                />
                <Toggle
                  label={t("prefs.autoHideToolbar")}
                  description={t("prefs.autoHideToolbarHint")}
                  value={autoHideToolbar}
                  onChange={setAutoHideToolbar}
                />
                <Toggle
                  label={t("session.lockZoom")}
                  description={t("prefs.zoomLockedHint")}
                  value={zoomLocked}
                  onChange={setZoomLocked}
                />
                <Toggle
                  label={t("session.panByEdges")}
                  description={t("prefs.edgePanHint")}
                  value={edgePan}
                  onChange={setEdgePan}
                />

                <div className="border-t border-subtle pt-5">
                  <p className="text-sm font-medium text-primary">{t("prefs.newDefaults")}</p>
                  <p className="mt-0.5 text-xs text-tertiary">
                    {t("prefs.newDefaultsHint")}
                  </p>
                </div>

                <Toggle
                  label={t("prefs.viewOnly")}
                  description={t("prefs.viewOnlyHint")}
                  value={viewDefaults.viewOnly}
                  onChange={(viewOnly) => setViewDefaults({ viewOnly })}
                />
                <Toggle
                  label={t("session.alwaysFresh")}
                  description={t("session.alwaysFreshHint")}
                  value={viewDefaults.alwaysRefresh}
                  onChange={(alwaysRefresh) => setViewDefaults({ alwaysRefresh })}
                />
                <Toggle
                  label={t("session.passShortcuts")}
                  description={t("prefs.passShortcutsHint")}
                  value={viewDefaults.passthrough}
                  onChange={(passthrough) => setViewDefaults({ passthrough })}
                />
              </>
            ) : null}
            {tab === "Input" ? (
              <>
                <Choice
                  label={t("prefs.quickConnectShortcut")}
                  value={settings.quickConnectShortcut}
                  options={[["t", quickConnectShortcutLabel("t")], ["shift-j", quickConnectShortcutLabel("shift-j")]]}
                  onChange={(quickConnectShortcut) => update({ quickConnectShortcut })}
                />
                <Choice
                  label={t("prefs.sessionToolbarShortcut")}
                  value={settings.sessionToolbarShortcut}
                  options={[["shift-m", toolbarShortcutLabel("shift-m")], ["shift-b", toolbarShortcutLabel("shift-b")]]}
                  onChange={(sessionToolbarShortcut) => update({ sessionToolbarShortcut })}
                />
                <Toggle
                  label={t("prefs.matchScroll")}
                  description={t("prefs.matchScrollHint")}
                  value={naturalScroll}
                  onChange={setNaturalScroll}
                />
                <Toggle
                  label={t("prefs.matchKeyboard")}
                  description={t("prefs.matchKeyboardHint")}
                  value={matchLocalLayout}
                  onChange={setMatchLocalLayout}
                />
                <Toggle
                  label={t("prefs.typeDictation")}
                  description={t("prefs.typeDictationHint")}
                  value={forwardInsertedText}
                  onChange={setForwardInsertedText}
                />
                <Toggle
                  label={t("prefs.typeLocalPaste")}
                  description={t("prefs.typeLocalPasteHint")}
                  value={typeLocalPaste}
                  onChange={setTypeLocalPaste}
                />
                <Toggle
                  label={t("session.showRemotePointer")}
                  description={t("prefs.showRemotePointerHint")}
                  value={settings.showRemoteCursor}
                  onChange={(v) => update({ showRemoteCursor: v })}
                />
                <Choice
                  label={t("session.myPointer")}
                  description={t("prefs.pointerHint")}
                  value={settings.localCursor}
                  options={
                    [
                      ["standard", t("session.cursorStandard")],
                      ["dot", t("session.cursorDot")],
                      ["off", t("session.cursorHidden")],
                    ] as [LocalCursor, string][]
                  }
                  onChange={(localCursor) => update({ localCursor })}
                />
              </>
            ) : null}
            {tab === "Clipboard" ? (
              <>
                <Toggle
                  label={t("prefs.clipboardSync")}
                  description={t("prefs.clipboardSyncHint")}
                  value={clipboardAuto}
                  onChange={setClipboardAuto}
                />
                <Toggle
                  label={t("prefs.clipboardOnFocus")}
                  description={t("prefs.clipboardOnFocusHint")}
                  value={clipboardOnFocus}
                  onChange={setClipboardOnFocus}
                  disabled={!clipboardAuto}
                />
                <Toggle
                  label={t("prefs.clipboardOnPaste")}
                  description={t("prefs.clipboardOnPasteHint")}
                  value={clipboardOnPaste}
                  onChange={setClipboardOnPaste}
                  disabled={!clipboardAuto}
                />
              </>
            ) : null}
            {tab === "Security" ? (
              <>
                <div data-pref-label={t("prefs.credentialStorage")}>
                  <p className="text-sm font-medium text-primary">{t("prefs.credentialStorage")}</p>
                  <p role="status" className="mt-1 text-xs text-secondary">
                    {!inTauri() ? t("prefs.credentialsDesktop")
                      : credBackend === undefined ? t("prefs.credentialsChecking")
                        : credBackend ? t(credentialBackendKey(credBackend))
                          : t("prefs.backendUnknown")}
                  </p>
                  {/*
                    A locked vault is not a state to describe and leave: every
                    password save fails until somebody opens it, and the error
                    the save throws points at this door without naming it.
                  */}
                  {credBackend === "Locked" ? (
                    <div className="mt-2 flex items-center gap-2">
                      <button
                        type="button"
                        className="btn-secondary"
                        onClick={() => setVaultPrompt(true)}
                      >
                        {t("vault.unlockAction")}
                      </button>
                    </div>
                  ) : null}
                </div>
              </>
            ) : null}
            {tab === "Network" ? (
              <>
                <Toggle
                  label={t("prefs.deepNames")}
                  description={t("prefs.deepNamesHint")}
                  value={deepNames}
                  onChange={setDeepNames}
                />
                <Toggle
                  label={t("prefs.probeRdp")}
                  description={t("prefs.probeRdpHint")}
                  value={probeRdp}
                  onChange={setProbeRdp}
                />
                {/*
                  The proxy lives here, in Network, and its fields appear only
                  when it is switched on — the reason is the same one the
                  Agents tab learned: a setting nobody uses should not add
                  chrome to the place a person looks at their network.
                */}
                <div className="border-t border-subtle pt-5">
                  <Toggle
                    label={t("prefs.socks5")}
                    description={t("prefs.socks5Hint")}
                    value={proxyOn}
                    onChange={setProxyOn}
                  />
                  {proxyOn && (
                    <ProxyCheck host={proxyHost} port={proxyPort} setHost={setProxyHost} setPort={setProxyPort} />
                  )}
                </div>
                <RegistryCheck />
              </>
            ) : null}
            {/*
              The whole agent section, not a summary of it: the plane switch,
              what the agents are allowed to run, and which machines they may
              open. It used to be a modal opened from the library sidebar,
              which put the switch behind the feature and the chrome in front
              of the machines; this tab is now the only way in, in both states.
            */}
            {tab === "Other" && (
              <>
                {windowsStartup && <WindowsStartup enabled={receiving?.autostart} />}
                <Toggle
                  label={t("prefs.showRunbooks")}
                  description={t("prefs.showRunbooksHint")}
                  value={settings.showRunbooks}
                  onChange={(showRunbooks) => update({ showRunbooks })}
                />
                <Toggle
                  label={t("prefs.showSessionMenu")}
                  description={t("prefs.showSessionMenuHint")}
                  value={settings.showSessionMenu}
                  onChange={(showSessionMenu) => update({ showSessionMenu })}
                />
              </>
            )}
            {tab === "Agents" ? (
              <>
                <AgentSettings />

                <div className="border-t border-subtle pt-5">
                  <Toggle
                    label={t("prefs.hideAgentCounts")}
                    description={t("prefs.hideAgentCountsHint")}
                    value={hideAgentStatus}
                    onChange={setHideAgentStatus}
                  />
                </div>
                <div className="border-t border-subtle pt-5">
                  <p className="text-sm font-medium text-primary">{t("prefs.rightNow")}</p>
                  {/*
                    The same sentence the strip draws, from the same function.
                    A person deciding whether to hide something should be able
                    to see what they are hiding.
                  */}
                  <p className="mono mt-0.5 text-xs text-secondary">{planeStatusLine(plane, t)}</p>
                  <p className="mt-1.5 text-xs text-tertiary">
                    {t("prefs.rightNowHint")}
                  </p>
                </div>
              </>
            ) : null}
        </div>
        </div>
        )}
      </Dialog>
      )}
      {vaultPrompt ? (
        <UnlockVaultPrompt
          onDone={() => {
            setVaultPrompt(false);
            setCredBackend(undefined);
            void safeInvoke<string | null>("credential_backend", undefined, null).then(
              setCredBackend,
            );
          }}
          onCancel={() => setVaultPrompt(false)}
        />
      ) : null}
    </>
  );
}

/**
 * One of several, laid out like the theme picker.
 *
 * Buttons rather than a `<select>`: the lists here are short and the whole
 * point of a defaults page is being able to see what the choices are without
 * opening anything.
 */
function Choice<T extends string>({
  label,
  description,
  value,
  options,
  onChange,
}: {
  label: string;
  description?: string;
  value: T;
  options: [T, string][];
  onChange: (value: T) => void;
}): ReactNode {
  const lang = useLang();
  const refs = useRef<Array<HTMLButtonElement | null>>([]);
  return (
    <div data-pref-label={label} className="preference-row">
      <p className="text-sm font-medium text-primary">{label}</p>
      {description && <p className="text-xs text-tertiary">{description}</p>}
      <div className="mt-2 flex flex-wrap gap-2" role="radiogroup" aria-label={label}>
        {options.map(([key, text], i) => (
          <button
            key={key}
            ref={(el) => {
              refs.current[i] = el;
            }}
            type="button"
            role="radio"
            aria-checked={value === key}
            tabIndex={value === key ? 0 : -1}
            className="preference-option"
            onClick={() => onChange(key)}
            onKeyDown={(e) => {
              const next = radioMove(e.key, i, options.length, lang === "ar" ? "rtl" : "ltr");
              if (next === null) return;
              e.preventDefault();
              onChange(options[next][0]);
              refs.current[next]?.focus();
            }}
          >
            {text}
          </button>
        ))}
      </div>
    </div>
  );
}

/** A quiet divider heading for a group of related toggles. */
function SectionHeading({ children }: { children: ReactNode }): ReactNode {
  return (
    <p data-pref-label={typeof children === "string" ? children : undefined}
      className="border-t border-subtle pt-4 text-sm font-semibold text-secondary">
      {children}
    </p>
  );
}

function WindowsStartup({ enabled }: { enabled?: boolean }) {
  const t = useT();
  const [pending, setPending] = useState(false);
  const [failed, setFailed] = useState(false);

  async function change(enabled: boolean) {
    setPending(true);
    setFailed(false);
    try {
      await support.setAutostart(enabled);
    } catch {
      setFailed(true);
    } finally {
      setPending(false);
    }
  }

  return (
    <div>
      <Toggle
        label={t("prefs.windowsStartup")}
        description={t("prefs.windowsStartupHint")}
        value={enabled ?? false}
        disabled={enabled === undefined || pending}
        onChange={(enabled) => void change(enabled)}
      />
      {failed && <p role="alert" className="mt-2 text-xs text-secondary">{t("prefs.windowsStartupError")}</p>}
    </div>
  );
}

function Toggle({
  label,
  description,
  value,
  onChange,
  disabled = false,
}: {
  label: string;
  description: string;
  value: boolean;
  onChange: (v: boolean) => void;
  disabled?: boolean;
}): ReactNode {
  return (
    <label data-pref-label={label} className="preference-row flex items-center justify-between gap-3">
      <span className="min-w-0">
        <span className="block text-sm font-medium text-primary">{label}</span>
        <span className="block text-xs text-tertiary">{description}</span>
      </span>
      <button
        type="button"
        role="switch"
        aria-checked={value}
        aria-label={label}
        disabled={disabled}
        className={classNames(
          "relative h-6 w-10 shrink-0 rounded-pill border p-0 transition-colors motion-reduce:transition-none disabled:cursor-not-allowed disabled:opacity-50",
          value ? "border-accent bg-accent" : "border-strong bg-inset",
        )}
        onClick={() => onChange(!value)}
      >
        <span
          className={classNames(
            "absolute top-1/2 size-[1.125rem] -translate-y-1/2 rounded-full shadow transition-[inset-inline-start] motion-reduce:transition-none",
            value ? "start-[1.125rem] bg-accent-fg" : "start-0.5 bg-secondary",
          )}
        />
      </button>
    </label>
  );
}

function PersonalNumberSettings() {
  const ar = useLang() === "ar";
  const [number, setNumber] = useState("");
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const lock = useRef(false);
  useEffect(() => {
    let active = true;
    void safeInvoke<{number: string} | null>("machine_identity", {}, null).then(value => {
      if (active && value) setNumber(value.number);
    });
    return () => { active = false; };
  }, []);
  async function change() {
    if (lock.current || !number) return;
    lock.current = true;
    setBusy(true);
    setMessage("");
    try {
      const next = await mustInvoke<string>("registry_change_number", { current: number });
      setNumber(next);
      window.dispatchEvent(new CustomEvent("oraxdesk:registry-number", { detail: next }));
      setMessage(ar ? "تم تغيير الرقم. شارك الرقم الجديد مع من تثق به." : "Number changed. Share the new number with trusted contacts.");
    } catch {
      setMessage(ar ? "تعذّر تأكيد تغيير الرقم. تحقّق من التسجيل والاتصال قبل المحاولة مجددًا." : "Could not confirm the change. Check registration and connectivity before retrying.");
    } finally {
      lock.current = false;
      setBusy(false);
      setConfirming(false);
    }
  }
  return <section className="rounded-lg border border-subtle p-3">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <span>{ar ? "رقم الجهاز الشخصي" : "Personal device number"}</span>
      <bdi dir="ltr" className="font-mono text-lg font-semibold">{number.match(/.{1,3}/g)?.join(" ") ?? "—"}</bdi>
      {!confirming && <button type="button" className="btn-secondary" disabled={!number}
        onClick={() => { setConfirming(true); setMessage(""); }}>{ar ? "تغيير الرقم" : "Change number"}</button>}
    </div>
    {confirming && <>
      <p className="my-2 text-sm">{ar ? "سيُخصّص لك رقم جديد ويتوقف الرقم القديم عن الوصول إلى جهازك. ستبقى الأجهزة المقترنة وصلاحياتها. هل تريد المتابعة؟" : "A new number will replace this one. Paired devices and their permissions stay unchanged. Continue?"}</p>
      <div className="flex flex-wrap gap-2">
        <button type="button" className="btn-secondary" disabled={busy} onClick={() => setConfirming(false)}>{ar ? "إلغاء" : "Cancel"}</button>
        <button type="button" className="btn-primary" disabled={busy} onClick={() => void change()}>{busy ? "…" : ar ? "تأكيد تغيير الرقم" : "Confirm number change"}</button>
      </div>
    </>}
    {message && <p className="mt-2 text-sm" role="status">{message}</p>}
  </section>;
}
