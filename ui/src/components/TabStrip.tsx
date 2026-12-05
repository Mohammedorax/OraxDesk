/**
 * The tab strip across the top of the library window (tabbed view).
 *
 * Reads like browser tabs on purpose: the library is the pinned first tab and
 * cannot be closed, every session after it carries a status dot, the desktop's
 * own name, and a close button. Middle-click closes, matching the same habit.
 */
import { useEffect, useRef, type ReactNode, type Ref } from "react";
import { useT } from "../lib/i18n";
import { classNames } from "../lib/util";
import type { SessionState } from "../lib/types";
import type { TabSummary } from "../state/TabsContext";
import { SESSION_PANEL_ID } from "./SplitView";
import { IconGrid, IconWindows, IconX } from "./icons";

/**
 * DOM id of the surface a tab controls.
 *
 * There are two, not one per tab: the library, and the one every session is
 * laid out on. `SplitView` mounts every tab's sessions at once in a single
 * element so that moving one between panes cannot re-parent its canvas, so a
 * per-tab panel element does not exist to point at. One panel whose contents
 * follow the selected tab is the shape this actually has.
 */
export function tabPanelId(id: string | null): string {
  return id === null ? "pane-library" : SESSION_PANEL_ID;
}

/** Colour of a tab's status dot, and what a screen reader hears for it. */
function statusOf(state: SessionState, t: ReturnType<typeof useT>): { className: string; label: string } {
  switch (state.state) {
    case "connected":
      return { className: "bg-success", label: t("ssh.connected") };
    case "disconnected":
      return { className: "bg-danger", label: t("ssh.disconnected") };
    case "reconnecting":
      return { className: "bg-warning animate-pulse", label: t("common.reconnecting") };
    default:
      return { className: "bg-accent animate-pulse", label: t("common.connecting") };
  }
}

const NO_TABS_DRIVEN: ReadonlySet<string> = new Set();

