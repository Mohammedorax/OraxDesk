import type { MouseEvent, ReactNode } from "react";
import { useI18n } from "../lib/i18n";
import { normalizeDeviceNumber } from "../lib/help";
import { HOST_PROTOCOLS, protocolLabel, type HostGroup, type HostProfile, type ProtocolKind } from "../lib/types";
import { timeAgo } from "../lib/util";
import { useLibraryLabels, type DeviceFilters, type DeviceStatus, type useFavoriteOrder } from "../lib/supportLibrary";
import { addressLabel, osLabel, DeviceCover } from "./HostTile";
import { IconMonitor, IconTerminal, IconStar, IconPin, IconMore, IconEdit, IconArrowRight,
  IconTabs, IconFile } from "./icons";
import { Dialog, Select } from "./primitives";
import { DeviceIdentityChip } from "./DeviceIdentityChip";
import "../styles/supportLibrary.css";

export function deviceNumber(host: HostProfile) {
  return host.protocol === "boundary" ? normalizeDeviceNumber(host.address) : null;
}

function statusName(status: DeviceStatus | undefined, l: ReturnType<typeof useLibraryLabels>, unknown: string) {
  return status ? l[status] : unknown;
}

export function SupportDashboard({
  order, hosts, groups, statuses, onConnect, onEdit, onDetails, onMenu, onFavorite, onNavigate,
  onQuick, children,
}: {
  order: ReturnType<typeof useFavoriteOrder>;
  hosts: HostProfile[];
  groups: HostGroup[];
  statuses: Map<string, DeviceStatus>;
  onConnect: (host: HostProfile) => void;
  onEdit: (host: HostProfile) => void;
  onDetails: (host: HostProfile) => void;
  onMenu: (e: MouseEvent, host: HostProfile) => void;
  onFavorite: (id: string) => void;
  onNavigate: (kind: "all" | "favorites") => void;
  onQuick: (protocol: ProtocolKind) => void;
  children: ReactNode;
}) {
  const { t, lang } = useI18n();
  const l = useLibraryLabels();
  const hasFavorites = order.favorites.length > 0;
  const cards = hasFavorites ? order.favorites : hosts;
  return (
    <div className="support-home flex flex-col gap-6">
      <div className="support-dashboard-heading">
        <h1 className="text-2xl font-semibold text-primary">{l.dashboard}</h1>
        <DeviceIdentityChip toolbar />
        <div className="flex flex-wrap gap-2" role="group" aria-label={l.quick}>
          {(["vnc", "rdp", "ssh"] as const).map(protocol => {
            const Icon = protocol === "ssh" ? IconTerminal : protocol === "rdp" ? IconTabs : IconMonitor;
            return (
              <button key={protocol} type="button" className="support-shortcut"
                title={protocol === "ssh" ? l.terminal : protocol === "rdp" ? l.desktop : l.screen}
                onClick={() => onQuick(protocol)}>
                <Icon size={16} /> <bdi>{protocolLabel(protocol)}</bdi>
              </button>
            );
          })}
          <details className="relative">
            <summary className="support-shortcut cursor-pointer"><IconFile size={16} /><bdi>SFTP</bdi></summary>
            <div className="absolute end-0 z-10 mt-2 w-60 rounded-md border border-subtle bg-raised p-3 text-sm shadow-(--shadow-pop)">
              <p>{l.transfer}</p>
              <button className="mt-2 text-accent" type="button" onClick={() => onNavigate("all")}>{l.devices}</button>
            </div>
          </details>
        </div>
      </div>
      {cards.length > 0 && (
        <section>
          <div className="mb-3 flex items-center justify-between gap-2">
            <h2 className="text-lg font-semibold text-primary">{hasFavorites ? t("common.favorites") : l.saved}
              <span className="ms-2 text-sm font-normal text-secondary">{cards.length}</span>
            </h2>
            <button className="inline-flex items-center gap-1 text-sm font-medium text-accent" type="button"
              onClick={() => onNavigate(hasFavorites ? "favorites" : "all")}>
              {l.showAll}<IconArrowRight size={15} className="rtl:rotate-180" />
            </button>
          </div>
          <div className="support-strip">
            {cards.slice(0, 12).map((h, i) => {
              const group = groups.find(g => g.id === h.groupId);
              const status = statuses.get(h.id);
              const favoriteLabel = t(h.favorite ? "library.menuRemoveFavorite" : "library.menuAddFavorite");
              return (
                <div role="group" key={h.id} data-host-id={h.id} className="support-card"
                  aria-label={t("host.tileAria", { name: h.friendlyName, os: osLabel(h.osHint, t), address: h.address })}
                  onContextMenu={e => { e.preventDefault(); onMenu(e, h); }}>
                  <DeviceCover protocol={h.protocol} />
                  <div className="absolute inset-x-3 top-2.5 flex items-center gap-2">
                    <span className="rounded-sm bg-surface px-2 py-1 text-xs font-semibold"><bdi>{protocolLabel(h.protocol)}</bdi></span>
                    {i < order.pinnedCount && <span title={l.pinned} aria-label={l.pinned} role="img"><IconPin size={16} /></span>}
                    <button className="support-icon ms-auto bg-surface" type="button" title={favoriteLabel}
                      aria-label={favoriteLabel + " · " + h.friendlyName} aria-pressed={!!h.favorite}
                      onClick={() => onFavorite(h.id)}><IconStar size={17} /></button>
                  </div>
                  <div className="p-3.5">
                    <button type="button" className="block w-full truncate text-start text-base font-semibold hover:text-accent"
                      title={l.details + " · " + h.friendlyName} onClick={() => onDetails(h)}><bdi>{h.friendlyName}</bdi></button>
                    <div className="mt-0.5 flex items-center gap-1.5 text-xs text-secondary">
                      {group && <><bdi className="truncate" title={group.name}>{group.name}</bdi>·</>}
                      {h.osHint && h.osHint !== "unknown" && <><bdi>{osLabel(h.osHint, t)}</bdi>·</>}
                      <bdi className="mono truncate" dir="ltr" title={addressLabel(h)}>{addressLabel(h)}</bdi>
                    </div>
                    <div className="mt-3 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-secondary">
                      <span className="inline-flex items-center gap-1.5">
                        <span className={"size-2 rounded-full " + (status === "connected" ? "bg-success" : status ? "bg-accent" : "bg-tertiary/60")} />
                        {statusName(status, l, t("common.statusUnknown"))}
                      </span>
                      {h.lastConnected && <span title={l.last} className="ms-auto">{timeAgo(h.lastConnected, t, lang)}</span>}
                    </div>
                    <div className="mt-4 flex items-center gap-1">
                      <button type="button" className="btn-primary me-auto" aria-label={t("host.connectAria", { name: h.friendlyName })}
                        onClick={() => onConnect(h)}>{t("host.actionConnect")}</button>
                      <button type="button" className="support-icon" title={t("host.actionEdit")}
                        aria-label={t("host.editAria", { name: h.friendlyName })} onClick={() => onEdit(h)}><IconEdit size={16} /></button>
                      <button type="button" className="support-icon" title={l.more} aria-label={l.more + " · " + h.friendlyName}
                        aria-haspopup="menu" onClick={e => onMenu(e, h)}><IconMore size={17} /></button>
                    </div>
                  </div>
                </div>
              );
            })}
          </div>
          {!hasFavorites && <p className="mt-1 text-xs text-secondary">{l.favoriteHint}</p>}
        </section>
      )}
      {children}
    </div>
  );
}

