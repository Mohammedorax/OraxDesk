/** Library left sidebar: Nearby / All Hosts / Favorites / Recents / Groups. */
import { useState, useEffect, useMemo, type ReactNode } from "react";
import { hasBoolPref, readBoolPref, writeBoolPref } from "../lib/prefs";
import { indexGroups } from "../lib/sidebarGroups";
import type { HostGroup, HostProfile } from "../lib/types";
import { useI18n } from "../lib/i18n";
import { useSettings } from "../state/SettingsContext";
import { useLibraryLabels } from "../lib/supportLibrary";
import { classNames } from "../lib/util";
import {
  IconChevronDown,
  IconChevronRight,
  IconClock,
  IconFolder,
  IconMonitor,
  IconStar,
  IconTerminal,
  IconZap,
  IconGear,
  IconPlus,
  IconGrid,
  IconActivity,
  IconTabs,
} from "./icons";

import { RunbooksDialog } from "./RunbooksDialog";

export type SidebarSelection =
  | { kind: "dashboard" }
  | { kind: "active" }
  | { kind: "history" }
  | { kind: "all" }
  | { kind: "nearby" }
  | { kind: "favorites" }
  | { kind: "recents" }
  | { kind: "group"; id: string }
  | { kind: "tags" };

export function Sidebar({
  sessionCount,
  hosts,
  groups,
  nearbyCount,
  selection,
  onSelect,
  onNewGroup,
  onOpenPreferences,
  onGroupContextMenu,
  dragging = false,
  dropOverKey = null,
  actions,
  footer,
}: {
  sessionCount: number;
  hosts: HostProfile[];
  groups: HostGroup[];
  nearbyCount: number;
  selection: SidebarSelection;
  onSelect: (s: SidebarSelection) => void;
  onNewGroup: () => void;
  onOpenPreferences: () => void;
  /**
   * Secondary click on a group. The Library owns the menu itself, since what
   * belongs on it (open as a grid, forget the saved arrangement) is about
   * sessions, which the sidebar knows nothing about.
   */
  onGroupContextMenu?: (group: HostGroup, x: number, y: number) => void;
  /**
   * Hosts are being dragged over the library right now. Groups and tags are
   * drop targets, so they light up to say so; the Library owns the gesture
   * (see `useHostDragSelect`) and hit-tests the `data-drop` attributes below.
   */
  dragging?: boolean;
  /** The `data-drop` key currently under the pointer, if any. */
  dropOverKey?: string | null;
  /**
   * Quiet actions on the current selection.
   *
   * They sit with the sidebar's own rows rather than among the full-width
   * support buttons at the foot, so a destructive action never looks like
   * one of the three big buttons above it. The Library owns what they do.
   */
  actions?: ReactNode;
  /** Support actions, kept at the bottom of the always-visible sidebar. */
  footer?: ReactNode;
}): ReactNode {
  const { t: translate } = useI18n();
  const l = useLibraryLabels();
  const [narrow, setNarrow] = useState(() => window.matchMedia?.("(max-width: 940px)")?.matches ?? false);
  useEffect(() => {
    const query = window.matchMedia?.("(max-width: 940px)");
    if (!query) return;
    const sync = () => setNarrow(query.matches);
    query.addEventListener("change", sync);
    return () => query.removeEventListener("change", sync);
  }, []);
  // Keep the automatic narrow layout independent of desktop preferences.
  const size = narrow ? "sidebarCompactSmall" : "sidebarCompactLarge";
  const [choices, setChoices] = useState(() => {
    const read = (key: string) => hasBoolPref(key) ? readBoolPref(key, false) : null;
    return { sidebarCompactSmall: read("sidebarCompactSmall"), sidebarCompactLarge: read("sidebarCompactLarge") };
  });
  const compact = choices[size];
  const index = useMemo(() => indexGroups(groups, hosts), [groups, hosts]);
  const rootGroups = index.children.get(null) ?? [];

  /**
   * Runbooks, owned here for the same reason as the connect modal above: one
   * row opens it, it closes itself, and no other surface needs to know. The
   * dialog does not run anything — it composes a command and explains who can
   * (an agent through `dvv_job`, or the person in a terminal on the machine).
   */
  const [runbooksOpen, setRunbooksOpen] = useState(false);
  const { settings } = useSettings();

  return (
    <>
    <div className="support-sidebar flex min-h-0 w-56 shrink-0 flex-col border-e border-subtle bg-surface/60" data-compact={compact ?? "auto"}>
    <nav
      className="flex min-h-0 flex-1 flex-col gap-1 overflow-y-auto px-2.5 py-3"
      aria-label={translate("common.librarySections")}
    >
      <SidebarRow icon={<IconGrid size={16} />} label={l.dashboard}
        active={selection.kind === "dashboard"}
        expanded={selection.kind === "dashboard" ? !(compact ?? narrow) : undefined}
        hint={selection.kind === "dashboard" ? ((compact ?? narrow) ? l.expand : l.collapse) : undefined}
        onClick={() => {
          if (selection.kind !== "dashboard") return onSelect({ kind: "dashboard" });
          const next = !(compact ?? narrow);
          setChoices(previous => ({ ...previous, [size]: next }));
          writeBoolPref(size, next);
        }} />
      {/* Also the "take these out of their group" target: dropping a
          selection on the unfiltered list is the natural way to say it. */}
      <SidebarRow
        icon={<IconMonitor size={16} />}
        label={l.devices}
        count={hosts.length}
        active={selection.kind === "all"}
        onClick={() => onSelect({ kind: "all" })}
        dropKey="ungroup"
        dropActive={dropOverKey === "ungroup"}
        dropHint={dragging ? translate("common.dropToUngroup") : undefined}
      />
      <SidebarRow
        icon={<IconStar size={16} />}
        label={translate("common.favorites")}
        count={index.favorites}
        active={selection.kind === "favorites"}
        onClick={() => onSelect({ kind: "favorites" })}
      />
      <SidebarRow icon={<IconActivity size={16} />} label={l.active} count={sessionCount}
        active={selection.kind === "active"} onClick={() => onSelect({ kind: "active" })} />
      <SidebarRow icon={<IconClock size={16} />} label={l.history}
        active={selection.kind === "history"} onClick={() => onSelect({ kind: "history" })} />
      <div className="my-1.5 border-t border-subtle" />
      <SidebarRow icon={<IconZap size={16} />} label={translate("common.nearby")} count={nearbyCount}
        active={selection.kind === "nearby"} onClick={() => onSelect({ kind: "nearby" })} />
      <SidebarRow
        icon={<IconTabs size={16} />}
        label={translate("common.recents")}
        active={selection.kind === "recents"}
        onClick={() => onSelect({ kind: "recents" })}
      />

      <div className="support-groups shrink-0">
      <Section title={translate("common.groups")} onAdd={onNewGroup} addLabel={translate("common.newGroup")}>
        {rootGroups.length === 0 ? (
          <p className="px-2 py-1 text-xs text-tertiary">
            {dragging ? translate("common.makeGroupFirst") : translate("common.noGroups")}
          </p>
        ) : (
          rootGroups.map((g) => (
            <GroupRow
              key={g.id}
              group={g}
              onContextMenu={onGroupContextMenu}
              depth={0}
              index={index}
              selection={selection}
              onSelect={onSelect}
              dragging={dragging}
              dropOverKey={dropOverKey}
            />
          ))
        )}
      </Section>
      </div>

    </nav>
    {/* Keep settings and support reachable when the groups take more room than the window. */}
    <div className="support-sidebar-tools shrink-0 border-t border-subtle">
      <div className="space-y-1 px-2.5 py-2">
        {settings.showRunbooks && <SidebarRow
          icon={<IconTerminal size={16} />}
          label={translate("common.runbooks")}
          active={runbooksOpen}
          onClick={() => setRunbooksOpen(true)}
        />}
        <SidebarRow
          icon={<IconGear size={16} />}
          label={translate("common.preferences")}
          active={false}
          onClick={onOpenPreferences}
        />
        {actions ? <div className="mt-1 flex items-center gap-2 px-2">{actions}</div> : null}
      </div>
    {footer ? (
      <div className="support-help flex flex-col gap-2 border-t border-subtle px-2.5 py-2 [&>button]:w-full [&>button]:justify-center">
        {footer}
      </div>
    ) : null}
    </div>
    </div>
    {settings.showRunbooks && runbooksOpen ? <RunbooksDialog onClose={() => setRunbooksOpen(false)} /> : null}
    </>
  );
}

