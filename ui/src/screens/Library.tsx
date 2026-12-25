import { markSupportDial } from "../lib/supportTiming";
/** The Library, home surface (PRD/03 §2, PRD/11 §3.1). */
import { registryErrorKind } from "../lib/help";
import { parseDeviceEntry } from "../lib/deviceEntry";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react";
import { useHosts } from "../state/HostsContext";
import { canonicalAddress } from "../lib/deviceEntry";
import { useDiscovery } from "../state/DiscoveryContext";
import { useSettings, MAX_QUICK_CONNECT_HISTORY } from "../state/SettingsContext";
import { useToasts } from "../state/ToastContext";
import type { DiscoveredHost, HostGroup, HostProfile, ProtocolKind } from "../lib/types";
import { serializeRdpSettings } from "../lib/rdp";
import { serializeSshSettings } from "../lib/ssh";
import { loadSshDefaults } from "../lib/sshDefaults";
import { cleanDisplayName, hostCredentialPayload } from "../lib/hostDraft";
import {
  hostMac,
  hostProtocol,
  protocolLabel,
  resolvedOsHint,
  serializeSshTunnel,
} from "../lib/types";
import {
  allowsMultipleSessions,
  inTauri,
  openSessionWindow,
  safeInvoke,
  safeListen,
  forgetCertificate,
  hasSavedPassword,
  setHasPassword,
  type OpenSessionOptions,
  type SessionWindowOutcome,
} from "../lib/tauri";
import { seedMockThumbnails, useMockData } from "../lib/mock";
import { SupportDashboard, DeviceFiltersBar, DeviceDetails, deviceNumber } from "../components/SupportDashboard";
import { SupportActivity } from "../components/SupportActivity";
import { Wordmark } from "../components/Wordmark";
import { useFavoriteOrder, useLibraryLabels, defaultFilters, type DeviceFilters, type DeviceStatus } from "../lib/supportLibrary";
import { writeClipboard } from "../lib/tauri";
import { useSupportActivity, useTileActivity } from "../state/SessionsContext";
import { useTabs } from "../state/TabsContext";
import { gridLayout } from "../lib/layout";
import {
  forgetGroupLayout,
  hasSavedLayout,
  restoreLayout,
  saveGroupLayout,
} from "../lib/groupLayout";
import { diagnoseStartFailure } from "../lib/diagnose";
import { classNames, describeError, formatBps, fuzzyMatch, modKeyLabel, timeAgo } from "../lib/util";
import { quickConnectShortcutLabel } from "../lib/connectionShortcuts";
import { libraryMatcher, mostRecentProfile } from "../lib/connectionLibrary";
import type { QuickMode } from "../lib/quickConnect";
import { radioMove } from "../lib/radioGroup";
import { useI18n, useLang, useT } from "../lib/i18n";
import { formatTarget } from "../lib/address";
import { Sidebar, type SidebarSelection } from "../components/Sidebar";
import { SidebarDeleteButton } from "../components/SidebarDeleteButton";
import { DeleteHostsDialog } from "../components/DeleteHostsDialog";
import { UnlockVaultPrompt } from "../components/UnlockVaultPrompt";
import { deleteSelection } from "../lib/hostDeletion";
import { useHostDragSelect, type DropTarget } from "../hooks/useHostDragSelect";
import { useLocalOffline } from "../hooks/useLocalOffline";
import {
  useMeasuredRowHeight,
  usePinnedFocus,
  useScrollWindow,
} from "../hooks/useVirtualRows";
import { gridColumns, rowsHeight, virtualWindow } from "../lib/virtualWindow";
import { HostTile, DiscoveredTile, addressLabel, osLabel, StatusDot } from "../components/HostTile";
import { CommandPalette, type PaletteAction } from "../components/CommandPalette";
import { HostDialog, draftFromHost, type HostDraft } from "../components/HostDialog";
import { loadRdpDefaults } from "../lib/rdpDefaults";
import { QuickConnect } from "../components/QuickConnect";
import { HelpCenter } from "../components/HelpCenter";
import { IPC_CONTRACT_VERSION, importRdpFiles, mustInvoke } from "../lib/tauri";
import { DeviceIdentityChip } from "../components/DeviceIdentityChip";
import { registry } from "../lib/support";
import { ContextMenu, Dialog, EmptyState, Select, TileSkeleton, type MenuItem } from "../components/primitives";
import {
  IconAlert,
  IconFile,
  IconGrid,
  IconList,
  IconPlus,
  IconMonitor,
  IconMore,
  IconStar,
  IconZap,
} from "../components/icons";
import { relaunch } from "@tauri-apps/plugin-process";
import {
  AGENT_OPEN_EVENT,
  type AgentOpenRequest,
  EDIT_HOST_EVENT,
  type EditHostRequest,
} from "../lib/editHost";

interface CtxMenuState {
  x: number;
  y: number;
  host: HostProfile;
}

/** Secondary click on a group in the sidebar. */
interface GroupMenuState {
  x: number;
  y: number;
  group: HostGroup;
}

/**
 * `.host-grid` uses `auto-fit`, so a two-host library would otherwise stretch
 * those two tiles across the whole window. Capping the grid's width at
 * "how wide N tiles are allowed to be" keeps tiles at a sane size while still
 * letting them fill the content area as soon as there are enough of them.
 */
const TILE_MAX_WIDTH = { normal: 440, compact: 320 };
const TILE_GAP = { normal: 16, compact: 12 };

/**
 * The minimum track width `.host-grid` declares.
 *
 * The browser owns the responsive layout, but a windowed grid has to know how
 * many columns exist in order to know how many ROWS exist. These are the same
 * two numbers as the `minmax(...)` in `styles/index.css`; they live here only
 * so the count can be derived from the measured container width. Changing one
 * without the other is the one way to make the spacers disagree with the grid,
 * which is why the pair is stated together and why the rendered grid pins its
 * track count (see `gridColumns`).
 */
const TILE_MIN_WIDTH = { normal: 250, compact: 190 };

/**
 * Extra rows kept mounted beyond each edge of the viewport.
 *
 * Two grid rows is roughly two tile heights of cover, enough that a flick of
 * the wheel lands on already-painted tiles rather than a blank strip. The table
 * row is short, so it gets a deeper margin: ten rows still costs less than a
 * screenful of subscriptions and makes a fast scroll look continuous.
 */
const GRID_OVERSCAN_ROWS = 2;
const LIST_OVERSCAN_ROWS = 10;

/**
 * A session id for the browser-dev mock, where there is no shell to mint one.
 * Unique per tab, or two mock sessions would collide on one tab.
 */
function devSessionId(): string {
  return `dev-${Math.random().toString(36).slice(2, 10)}`;
}

function gridCap(count: number, compact: boolean): CSSProperties | undefined {
  if (count <= 0) return undefined;
  const density = compact ? "compact" : "normal";
  return { maxWidth: count * TILE_MAX_WIDTH[density] + (count - 1) * TILE_GAP[density] };
}