export function DeviceFiltersBar({ filters, change, children, isFavorites }: {
  filters: DeviceFilters;
  change: (filters: DeviceFilters) => void;
  children: ReactNode;
  isFavorites: boolean;
}) {
  const { t } = useI18n();
  const l = useLibraryLabels();
  return (
    <div className="mb-4 flex flex-wrap items-center gap-2 text-sm">
      <Select aria-label={t("library.colProtocol")} value={filters.protocol} onChange={e => change({ ...filters, protocol: e.target.value })}>
        <option value="all">{l.anyProtocol}</option>
        {HOST_PROTOCOLS.map(p => <option key={p} value={p}>{protocolLabel(p)}</option>)}
      </Select>
      <Select aria-label={l.status} value={filters.status} onChange={e => change({ ...filters, status: e.target.value as DeviceFilters["status"] })}>
        <option value="all">{l.anyStatus}</option>
        <option value="connected">{l.connected}</option>
        <option value="open">{l.open}</option>
        <option value="unknown">{t("common.statusUnknown")}</option>
      </Select>
      <Select aria-label={l.sort} value={filters.sort} onChange={e => change({ ...filters, sort: e.target.value as DeviceFilters["sort"] })}>
        {isFavorites && <option value="order">{l.order}</option>}
        <option value="name">{t("host.name")}</option>
        <option value="status">{l.status}</option>
        <option value="last">{l.last}</option>
        {!isFavorites && <option value="favorites">{l.favoritesFirst}</option>}
      </Select>
      {children}
    </div>
  );
}