function SidebarRow({
  hint, expanded,
  icon,
  label,
  count,
  active,
  onClick,
  dropKey,
  dropActive,
  dropHint,
}: {
  hint?: string;
  expanded?: boolean;
  icon: ReactNode;
  label: string;
  count?: number;
  active: boolean;
  onClick: () => void;
  dropKey?: string;
  dropActive?: boolean;
  dropHint?: string;
}): ReactNode {
  return (
    <button
      type="button"
      aria-current={active ? "true" : undefined}
      data-drop={dropKey}
      aria-expanded={expanded}
      title={dropHint ?? hint ?? label}
      className={classNames(
        "support-nav-row flex w-full shrink-0 items-center gap-2.5 rounded-md px-2 py-2 text-sm",
        active ? "bg-accent/15 font-medium text-primary" : "text-secondary hover:bg-inset hover:text-primary",
        dropActive && "ring-2 ring-accent",
      )}
      onClick={onClick}
    >
      <span className={active ? "text-primary" : "text-tertiary"}>{icon}</span>
      <span className="min-w-0 flex-1 truncate text-start">{label}</span>
      {count !== undefined && count > 0 ? (
        <span className="text-xs text-tertiary"> {count}</span>
      ) : null}
    </button>
  );
}

function Section({
  title,
  children,
  onAdd,
  addLabel,
  extra,
}: {
  title: string;
  children: ReactNode;
  onAdd?: () => void;
  addLabel?: string;
  extra?: ReactNode;
}): ReactNode {
  const [open, setOpen] = useState(true);
  return (
    <div className="mt-3">
      <div className="support-group-heading flex items-center gap-1 px-2">
        <button
          type="button"
          aria-label={title}
          title={title}
          className="flex flex-1 items-center gap-1 text-2xs font-semibold uppercase tracking-wider text-tertiary hover:text-secondary"
          aria-expanded={open}
          onClick={() => setOpen((o) => !o)}
        >
          {open ? <IconChevronDown size={12} /> : <IconChevronRight size={12} />}
          <span>{title}</span>
        </button>
        {extra}
        {onAdd ? (
          <button
            type="button"
            aria-label={addLabel}
            title={addLabel}
            className="rounded-sm p-0.5 text-tertiary hover:bg-inset hover:text-primary"
            onClick={onAdd}
          >
            <IconPlus size={13} />
          </button>
        ) : null}
      </div>
      {open ? <div className="mt-1">{children}</div> : null}
    </div>
  );
}

