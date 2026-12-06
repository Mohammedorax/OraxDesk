/** Host tiles for the Library grid: saved hosts and the discovered-but-unsaved band. */
import { memo, useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import type { DiscoveredHost, HostProfile, OsHint, ProtocolKind } from "../lib/types";
import {
  DEFAULT_PORT,
  discoveredThumbKey,
  legacyBoundaryThumbKey,
  hostMac,
  hostProtocol,
  isWindowsNameSource,
  nameSourceLabel,
  protocolLabel,
  resolvedOsHint,
} from "../lib/types";
import { deviceNumberForEndpoint } from "../lib/help";
import { writeClipboard } from "../lib/tauri";
import { useToasts } from "../state/ToastContext";
import { useT, type Translate } from "../lib/i18n";
import { classNames, colorFromId, formatBps } from "../lib/util";
import { createVisibleOnce, type VisibleOnce } from "../lib/visibleOnce";
import { useHosts } from "../state/HostsContext";
import { useLivePreviews, useTileActivity } from "../state/SessionsContext";
import type { TileActivity } from "../state/sessionActivity";
import { IconClipboard, IconKey, IconMonitor, IconMore, IconZap, IconEdit, IconLock, IconAlert, IconPlus } from "./icons";

/**
 * The OS badge.
 *
 * The fallback is "Remote": we do not know the operating system, and the old
 * fallback said "VNC", which is a protocol name standing in for one. That
 * became wrong the moment a Windows machine reached over RDP had no OS hint,
 * and the protocol has its own badge now. It is a translated string because it
 * is read, not a proper noun like the three names above it.
 */
export function osLabel(os: OsHint | null, t: Translate): string {
  switch (os) {
    case "macos":
      return "macOS";
    case "windows":
      return "Windows";
    case "linux":
      return "Linux";
    case "qemu":
      return "QEMU";
    default:
      return t("common.osRemote");
  }
}

/** The address, with the port hidden when it is this protocol's default. */
export function addressLabel(host: {
  address: string;
  port: number;
  protocol?: string | null;
}): string {
  const dflt = DEFAULT_PORT[hostProtocol(host)];
  return host.port === dflt ? host.address : `${host.address}:${host.port}`;
}

export function HostAddress({ host }: { host: HostProfile }): ReactNode {
  const t = useT();
  const { push } = useToasts();
  const [resolved, setResolved] = useState<{ address: string; number: string } | null>(null);
  const endpoint = hostProtocol(host) === "boundary" ? host.address : null;
  useEffect(() => {
    if (endpoint === null) return;
    let active = true;
    void deviceNumberForEndpoint(endpoint).then((number) => {
      if (active) setResolved(number === null ? null : { address: endpoint, number });
    }).catch(() => {
      if (active) setResolved(null);
    });
    return () => { active = false; };
  }, [endpoint]);
  const address = addressLabel(host);
  const number = resolved?.address === endpoint ? resolved.number : null;
  return number ? (
    <button
      type="button"
      className="inline-flex max-w-full items-center gap-1 rounded-sm text-secondary hover:text-primary focus-visible:outline focus-visible:outline-accent"
      title={t("device.copyNumber")}
      aria-label={t("device.copyNumberAria", { number })}
      onClick={(event) => {
        event.stopPropagation();
        void writeClipboard(number).then((copied) => {
          push(copied ? "success" : "danger", t(copied ? "device.copied" : "gethelp.copyFailed"));
        });
      }}
      onDoubleClick={(event) => event.stopPropagation()}
    >
      <bdi dir="ltr" className="mono min-w-0 truncate">{number}</bdi>
      <IconClipboard size={13} className="shrink-0" />
    </button>
  ) : (
    <span className="mono block min-w-0 truncate" title={address}>{address}</span>
  );
}

/**
 * The protocol badge, shown on every tile once the library holds more than
 * one protocol and on none at all before that.
 *
 * One rule, no surprises, and it disappears entirely for the VNC-only user
 * who is the majority today. A per tile "only badge the unusual one" rule
 * reads as cleverness and leaves the user guessing what the unbadged tiles
 * are.
 */
export function ProtocolBadge({ protocol }: { protocol: string }): ReactNode {
  return (
    <span className="shrink-0 rounded-sm bg-inset px-1.5 py-px text-2xs font-medium text-tertiary">
      {protocolLabel(protocol)}
    </span>
  );
}

/**
 * Reachability.
 *
 * The backend never reports whether a saved machine is awake, so there is
 * nothing honest to say except that. The dot used to go green from a field
 * nothing ever populated, which promised a live machine to anyone who looked.
 * It keeps the "unknown" wording only, one vocabulary for one fact.
 */
function StatusDot(): ReactNode {
  const t = useT();
  return (
    <span
      className="inline-block h-2 w-2 shrink-0 rounded-full bg-tertiary/60"
      role="img"
      aria-label={t("common.statusUnknown")}
    />
  );
}

// ------------------------------------------------------------- live overlays
//
// The strip and sparkline sit over the thumbnail image, so their backdrop is
// effectively always dark (a black gradient scrim) whatever the app theme, // the series colors are chosen against that scrim, not against the surface.
// RX is the prominent series in the app's accent-blue family (a lighter step
// so it clears the dark backdrop); TX is the de-emphasized companion in
// translucent white. Values and labels stay in white text ink; identity comes
// from the key-dot beside each value and the ↓/↑ glyphs, never color alone.

/** RX series, lighter step of the app accent blue, legible on the scrim. */
const RX_COLOR = "#7fb0f9";
/**
 * TX series, de-emphasis white, secondary by design. At 50% over the scrim
 * (≈ #808080) it sits ΔE ≈ 19 from the blue for normal and CVD vision alike,
 * and identity never rides on color alone: the ↓/↑ glyphs, the key-dots and
 * the stroke weights all restate which line is which.
 */
const TX_COLOR = "rgba(255, 255, 255, 0.5)";

const SPARK_W = 56;
const SPARK_H = 16;
/**
 * Scale floor in bits/sec. The y-scale is linear against the 60 s window max,
 * but an idle link's max is a few kb/s, without a floor those samples would
 * be stretched to full height and read as violent noise.
 */
const SPARK_FLOOR_BPS = 256_000;

interface BandwidthInfo {
  rx: number;
  tx: number;
  samples: readonly { rx: number; tx: number }[];
}

/** Right-aligned polyline: newest sample at the right edge, history grows left. */
function sparkPoints(
  samples: readonly { rx: number; tx: number }[],
  pick: (s: { rx: number; tx: number }) => number,
  max: number,
): string {
  // 1px inset on every side so the stroke and its round caps never clip.
  const step = (SPARK_W - 2) / 59; // fixed per-sample step for the 60-sample window
  const points: string[] = [];
  for (let i = 0; i < samples.length; i++) {
    const x = SPARK_W - 1 - (samples.length - 1 - i) * step;
    const v = Math.min(Math.max(pick(samples[i]), 0), max);
    const y = SPARK_H - 1 - (v / max) * (SPARK_H - 2);
    points.push(`${x.toFixed(1)},${y.toFixed(1)}`);
  }
  return points.join(" ");
}

/** ~Last 60 s of throughput as two thin lines; rx prominent, tx secondary. */
function Sparkline({ samples }: { samples: BandwidthInfo["samples"] }): ReactNode {
  if (samples.length < 2) return null; // one point draws nothing
  let max = SPARK_FLOOR_BPS;
  for (const s of samples) max = Math.max(max, s.rx, s.tx);
  return (
    <svg
      width={SPARK_W}
      height={SPARK_H}
      viewBox={`0 0 ${SPARK_W} ${SPARK_H}`}
      className="shrink-0"
      aria-hidden="true"
    >
      <polyline
        points={sparkPoints(samples, (s) => s.tx, max)}
        fill="none"
        stroke={TX_COLOR}
        strokeWidth={1}
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <polyline
        points={sparkPoints(samples, (s) => s.rx, max)}
        fill="none"
        stroke={RX_COLOR}
        strokeWidth={1.5}
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

/**
 * Bottom strip over the thumbnail: `↓ rx ↑ tx` plus the sparkline, on a
 * gradient scrim so it reads on both the image and the placeholder color.
 * Shown whenever fresh stats exist, independent of the live-previews toggle.
 */
function BandwidthStrip({
  bandwidth,
  className,
}: {
  bandwidth: BandwidthInfo;
  className?: string;
}): ReactNode {
  const t = useT();
  return (
    <div
      className={classNames(
        "pointer-events-none absolute inset-x-0 bottom-0 flex items-end justify-between gap-2 px-2 pb-1.5 pt-5",
        "bg-linear-to-t from-black/65 to-transparent",
        className,
      )}
      // NOT a live region: these values tick every second, and a role="status"
      // would have a screen reader announce each tick.
      aria-label={t("host.bandwidthAria", {
        rx: formatBps(bandwidth.rx),
        tx: formatBps(bandwidth.tx),
      })}
    >
      {/* tabular figures: the values change every second and must not jitter */}
      <div className="flex min-w-0 items-center gap-2 text-2xs font-medium text-white/90 [font-variant-numeric:tabular-nums]">
        <span className="flex items-center gap-1 whitespace-nowrap">
          <span
            className="h-1.5 w-1.5 shrink-0 rounded-full"
            style={{ background: RX_COLOR }}
            aria-hidden="true"
          />
          ↓ {formatBps(bandwidth.rx)}
        </span>
        <span className="flex items-center gap-1 whitespace-nowrap">
          <span
            className="h-1.5 w-1.5 shrink-0 rounded-full"
            style={{ background: TX_COLOR }}
            aria-hidden="true"
          />
          ↑ {formatBps(bandwidth.tx)}
        </span>
      </div>
      <Sparkline samples={bandwidth.samples} />
    </div>
  );
}

/** Small "this picture is live" marker for tiles showing a preview stream. */
function LiveBadge(): ReactNode {
  const t = useT();
  return (
    <span className="pointer-events-none absolute end-1.5 top-1.5 flex items-center gap-1 rounded-pill bg-black/55 px-1.5 py-0.5 text-2xs font-semibold tracking-wide text-white/90">
      <span className="h-1.5 w-1.5 rounded-full bg-success motion-safe:animate-pulse" aria-hidden="true" />
      {t("host.liveBadge")}
    </span>
  );
}

/** The preview frame to show, or null (toggle off / none published yet). */
function livePreviewOf(activity: TileActivity, enabled: boolean): string | null {
  return enabled && activity.preview ? activity.preview.dataUrl : null;
}

/**
 * The Library's one visibility watcher, made when the first tile needs it.
 *
 * One observer for every tile rather than one per tile, which is what
 * `lib/visibleOnce` exists to keep straight.
 */
let tileVisibility: VisibleOnce | null = null;

function watchTile(el: Element, onVisible: () => void): () => void {
  tileVisibility ??= createVisibleOnce(
    (hit) =>
      new IntersectionObserver((entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) hit(entry.target);
        }
      }),
  );
  return tileVisibility.watch(el, onVisible);
}

/**
 * Ask for a tile's picture the first time the tile can be seen.
 *
 * The grid renders every tile at once, and asking the moment each one
 * mounted meant opening the window read one PNG per host off disk for
 * pictures nobody had looked at yet. Watching the tile asks for the first
 * screenful now and the rest as they are scrolled to.
 *
 * `signal` is whatever the caller re-asks on — a fresh capture timestamp.
 * It is only a dependency here, never a value: once a tile has been seen
 * the gate is done with that key, and a change of the signal asks again
 * straight away.
 *
 * The gate decides only WHEN the first read happens. `requestThumbnail` in
 * `HostsContext` still owns the pending/known sets and the generation
 * counter that stops a slow read from overwriting a newer one, and the
 * write paths (a save, and the capture event from another window) go
 * through `refreshThumbnail`, which was never behind this gate.
 */
function useThumbnailWhenVisible<Element extends HTMLElement>(
  key: string | null,
  signal: unknown,
  request: (key: string) => void,
  fallbackKey?: string | null,
  legacyKey?: string | null,
): (el: Element | null) => void {
  const elRef = useRef<Element | null>(null);
  const seen = useRef(new Set<string>());
  useEffect(() => {
    const el = elRef.current;
    if (!el || !key) return;
    const requestKeys = (): void => {
      request(key);
      if (fallbackKey) request(fallbackKey);
      if (legacyKey) request(legacyKey);
    };
    // A webview with no observer falls back to the old behaviour: ask on
    // render. Eager, but never wrong, and every webview we ship in has one.
    if (seen.current.has(key) || typeof IntersectionObserver === "undefined") {
      requestKeys();
      return;
    }
    return watchTile(el, () => {
      seen.current.add(key);
      requestKeys();
    });
  }, [key, fallbackKey, legacyKey, signal, request]);
  // Stable, so React never detaches and re-attaches the element on a
  // re-render of an already-watched tile.
  return useCallback((el: Element | null) => {
    elRef.current = el;
  }, []);
}

function useHostThumbnail<Element extends HTMLElement>(
  protocol: ProtocolKind,
  address: string | null,
  port: number,
  profileId?: string,
  thumbnailAt?: number | null,
) {
  const { thumbnailUrl, requestThumbnail } = useHosts();
  const endpointKey = address ? discoveredThumbKey(protocol, address, port) : null;
  const legacyKey = address ? legacyBoundaryThumbKey(protocol, address, port) : null;
  const key = profileId ?? endpointKey;
  const thumb = (key ? thumbnailUrl(key) : null)
    ?? (profileId && endpointKey ? thumbnailUrl(endpointKey) : null)
    ?? (legacyKey ? thumbnailUrl(legacyKey) : null);
  const ref = useThumbnailWhenVisible<Element>(
    key,
    thumbnailAt,
    requestThumbnail,
    profileId ? endpointKey : null,
    legacyKey,
  );
  return { thumb, ref };
}

export function LibraryThumbnail({
  host,
  large = false,
}: {
  host: {
    address: string | null;
    port: number;
    protocol: ProtocolKind;
    profileId?: string;
    thumbnailAt?: number | null;
  };
  large?: boolean;
}): ReactNode {
  const { ref, thumb } = useHostThumbnail<HTMLSpanElement>(
    host.protocol, host.address, host.port, host.profileId, host.thumbnailAt,
  );
  return (
    <span
      ref={ref}
      aria-hidden="true"
      className={classNames(
        "inline-flex shrink-0 items-center justify-center",
        large
          ? "aspect-[16/10] w-full overflow-hidden rounded-t-lg bg-inset text-tertiary"
          : "h-6 w-9 overflow-hidden rounded-sm bg-inset text-tertiary",
      )}
    >
      {thumb ? (
        <img src={thumb} alt="" draggable={false} className="h-full w-full object-cover" />
      ) : (
        <IconMonitor size={large ? 36 : 16} />
      )}
    </span>
  );
}

export type HostMenuPosition = Pick<MouseEvent, "clientX" | "clientY"> & {
  forHostButton?: boolean;
};

export function HostOptionsButton({
  name,
  onOpen,
}: {
  name: string;
  onOpen: (position: HostMenuPosition) => void;
}): ReactNode {
  const t = useT();
  const label = t("host.optionsAria", { name });
  return (
    <button
      type="button"
      aria-label={label}
      aria-haspopup="menu"
      title={label}
      className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-sm text-secondary hover:bg-inset hover:text-primary focus-visible:outline-2 focus-visible:outline-accent"
      onClick={(e) => {
        e.stopPropagation();
        const rect = e.currentTarget.getBoundingClientRect();
        onOpen({ clientX: rect.left, clientY: rect.bottom, forHostButton: true });
      }}
      onKeyDown={(e) => e.stopPropagation()}
      onDoubleClick={(e) => e.stopPropagation()}
    >
      <IconMore size={16} aria-hidden="true" />
    </button>
  );
}

function HostTileView({
  host,
  selected,
  flash,
  onConnect,
  onEdit,
  onWake,
  onContextMenu,
  showProtocol,
}: {
  host: HostProfile;
  selected: boolean;
  flash?: boolean;
  onConnect: () => void;
  onEdit: () => void;
  onWake: () => void;
  onContextMenu: (position: HostMenuPosition) => void;
  /** True when the library holds more than one protocol; see
   *  {@link ProtocolBadge} for why it is all-or-nothing. */
  showProtocol?: boolean;
}): ReactNode {
  const t = useT();
  const { livePreviews } = useLivePreviews();

  // Ask unconditionally rather than only when `thumbnailAt` is set. The PNG on
  // disk, not the column, is what decides whether there is a picture, and
  // the two drift apart easily (an ad-hoc session writes a file against no
  // profile row at all). A host without one costs a single empty IPC reply,
  // whereas trusting a stale null leaves a tile permanently blank.
  const { ref: tileRef, thumb } = useHostThumbnail<HTMLDivElement>(
    hostProtocol(host), host.address, host.port, host.id, host.thumbnailAt,
  );

  // Subscribed to this host's key only: another session's stats tick, or a
  // preview frame for another tile, no longer repaints this one.
  const activity = useTileActivity(host.id);
  const preview = livePreviewOf(activity, livePreviews);

  return (
    <div
      // The Library's pointer pipeline reads this to know which tile a press,
      // a marquee sweep or a drag is about (see useHostDragSelect), so it must
      // stay on the outermost element of the tile.
      data-host-id={host.id}
      ref={tileRef}
      role="group"
      aria-label={t("host.tileAria", {
        name: host.friendlyName,
        os: osLabel(host.osHint, t),
        address: host.address,
      })}
      className={classNames(
        "group relative cursor-default select-none overflow-hidden rounded-md border bg-surface text-start outline-none",
        "transition-[transform,box-shadow,border-color] duration-120 motion-reduce:transition-none",
        selected ? "border-accent ring-2 ring-accent/40" : "border-subtle",
        "shadow-(--shadow-tile) hover:shadow-(--shadow-tile-lift) motion-safe:hover:-translate-y-0.5",
        "active:scale-[0.98]",
      )}
      onDoubleClick={onConnect}
      onContextMenu={(e) => {
        e.preventDefault();
        onContextMenu(e);
      }}
    >
      {/* 16:10 live preview, thumbnail, or hashed-color placeholder */}
      <div className="relative aspect-[16/10] w-full overflow-hidden bg-inset">
        {preview ? (
          <img src={preview} alt="" className="h-full w-full object-cover" draggable={false} />
        ) : thumb ? (
          <img src={thumb} alt="" className="h-full w-full object-cover" draggable={false} />
        ) : (
          <div
            className="flex h-full w-full items-center justify-center"
            style={{ background: colorFromId(host.id) }}
          >
            <IconMonitor size={40} className="text-white/80" />
          </div>
        )}
        {preview ? <LiveBadge /> : null}
        {activity.bandwidth ? (
          // Yields to the hover quick actions below, which land in the same spot.
          <BandwidthStrip
            bandwidth={activity.bandwidth}
            className="transition-opacity duration-120 group-hover:opacity-0 group-focus-within:opacity-0 motion-reduce:transition-none"
          />
        ) : null}
        {flash ? <div className="shutter-flash pointer-events-none absolute inset-0 bg-white" /> : null}
        {/* hover quick actions */}
        <div
          className={classNames(
            "absolute inset-x-0 bottom-0 flex items-center justify-center gap-1.5 p-2",
            "translate-y-2 opacity-0 transition-[transform,opacity] duration-120 motion-reduce:transition-none",
            "group-hover:translate-y-0 group-hover:opacity-100 group-focus-within:translate-y-0 group-focus-within:opacity-100",
          )}
        >
          <QuickAction label={t("host.connectAria", { name: host.friendlyName })} onClick={onConnect}>
            <IconZap size={14} /> {t("host.actionConnect")}
          </QuickAction>
          <QuickAction label={t("host.editAria", { name: host.friendlyName })} onClick={onEdit}>
            <IconEdit size={14} /> {t("host.actionEdit")}
          </QuickAction>
          {host.wolMac ? (
            <QuickAction label={t("host.wakeAria", { name: host.friendlyName })} onClick={onWake}>
              <IconZap size={14} /> {t("host.actionWake")}
            </QuickAction>
          ) : null}
        </div>
      </div>

      <div className="space-y-0.5 px-3 py-2.5">
        <div className="flex items-center gap-2">
          <StatusDot />
          <span
            className="min-w-0 flex-1 truncate text-sm font-medium text-primary"
            title={host.friendlyName}
          >
            {host.friendlyName}
          </span>
          {host.hasPassword ? (
            <span className="shrink-0 text-tertiary" role="img" aria-label={t("common.passwordSaved")}>
              <IconKey size={14} />
            </span>
          ) : null}
          <HostOptionsButton name={host.friendlyName} onOpen={onContextMenu} />
        </div>
        <div className="flex items-center gap-1.5 text-xs text-secondary">
          <span className="shrink-0 rounded-sm bg-inset px-1.5 py-px text-2xs font-medium text-tertiary">
            {osLabel(host.osHint, t)}
          </span>
          {showProtocol ? <ProtocolBadge protocol={host.protocol} /> : null}
          {/* Non-default ports are shown here as they are in the list view, two hosts on one machine are otherwise indistinguishable. */}
          <div className="min-w-0 flex-1"><HostAddress host={host} /></div>
        </div>
      </div>
    </div>
  );
}

/**
 * The tile, memoized on the fields it renders and the fields its own actions
 * read.
 *
 * Every preview frame and every stats sample used to change the session
 * context's identity, and the Library re-renders for its own reasons too
 * (selection, search, a host save), so an un-memoized tile was rebuilt for all
 * of them. Comparing values rather than the `host` object keeps a refreshed
 * list from repainting tiles whose content did not move.
 *
 * The callback props are not compared: the Library builds them from the same
 * `host` on every render, so a skipped re-render keeps a callback that is
 * still correct. That is only true while every field those callbacks read is
 * part of this comparison, which is why the editor's input fields are here
 * too and not just the ones painted on the tile.
 */
export const HostTile = memo(HostTileView, sameTile);

function sameTile(
  prev: {
    host: HostProfile;
    selected: boolean;
    flash?: boolean;
    showProtocol?: boolean;
  },
  next: {
    host: HostProfile;
    selected: boolean;
    flash?: boolean;
    showProtocol?: boolean;
  },
): boolean {
  if (
    prev.selected !== next.selected ||
    prev.flash !== next.flash ||
    prev.showProtocol !== next.showProtocol
  ) {
    return false;
  }
  const a = prev.host;
  const b = next.host;
  return (
    a.id === b.id &&
    a.friendlyName === b.friendlyName &&
    a.address === b.address &&
    a.port === b.port &&
    a.protocol === b.protocol &&
    a.osHint === b.osHint &&
    a.hasPassword === b.hasPassword &&
    a.wolMac === b.wolMac &&
    a.thumbnailAt === b.thumbnailAt &&
    // What the editor copies into its draft.
    a.groupId === b.groupId &&
    a.tags === b.tags &&
    a.securityPref === b.securityPref &&
    a.qualityPref === b.qualityPref &&
    a.scalingMode === b.scalingMode &&
    a.keyboardMode === b.keyboardMode &&
    a.passthrough === b.passthrough &&
    a.sshTunnel === b.sshTunnel &&
    a.rdpSettings === b.rdpSettings &&
    a.sshSettings === b.sshSettings
  );
}

function QuickAction({
  label,
  onClick,
  children,
}: {
  label: string;
  onClick: () => void;
  children: ReactNode;
}): ReactNode {
  return (
    <button
      type="button"
      aria-label={label}
      className="flex items-center gap-1 rounded-pill border border-subtle bg-raised/95 px-2.5 py-1 text-xs font-medium text-primary shadow-(--shadow-tile) hover:bg-raised"
      onClick={(e) => {
        e.stopPropagation();
        onClick();
      }}
      // The tile's own Enter handler is one level up; a key pressed here is
      // this button's, and it must not also be read as "connect".
      onKeyDown={(e) => e.stopPropagation()}
      onDoubleClick={(e) => e.stopPropagation()}
    >
      {children}
    </button>
  );
}

/**
 * Discovered-but-unsaved host: dashed border, distinct band (PRD/11 §3.1).
 *
 * Shows the screenshot from an earlier ad-hoc connect when there is one, and
 * the colour-hash placeholder when there genuinely is not.
 */
export function DiscoveredTile({
  host,
  view,
  onAdd,
  onEdit,
  onConnect,
  thumb,
}: {
  host: DiscoveredHost;
  view: "grid" | "list";
  /** Save this machine in the library, in one click. */
  onAdd: () => void;
  /** Open the full editor for it. */
  onEdit: () => void;
  onConnect: () => void;
  /**
   * blob: URL of a screenshot captured on a previous ad-hoc connect.
   * Optional override; by default the tile fetches its own, exactly as a
   * saved-host tile does.
   */
  thumb?: string | null;
}): ReactNode {
  const t = useT();
  const inList = view === "list";
  const { thumbnailUrl, requestThumbnail } = useHosts();
  const { livePreviews } = useLivePreviews();
  const key = discoveredThumbKey(hostProtocol(host), host.address, host.port);

  // The tile asks for its own image. Leaving this to the Library was the
  // reason a Nearby machine never showed one: the grid read the cache but
  // nothing ever populated it for an endpoint key, so the lookup was null on
  // every render no matter how many screenshots were on disk. Asked when the
  // tile can be seen, as a saved host's tile is.
  const tileRef = useThumbnailWhenVisible<HTMLDivElement>(key, null, requestThumbnail);

  const image = thumb ?? thumbnailUrl(key);
  const activity = useTileActivity(key);
  const preview = livePreviewOf(activity, livePreviews);

  // What the machine actually is, and why we believe it: a name answered over
  // NetBIOS / MS-RPC / RDP is proof of Windows and outranks the `osHint`
  // substring guess. Both inputs may be missing entirely (older event, mDNS-only
  // host), which resolves to the neutral fallback badge rather than crashing.
  const os = resolvedOsHint(host);
  const proven = isWindowsNameSource(host.nameSource);
  const via = nameSourceLabel(host.nameSource);
  const osTitle = proven
    ? t("host.osWindowsResolved", { via: via ?? "" })
    : os === "unknown"
      ? t("common.osUnknown")
      : t("host.osInferred", { os: osLabel(os, t) });

  // The MAC is not tile furniture: it is unreadable at a glance and only
  // matters at the moment you save the host (it becomes the Wake-on-LAN
  // address). So it rides along in the address tooltip, where someone
  // wondering "can I wake this?" will look, and nowhere else.
  const mac = hostMac(host);
  const address = addressLabel(host);
  const addressTitle = mac ? t("host.macTooltip", { address, mac }) : address;

  const secIcon =
    host.security === "unencrypted" ? (
      <span className="flex shrink-0 items-center gap-1 whitespace-nowrap text-warning">
        <IconAlert size={13} className="shrink-0" /> {host.securityHint ?? t("host.securityUnencrypted")}
      </span>
    ) : (
      <span className="flex shrink-0 items-center gap-1 whitespace-nowrap text-secondary">
        <IconLock size={13} className="shrink-0" /> {host.securityHint ?? t("host.securityEncrypted")}
      </span>
    );
  return (
    <div
      className={classNames(
        "flex overflow-hidden rounded-md border border-dashed border-strong",
        inList ? "items-center gap-3 px-3" : "flex-col",
      )}
      ref={tileRef}
    >
      <div
        className={classNames(
          "relative aspect-[16/10] items-center justify-center overflow-hidden",
          inList ? "hidden w-20 shrink-0 rounded sm:flex" : "flex",
        )}
        style={{ background: `color-mix(in srgb, ${colorFromId(host.address)} 22%, transparent)` }}
      >
        {preview ? (
          <img src={preview} alt="" className="h-full w-full object-cover" draggable={false} />
        ) : image ? (
          <img
            src={image}
            alt=""
            className="h-full w-full object-cover"
            draggable={false}
          />
        ) : (
          <IconMonitor size={inList ? 20 : 36} className="text-tertiary" />
        )}
        {preview ? <LiveBadge /> : null}
        {activity.bandwidth ? <BandwidthStrip bandwidth={activity.bandwidth} /> : null}
      </div>
      <div className={classNames("min-w-0 flex-1 space-y-1.5 py-2.5", !inList && "px-3")}>
        <div className="truncate text-sm font-medium text-primary" title={host.name}>
          {host.name}
        </div>
        <div className="flex flex-wrap items-center gap-1.5 text-xs">
          <span
            className="shrink-0 rounded-sm bg-inset px-1.5 py-px text-2xs font-medium text-tertiary"
            title={osTitle}
          >
            {osLabel(os, t)}
          </span>
          {host.protocol && host.protocol !== "vnc" ? (
            <ProtocolBadge protocol={host.protocol} />
          ) : null}
          {/*
            The tile says so, rather than leaving it to the dashed border and
            a section heading that sits below the whole grid of saved
            computers. A person with thirty saved computers never scrolls down
            to find that heading.
          */}
          <span className="shrink-0 rounded-sm bg-inset px-1.5 py-px text-2xs font-medium text-tertiary">
            {t("host.notSavedYet")}
          </span>
          <span
            className="mono min-w-16 max-w-full truncate text-secondary"
            title={addressTitle}
            aria-label={mac ? t("host.addressWithMacAria", { address, mac }) : address}
            dir="ltr"
          >
            {address}
          </span>
          {secIcon}
        </div>
        <div className="flex flex-wrap gap-1.5 pt-1">
          {/*
            "Add" saves the machine in one click. Discovery already knows its
            name, address, port, protocol and MAC address, so making a person
            fill in a fourteen-field form to keep one machine is the longest
            possible way to do the shortest thing. "Edit" is still there for
            anyone who wants the whole form, and the save can be undone from
            the toast.
          */}
          <button
            type="button"
            className={classNames("btn-primary justify-center !px-2.5 !py-1 !text-xs", !inList && "flex-1")}
            onClick={onAdd}
          >
            <IconPlus size={13} className="shrink-0" /> {t("library.add")}
          </button>
          <button
            type="button"
            className="btn-secondary shrink-0 !px-2.5 !py-1 !text-xs"
            onClick={onEdit}
          >
            <IconEdit size={13} className="shrink-0" /> {t("library.edit")}
          </button>
          <button
            type="button"
            className="btn-secondary shrink-0 !px-2.5 !py-1 !text-xs"
            onClick={onConnect}
          >
            <IconZap size={13} className="shrink-0" /> {t("quick.connect")}
          </button>
        </div>
      </div>
    </div>
  );
}