export function DeviceDetails({ host, status, group, onClose, onCopy, onEdit, onConnect }: {
  host: HostProfile;
  status?: DeviceStatus;
  group?: string;
  onClose: () => void;
  onCopy: () => void;
  onEdit: () => void;
  onConnect: () => void;
}) {
  const { t, lang } = useI18n();
  const l = useLibraryLabels();
  const number = deviceNumber(host);
  return (
    <Dialog title={l.details} width={470} onClose={onClose}>
      <h3 className="mb-4 break-words text-lg font-semibold"><bdi>{host.friendlyName}</bdi></h3>
      <dl className="support-facts">
        <dt>{l.status}</dt><dd>{statusName(status, l, t("common.statusUnknown"))}</dd>
        <dt>{t("library.colProtocol")}</dt><dd><bdi>{protocolLabel(host.protocol)}</bdi></dd>
        <dt>{number ? l.number : t("host.address")}</dt><dd className="mono" dir="ltr">{number ?? host.address}</dd>
        {host.port > 0 && <><dt>{t("host.port")}</dt><dd><bdi>{host.port}</bdi></dd></>}
        <dt>{t("host.os")}</dt><dd>{host.osHint && host.osHint !== "unknown" ? osLabel(host.osHint, t) : t("host.osUnknown")}</dd>
        {group && <><dt>{t("host.group")}</dt><dd><bdi>{group}</bdi></dd></>}
        <dt>{l.last}</dt><dd>{host.lastConnected ? new Date(host.lastConnected * 1000).toLocaleString(lang) : t("util.never")}</dd>
      </dl>
      <details className="my-4 text-sm">
        <summary className="cursor-pointer text-accent">{l.config}</summary>
        <dl className="support-facts mt-3">
          <dt>{l.id}</dt><dd className="mono" dir="ltr">{host.id}</dd>
          {host.protocol === "vnc" && <><dt>{t("host.quality")}</dt><dd><bdi>{host.qualityPref}</bdi></dd></>}
          {host.protocol !== "ssh" && <><dt>{t("host.scaling")}</dt><dd><bdi>{host.scalingMode}</bdi></dd></>}
        </dl>
      </details>
      <div className="flex flex-wrap gap-2">
        <button className="btn-secondary" type="button" onClick={onCopy}>{number ? t("device.copyNumber") : l.copy}</button>
        <button className="btn-secondary ms-auto" type="button" onClick={onEdit}>{t("library.menuEdit")}</button>
        <button className="btn-primary" type="button" onClick={onConnect}>{t("host.actionConnect")}</button>
      </div>
    </Dialog>
  );
}