export function Library({
  onOpenPreferences,
  onOpenAbout,
}: {
  onOpenPreferences: () => void;
  onOpenAbout: () => void;
}): ReactNode {
  const { hosts, groups, tags, loading, loadFailed, metadataFailed, saveHost, deleteHost, saveGroup, saveTag, setHostsGroup, addTagToHosts, removeTagFromHosts, wakeHost, toggleFavorite, refresh, reload, refreshThumbnail } = useHosts();
  const { discovered, startBrowse, startScan } = useDiscovery();
  const { settings, update } = useSettings();
  const {
    summaries, open: openTab, select: selectTab, selectSession, has: hasTab,
    activeId: activeTabId, openArranged, adopt, serializeActive,
  } = useTabs();
  /** Is the library the pane on screen, or is a session tab in front of it? */
  const inFront = activeTabId === null;
  const { push, dismiss } = useToasts();
  const { t, lang } = useI18n();
  function connectionError(error: unknown) {
    const { key, args } = diagnoseStartFailure(error);
    return t(key, args);
  }

  const [selection, setSelection] = useState<SidebarSelection>({ kind: "dashboard" });
  const localOffline = useLocalOffline();
  const l = useLibraryLabels();
  const [detailsId, setDetailsId] = useState<string | null>(null);
  const [forgetAsk, setForgetAsk] = useState<HostProfile | null>(null);
  const [filters, setFilters] = useState<DeviceFilters>(defaultFilters);
  const { live } = useSupportActivity();
  const statuses = useMemo(() => {
    const result = new Map<string, DeviceStatus>();
    for (const session of live) {
      if (session.profileId && result.get(session.profileId) !== "connected") {
        result.set(session.profileId, session.state === "connected" ? "connected" : "open");
      }
    }
    return result;
  }, [live]);
  const activityPage = selection.kind === "dashboard" || selection.kind === "active" || selection.kind === "history";
  const [search, setSearch] = useState("");
  const [retryingLibrary, setRetryingLibrary] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [hostDialog, setHostDialog] = useState<HostDraft | null>(null);
  const [vaultPrompt, setVaultPrompt] = useState<{ retry: () => Promise<void>; cancel: () => void } | null>(null);
  const [ipcMismatch, setIpcMismatch] = useState<{ webview: number; shell: number } | null>(null);

  async function retryLibrary(): Promise<void> {
    setRetryingLibrary(true);
    try {
      await reload();
    } finally {
      setRetryingLibrary(false);
    }
  }

  // Shell/webview version handshake (IPC_CONTRACT.md, "Mismatched builds"):
  // a stale webview against a new shell fails command by command with raw
  // "invalid args" strings. Refuse to run rather than letting every action fail.
  useEffect(() => {
    void safeInvoke<{ ipcContractVersion?: number } | null>("about_info", undefined, null).then(
      (info) => {
        const shell = info?.ipcContractVersion;
        if (typeof shell === "number" && shell !== IPC_CONTRACT_VERSION) {
          setIpcMismatch({ webview: IPC_CONTRACT_VERSION, shell });
        }
      },
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const [ctxMenu, setCtxMenu] = useState<CtxMenuState | null>(null);
  const [groupMenu, setGroupMenu] = useState<GroupMenuState | null>(null);
  const [namePrompt, setNamePrompt] = useState<"group" | "tag" | null>(null);
  /** The machines the sidebar's trash button is about to delete, if it asked. */
  const [deleteAsk, setDeleteAsk] = useState<HostProfile[] | null>(null);
  const quickConnectRef = useRef<HTMLInputElement>(null);
  const focusQuickMode = useRef<((mode: QuickMode, protocol?: ProtocolKind) => void) | null>(null);

  const focusQuickConnect = useCallback((): void => {
    focusQuickMode.current?.("connect");
  }, []);

  // ------------------------------------------------------------ connect

  const tabbed = settings.windowMode === "tabs";
  const pendingNumber = useRef<{ digits: string; request: AbortController } | null>(null);
  const [resolving, setResolving] = useState<string | null>(null);
  const cancelLookup = useCallback(() => {
    pendingNumber.current?.request.abort();
    pendingNumber.current = null;
    setResolving(null);
  }, []);
  useEffect(() => () => pendingNumber.current?.request.abort(), []);
  const opening = useRef(new Set<string>());
  const mountSessionTab = useCallback((outcome: SessionWindowOutcome, background = false) => {
    if (outcome.target !== "tab" || !outcome.params) return;
    openTab(outcome.sessionId, { ...outcome.params, sessionId: outcome.sessionId }, undefined, background);
  }, [openTab]);

  /**
   * Every connect gesture, in one place.
   *
   * The shell still decides everything that matters, we only act on what it
   * reports back. `reused` means an already-open session was brought forward
   * and nothing new was connected, so the history counter must not be bumped
   * either. `target` says where that session actually lives: a machine opened
   * in its own window before the preference was switched to tabs is still
   * found, and is still raised as a window rather than duplicated into a tab.
   */
  const dispatchSession = useCallback(
    async (
      options: OpenSessionOptions,
      label: string,
      onConnected?: () => void,
      propagateError = false,
    ): Promise<void> => {
      const background = options.background === true;
      let outcome: SessionWindowOutcome | null;
      try {
        outcome = await openSessionWindow({ ...options, asTab: tabbed });
      } catch (err) {
        if (propagateError) throw err;
        // The shell refused or failed to open the session. Say so: a connect
        // that fails silently is a button that does nothing, and the user has
        // no way to tell that from a machine that is simply not answering.
        push(
          "danger",
          t("library.connectFailed", { name: label, reason: connectionError(err) }),
        );
        return;
      }
      if (!outcome) return;
      // A tab the shell believes is still open, but which is not on the strip,
      // is a session on its way out: `disconnect_session` only ASKS the session
      // to stop, and the shell's liveness test for a tab is whether the library
      // window still exists, which it always does. Closing a tab and
      // reconnecting straight away would otherwise be answered with "already
      // open" and connect nothing at all. Ask once more, saying outright that a
      // new one is wanted.
      if (outcome.reused && outcome.target === "tab" && !hasTab(outcome.sessionId)) {
        try {
          outcome = await openSessionWindow({ ...options, asTab: tabbed, forceNew: true });
        } catch (err) {
          if (propagateError) throw err;
          push(
            "danger",
            t("library.connectFailed", { name: label, reason: connectionError(err) }),
          );
          return;
        }
        if (!outcome) return;
      }
      if (outcome.reused) {
        // A tab no longer means a session: it is a layout that may hold
        // several, so the session has to be looked up rather than assumed to
        // be the tab's own name. This also lands the keyboard on the right
        // pane, not merely the right tab.
        if (background) return;
        if (outcome.target === "tab") selectSession(outcome.sessionId);
        push("info", t("library.alreadyOpen", { name: label }));
        return;
      }
      mountSessionTab(outcome, background);
      onConnected?.();
    },
    [tabbed, selectSession, mountSessionTab, hasTab, push, t],
  );

  // The native window registry handles existing sessions. While a window is
  // still being created, also guard against repeated gestures in this view.
  const openSession = useCallback(async (
    options: OpenSessionOptions, label: string, onConnected?: () => void, propagateError = false,
  ) => {
    if (options.background || options.forceNew || propagateError || options.boundaryPassword !== undefined) {
      return dispatchSession(options, label, onConnected, propagateError);
    }
    const key = options.profileId ? "profile:" + options.profileId
      : JSON.stringify([options.protocol, options.address, options.port]);
    if (opening.current.has(key)) return;
    opening.current.add(key);
    // Avoid a flash for a reused tab while giving slow opens visible feedback.
    let notice: number | undefined;
    const timer = window.setTimeout(() => {
      notice = push("info", options.port
        ? t("library.connectingToPort", { address: label, port: options.port })
        : t("library.connectingTo", { address: label }));
    }, 120);
    try {
      await dispatchSession(options, label, onConnected, propagateError);
    } finally {
      window.clearTimeout(timer);
      if (notice !== undefined) dismiss(notice);
      opening.current.delete(key);
    }
  }, [dispatchSession, push, dismiss, t]);

  const connectHost = useCallback(
    (host: HostProfile, forceNew = false): void => {
      cancelLookup();
      const protocol = hostProtocol(host);
      if (inTauri()) {
        void openSession({ profileId: host.id, forceNew }, host.friendlyName, () => {
          void safeInvoke("touch_connected", { hostId: host.id }, null);
        });
        return;
      }
      // Browser dev: no shell to resolve anything, so mount the mock session
      // directly. `profileId` rides along exactly as the shell would set it,
      // so the mock session's thumbnail capture attaches to this host.
      if (tabbed) {
        const id = devSessionId();
        openTab(id, {
          sessionId: id,
          profileId: host.id,
          address: host.address,
          port: host.port,
          name: host.friendlyName,
          protocol,
        });
        return;
      }
      window.location.search =
        `?sessionId=dev&profileId=${encodeURIComponent(host.id)}` +
        `&name=${encodeURIComponent(host.friendlyName)}` +
        (protocol === "vnc" ? "" : `&protocol=${protocol}`);
    },
    [openSession, tabbed, openTab, cancelLookup],
  );

  const connectAdHoc = useCallback(
    (protocol: ProtocolKind, address: string, port: number, title?: string): void => {
      const label = title ?? address;
      if (inTauri()) {
        void openSession({ address, port, protocol, title }, label);
        return;
      }
      // Endpoint rides along exactly as the shell sets it: an ad-hoc session
      // is keyed by `discovered:<address>:<port>`, so without it the browser
      // dev session has nothing to attach its capture to.
      if (tabbed) {
        const id = devSessionId();
        openTab(id, {
          sessionId: id,
          profileId: null,
          address,
          port,
          name: label,
          protocol,
        });
        return;
      }
      window.location.search =
        `?sessionId=dev&address=${encodeURIComponent(address)}&port=${port}` +
        `&name=${encodeURIComponent(label)}` +
        (protocol === "vnc" ? "" : `&protocol=${protocol}`);
    },
    [openSession, tabbed, openTab],
  );

  // Resolve a nine-digit device number through the app's effective registry,
  // then connect to the returned Boundary endpoint.
  //
  // `connectAdHoc` is a dependency, not a captured variable. It used to be
  // declared AFTER this callback with an empty dependency list, which froze
  // the very first render's copy of it: the connection then used whatever the
  // window mode was when the library opened, for the rest of the session, so
  // switching between tabs and windows and then typing a number opened the
  // wrong kind of thing.
  const connectAdHocResolved = useCallback(
    (protocol: ProtocolKind, address: string, port: number): void => {
      const digits = /^\d{9}$/.test(address) ? address : null;
      if (
        (protocol === "vnc" || protocol === "boundary") &&
        digits !== null &&
        inTauri()
      ) {
        if (pendingNumber.current?.digits === digits) return;
        pendingNumber.current?.request.abort();
        const request = new AbortController();
        pendingNumber.current = { digits, request };
        const started = performance.now();
        setResolving(digits);
        // Parse the viewer while the fresh registry request is in flight.
        void import("./Session").catch(() => undefined);
        void (async () => {
          try {
            const record = await registry.lookupNumber("", digits, true);
            if (request.signal.aborted) return;
            markSupportDial(record.id, started);
            connectAdHoc("boundary", record.id, 0, digits);
          } catch (err) {
            if (request.signal.aborted) return;
            const kind = registryErrorKind(err);
            if (kind === "revoked") push("danger", t("support.numberRevoked"));
            else if (kind === "notFound") push("danger", t("library.numberNotRegistered", { number: digits }));
            else push("danger", t("library.numberLookupFailed", { number: digits, reason: describeError(err) }));
          } finally {
            if (!request.signal.aborted) cancelLookup();
          }
        })();
        return;
      }
      cancelLookup();
      connectAdHoc(protocol, address, port);
    },
    [connectAdHoc, push, t, cancelLookup],
  );

  /**
   * Open every machine in a group at once, side by side in one tab.
   *
   * A group that has been arranged before comes back exactly as it was left,
   * down to where the dividers sat. One that has not is laid out as an even
   * grid in whatever order the library is currently sorted, which the user can
   * then rearrange and save, so the arrangement is something a group acquires
   * rather than something it has to be given up front.
   *
   * The panes are created and shown FIRST, then filled as each connection
   * answers. Dialling half a dozen machines takes a moment and they will not
   * finish in any particular order, so the alternative is either a blank window
   * or a layout that shuffles itself as replies arrive.
   */
  const openGroupAsGrid = useCallback(
    (group: HostGroup): void => {
      const childIds = groups.filter((g) => g.parentId === group.id).map((g) => g.id);
      const inGroup = hosts.filter(
        (h) => h.groupId === group.id || (h.groupId !== null && childIds.includes(h.groupId)),
      );
      if (inGroup.length === 0) {
        push("info", t("library.groupEmpty", { group: group.name }));
        return;
      }

      const saved = restoreLayout(group.id);
      // A saved arrangement can name a host that has since been deleted, and
      // the library can have gained hosts since it was saved. Honour the
      // arrangement for what it still knows about, and say so if the two have
      // drifted, rather than silently opening the wrong set of machines.
      let places: Array<{ paneId: string; profileId: string }>;
      let tabId: string;
      if (saved) {
        const known = new Set(inGroup.map((h) => h.id));
        places = saved.places.filter((p) => known.has(p.profileId));
        ({ tabId } = openArranged(saved.root));
        const missing = saved.places.length - places.length;
        const added = inGroup.length - places.length;
        if (missing > 0 || added > 0) {
          push("info", t("library.groupLayoutChanged", { group: group.name }));
        }
      } else {
        const { tabId: id, paneIds } = openArranged(gridLayout(inGroup.length));
        tabId = id;
        places = inGroup.map((h, i) => ({ paneId: paneIds[i], profileId: h.id }));
      }

      for (const { paneId, profileId } of places) {
        const host = inGroup.find((h) => h.id === profileId);
        if (!host) continue;
        if (!inTauri()) {
          const id = devSessionId();
          openTab(
            id,
            {
              sessionId: id,
              profileId: host.id,
              address: host.address,
              port: host.port,
              name: host.friendlyName,
              protocol: hostProtocol(host),
            },
            { tabId, paneId },
          );
          continue;
        }
        void openSessionWindow({ profileId: host.id, asTab: true })
          .then(async (outcome) => {
            if (!outcome) return;
            if (outcome.reused) {
              // Already connected somewhere: move it in rather than refusing.
              // A tab the shell believes is still open but which is not on the
              // strip is a session on its way out (see `openSession`), so ask
              // again for a new one instead of adopting a session no pane can
              // hold. A session in its own window cannot be moved at all, and
              // saying so is better than a pane that silently stays empty.
              if (outcome.target === "window") {
                push("info", t("library.alreadyOpen", { name: host.friendlyName }));
                return;
              }
              if (!hasTab(outcome.sessionId)) {
                try {
                  outcome = await openSessionWindow({
                    profileId: host.id,
                    asTab: true,
                    forceNew: true,
                  });
                } catch (err: unknown) {
                  push(
                    "danger",
                    t("library.connectFailed", {
                      name: host.friendlyName,
                      reason: connectionError(err),
                    }),
                  );
                  return;
                }
                if (!outcome) return;
                if (outcome.reused) {
                  push("info", t("library.alreadyOpen", { name: host.friendlyName }));
                  return;
                }
              } else {
                adopt(tabId, paneId, outcome.sessionId);
                return;
              }
            }
            if (outcome.target !== "tab" || !outcome.params) return;
            openTab(
              outcome.sessionId,
              {
                sessionId: outcome.sessionId,
                profileId: outcome.params.profileId,
                address: outcome.params.address,
                port: outcome.params.port,
                name: outcome.params.name,
                protocol: outcome.params.protocol,
              },
              { tabId, paneId },
            );
            void safeInvoke("touch_connected", { hostId: host.id }, null);
          })
          .catch((err: unknown) => {
            push(
              "danger",
              t("library.connectFailed", {
                name: host.friendlyName,
                reason: connectionError(err),
              }),
            );
          });
      }
    },
    [groups, hosts, openArranged, openTab, adopt, hasTab, push, t],
  );

  /**
   * Remember the arrangement in front against a group.
   *
   * Offered on the group rather than on the layout because a group is already
   * the name the user gave to "these machines together", and giving layouts
   * names of their own would be a second list to keep in step with the first.
   */
  const saveLayoutToGroup = useCallback(
    (group: HostGroup): void => {
      const serialized = serializeActive();
      if (!serialized) {
        push("info", t("library.openGridFirst"));
        return;
      }
      saveGroupLayout(group.id, serialized);
      push("success", t("library.layoutSaved", { group: group.name }));
    },
    [serializeActive, push, t],
  );

  const groupMenuItems = useCallback(
    (group: HostGroup): MenuItem[] => {
      const items: MenuItem[] = [
        {
          label: hasSavedLayout(group.id)
            ? t("library.menuOpenGridSaved")
            : t("library.menuOpenGrid"),
          onSelect: () => openGroupAsGrid(group),
        },
      ];
      // Only worth offering with a session in front: with the library showing
      // there is no arrangement to save.
      if (activeTabId !== null) {
        items.push({ label: t("library.menuSaveLayout"), onSelect: () => saveLayoutToGroup(group) });
      }
      if (hasSavedLayout(group.id)) {
        items.push({
          label: t("library.menuForgetLayout"),
          onSelect: () => {
            forgetGroupLayout(group.id);
            push("info", t("library.layoutForgotten", { group: group.name }));
          },
        });
      }
      return items;
    },
    [openGroupAsGrid, saveLayoutToGroup, activeTabId, push, t],
  );

  /** Most recent first, no duplicates, oldest dropped past the cap. */
  const rememberQuickConnect = useCallback(
    (address: string): void => {
      update({
        quickConnectHistory: [
          address,
          ...settings.quickConnectHistory.filter((a) => a !== address),
        ].slice(0, MAX_QUICK_CONNECT_HISTORY),
      });
    },
    [settings.quickConnectHistory, update],
  );

  // "Connect in new window" only makes sense when the user has allowed more
  // than one window per computer; otherwise it would be a second Connect.
  // Re-read when a menu opens, since Preferences may have changed it since.
  const [allowMultiple, setAllowMultiple] = useState(false);
  const refreshAllowMultiple = useCallback(() => {
    void allowsMultipleSessions().then(setAllowMultiple);
  }, []);
  useEffect(refreshAllowMultiple, [refreshAllowMultiple]);

  // Browser dev only: stand in for "this machine was connected to once
  // already" so a Nearby tile can be seen with a real picture (see mock.ts).
  const mock = useMockData();
  // The Preferences defaults a new Remote Desktop or SSH host starts with,
  // cached once so building a draft stays synchronous. See `lib/rdpDefaults.ts`
  // and `lib/sshDefaults.ts`. A default with no reader here is worse than no
  // default at all, since Preferences would look like it works while a new
  // SSH host quietly never sees the multiplexer the user picked.
  useEffect(() => {
    void loadRdpDefaults();
    void loadSshDefaults();
  }, []);

  useEffect(() => {
    if (mock) seedMockThumbnails();
  }, [mock]);

  // ------------------------------------------------------------ filtering

  const orderedHosts = useMemo(
    () => [...hosts].sort((a, b) => a.friendlyName.localeCompare(b.friendlyName)),
    [hosts],
  );
  const savedEndpoints = useMemo(
    () => new Set(hosts.map(({ address, port }) => `${address}:${port}`)),
    [hosts],
  );

  const order = useFavoriteOrder(orderedHosts);
  const matchLibrary = useMemo(() => libraryMatcher(groups, tags), [groups, tags]);
  const visibleHosts = useMemo((): HostProfile[] => {
    if (activityPage || selection.kind === "nearby") return [];
    let list = orderedHosts;
    switch (selection.kind) {
      case "favorites":
        list = list.filter((h) => h.favorite);
        break;
      case "recents":
        list = list.filter((h) => h.lastConnected !== null);
        break;
      case "group": {
        const childIds = groups.filter((g) => g.parentId === selection.id).map((g) => g.id);
        list = list.filter(
          (h) => h.groupId === selection.id || (h.groupId !== null && childIds.includes(h.groupId)),
        );
        break;
      }
      default:
        break;
    }
    if (search.trim()) list = list.filter(matchLibrary(search));
    if (filters.protocol !== "all") list = list.filter(h => h.protocol === filters.protocol);
    if (filters.status !== "all") list = list.filter(h =>
      filters.status === "open" ? statuses.has(h.id) : (statuses.get(h.id) ?? "unknown") === filters.status,
    );
    switch (filters.sort) {
      case "order":
        return [...list].sort((a, b) => (order.index.get(a.id) ?? Infinity) - (order.index.get(b.id) ?? Infinity));
      case "favorites":
        return [...list].sort((a, b) => Number(!!b.favorite) - Number(!!a.favorite));
      case "last":
        return [...list].sort((a, b) => (b.lastConnected ?? 0) - (a.lastConnected ?? 0));
      case "status": {
        const rank = (h: HostProfile) => statuses.get(h.id) === "connected" ? 0 : statuses.has(h.id) ? 1 : 2;
        return [...list].sort((a, b) => rank(a) - rank(b));
      }
      default:
        return list;
    }
  }, [orderedHosts, groups, matchLibrary, selection, search, activityPage, filters, statuses, order]);

  /**
   * Badge every tile, or none.
   *
   * A library that speaks one protocol has nothing to disambiguate, and it is
   * the majority case today; the moment a second one appears every tile needs
   * to say which it is, because a badge on some tiles leaves the user
   * guessing what the unbadged ones are.
   */
  const showProtocol = useMemo(
    () => new Set(hosts.map((h) => h.protocol)).size > 1,
    [hosts],
  );

  const unsavedDiscovered = useMemo(
    () =>
      discovered.filter(
        (d) =>
          d.savedHostId === null &&
          !savedEndpoints.has(`${d.address}:${d.port}`) &&
          (!search.trim() || fuzzyMatch(search, `${d.name} ${d.address}`)),
      ),
    [discovered, savedEndpoints, search],
  );

  const showNearbyBand =
    ((selection.kind === "all" && filters.status === "all" && filters.protocol === "all") || selection.kind === "nearby") && unsavedDiscovered.length > 0;

  // --------------------------------------------------- selection and drag

  /** Display order, which is what a shift-click range and a marquee follow. */
  const visibleOrder = useMemo(() => visibleHosts.map((h) => h.id), [visibleHosts]);
  /** Id lookup: a Cmd+A selection turns every `hosts.find` into a full scan. */
  const hostById = useMemo(() => new Map(hosts.map((h) => [h.id, h] as const)), [hosts]);
  const hostName = useCallback(
    (id: string): string => hostById.get(id)?.friendlyName ?? t("library.hostWord"),
    [hostById, t],
  );

  /** "3 hosts" / "Studio", for toasts about a dropped selection. */
  const describe = useCallback(
    (ids: string[]): string =>
      ids.length === 1 ? hostName(ids[0]) : t.plural("library.hostsCount", ids.length),
    [hostName, t],
  );

  /**
   * A selection was dropped on a group or a tag in the sidebar.
   *
   * Every branch is undoable, because a drag is the easiest gesture in the app
   * to make by accident: the previous group of each host, and which of them
   * did not already carry the tag, are captured BEFORE the write so Undo can
   * put things back exactly, rather than blanket-clearing.
   */
  const dropOnTarget = useCallback(
    (ids: string[], target: DropTarget): void => {
      const previousGroup = new Map(
        ids.map((id) => [id, hostById.get(id)?.groupId ?? null] as const),
      );
      /**
       * Put every host back in the group it came from.
       *
       * Sequential, not a fan-out: each write ends with its own `refresh()`,
       * and three unordered refreshes can settle on the snapshot taken before
       * the last write landed, leaving a correct database behind a stale grid.
       */
      const undoGroups = async (): Promise<void> => {
        const byGroup = new Map<string | null, string[]>();
        for (const [id, gid] of previousGroup) byGroup.set(gid, [...(byGroup.get(gid) ?? []), id]);
        for (const [gid, members] of byGroup) await setHostsGroup(members, gid);
      };
      // An undo that fails has to say so. Letting the promise reject into
      // nothing is the very bug this change exists to fix, and it is no more
      // acceptable on the way back than on the way there.
      const reportUndo = (run: () => Promise<void>) => (): void => {
        void run().catch((err: unknown) =>
          push("danger", t("library.undoFailed", { reason: String(err) })),
        );
      };

      if (target.kind === "ungroup") {
        // Nothing to do for hosts that are not in a group anyway.
        const grouped = ids.filter((id) => previousGroup.get(id) !== null);
        if (grouped.length === 0) {
          push(
            "info",
            ids.length === 1
              ? t("library.notInGroupOne", { hosts: describe(ids) })
              : t("library.notInGroupMany", { hosts: describe(ids) }),
          );
          return;
        }
        void setHostsGroup(grouped, null).then(
          () =>
            push("success", t("library.removedFromGroup", { hosts: describe(grouped) }), {
              label: t("library.undo"),
              run: reportUndo(undoGroups),
            }),
          (err: unknown) =>
            push("danger", t("library.moveFailed", { reason: String(err) })),
        );
        return;
      }

      if (target.kind === "group") {
        const group = groups.find((g) => g.id === target.id);
        if (!group) return;
        const moving = ids.filter((id) => previousGroup.get(id) !== target.id);
        // Silence here would be indistinguishable from a drop that missed.
        if (moving.length === 0) {
          push("info", t("library.alreadyInGroup", { hosts: describe(ids), group: group.name }));
          return;
        }
        void setHostsGroup(moving, target.id).then(
          () =>
            push("success", t("library.movedToGroup", { hosts: describe(moving), group: group.name }), {
              label: t("library.undo"),
              run: reportUndo(undoGroups),
            }),
          (err: unknown) =>
            push("danger", t("library.moveFailed", { reason: String(err) })),
        );
        return;
      }

      const tag = tags.find((t) => t.id === target.id);
      if (!tag) return;
      // Hosts that already carry the tag are left out of the Undo, or undoing
      // would strip a tag the user had put there earlier by hand.
      const tagging = ids.filter((id) => !(hostById.get(id)?.tags ?? []).includes(target.id));
      if (tagging.length === 0) {
        push("info", t("library.alreadyTagged", { hosts: describe(ids), tag: tag.name }));
        return;
      }
      void addTagToHosts(tagging, target.id).then(
        () =>
          push("success", t("library.taggedWith", { hosts: describe(tagging), tag: tag.name }), {
            label: t("library.undo"),
            run: reportUndo(() => removeTagFromHosts(tagging, target.id)),
          }),
        (err: unknown) => push("danger", t("library.tagFailed", { reason: String(err) })),
      );
    },
    [hostById, groups, tags, setHostsGroup, addTagToHosts, removeTagFromHosts, describe, push, t],
  );

  const {
    selectedIds,
    selectOnly,
    selectAll,
    clear: clearSelection,
    containerRef,
    onPointerDown,
    isGesturing,
    cancelGesture,
    marquee,
    drag,
  } = useHostDragSelect({ order: visibleOrder, onDrop: dropOnTarget });

  /**
   * What the sidebar's trash button may act on.
   *
   * The selection is a set of ids and an id can name a machine that is no
   * longer in the library, so the ids are resolved before anything is
   * deleted (see `lib/hostDeletion.ts`).
   */
  const deletion = useMemo(() => deleteSelection(hosts, selectedIds), [hosts, selectedIds]);
  const details = detailsId ? hostById.get(detailsId) : undefined;
  const navigate = useCallback((next: SidebarSelection) => {
    clearSelection();
    setSelection(next);
    setFilters({ ...defaultFilters, sort: next.kind === "favorites" ? "order" : next.kind === "recents" ? "last" : "name" });
    if (containerRef.current) containerRef.current.scrollTop = 0;
    if (next.kind === "nearby") startBrowse();
  }, [clearSelection, containerRef, startBrowse]);
  // A group can disappear after a refresh from another window.
  useEffect(() => {
    if (!loading && selection.kind === "group" && !groups.some(group => group.id === selection.id)) {
      navigate({ kind: "all" });
    }
  }, [loading, selection, groups, navigate]);

  const searchDevices = useCallback((value: string) => {
    // Keep links, invitation query strings and userinfo out of search results
    // and Add Device drafts. Quick Connect owns validation and dispatch.
    if (/[?#@\\]/.test(value) || value.includes("://")) {
      setSearch("");
      return;
    }
    setSearch(value);
    if (value.trim()) setSelection(current =>
      current.kind === "dashboard" || current.kind === "active" || current.kind === "history"
        ? { kind: "all" } : current,
    );
  }, []);
  const copyId = useCallback(async (host: HostProfile) => {
    const ok = await writeClipboard(deviceNumber(host) ?? host.id);
    push(ok ? "info" : "danger", t(ok ? "gethelp.copied" : "gethelp.copyFailed"));
  }, [push, t]);

  /**
   * What the Escape / Select-all shortcuts need to know, in a ref.
   *
   * Through the state itself, the keydown effect below would tear down and
   * re-register its window listener every time the selection or a dialog
   * changed, which during a marquee sweep is once per pointer move.
   */
  const selectionKeys = useRef({ overlaid: false, hasSelection: false });
  selectionKeys.current = {
    overlaid:
      details !== undefined ||
      forgetAsk !== null ||
      hostDialog !== null ||
      vaultPrompt !== null ||
      paletteOpen ||
      namePrompt !== null ||
      ctxMenu !== null ||
      deleteAsk !== null,
    hasSelection: selectedIds.size > 0,
  };

  const openCtxMenu = useCallback(
    (e: { clientX: number; clientY: number; type?: string; currentTarget?: EventTarget }, host: HostProfile): void => {
      refreshAllowMultiple();
      // Right-clicking outside the selection is a fresh start, exactly as it
      // is in a file manager; inside it, the selection is kept so the menu can
      // act on all of it.
      if (!activityPage && !selectedIds.has(host.id)) selectOnly(host.id);
      const anchor = e.type === "click" && e.currentTarget instanceof Element ? e.currentTarget.getBoundingClientRect() : null;
      setCtxMenu({ x: anchor?.left ?? e.clientX, y: anchor?.bottom ?? e.clientY, host });
    },
    [refreshAllowMultiple, selectedIds, selectOnly, activityPage],
  );

  // ------------------------------------------------------------ actions

  /**
   * Carry everything discovery learned into the new-host draft.
   *
   * The MAC especially: Wake-on-LAN cannot work without one and the app has no
   * other way to find it out, so dropping it here means the user must go read
   * it off the machine by hand. `osHint` goes through `resolvedOsHint` so a
   * name proven to come from Windows wins over the server-string guess.
   */
  const addDiscovered = useCallback(
    (d: DiscoveredHost): void => {
      setHostDialog(
        draftFromHost(null, {
          friendlyName: cleanDisplayName(d.name, d.address),
          address: d.address,
          port: d.port,
          // The discovery row already knows what answers on that port, so the
          // editor opens on the right side of the protocol selector rather
          // than making the user notice and switch it.
          protocol: d.protocol ?? "vnc",
          osHint: resolvedOsHint(d),
          wolMac: hostMac(d),
        }),
      );
    },
    [],
  );

  /**
   * Save a discovered machine in one click.
   *
   * Discovery already knows the name, the address, the port, the protocol and
   * the MAC address, so the editor's whole job here is to let a person check
   * and adjust what the app already worked out. Making them fill in a
   * fourteen-field form to keep one machine is the longest possible way to
   * do the shortest thing.
   *
   * Two clicks must still mean one host. The button stays live while the
   * write is in flight (the list refreshes under it), and a fresh draft used
   * to get a fresh UUID per click, so a double click wrote two rows with the
   * same endpoint and two separate keychain entries. An endpoint that is
   * already saved is not written again either: the same address, port and
   * protocol IS the same machine, and adding a second tile for it is a
   * duplicate card, a duplicate key icon and a confusing "which one am I
   * connecting to".
   *
   * The tile's "Edit" button still opens the full form for anyone who wants
   * it, and the toast offers Undo, so nothing is taken away.
   */
  const savingDiscovered = useRef(new Set<string>());
  const saveDiscovered = useCallback(
    (d: DiscoveredHost): void => {
      const protocol = d.protocol ?? "vnc";
      const address = canonicalAddress(d.address);
      const endpoint = `${protocol}|${address}|${d.port}`;
      const existing = hostsRef.current.find(
        (h) => h.protocol === protocol && h.port === d.port && canonicalAddress(h.address) === address,
      );
      if (existing) {
        push("info", t("library.alreadyInLibrary", { name: existing.friendlyName }));
        return;
      }
      if (savingDiscovered.current.has(endpoint)) return;
      savingDiscovered.current.add(endpoint);
      const draft = draftFromHost(null, {
        friendlyName: cleanDisplayName(d.name, d.address),
        address: d.address,
        port: d.port,
        protocol,
        osHint: resolvedOsHint(d),
        wolMac: hostMac(d),
      });
      void (async () => {
        try {
          const created = await saveHost({
            id: draft.id,
            friendlyName: draft.friendlyName,
            address: draft.address,
            port: draft.port,
            protocol: draft.protocol,
            osHint: draft.osHint,
            wolMac: draft.wolMac,
            securityPref: null,
            qualityPref: "auto",
            scalingMode: "aspect-fit",
            keyboardMode: "auto",
            passthrough: false,
            sshTunnel: null,
            groupId: null,
            tags: [],
            hasPassword: false,
            rdpSettings: null,
            sshSettings: null,
          });
          if (!created) return;
          push("success", t("library.added", { name: created.friendlyName }), {
            label: t("library.undo"),
            run: () => {
              // Exactly the row this click created. Matching on address and
              // port instead would take out a profile that was already saved
              // by hand before the tile was ever clicked.
              void deleteHost(created.id).catch((err: unknown) =>
                push("danger", t("library.removeFailed", { reason: describeError(err) })),
              );
            },
          });
        } catch (err) {
          push(
            "danger",
            t("library.saveFailed", { name: d.name, reason: describeError(err) }),
          );
        } finally {
          savingDiscovered.current.delete(endpoint);
        }
      })();
    },
    [saveHost, deleteHost, push, t],
  );

  /** The MAC discovery is currently reporting for this endpoint, if any. */
  const discoveredMacFor = useCallback(
    (address: string, port: number): string | null => {
      const d = discovered.find((x) => x.address === address && x.port === port);
      return hostMac(d);
    },
    [discovered],
  );

  /**
   * Edit a saved host, offering the MAC discovery has since learned when the
   * profile has none. It is only a pre-fill, nothing is written until Save, * so a host added before NetBIOS lookups existed can pick one up simply by
   * being opened.
   */
  // Read inside the listener rather than captured, so the subscription is
  // not torn down and rebuilt every time a host list arrives.
  const hostsRef = useRef(hosts);
  hostsRef.current = hosts;

  const editHost = useCallback(
    (host: HostProfile): void => {
      setHostDialog(
        draftFromHost(
          host,
          host.wolMac ? undefined : { wolMac: discoveredMacFor(host.address, host.port) },
        ),
      );
    },
    [discoveredMacFor],
  );

  /** Review imported .rdp files in the ordinary host editor before saving. */
  const importRdp = useCallback((): void => {
    void importRdpFiles().then(
      (rows) => {
        const chosen = rows.find((row) => row.import)?.import;
        const warnings = rows.flatMap((row) =>
          row.error ? [row.error] : (row.import?.warnings ?? []),
        );
        if (!chosen) {
          if (rows.length > 0) push("danger", warnings.join("\n"));
          return;
        }
        // Import produces an unsaved template. It must go through the same
        // duplicate checks as Add device, without reading another host's vault.
        setHostDialog({
          ...draftFromHost(chosen.profile, {
            rdpUser: chosen.username ?? "",
            importWarnings: warnings,
          }),
          id: crypto.randomUUID(),
          isNew: true,
        });
      },
      (err: unknown) =>
        push("danger", t("library.importRdpFailed", { reason: describeError(err) })),
    );
  }, [push, t]);

  /**
   * Wake, and say what happened.
   *
   * The context menu reports both outcomes; a tile's Wake button is the same
   * gesture, and silence on success reads as a button that did nothing. Lifted
   * out of the tile's inline callback because the windowed grid now renders
   * tiles in a child component, and a callback rebuilt per render there would
   * be one more thing the memo comparison has to ignore.
   */
  const wakeFromTile = useCallback(
    (host: HostProfile): void => {
      void wakeHost(host.id).then(
        () => push("info", t("library.magicPacketSent", { name: host.friendlyName })),
        (err: unknown) =>
          push(
            "danger",
            t("library.wakeFailed", {
              name: host.friendlyName,
              reason: describeError(err),
            }),
          ),
      );
    },
    [wakeHost, push, t],
  );

  /**
   * A session window asked for a host's security settings.
   *
   * The disconnect panel names a setting, and the editor lives here rather
   * than in the session window, so the request arrives as a broadcast. The
   * dialog opens with Advanced and Security already expanded, which
   * `HostDialog` does for itself whenever either of those switches is on and
   * which is exactly the state a user sent here needs.
   */
  useEffect(() => {
    if (!inTauri()) return;
    let cancelled = false;
    let stop: (() => void) | undefined;
    void safeListen<EditHostRequest>(EDIT_HOST_EVENT, (e) => {
      if (cancelled) return;
      const host = hostsRef.current.find((h) => h.id === e.hostId);
      if (host) editHost(host);
    }).then((un) => {
      if (cancelled) un();
      else stop = un;
    });
    return () => {
      cancelled = true;
      stop?.();
    };
  }, [editHost]);

  /**
   * An agent opening a machine goes through the SAME path as a click, so it
   * lands in a tab or a window according to the person's preference, is
   * de-duplicated against a session already open, and is mounted by the code
   * that mounts every other session. See `AGENT_OPEN_EVENT`.
   */
  useEffect(() => {
    if (!inTauri()) return;
    let cancelled = false;
    let stop: (() => void) | undefined;
    void safeListen<AgentOpenRequest>(AGENT_OPEN_EVENT, (ask) => {
      if (cancelled) return;
      if (!ask) return;
      const host = ask.hostId ? hostsRef.current.find((h) => h.id === ask.hostId) : undefined;
      const background = ask.background === true;
      const options: OpenSessionOptions = host
        ? { profileId: host.id, background }
        : { address: ask.address, port: ask.port, protocol: ask.protocol, background };
      void openSession(options, host?.friendlyName || ask.address);
    }).then((un) => {
      if (cancelled) un();
      else stop = un;
    });
    return () => {
      cancelled = true;
      stop?.();
    };
  }, [openSession]);

  const saveDraft = useCallback(
    async (draft: HostDraft): Promise<void> => {
      const endpoint = `${draft.protocol}|${canonicalAddress(draft.address)}|${draft.port}`;
      if (draft.isNew) {
        if (savingDiscovered.current.has(endpoint)) return;
        const existing = hostsRef.current.find(h => hostProtocol(h) === draft.protocol &&
          h.port === draft.port && canonicalAddress(h.address) === canonicalAddress(draft.address));
        if (existing) {
          push("info", t("library.alreadyInLibrary", { name: existing.friendlyName }));
          return;
        }
        savingDiscovered.current.add(endpoint);
      }
      let saved: HostProfile | null;
      try {
        saved = await saveHost({
          id: draft.id,
          friendlyName: draft.friendlyName,
          address: draft.address,
          port: draft.port,
          groupId: draft.groupId,
          osHint: draft.osHint,
          securityPref: draft.securityPref,
          qualityPref: draft.qualityPref,
          scalingMode: draft.scalingMode,
          keyboardMode: draft.keyboardMode,
          passthrough: draft.passthrough,
          sshTunnel: serializeSshTunnel(draft.sshTunnel),
          wolMac: draft.wolMac,
          tags: draft.tagIds,
          hasPassword: draft.hasPassword,
          protocol: draft.protocol,
          // An untouched settings object stores null, so the column only fills
          // once the user actually changes something and the Rust side keeps
          // applying its own defaults.
          rdpSettings: draft.protocol === "rdp" ? serializeRdpSettings(draft.rdp) : null,
          sshSettings: draft.protocol === "ssh" ? serializeSshSettings(draft.ssh) : null,
        });
      } catch (err) {
        // The profile was not written. Say so and keep the dialog open, with
        // everything the user typed still in it, rather than closing it and
        // claiming success.
        push(
          "danger",
          t("library.saveFailed", { name: draft.friendlyName, reason: describeError(err) }),
        );
        return;
      } finally {
        if (draft.isNew) savingDiscovered.current.delete(endpoint);
      }
      const id = saved?.id ?? draft.id;
      const finishSave = (): void => {
        // The one thing a person usually wants next is to connect to the
        // computer they have just added, and the toast is where that belongs.
        push(
          "success",
          draft.isNew
            ? t("library.added", { name: draft.friendlyName })
            : t("library.hostUpdated"),
          {
            label: t("quick.connect"),
            run: () => {
              const saved = hostsRef.current.find((h) => h.id === id);
              if (saved) connectHost(saved);
            },
          },
        );
      };
      const creds = hostCredentialPayload(draft);
      if (id && creds && inTauri()) {
        const persist = async (): Promise<void> => {
          await mustInvoke("save_password", { hostId: id, creds });
          await refresh();
        };
        const reportFailure = (reason: string): void => {
          push("danger", t("library.savedWithoutPassword", { name: draft.friendlyName, reason }));
        };
        try {
          await persist();
        } catch (err) {
          const backend = await safeInvoke<string | null>("credential_backend", undefined, null);
          setHostDialog(null);
          if (backend === "Locked") {
            setVaultPrompt({
              retry: async () => {
                try {
                  await persist();
                  finishSave();
                } catch (error) {
                  reportFailure(describeError(error));
                }
              },
              cancel: () => reportFailure(t("vault.saveAfterUnlock")),
            });
          } else {
            reportFailure(describeError(err));
          }
          return;
        }
      }
      setHostDialog(null);
      finishSave();
    },
    [saveHost, refresh, push, connectHost, t],
  );

  const lastProfile = useMemo(() => mostRecentProfile(hosts), [hosts]);
  const paletteActions = useMemo((): PaletteAction[] => {
    return [
      // Sessions open in tabs are reachable from here as well as from the
      // strip, so a library with a long list of machines still has one keyboard
      // route back to the one you were working in.
      ...summaries.map((summary, i) => ({
        id: `go-to-tab-${summary.id}`,
        label: t("library.paletteGoTo", { title: summary.title }),
        hint: i < 8 ? `${modKeyLabel}${i + 2}` : "",
        run: () => selectTab(summary.id),
      })),
      { id: "new-host", label: t("host.new"), hint: "", run: () => setHostDialog(draftFromHost(null)) },
      ...(lastProfile ? [{
        id: "reconnect-last",
        label: (lang === "ar" ? "إعادة الاتصال بآخر جهاز" : "Reconnect to last device") + " · " + lastProfile.friendlyName,
        hint: modKeyLabel + "⇧Enter", run: () => connectHost(lastProfile),
      }] : []),
      { id: "quick-connect", label: t("library.paletteConnectAddress"), hint: quickConnectShortcutLabel(settings.quickConnectShortcut), run: focusQuickConnect },
      { id: "scan", label: t("about.scanNetwork"), hint: "", run: () => void startScan().catch((err: unknown) => push("danger", describeError(err))) },
      {
        id: "toggle-view",
        label: settings.libraryView === "grid" ? t("library.paletteSwitchList") : t("library.paletteSwitchGrid"),
        run: () => update({ libraryView: settings.libraryView === "grid" ? "list" : "grid" }),
      },
      { id: "preferences", label: t("about.shortcut.preferences"), run: onOpenPreferences },
      { id: "refresh", label: t("library.paletteRefresh"), run: () => void reload() },
      { id: "help", label: t("library.paletteHelp"), run: onOpenAbout },
      { id: "about", label: t("about.title"), run: onOpenAbout },
    ];
    }, [summaries, selectTab, settings.libraryView, settings.quickConnectShortcut, update, startScan, focusQuickConnect, onOpenPreferences, onOpenAbout, reload, push, t, lastProfile, lang, connectHost]);


  /**
   * Restore a deleted host, with the key icon telling the truth.
   *
   * `delete_host` drops the profile AND its keychain entry, and the profile we
   * kept for Undo still says a password was saved. Writing that flag back drew
   * a key icon for a secret that no longer exists — the tile claimed a saved
   * password and the next connect asked for one. The vault may also have
   * refused to delete (locked), so the answer is asked for rather than
   * assumed: `has_password` reports what is in the keychain now.
   */
  const restoreHost = useCallback(
    async (host: HostProfile): Promise<void> => {
      const restored = await saveHost({ ...host, hasPassword: false });
      if (!restored) return;
      const saved = await hasSavedPassword(restored.id, hostProtocol(restored));
      if (saved === true) await setHasPassword(restored.id, true);
    },
    [saveHost],
  );

  /**
   * Delete the machines a confirmation asked about.
   *
   * Every route that deletes more than nothing now arrives here: the sidebar's
   * trash button, the tile's own Delete, and a multi-selection's context menu.
   * One contract — name the machines and the saved passwords, ask, then
   * delete — rather than a destructive gesture that depends on where it was
   * started from.
   *
   * One machine at a time, because each delete ends with its own refresh
   * and the toast must not claim the work is done before any of it has been
   * attempted. The machines that actually went are the ones the Undo
   * restores, not the ones that were asked for: a delete that failed is
   * still there, and restoring it would say it had been removed.
   */
  const deleteHosts = useCallback(
    async (doomed: HostProfile[]): Promise<void> => {
      const gone: HostProfile[] = [];
      for (const h of doomed) {
        try {
          await deleteHost(h.id);
          gone.push(h);
        } catch (err) {
          push(
            "danger",
            t("library.deleteFailed", { name: h.friendlyName, reason: describeError(err) }),
          );
        }
      }
      if (gone.length === 0) return;
      clearSelection();
      push(
        "info",
        t.plural("library.deleted", gone.length, {
          name: gone[0].friendlyName,
        }),
        {
          label: t("library.undo"),
          run: () => {
            void (async () => {
              for (const h of gone) await restoreHost(h);
            })().catch((err: unknown) =>
              push("danger", t("library.restoreFailed", { reason: describeError(err) })),
            );
          },
        },
      );
    },
    [deleteHost, restoreHost, clearSelection, push, t],
  );

  // ------------------------------------------------------------ hotkeys

  useEffect(() => {
    const onKey = (e: KeyboardEvent): void => {
      // These listen on `window`, and in tabbed view the library stays mounted
      // behind whichever session is in front. Without this, Cmd+F would move
      // the focus into a search box nobody can see.
      if (!inFront || e.defaultPrevented) return;
      const mod = e.metaKey || e.ctrlKey;
      // Typing in the search box or a dialog field: only the app-level
      // shortcuts below apply, "select all" belongs to the text there.
      // `instanceof` rather than a cast: a keydown delivered with no element
      // target (window) would otherwise throw on `.closest` and take the rest
      // of these shortcuts down with it.
      const el = e.target instanceof HTMLElement ? e.target : null;
      const typing = el?.closest("input, textarea, select") != null;
      // A dialog, the palette or a context menu is in front: Escape belongs to
      // whatever is on top, and selecting every tile behind a modal (then
      // popping the selection bar up underneath it) helps nobody.
      const { overlaid, hasSelection } = selectionKeys.current;
      if (lastProfile && mod && e.shiftKey && !e.altKey && e.key === "Enter" &&
          !overlaid && !typing && !el?.isContentEditable && !e.isComposing) {
        e.preventDefault();
        if (!e.repeat) connectHost(lastProfile);
        return;
      }
      if (mod && e.key.toLowerCase() === "a" && !typing && !overlaid) {
        e.preventDefault();
        selectAll();
        return;
      }
      // One owner for Escape. Mid-gesture it means "cancel this sweep", which
      // puts back the selection the sweep started from; otherwise it clears.
      if (e.key === "Escape" && !typing && !overlaid) {
        if (isGesturing()) cancelGesture();
        else if (hasSelection) clearSelection();
        else return;
        return;
      }
      if (mod && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setPaletteOpen((o) => !o);
      } else if (mod && !e.altKey && !overlaid && (settings.quickConnectShortcut === "shift-j"
        ? e.shiftKey && e.code === "KeyJ"
        : !e.shiftKey && e.code === "KeyT")) {
        e.preventDefault();
        if (!e.repeat) focusQuickConnect();
      } else if (mod && e.key.toLowerCase() === "f") {
        e.preventDefault();
        focusQuickMode.current?.("search");
      } else if (mod && e.key.toLowerCase() === "n") {
        e.preventDefault();
        setHostDialog(draftFromHost(null));
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [inFront, settings.quickConnectShortcut, focusQuickConnect, selectAll, clearSelection, isGesturing, cancelGesture, lastProfile, connectHost]);

  // The library's own Windows/Linux menu items, delivered the same way the
  // session items are. `menu:connect` and `menu:wake` act on the host selected
  // here, which is why `menu.rs` routes them to this window rather than to
  // whichever session has the focus.
  const selectedIdsRef = useRef(selectedIds);
  selectedIdsRef.current = selectedIds;
  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    void safeListen<{ id: string }>("menu://action", ({ id }) => {
      if (cancelled) return;
      if (id === "menu:connect" || id === "menu:wake") {
        selectTab(null);
        const chosen = [...selectedIdsRef.current]
          .map((hostId) => hostsRef.current.find((h) => h.id === hostId))
          .filter((h): h is HostProfile => h !== undefined);
        // Both gestures act on one machine. Nine selected and "Connect" is
        // not a request to dial nine hosts by accident, the context menu
        // already says the same thing.
        if (chosen.length !== 1) {
          push(
            "info",
            t(id === "menu:connect" ? "library.selectOneToConnect" : "library.selectOneToWake"),
          );
          return;
        }
        const host = chosen[0];
        if (id === "menu:connect") {
          connectHost(host);
          return;
        }
        if (!host.wolMac) {
          push("info", t("library.wakeNeedsMac"));
          return;
        }
        void wakeHost(host.id)
          .then(() => push("info", t("library.magicPacketSent", { name: host.friendlyName })))
          .catch((err: unknown) =>
            push(
              "danger",
              t("library.wakeFailed", {
                name: host.friendlyName,
                reason: describeError(err),
              }),
            ),
          );
        return;
      }
      if (id !== "menu:quick-connect" && id !== "menu:new-host") return;
      selectTab(null);
      // Focus cannot land on an element that is still hidden, so let the pane
      // swap paint first.
      requestAnimationFrame(() => {
        if (id === "menu:quick-connect") focusQuickConnect();
        else setHostDialog(draftFromHost(null));
      });
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [focusQuickConnect, selectTab, connectHost, wakeHost, push, t]);

  /**
   * A recent machine picked from the tray icon.
   *
   * `tray.rs` raises the library and emits the host id; nothing was listening,
   * so the gesture changed the window and connected nothing. The tray menu is
   * built at startup, so a host deleted since is answered with a sentence
   * rather than silence.
   */
  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    void safeListen<{ hostId: string }>("tray://connect", ({ hostId }) => {
      if (cancelled) return;
      const host = hostsRef.current.find((h) => h.id === hostId);
      if (!host) {
        push("info", t("library.hostGone"));
        return;
      }
      connectHost(host);
    }).then((fn) => {
      if (cancelled) fn();
      else unlisten = fn;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [connectHost, push, t]);

  // ------------------------------------------------------------ context menu

  /**
   * Menu for a right-click inside a multi-selection. Connect and Edit are
   * deliberately absent: they are single-host gestures, and "connect to nine
   * machines at once" is not something to offer by accident.
   */
  const multiMenuItems = useCallback(
    (ids: string[]): MenuItem[] => {
      const grouped = ids.filter((id) => hosts.find((h) => h.id === id)?.groupId);
      return [
        {
          label: t.plural("library.menuRemoveFromGroup", ids.length),
          disabled: grouped.length === 0,
          onSelect: () => dropOnTarget(ids, { kind: "ungroup" }),
        },
        ...groups.map((g) => ({
          label: t("library.menuMoveTo", { group: g.name }),
          onSelect: () => dropOnTarget(ids, { kind: "group", id: g.id }),
        })),
        ...tags.map((tag) => ({
          label: t("library.menuTagWith", { tag: tag.name }),
          separatorAbove: tag.id === tags[0]?.id,
          onSelect: () => dropOnTarget(ids, { kind: "tag", id: tag.id }),
        })),
        {
          label: t.plural("library.menuDelete", ids.length),
          danger: true,
          separatorAbove: true,
          /*
            One destructive contract. This route used to delete on the click
            and offer an Undo that could not bring back a saved password, while
            the sidebar's trash button asked first. Both now ask the same
            question, and the delete itself lives in `deleteHosts`.
          */
          onSelect: () =>
            setDeleteAsk(
              ids
                .map((id) => hostById.get(id))
                .filter((h): h is HostProfile => h !== undefined),
            ),
        },
      ];
    },
    [hostById, groups, tags, dropOnTarget, t],
  );

  const menuItemsFor = useCallback(
    (host: HostProfile): MenuItem[] => {
      const action = order.actions(host.id);
      return [
        { label: t("quick.connect"), onSelect: () => connectHost(host) },
        { label: l.details, onSelect: () => setDetailsId(host.id) },
        { label: deviceNumber(host) ? t("device.copyNumber") : l.copy, onSelect: () => void copyId(host) },
        ...(allowMultiple
          ? [
              {
                label: tabbed
                  ? t("library.menuConnectNewTab")
                  : t("library.menuConnectNewWindow"),
                onSelect: () => connectHost(host, true),
              },
            ]
          : []),
        {
          label: t("library.menuEdit"),
          onSelect: () => editHost(host),
        },
        {
          label: host.favorite
            ? t("library.menuRemoveFavorite")
            : t("library.menuAddFavorite"),
          onSelect: () => toggleFavorite(host.id),
        },
        ...(action ? [
          { label: action.isPinned ? l.unpin : l.pin, onSelect: action.toggle },
          { label: l.previous, disabled: action.first, onSelect: () => action.move(-1) },
          { label: l.next, disabled: action.last, onSelect: () => action.move(1) },
        ] : []),
        {
          label: t("library.menuDuplicate"),
          // Reuse display preferences without cloning identity, pin, endpoint
          // or authentication details. A new target must pass the same checks.
          onSelect: () => {
            const source = draftFromHost(host);
            setHostDialog({
              ...draftFromHost(null, { protocol: source.protocol, port: source.port }),
              friendlyName: t("library.copyName", { name: host.friendlyName }),
              groupId: source.groupId,
              tagIds: source.tagIds,
              osHint: source.osHint,
              qualityPref: source.qualityPref,
              scalingMode: source.scalingMode,
              keyboardMode: source.keyboardMode,
            });
          },
        },
        {
          label: t("library.menuWake"),
          disabled: !host.wolMac,
          // A greyed-out row with no reason is a dead end: the person cannot
          // tell whether the app has forgotten something, whether there is
          // something to do first, or whether the row is simply broken. This
          // host has no MAC address, and that is the whole reason.
          disabledReason: host.wolMac ? undefined : t("library.wakeNeedsMac"),
          onSelect: () => {
            // The message waits for the packet to have been sent. The Rust side
            // refuses when the host has no MAC address stored, and the old code
            // said "Magic packet sent" whether or not that had happened.
            void wakeHost(host.id)
              .then(() => push("info", t("library.magicPacketSent", { name: host.friendlyName })))
              .catch((err: unknown) =>
                push(
                  "danger",
                  t("library.wakeFailed", {
                    name: host.friendlyName,
                    reason: describeError(err),
                  }),
                ),
              );
          },
        },
        {
          // Thumbnails are captured by the SESSION window (capture_thumbnail
          // takes a raw RGBA body, not a host id), so from here we can only
          // re-read what the store already has.
          label: t("library.menuReloadThumbnail"),
          onSelect: () => refreshThumbnail(host.id),
        },
        {
          // A changed server key is a deliberate hard stop that cannot be
          // clicked through, so without this a legitimately rebuilt machine, // new TLS certificate or new RA2 key, would be permanently
          // unreachable. Forgetting returns it to first-contact state, where the
          // usual "Trust this computer" prompt applies.
          label: t("library.menuForgetKey"),
          onSelect: () => setForgetAsk(host),
        },
        {
          label: t.plural("library.menuDelete", 1),
          danger: true,
          separatorAbove: true,
          // The same question the sidebar's trash button asks. Deleting from
          // here used to be a single click plus an Undo that could not restore
          // the saved password, which is the one part of a host that cannot be
          // rebuilt from the profile; the confirmation is the last moment where
          // that is still true.
          onSelect: () => setDeleteAsk([host]),
        },
      ];
    },
    [allowMultiple, tabbed, connectHost, editHost, wakeHost, refreshThumbnail, push, t, toggleFavorite, order, l, copyId],
  );

  // ------------------------------------------------------------ render

  const gridClass = classNames("host-grid", settings.compact && "is-compact");

  if (ipcMismatch) {
    return (
      <div className="flex h-full items-center justify-center bg-canvas p-6" role="alertdialog" aria-modal="true">
        <div className="max-w-lg rounded-lg border border-subtle bg-raised p-6 text-center">
          <h1 className="text-lg font-semibold text-primary">{t("ipc.mismatchTitle")}</h1>
          <p className="mt-3 text-sm text-secondary">
            {t("ipc.mismatch", {
              webview: ipcMismatch.webview,
              shell: ipcMismatch.shell,
            })}
          </p>
          <button
            type="button"
            className="btn-primary mt-5 px-5 py-2"
            onClick={() => {
              void relaunch().catch(() => window.location.reload());
            }}
          >
            {t("ipc.restart")}
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="support-workspace flex h-full flex-col bg-canvas">
      <header className="support-header border-b border-subtle bg-surface" data-dashboard={selection.kind === "dashboard"}>
        <div className="support-brand" role="img" aria-label={lang === "ar" ? "أوراكس ديســـك" : "OraxDesk"}>
          <Wordmark />
        </div>
        {selection.kind !== "dashboard" && <DeviceIdentityChip toolbar />}
        <div className="support-search flex min-w-0">
          <QuickConnect
            hosts={hosts}
            discovered={discovered}
            recents={settings.quickConnectHistory}
            inputRef={quickConnectRef}
            focusRef={focusQuickMode}
            onConnectHost={connectHost}
            onConnectAddress={connectAdHocResolved}
            resolving={resolving}
            cancelLookup={cancelLookup}
            onRemember={rememberQuickConnect}
            onSearch={searchDevices}
            shortcut={quickConnectShortcutLabel(settings.quickConnectShortcut)}
            embedded
            showSupport={false}
          />
        </div>
        <div className="support-header-actions flex items-center justify-end gap-2">
          <button type="button" className="support-add-device btn-primary"
            onClick={() => setHostDialog(draftFromHost(null))}>
            <IconPlus size={17} />
            {l.add}
          </button>
          <button
            type="button"
            aria-label={t("library.importRdp")}
            title={t("library.importRdp")}
            className="support-import-rdp btn-secondary"
            onClick={importRdp}
          >
            <IconFile size={17} />
            <span>{t("library.importRdp")}</span>
          </button>
        </div>
      </header>

      {/* `relative` anchors the floating selection bar: it must NOT be part of
          the flow, or appearing on the first click would push every tile down
          by its height and land the second click of a Shift-range on the wrong
          row. */}
      <div className="relative flex min-h-0 flex-1">
        <Sidebar
          sessionCount={live.length}
          hosts={hosts}
          groups={groups}
          nearbyCount={unsavedDiscovered.length}
          selection={selection}
          onSelect={navigate}
          onNewGroup={() => setNamePrompt("group")}
          onOpenPreferences={onOpenPreferences}
          onGroupContextMenu={(group, x, y) => setGroupMenu({ group, x, y })}
          dragging={drag !== null}
          dropOverKey={drag?.over ?? null}
          actions={
            <SidebarDeleteButton
              targets={deletion.targets}
              onAsk={() => setDeleteAsk(deletion.targets)}
            />
          }
          footer={<HelpCenter openMachine={(options, title) => openSession(options, title, undefined, true)}
            openInvitationTab={tabbed ? mountSessionTab : undefined} />}
        />

        <main
          ref={containerRef}
          onPointerDown={activityPage ? undefined : onPointerDown}
          // select-none on the whole pane, not just the tiles: a marquee that
          // starts on a heading or on the empty-state copy would otherwise
          // drag a text highlight along with the rectangle.
          className="support-main min-w-0 flex-1 select-none overflow-y-auto"
          aria-label={t("library.hosts")}
          aria-busy={loading || retryingLibrary}
        >
          {loading ? (
            <div className={gridClass} style={gridCap(8, settings.compact)}>
              {Array.from({ length: 8 }, (_, i) => (
                <TileSkeleton key={i} />
              ))}
            </div>
          ) : loadFailed && hosts.length === 0 ? (
            /*
              A failed read is not an empty library. Showing "How do you want
              to start?" here told the person their machines were gone when
              the app had simply not managed to ask the store, and offered
              them a scan or a new host as if nothing had ever been saved.
            */
            <EmptyState
              icon={<IconAlert size={56} />}
              title={t("library.loadFailedTitle")}
              body={t("library.loadFailedBody")}
              primary={{
                label: t(retryingLibrary ? "library.loadRetrying" : "library.loadFailedRetry"),
                onClick: () => void retryLibrary(),
                disabled: retryingLibrary,
              }}
            />
          ) : (
            <>
              {loadFailed || metadataFailed ? (
                <div className="mb-4 flex flex-wrap items-center gap-3 rounded-md border border-subtle bg-raised p-3 text-sm text-secondary">
                  <IconAlert size={18} aria-hidden="true" />
                  <p role="status" className="min-w-0 grow">{t(loadFailed ? "library.staleList" : "library.staleMetadata")}</p>
                  <button
                    type="button"
                    className="btn-secondary ms-auto"
                    disabled={retryingLibrary}
                    onClick={() => void retryLibrary()}
                  >
                    {t(retryingLibrary ? "library.loadRetrying" : "library.loadFailedRetry")}
                  </button>
                </div>
              ) : null}
              {selection.kind === "dashboard" ? (
                <SupportDashboard order={order} hosts={orderedHosts} groups={groups} statuses={statuses}
                  onConnect={connectHost} onEdit={editHost} onDetails={h => setDetailsId(h.id)}
                  onMenu={openCtxMenu}
                  onFavorite={toggleFavorite} onNavigate={kind => navigate({ kind })}
                  onQuick={p => focusQuickMode.current?.("connect", p)}>
                  <SupportActivity mode="dashboard" onConnect={connectHost} onQuickConnect={focusQuickConnect} onNavigate={kind => navigate({ kind })} />
                </SupportDashboard>
              ) : selection.kind === "active" || selection.kind === "history" ? (
                <SupportActivity mode={selection.kind} onConnect={connectHost} onQuickConnect={focusQuickConnect} onNavigate={kind => navigate({ kind })} />
              ) : selection.kind !== "nearby" ? (
                <>
                  <h1 className="mb-4 break-words text-2xl font-semibold text-primary">
                    {selection.kind === "favorites" ? t("common.favorites") : selection.kind === "recents" ? t("common.recents")
                      : selection.kind === "group" ? groups.find(g => g.id === selection.id)?.name : l.devices}
                    <span className="ms-2 text-sm font-normal text-secondary">{visibleHosts.length}</span>
                  </h1>
                  <DeviceFiltersBar filters={filters} isFavorites={selection.kind === "favorites"} change={next => {
                    clearSelection();
                    setFilters(next);
                  }}>
                    <div className="ms-auto flex overflow-hidden rounded-sm border border-subtle" role="group" aria-label={t("library.viewMode")}>
                      <button
                        type="button"
                        aria-label={t("library.gridView")}
                        aria-pressed={settings.libraryView === "grid"}
                        className={classNames("p-2", settings.libraryView === "grid" ? "bg-accent text-accent-fg" : "text-secondary hover:bg-inset")}
                        onClick={() => update({ libraryView: "grid" })}
                      >
                        <IconGrid size={16} />
                      </button>
                      <button
                        type="button"
                        aria-label={t("library.listView")}
                        aria-pressed={settings.libraryView === "list"}
                        className={classNames("p-2", settings.libraryView === "list" ? "bg-accent text-accent-fg" : "text-secondary hover:bg-inset")}
                        onClick={() => update({ libraryView: "list" })}
                      >
                        <IconList size={16} />
                      </button>
                    </div>
                  </DeviceFiltersBar>
                  {visibleHosts.length === 0 && (filters.protocol !== "all" || filters.status !== "all") ? (
                    <EmptyState title={l.noMatches} primary={{label: l.reset, onClick: () => navigate(selection)}} />
                  ) : visibleHosts.length === 0 && search.trim() ? (
                    <EmptyState
                      title={t("library.noMatch", { search: search.trim() })}
                      primary={!parseDeviceEntry(search).ok ? undefined : {
                        label: t("library.addAsHost", { search: search.trim() }),
                        onClick: () =>
                          setHostDialog(draftFromHost(null, { address: search.trim(), friendlyName: search.trim() })),
                      }}
                    />
                  ) : visibleHosts.length === 0 && selection.kind === "group" ? (
                    /*
                      A group with no members used to render as a blank pane:
                      the grid was simply empty, with nothing saying whether the
                      group was empty, the read had failed or the tiles were
                      still loading. The tag filter is excluded because with it
                      on, "this group is empty" may be false: the hosts exist and
                      are filtered out.
                    */
                    <EmptyState
                      icon={<IconMonitor size={48} />}
                      title={t("library.groupEmpty", {
                        group: groups.find((g) => g.id === selection.id)?.name ?? "",
                      })}
                      body={t("library.groupEmptyBody")}
                    />
                  ) : visibleHosts.length === 0 && (selection.kind === "favorites" || selection.kind === "recents") ? (
                    <EmptyState
                      title={t(selection.kind === "favorites" ? "library.noFavorites" : "library.noRecents")}
                      primary={{ label: t("library.showAllDevices"), onClick: () => navigate({ kind: "all" }) }}
                    />
                  ) : settings.libraryView === "grid" ? (
                    <VirtualHostGrid
                      hosts={visibleHosts}
                      statuses={statuses}
                      scrollerRef={containerRef}
                      compact={settings.compact}
                      showProtocol={showProtocol}
                      selectedIds={selectedIds}
                      onConnect={connectHost}
                      onEdit={editHost}
                      onWake={wakeFromTile}
                      onContextMenu={openCtxMenu}
                    />
                  ) : (
                    <HostListView
                      hosts={visibleHosts}
                      statuses={statuses}
                      groups={groups}
                      tags={tags}
                      selectedIds={selectedIds}
                      showProtocol={showProtocol}
                      scrollerRef={containerRef}
                      onConnect={connectHost}
                      onContextMenu={(e, h) => {
                        e.preventDefault();
                        openCtxMenu(e, h);
                      }}
                    />
                  )}
                </>
              ) : null}

              {showNearbyBand ? (
                <section className="mt-6" aria-label={t("library.nearbyHeading")}>
                  <h2 className="mb-3 text-2xs font-semibold uppercase tracking-wider text-tertiary">
                    {t("library.nearbyHeading")}
                  </h2>
                  <div className={gridClass} style={gridCap(unsavedDiscovered.length, settings.compact)}>
                    {unsavedDiscovered.map((d) => (
                      <DiscoveredTile
                        key={d.id}
                        host={d}
                        onAdd={() => saveDiscovered(d)}
                        onEdit={() => addDiscovered(d)}
                        onConnect={() => {
                          // The same path a quick connect takes, so the
                          // address is remembered in the recents list like
                          // every other ad-hoc connection.
                          connectAdHocResolved(d.protocol ?? "vnc", d.address, d.port);
                          rememberQuickConnect(
                            formatTarget(d.protocol ?? "vnc", d.address, d.port),
                          );
                        }}
                      />
                    ))}
                  </div>
                </section>
              ) : selection.kind === "nearby" && unsavedDiscovered.length === 0 ? (
                <EmptyState
                  icon={<IconZap size={48} />}
                  title={t("library.nothingDiscovered")}
                  body={t("library.nothingDiscoveredBody")}
                  primary={{ label: t("library.scanThisNetwork"), onClick: () => void startScan().catch((err: unknown) => push("danger", describeError(err))) }}
                  secondary={{ label: t("library.addManually"), onClick: () => setHostDialog(draftFromHost(null)) }}
                />
              ) : null}
            </>
          )}
        </main>

        {/* Two or more only: with a single host selected the bar is noise, and
            everything on it is already on that host's own tile or its
            right-click menu. */}
        {selectedIds.size > 1 ? (
          <SelectionBar
            count={selectedIds.size}
            groups={groups}
            tags={tags}
            onMoveToGroup={(gid) =>
              dropOnTarget([...selectedIds], gid === null ? { kind: "ungroup" } : { kind: "group", id: gid })
            }
            onAddTag={(tid) => dropOnTarget([...selectedIds], { kind: "tag", id: tid })}
            onClear={clearSelection}
          />
        ) : null}
      </div>

      {/* Overlays */}
      {marquee ? (
        <div
          className="pointer-events-none fixed z-40 rounded-xs border border-accent bg-accent/15"
          style={{
            left: marquee.left,
            top: marquee.top,
            width: marquee.right - marquee.left,
            height: marquee.bottom - marquee.top,
          }}
        />
      ) : null}
      {/* The dragged stack follows the pointer. `pointer-events: none` is not
          decoration: the drop target is found with elementFromPoint, and a
          ghost that could be hit would always be the answer. */}
      {drag ? (
        <div
          className="pointer-events-none fixed z-50 flex items-center gap-2 rounded-pill border border-subtle bg-raised px-2.5 py-1 text-xs font-medium text-primary shadow-(--shadow-pop)"
          style={{ left: drag.x + 14, top: drag.y + 14 }}
        >
          <IconMonitor size={13} className="text-tertiary" />
          {drag.ids.length === 1 ? hostName(drag.ids[0]) : t.plural("library.hostsCount", drag.ids.length)}
        </div>
      ) : null}
      {localOffline && (
        <p role="status" className="flex shrink-0 items-center gap-2 border-t border-subtle bg-surface px-4 py-2 text-xs text-secondary">
          <IconAlert size={16} className="shrink-0 text-warning" />
          {l.offline}
        </p>
      )}
      {details && (
        <DeviceDetails host={details} status={statuses.get(details.id)} group={groups.find(g => g.id === details.groupId)?.name}
          onClose={() => setDetailsId(null)} onCopy={() => void copyId(details)}
          onEdit={() => { setDetailsId(null); editHost(details); }}
          onConnect={() => { setDetailsId(null); connectHost(details); }} />
      )}
      {forgetAsk && (
        <Dialog title={l.confirmation} onClose={() => setForgetAsk(null)} width={440}>
          <p className="break-words font-medium"><bdi>{forgetAsk.friendlyName}</bdi></p>
          <p className="mt-2 text-sm text-secondary">{l.confirmBody}</p>
          <div className="mt-4 flex flex-wrap justify-end gap-2">
            <button className="btn-secondary" data-autofocus type="button" onClick={() => setForgetAsk(null)}>{t("host.cancel")}</button>
            <button className="btn-secondary text-danger" type="button" onClick={() => {
              const host = forgetAsk;
              setForgetAsk(null);
              void forgetCertificate(host.address, host.port).then(
                () => push("info", t("library.forgotKey", { name: host.friendlyName })),
                (error: unknown) => push("danger", t("library.forgetKeyFailed", {
                  name: host.friendlyName, reason: describeError(error),
                })),
              );
            }}>{t("library.menuForgetKey")}</button>
          </div>
        </Dialog>
      )}
      {ctxMenu ? (
        <ContextMenu
          x={ctxMenu.x}
          y={ctxMenu.y}
          items={
            selectedIds.size > 1 && selectedIds.has(ctxMenu.host.id)
              ? multiMenuItems([...selectedIds])
              : menuItemsFor(ctxMenu.host)
          }
          onClose={() => setCtxMenu(null)}
        />
      ) : null}
      {groupMenu ? (
        <ContextMenu
          x={groupMenu.x}
          y={groupMenu.y}
          items={groupMenuItems(groupMenu.group)}
          onClose={() => setGroupMenu(null)}
        />
      ) : null}
      {paletteOpen ? (
        <CommandPalette
          hosts={hosts}
          actions={paletteActions}
          onConnect={connectHost}
          onClose={() => setPaletteOpen(false)}
        />
      ) : null}
      {hostDialog ? (
        <HostDialog
          draft={hostDialog}
          groups={groups}
          tags={tags}
          existingHosts={hosts}
          onSave={saveDraft}
          onClose={() => setHostDialog(null)}
        />
      ) : null}
      {namePrompt ? (
        <NamePromptDialog
          kind={namePrompt}
          onSubmit={(name, color) => {
            const kind = namePrompt;
            const created = kind === "group" ? saveGroup({ name }) : saveTag({ name, color });
            // A failure here used to be invisible: the dialog closed, nothing
            // appeared in the sidebar, and the only trace was a console
            // warning nobody sees in a packaged app.
            void created.then(
              () =>
                push(
                  "success",
                  kind === "group"
                    ? t("library.groupCreated", { name })
                    : t("library.tagCreated", { name }),
                ),
              (err: unknown) =>
                push(
                  "danger",
                  kind === "group"
                    ? t("library.groupCreateFailed", { reason: String(err) })
                    : t("library.tagCreateFailed", { reason: String(err) }),
                ),
            );
            setNamePrompt(null);
          }}
          onClose={() => setNamePrompt(null)}
        />
      ) : null}
      {deleteAsk ? (
        <DeleteHostsDialog
          hosts={deleteAsk}
          onCancel={() => setDeleteAsk(null)}
          onConfirm={() => {
            // The question is closed before the work starts: the dialog is the
            // question, and the toast is the answer.
            const doomed = deleteAsk;
            setDeleteAsk(null);
            void deleteHosts(doomed);
          }}
        />
      ) : null}
      {vaultPrompt ? (
        <UnlockVaultPrompt
          pendingSave
          onDone={() => {
            void vaultPrompt.retry().finally(() => setVaultPrompt(null));
          }}
          onCancel={() => {
            setVaultPrompt(null);
            vaultPrompt.cancel();
          }}
        />
      ) : null}
    </div>
  );
}

// ----------------------------------------------------------- virtualized grid

/**
 * The saved-host grid, windowed by whole rows.
 *
 * The CSS still decides the columns (`.host-grid` is `auto-fit`); this only
 * reads the resolved width to know how many rows exist, then mounts the rows
 * the scroller can show plus two of overscan on either side. The spacers stand
 * in for the rows that are not mounted, using the measured tile height, so the
 * scrollbar and every scroll offset are the same as the un-windowed grid's.
 *
 * Whole rows, not individual tiles: tab order stays row-major, a row is one
 * tile height even when it is the last, partial one, and the drag pipeline's
 * rectangle queries see an ordinary grid. The focused host's row is kept
 * mounted even when it is outside the window (see `usePinnedFocus`), so
 * scrolling with a tile focused cannot drop the keyboard onto `<body>`.
 */
function VirtualHostGrid({
  hosts,
  statuses,
  scrollerRef,
  compact,
  showProtocol,
  selectedIds,
  onConnect,
  onEdit,
  onWake,
  onContextMenu,
}: {
  hosts: HostProfile[];
  statuses: Map<string, DeviceStatus>;
  scrollerRef: React.RefObject<HTMLDivElement | null>;
  compact: boolean;
  showProtocol?: boolean;
  selectedIds: ReadonlySet<string>;
  onConnect: (h: HostProfile) => void;
  onEdit: (h: HostProfile) => void;
  onWake: (h: HostProfile) => void;
  onContextMenu: (e: React.MouseEvent, h: HostProfile) => void;
}): ReactNode {
  const shellRef = useRef<HTMLDivElement | null>(null);
  const gridRef = useRef<HTMLDivElement | null>(null);
  const [width, setWidth] = useState(0);

  const density = compact ? "compact" : "normal";
  const gap = TILE_GAP[density];
  const rowHeight = useMeasuredRowHeight(gridRef, "[data-host-id]", compact ? 220 : 280);
  const viewport = useScrollWindow(scrollerRef, gridRef, rowHeight + gap);
  const focus = usePinnedFocus(gridRef);

  /*
    The shell is the max width `gridCap` already imposed on the old grid: a
    one-host library must not stretch its tile across the window. Measuring it
    rather than the pane means the column count is derived from exactly the
    box the CSS is laying out in.
  */
  useLayoutEffect(() => {
    const el = shellRef.current;
    if (!el) return;
    const measure = (): void => {
      // A fractional width, unlike `clientWidth`: the auto-fit threshold is
      // exact, and rounding a 515.6px pane to 516 would claim a second column
      // that the CSS does not have.
      const next = el.getBoundingClientRect().width;
      setWidth((prev) => (Math.abs(prev - next) < 0.01 ? prev : next));
    };
    measure();
    // The observer catches a pane resize, and the window event is the fallback
    // for a webview without one (the same bargain as the thumbnail gate).
    window.addEventListener("resize", measure);
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      observer = new ResizeObserver(measure);
      observer.observe(el);
    }
    return () => {
      window.removeEventListener("resize", measure);
      observer?.disconnect();
    };
  }, []);

  const columns = gridColumns({
    width,
    minTileWidth: TILE_MIN_WIDTH[density],
    gap,
    itemCount: hosts.length,
  });

  const range = virtualWindow({
    itemCount: hosts.length,
    columns,
    rowHeight,
    gap,
    viewportHeight: viewport.viewportHeight,
    scrollTop: viewport.scrollTop,
    overscanRows: GRID_OVERSCAN_ROWS,
  });

  const indexById = useMemo(() => {
    const map = new Map<string, number>();
    hosts.forEach((h, i) => map.set(h.id, i));
    return map;
  }, [hosts]);
  const focusedIndex = focus.focusedId === null ? undefined : indexById.get(focus.focusedId);
  const pinnedRow = focusedIndex === undefined ? null : Math.floor(focusedIndex / columns);

  /** Row indices to mount: the window plus the focused host's row, if apart. */
  const rows: number[] = [];
  for (let row = range.firstRow; row < range.lastRow; row++) rows.push(row);
  if (pinnedRow !== null && (pinnedRow < range.firstRow || pinnedRow >= range.lastRow)) {
    rows.push(pinnedRow);
    // Sorted so the DOM order, and with it the tab order, stays the display
    // order. A pinned row above the window must come before it, not after.
    rows.sort((a, b) => a - b);
  }

  const strips: ReactNode[] = [];
  let nextRow = 0;
  for (const row of rows) {
    if (row > nextRow) {
      strips.push(
        <div
          key={`gap-${nextRow}`}
          // A spacer is layout, not content: it must not be announced and must
          // not become a tab stop.
          aria-hidden="true"
          style={{ gridColumn: "1 / -1", height: rowsHeight(row - nextRow, rowHeight, gap) }}
        />,
      );
    }
    const first = row * columns;
    const last = Math.min(hosts.length, first + columns);
    for (let i = first; i < last; i++) {
      const h = hosts[i];
      strips.push(
        <HostTile
          key={h.id}
          host={h}
          status={statuses.get(h.id)}
          selected={selectedIds.has(h.id)}
          showProtocol={showProtocol}
          onConnect={() => onConnect(h)}
          onEdit={() => onEdit(h)}
          onWake={() => onWake(h)}
          onContextMenu={(e) => {
            e.preventDefault();
            onContextMenu(e, h);
          }}
        />,
      );
    }
    nextRow = row + 1;
  }
  if (nextRow < range.rowCount) {
    strips.push(
      <div
        key={`gap-${nextRow}`}
        aria-hidden="true"
        style={{
          gridColumn: "1 / -1",
          height: rowsHeight(range.rowCount - nextRow, rowHeight, gap),
        }}
      />,
    );
  }

  return (
    <div ref={shellRef} style={gridCap(hosts.length, compact)}>
      <div
        ref={gridRef}
        className={classNames("host-grid", compact && "is-compact")}
        /*
          Pin the resolved track count. Leaving `auto-fit` in charge of a
          window that happens to contain only the last, partial row would
          collapse the empty tracks and stretch those two tiles to full width,
          which is both a different picture from the same row when it is fully
          windowed and a different measured row height.
        */
        style={{ gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))` }}
        onFocusCapture={focus.onFocusCapture}
        onBlurCapture={focus.onBlurCapture}
      >
        {strips}
      </div>
    </div>
  );
}

// -------------------------------------------------------------- selection bar

/**
 * What to do with the hosts that are selected, without dragging them anywhere.
 *
 * The drag onto the sidebar is the quick route, but it is invisible until you
 * try it, and it is awkward with a trackpad on a long list. This bar states
 * plainly what is selected and offers the same two writes.
 *
 * It floats over the bottom of the grid rather than sitting above it. In the
 * flow it would appear on the first click of a Shift-range and push every tile
 * down by its own height, so the second click would land on the wrong row.
 * Bottom RIGHT, because the toast shelf owns bottom centre.
 */
function SelectionBar({
  count,
  groups,
  tags,
  onMoveToGroup,
  onAddTag,
  onClear,
}: {
  count: number;
  groups: { id: string; name: string }[];
  tags: { id: string; name: string; color: string }[];
  onMoveToGroup: (groupId: string | null) => void;
  onAddTag: (tagId: string) => void;
  onClear: () => void;
}): ReactNode {
  const t = useT();
  return (
    <div
      className="fade-in absolute bottom-4 end-4 z-30 flex max-w-[calc(100%-2rem)] flex-wrap items-center gap-2 rounded-md border border-strong bg-raised/95 px-3 py-2 text-sm shadow-(--shadow-pop) backdrop-blur-sm"
    >
      {/* Only the count is a live region. Wrapping the selects in one would
          have a screen reader re-read every control each time the count
          changed, which during a marquee is constantly. */}
      <span className="font-medium text-primary" role="status">
        {t.plural("library.selectedCount", count)}
      </span>
      <span className="hidden text-xs text-tertiary lg:inline">
        {t("library.dragHint")}
      </span>
      <label className="flex items-center gap-1.5 text-xs text-secondary">
        {t("host.group")}
        <Select
          wrapperClassName="!inline-block"
          className="!w-auto !py-1 text-xs"
          aria-label={t("library.moveToGroupAria")}
          value=""
          onChange={(e) => {
            const v = e.target.value;
            if (v) onMoveToGroup(v === "__none__" ? null : v);
            e.target.value = "";
          }}
        >
          <option value="">{t("library.moveTo")}</option>
          {groups.map((g) => (
            <option key={g.id} value={g.id}>
              {g.name}
            </option>
          ))}
          <option value="__none__">{t("host.noGroup")}</option>
        </Select>
      </label>
      <label className="flex items-center gap-1.5 text-xs text-secondary">
        {t("host.tags")}
        <Select
          wrapperClassName="!inline-block"
          className="!w-auto !py-1 text-xs"
          aria-label={t("library.addTagAria")}
          value=""
          onChange={(e) => {
            const v = e.target.value;
            if (v) onAddTag(v);
            e.target.value = "";
          }}
        >
          <option value="">{t("library.addTag")}</option>
          {tags.map((tag) => (
            <option key={tag.id} value={tag.id}>
              {tag.name}
            </option>
          ))}
        </Select>
      </label>
      <button type="button" className="btn-secondary ms-auto !py-1 !text-xs" onClick={onClear}>
        {t("library.clearSelection")}
      </button>
    </div>
  );
}

// ------------------------------------------------------------------ list view

function HostListView({
  hosts,
  statuses,
  groups,
  tags,
  selectedIds,
  onConnect,
  onContextMenu,
  showProtocol,
  scrollerRef,
}: {
  hosts: HostProfile[];
  statuses: Map<string, DeviceStatus>;
  groups: { id: string; name: string }[];
  tags: { id: string; name: string; color: string }[];
  selectedIds: ReadonlySet<string>;
  onConnect: (h: HostProfile) => void;
  onContextMenu: (e: React.MouseEvent, h: HostProfile) => void;
  /** The library pane's scroller; windowing follows its scrollTop. */
  scrollerRef: React.RefObject<HTMLDivElement | null>;
  /** The library holds more than one protocol, so the column earns its width. */
  showProtocol?: boolean;
}): ReactNode {
  const { t } = useI18n();
  const labels = useLibraryLabels();
  const tbodyRef = useRef<HTMLTableSectionElement | null>(null);
  const rowHeight = useMeasuredRowHeight(tbodyRef, "tr[data-host-id]", 37);
  const viewport = useScrollWindow(scrollerRef, tbodyRef, rowHeight);
  const focus = usePinnedFocus(tbodyRef);

  const range = virtualWindow({
    itemCount: hosts.length,
    // One host per row. Keeping the table's own row layout is what preserves
    // its column alignment, sorting semantics and screen-reader table model.
    columns: 1,
    rowHeight,
    viewportHeight: viewport.viewportHeight,
    scrollTop: viewport.scrollTop,
    overscanRows: LIST_OVERSCAN_ROWS,
  });

  const indexById = useMemo(() => {
    const map = new Map<string, number>();
    hosts.forEach((h, i) => map.set(h.id, i));
    return map;
  }, [hosts]);
  const focusedIndex = focus.focusedId === null ? undefined : indexById.get(focus.focusedId);
  const pinnedRow = focusedIndex === undefined ? null : focusedIndex;

  const rows: number[] = [];
  for (let row = range.firstRow; row < range.lastRow; row++) rows.push(row);
  if (pinnedRow !== null && (pinnedRow < range.firstRow || pinnedRow >= range.lastRow)) {
    rows.push(pinnedRow);
    rows.sort((a, b) => a - b);
  }

  /*
    The table has one column per header cell. Spacer rows use `colSpan` so the
    table layout does not invent a narrow first column for them.
  */
  const columnCount = showProtocol ? 7 : 6;
  const strips: ReactNode[] = [];
  let nextRow = 0;
  const spacer = (rowsSkipped: number): ReactNode => (
    <tr key={`gap-${nextRow}`} aria-hidden="true">
      <td
        colSpan={columnCount}
        style={{ height: rowsHeight(rowsSkipped, rowHeight), padding: 0, border: 0 }}
      />
    </tr>
  );
  for (const row of rows) {
    if (row > nextRow) strips.push(spacer(row - nextRow));
    const h = hosts[row];
    strips.push(
      <HostRow
        key={h.id}
        host={h}
        status={statuses.get(h.id)}
        groups={groups}
        tags={tags}
        selected={selectedIds.has(h.id)}
        showProtocol={showProtocol}
        onConnect={onConnect}
        onContextMenu={onContextMenu}
      />,
    );
    nextRow = row + 1;
  }
  if (nextRow < range.rowCount) strips.push(spacer(range.rowCount - nextRow));

  return (
    <div className="select-none overflow-x-auto rounded-md border border-subtle bg-surface">
      <table className="w-full border-collapse text-sm">
        <thead>
          <tr className="border-b border-subtle text-start text-xs text-tertiary">
            <th className="px-3 py-2 font-medium">{t("host.name")}</th>
            <th className="px-3 py-2 font-medium">{t("host.address")}</th>
            <th className="px-3 py-2 font-medium">{t("host.group")}</th>
            <th className="px-3 py-2 font-medium">{t("host.tags")}</th>
            {showProtocol ? <th className="px-3 py-2 font-medium">{t("library.colProtocol")}</th> : null}
            <th className="px-3 py-2 font-medium">{t("host.os")}</th>
            <th className="px-3 py-2 font-medium">{labels.last}</th>
          </tr>
        </thead>
        {/*
          Every visible row is still a real `<tr>` in a real `<tbody>`: the
          spacer rows around them stand in for the ones that are not mounted,
          so the table's own height, scroll position and column layout are
          unchanged. Focus is pinned exactly as in the grid, but one row is one
          machine here, so a pinned row is one host rather than a whole row of
          tiles.
        */}
        <tbody
          ref={tbodyRef}
          onFocusCapture={focus.onFocusCapture}
          onBlurCapture={focus.onBlurCapture}
        >
          {strips}
        </tbody>
      </table>
    </div>
  );
}

/**
 * One table row.
 *
 * Its own component so the live-session hook can follow this host's key only;
 * a hook cannot be called inside the map, and reading the whole session
 * registry here would have re-rendered every row on every stats tick.
 */
function HostRow({
  host: h,
  status,
  groups,
  tags,
  selected,
  showProtocol,
  onConnect,
  onContextMenu,
}: {
  host: HostProfile;
  status?: DeviceStatus;
  groups: { id: string; name: string }[];
  tags: { id: string; name: string; color: string }[];
  selected: boolean;
  showProtocol?: boolean;
  onConnect: (h: HostProfile) => void;
  onContextMenu: (e: React.MouseEvent, h: HostProfile) => void;
}): ReactNode {
  const activity = useTileActivity(h.id);
  const { t, lang } = useI18n();
  const labels = useLibraryLabels();
  return (
    <tr
      data-host-id={h.id}
      tabIndex={0}
      /*
        No `aria-selected` on this row.

        `aria-selected` is only valid inside a grid or a treegrid, and
        this is a plain table: the attribute meant nothing to a screen
        reader and meant something FALSE to a validator. The table
        keeps its table semantics rather than pretending to be a grid
        it does not implement the keyboard model of, and the state is
        carried by the row's own name instead, so a selected row says
        so. `aria-current` is the state that IS valid on a row.
      */
      aria-current={selected ? "true" : undefined}
      className={classNames(
        "cursor-default border-b border-subtle last:border-b-0",
        selected ? "bg-accent/12" : "hover:bg-inset/60",
      )}
      onDoubleClick={() => onConnect(h)}
      onContextMenu={(e) => onContextMenu(e, h)}
      onKeyDown={(e) => {
        if (e.target === e.currentTarget && e.key === "Enter") onConnect(h);
      }}
    >
      <td className="px-3 py-2">
        <span className="flex items-center gap-2">
          <StatusDot status={status} />
          {h.favorite && <IconStar size={14} className="shrink-0 fill-current text-accent" />}
          <button type="button" className="whitespace-nowrap font-medium text-primary hover:text-accent"
            aria-label={t("host.connectAria", { name: h.friendlyName })} onClick={() => onConnect(h)}
            onDoubleClick={e => e.stopPropagation()}><bdi>{h.friendlyName}</bdi></button>
          <button type="button" className="support-icon ms-auto" title={labels.more} aria-haspopup="menu"
            aria-label={labels.more + " · " + h.friendlyName} onClick={e => onContextMenu(e, h)}
            onDoubleClick={e => e.stopPropagation()}><IconMore size={16} /></button>
          {selected ? <span className="sr-only"> {t("library.rowSelected")}</span> : null}
        </span>
      </td>
      <td className="mono px-3 py-2 text-secondary">
        <bdi dir="ltr">{addressLabel(h)}</bdi>
        <RowBandwidth bandwidth={activity.bandwidth} />
      </td>
      <td className="px-3 py-2 text-secondary">
        {groups.find((g) => g.id === h.groupId)?.name ?? "-"}
      </td>
      <td className="px-3 py-2">
        <span className="flex gap-1">
          {h.tags.map((tid) => {
            const tag = tags.find((x) => x.id === tid);
            return tag ? (
              <span
                key={tid}
                className="rounded-pill px-1.5 py-px text-2xs font-medium text-white"
                style={{ background: tag.color }}
              >
                {tag.name}
              </span>
            ) : null;
          })}
        </span>
      </td>
      {showProtocol ? (
        <td className="px-3 py-2 text-secondary">{protocolLabel(h.protocol)}</td>
      ) : null}
      <td className="px-3 py-2 text-secondary">{osLabel(h.osHint, t)}</td>
      <td className="px-3 py-2 text-secondary">{timeAgo(h.lastConnected, t, lang)}</td>
    </tr>
  );
}

/** Compact `↓/↑` for a row with fresh session stats (no sparkline in the table). */
function RowBandwidth({
  bandwidth,
}: {
  bandwidth: { rx: number; tx: number } | null;
}): ReactNode {
  if (!bandwidth) return null;
  return (
    <span className="ms-2 whitespace-nowrap text-2xs text-tertiary [font-variant-numeric:tabular-nums]">
      ↓ {formatBps(bandwidth.rx)} ↑ {formatBps(bandwidth.tx)}
    </span>
  );
}

// ------------------------------------------------------------- name prompt

const TAG_COLORS = ["#e5544b", "#e5a53a", "#34c26b", "#4f8ef7", "#8a63e8", "#e560a8"];

function NamePromptDialog({
  kind,
  onSubmit,
  onClose,
}: {
  kind: "group" | "tag";
  onSubmit: (name: string, color: string) => void;
  onClose: () => void;
}): ReactNode {
  const [name, setName] = useState("");
  const [color, setColor] = useState(TAG_COLORS[3]);
  const t = useT();
  const lang = useLang();
  const colorRefs = useRef<Array<HTMLButtonElement | null>>([]);
  return (
    <Dialog
      title={kind === "group" ? t("library.newGroup") : t("library.newTag")}
      onClose={onClose}
      width={400}
    >
      <form
        className="space-y-4"
        onSubmit={(e) => {
          e.preventDefault();
          if (name.trim()) onSubmit(name.trim(), color);
        }}
      >
        <input
          data-autofocus
          className="field"
          placeholder={kind === "group" ? t("library.groupPlaceholder") : t("library.tagPlaceholder")}
          aria-label={kind === "group" ? t("library.groupNameAria") : t("library.tagNameAria")}
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
        {kind === "tag" ? (
          <div className="flex gap-2" role="radiogroup" aria-label={t("library.tagColorAria")}>
            {TAG_COLORS.map((c, i) => (
              <button
                key={c}
                ref={(el) => {
                  colorRefs.current[i] = el;
                }}
                type="button"
                role="radio"
                aria-checked={color === c}
                tabIndex={color === c ? 0 : -1}
                aria-label={t("library.colorAria", { color: c })}
                className={classNames(
                  "h-6 w-6 rounded-full border-2",
                  color === c ? "border-primary" : "border-transparent",
                )}
                style={{ background: c }}
                onClick={() => setColor(c)}
                onKeyDown={(e) => {
                  const next = radioMove(e.key, i, TAG_COLORS.length, lang === "ar" ? "rtl" : "ltr");
                  if (next === null) return;
                  e.preventDefault();
                  setColor(TAG_COLORS[next]);
                  colorRefs.current[next]?.focus();
                }}
              />
            ))}
          </div>
        ) : null}
        <div className="flex justify-end gap-2.5">
          <button type="button" className="btn-secondary" onClick={onClose}>
            {t("host.cancel")}
          </button>
          <button type="submit" className="btn-primary" disabled={!name.trim()}>
            {t("library.create")}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