function GroupRow({
  group,
  depth,
  index,
  selection,
  onSelect,
  onContextMenu,
  dragging,
  dropOverKey,
}: {
  group: HostGroup;
  depth: number;
  index: ReturnType<typeof indexGroups>;
  selection: SidebarSelection;
  onSelect: (s: SidebarSelection) => void;
  onContextMenu?: (group: HostGroup, x: number, y: number) => void;
  dragging?: boolean;
  dropOverKey?: string | null;
}): ReactNode {
  const children = index.children.get(group.id) ?? [];
  const active = selection.kind === "group" && selection.id === group.id;
  const over = dropOverKey === `group:${group.id}`;
  const { lang } = useI18n();
  const name = group.name.trim();
  const groupSize = index.counts.get(group.id) ?? 0;
  const shortName = name.match(/\p{N}{1,2}$/u)?.[0] ?? Array.from(name).slice(0, 2).join("");
  return (
    <div>
      <button
        type="button"
        aria-current={active ? "true" : undefined}
        data-drop={`group:${group.id}`}
        title={dragging
          ? lang === "ar" ? `أفلت هنا لنقل الأجهزة إلى ${group.name}` : `Drop here to move these devices into ${group.name}`
          : group.name}
        className={classNames(
          "support-group-row flex w-full items-center gap-2 rounded-sm py-1.5 pe-2 text-sm",
          active ? "bg-accent/15 font-medium text-primary" : "text-secondary hover:bg-inset hover:text-primary",
          over && "ring-2 ring-accent",
        )}
        style={{ paddingInlineStart: 8 + depth * 14 }}
        onClick={() => onSelect({ kind: "group", id: group.id })}
        onContextMenu={(e) => {
          if (!onContextMenu) return;
          e.preventDefault();
          onContextMenu(group, e.clientX, e.clientY);
        }}
      >
        <IconFolder size={15} className={active ? "text-accent" : "text-tertiary"} />
        <bdi aria-hidden="true" className="support-group-initials hidden">{shortName}</bdi>
        <span className="min-w-0 flex-1 truncate text-start">{group.name}</span>
        {groupSize > 0 && <span className="text-xs text-tertiary"> {groupSize}</span>}
      </button>
      {children.map((c) => (
        <GroupRow
          key={c.id}
          group={c}
          depth={depth + 1}
          index={index}
          selection={selection}
          onSelect={onSelect}
          onContextMenu={onContextMenu}
          dragging={dragging}
          dropOverKey={dropOverKey}
        />
      ))}
    </div>
  );
}