export function TabStrip({
  tabs,
  activeId,
  onSelect,
  onClose,
  onUndock,
  onSelectRelative,
  drivenTabIds = NO_TABS_DRIVEN,
}: {
  tabs: readonly TabSummary[];
  activeId: string | null;
  onSelect: (id: string | null) => void;
  onClose: (id: string) => void;
  onUndock?: (sessionId: string, title: string) => void;
  /** Left/right arrow within the strip, the ARIA tablist keyboard contract. */
  onSelectRelative: (delta: number) => void;
  /**
   * Tabs holding at least one session an agent is driving.
   *
   * Empty until the agent plane is on, at which point every tab looks exactly
   * as it always has.
   */
  drivenTabIds?: ReadonlySet<string>;
}): ReactNode {
  const t = useT();
  const activeRef = useRef<HTMLDivElement>(null);

  // Keep the selected tab in view when it was chosen with the keyboard, or
  // when a new session lands off the right-hand end of a full strip.
  useEffect(() => {
    activeRef.current?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [activeId, tabs.length]);

  const onKeyDown = (e: React.KeyboardEvent): void => {
    if (e.key === "ArrowRight") {
      e.preventDefault();
      onSelectRelative(1);
    } else if (e.key === "ArrowLeft") {
      e.preventDefault();
      onSelectRelative(-1);
    }
  };

  return (
    <div
      role="tablist"
      aria-label={t("common.openSessions")}
      className="flex shrink-0 items-stretch gap-1 overflow-x-auto border-b border-subtle bg-inset/50 px-2 pt-1.5"
      onKeyDown={onKeyDown}
    >
      <Tab
        ref={activeId === null ? activeRef : undefined}
        selected={activeId === null}
        onSelect={() => onSelect(null)}
        panelId={tabPanelId(null)}
        icon={<IconGrid size={13} />}
        label={t("common.library")}
      />
      {tabs.map((tab) => {
        const selected = tab.id === activeId;
        const status = statusOf(tab.state, t);
        const driven = drivenTabIds.has(tab.id);
        const sessionId = tab.undockSessionId;
        return (
          <Tab
            key={tab.id}
            ref={selected ? activeRef : undefined}
            selected={selected}
            onSelect={() => onSelect(tab.id)}
            onClose={() => onClose(tab.id)}
            onUndock={onUndock && sessionId ? () => onUndock(sessionId, tab.title) : undefined}
            panelId={tabPanelId(tab.id)}
            // Both glyphs are decorative here: their meaning is already in the
            // tab's own accessible name, and announcing it twice is just noise.
            // The square is the same one the pane header uses, so a tab in the
            // background reads the same way as a pane in front does.
            icon={
              <span className="flex shrink-0 items-center gap-1">
                <span
                  aria-hidden="true"
                  className={classNames("h-1.5 w-1.5 shrink-0 rounded-full", status.className)}
                />
                {driven ? (
                  <span
                    aria-hidden="true"
                    className="h-1.5 w-1.5 shrink-0 rounded-[1px] bg-warning"
                  />
                ) : null}
              </span>
            }
            label={tab.title}
            // Said in words rather than left to a shape, because a shape is
            // exactly what a screen reader cannot pass on.
            status={driven ? t("common.tabDriven", { status: status.label }) : status.label}
          />
        );
      })}
    </div>
  );
}

function Tab({
  ref,
  selected,
  onSelect,
  onClose,
  onUndock,
  panelId,
  icon,
  label,
  status,
}: {
  ref?: Ref<HTMLDivElement>;
  selected: boolean;
  onSelect: () => void;
  onClose?: () => void;
  onUndock?: () => void;
  panelId: string;
  icon: ReactNode;
  label: string;
  status?: string;
}): ReactNode {
  const t = useT();
  const dragStart = useRef<{ pointer: number; x: number; y: number; moved: boolean } | null>(null);
  const detachedClick = useRef(false);
  return (
    <div
      ref={ref}
      role="tab"
      aria-selected={selected}
      aria-controls={panelId}
      // Named explicitly rather than from its contents: the close button is a
      // focusable descendant, so otherwise every tab would announce itself as
      // "my-desktop, Close my-desktop".
      aria-label={status ? `${label}, ${status}` : label}
      // Roving tabindex: Tab reaches the strip, then Left/Right move within it.
      tabIndex={selected ? 0 : -1}
      title={label}
      className={classNames(
        "group flex min-w-0 shrink-0 items-center gap-2 rounded-t-md border border-b-0 px-3 py-1.5 text-xs",
        onUndock ? "cursor-grab active:cursor-grabbing" : "cursor-default",
        selected
          ? "border-subtle bg-surface text-primary"
          : "border-transparent text-secondary hover:bg-surface/60",
      )}
      onClick={(e) => {
        if (detachedClick.current && e.detail !== 0) {
          detachedClick.current = false;
          return;
        }
        onSelect();
      }}
      onPointerDown={onUndock ? (e) => {
        detachedClick.current = false;
        if (e.button !== 0 || e.pointerType !== "mouse" || e.ctrlKey || e.metaKey ||
          (e.target as Element).closest("button")) return;
        dragStart.current = { pointer: e.pointerId, x: e.clientX, y: e.clientY, moved: false };
        try {
          e.currentTarget.setPointerCapture(e.pointerId);
        } catch {
          dragStart.current = null;
        }
      } : undefined}
      onPointerMove={onUndock ? (e) => {
        const start = dragStart.current;
        if (!start || start.pointer !== e.pointerId) return;
        if (!(e.buttons & 1)) {
          dragStart.current = null;
          return;
        }
        if (Math.hypot(e.clientX - start.x, e.clientY - start.y) >= 16) start.moved = true;
      } : undefined}
      onPointerCancel={() => { dragStart.current = null; }}
      onPointerUp={onUndock ? (e) => {
        const start = dragStart.current;
        dragStart.current = null;
        if (!start?.moved || start.pointer !== e.pointerId || e.button !== 0) return;
        const outside = e.clientX < 0 || e.clientX >= window.innerWidth ||
          e.clientY < 0 || e.clientY >= window.innerHeight;
        if (outside && Math.hypot(e.clientX - start.x, e.clientY - start.y) >= 16) {
          detachedClick.current = true;
          onUndock();
        }
      } : undefined}
      onLostPointerCapture={() => { dragStart.current = null; }}
      onKeyDown={(e) => {
        if (e.key === "Escape" && dragStart.current) {
          const { pointer } = dragStart.current;
          dragStart.current = null;
          if (e.currentTarget.hasPointerCapture(pointer)) e.currentTarget.releasePointerCapture(pointer);
        }
        if (e.target === e.currentTarget && (e.key === "Enter" || e.key === " ")) {
          e.preventDefault();
          onSelect();
        }
      }}
      // Middle-click to close, the habit every tabbed app has taught.
      onAuxClick={(e) => {
        if (e.button === 1 && onClose) {
          e.preventDefault();
          onClose();
        }
      }}
    >
      {icon}
      <span className={classNames("max-w-40 truncate", selected && "font-medium")}>{label}</span>
      {onUndock && (
        <button type="button"
          aria-label={t("session.undockTab", { title: label })}
          title={t("session.undockTab", { title: label })}
          className={classNames(
            "shrink-0 rounded-sm p-0.5 text-tertiary hover:bg-inset hover:text-primary",
            selected ? "" : "opacity-0 group-hover:opacity-100 focus-visible:opacity-100",
          )}
          onClick={(e) => { e.stopPropagation(); onUndock(); }}>
          <IconWindows size={12} />
        </button>
      )}
      {onClose ? (
        <button
          type="button"
          aria-label={t("session.closeTabAria", { title: label })}
          // Always visible on the tab in front: a close button that only shows
          // on hover cannot be found without a pointer.
          className={classNames(
            "-me-1 shrink-0 rounded-sm p-0.5 text-tertiary hover:bg-inset hover:text-primary",
            selected ? "" : "opacity-0 group-hover:opacity-100 focus-visible:opacity-100",
          )}
          onClick={(e) => {
            e.stopPropagation();
            onClose();
          }}
        >
          <IconX size={12} />
        </button>
      ) : null}
    </div>
  );
}
