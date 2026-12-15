/**
 * QuickConnect: the always-visible address bar. Type where to go, press Enter,
 * you are connected. Nothing is saved and nothing has to be set up first.
 *
 * It is deliberately a permanent strip rather than a dialog behind a shortcut,
 * because "I just want to reach this one machine once" is the single most
 * common thing a viewer is opened for, and a feature nobody can see is a
 * feature nobody uses.
 *
 * Typing an address that a saved host already covers connects through that
 * host, so its quality, view-only and stored password still apply. Anything
 * else connects ad-hoc.
 */
import { inTauri, mustInvoke } from "../lib/tauri";
import { BoundaryConnect } from "./BoundaryConnect";
import { GetHelp } from "./GetHelp";
import { useEffect, useId, useImperativeHandle, useMemo, useRef, useState, type ReactNode, type Ref } from "react";
import type { DiscoveredHost, HostProfile, ProtocolKind } from "../lib/types";
import { DEFAULT_PORT, PROTOCOLS, hostProtocol, protocolLabel, protocolName } from "../lib/types";
import {
  addressErrorText,
  formatTarget,
  isDisplayNumber,
  presetProtocol,
} from "../lib/address";
import { classNames, fuzzyMatch, modKeyLabel } from "../lib/util";
import { quickConnectShortcutLabel } from "../lib/connectionShortcuts";
import { useI18n, type MessageKey } from "../lib/i18n";
import { enterAction, modeToggle, type QuickMode } from "../lib/quickConnect";
import { embeddedPassword, entryCopy, parseQuickEntry } from "../lib/deviceEntry";
import { normalizeDeviceNumber } from "../lib/help";
import { Select } from "./primitives";
import { IconArrowRight, IconClock, IconMonitor, IconSearch, IconZap } from "./icons";

import { normalizeQuickAddress, quickHostIndex, topHosts } from "../lib/connectionLibrary";

/**
 * What a person typed is an endpoint rather than a library search.
 *
 * This is deliberately punctuation-based, not "parseConnectTarget says it is
 * valid": almost any word parses as a VNC hostname, and switching modes on
 * every letter would make the search box unusable. A colon, dot, slash or
 * at-sign, or the two OraxDesk number forms, is the intent to connect.
 */
function looksLikeAddress(value: string): boolean {
  const text = value.trim();
  return (
    /^[0-9a-fA-F]{64}$/.test(text) ||
    normalizeDeviceNumber(text) !== null ||
    /[:/@]/.test(text) ||
    /^(vnc|rdp|ssh):\/\//i.test(text)
  );
}

interface Suggestion {
  key: string;
  kind: "address" | "host" | "nearby" | "recent";
  label: string;
  sub: string;
  /** Shown as a chip on the row, so "Connect to rdp://frontdesk" and
   *  "Connect to frontdesk" are visibly different things. */
  protocol: ProtocolKind;
  /**
   * Which group of suggestions this row belongs to.
   *
   * The list used to be one flat wall of up to thirteen rows with no
   * headings, so a person who typed one character got a screen of recents
   * with no way to tell them from their own computers.
   */
  group: "typed" | "hosts" | "nearby" | "recent";
  run: () => void;
}

const MAX_HOST_SUGGESTIONS = 4;
const MAX_NEARBY_SUGGESTIONS = 3;
const MAX_RECENT_SUGGESTIONS = 5;

const GROUP_HEADINGS: Record<Suggestion["group"], MessageKey> = {
  typed: "quick.groupTyped",
  hosts: "quick.groupHosts",
  nearby: "quick.groupNearby",
  recent: "quick.groupRecent",
};

export function QuickConnect({
  hosts,
  discovered,
  recents,
  inputRef,
  focusRef,
  onConnectHost,
  onConnectAddress,
  onRemember,
  onSearch,
  resolving,
  cancelLookup,
  shortcut = quickConnectShortcutLabel("t"),
  embedded = false,
  showSupport = true,
}: {
  hosts: HostProfile[];
  discovered: DiscoveredHost[];
  /** Previously quick-connected addresses, most recent first. */
  recents: string[];
  inputRef: React.RefObject<HTMLInputElement | null>;
  focusRef?: Ref<(mode: QuickMode, protocol?: ProtocolKind) => void>;
  onConnectHost: (host: HostProfile) => void;
  onConnectAddress: (protocol: ProtocolKind, address: string, port: number) => void;
  onRemember: (address: string) => void;
  /** In search mode this feeds the Library filter. */
  onSearch?: (value: string) => void;
  resolving?: string | null;
  cancelLookup?: () => void;
  shortcut?: string;
  /** The header draws the field without its own border and padding. */
  embedded?: boolean;
  /** The sidebar owns the support actions when the field is in the header. */
  showSupport?: boolean;
}): ReactNode {
  const { t, lang } = useI18n();
  const copy = entryCopy[lang];
  const [value, setValue] = useState("");
  const [open, setOpen] = useState(false);
  /** -1 is "nothing picked yet", so Enter uses the field, not a highlighted row. */
  const [selected, setSelected] = useState(-1);
  /** Only red after the user actually tried to connect; typing is not an error. */
  const [attempted, setAttempted] = useState(false);
  const [mode, setMode] = useState<QuickMode>("search");
  const listRef = useRef<HTMLDivElement>(null);
  const searchMode = mode === "search";
  // Warm only the outbound transport. No recent number is sent or dialled.
  const supportRecent = recents.some(r => typeof r === "string" && /^\d{9}$/.test(r));
  useEffect(() => {
    if (!inTauri()) return;
    // Load the viewer before the click, including a first-ever paste.
    // Selecting connect mode never performs a device lookup.
    if (!searchMode || supportRecent) void import("../screens/Session").catch(() => undefined);
    if (!searchMode) {
      void mustInvoke("registry_origin", { prepareConnection: true }).catch(() => undefined);
    }
  }, [searchMode, supportRecent]);
  const toggle = modeToggle(mode);
  const [choice, setChoice] = useState<ProtocolKind | null>(null);
  useImperativeHandle(focusRef, () => (nextMode: QuickMode, protocol?: ProtocolKind) => {
    setChoice(protocol && PROTOCOLS.includes(protocol) ? protocol : null);
    setAttempted(false);
    setSelected(-1);
    setMode(nextMode);
    setOpen(true);
    inputRef.current?.focus();
    inputRef.current?.select();
  }, [inputRef]);

  // Changing the library selection while entering a device number
  // moves the dialler and produces a misleading empty result.
  useEffect(() => {
    const dialing = !searchMode || /^[\d٠-٩۰-۹\s.\u061c\u200e\u200f\u2066-\u2069-]+$/u.test(value);
    onSearch?.(dialing || embeddedPassword(value) ? "" : value);
  }, [onSearch, value, searchMode]);

  const setConnectMode = (): void => {
    setMode("connect");
    setOpen(true);
  };
  const setSearchMode = (): void => {
    setChoice(null);
    setMode("search");
    setOpen(true);
  };

  const trimmed = value.trim();
  const parsed = useMemo(() => parseQuickEntry(value, choice), [value, choice]);
  const index = useMemo(() => quickHostIndex(hosts), [hosts]);
  const savedById = trimmed && !embeddedPassword(trimmed) ? index.byId.get(trimmed) : undefined;

  /**
   * Go through the saved host when the typed address is one we already know:
   * the alternative is an ad-hoc session that silently drops the password and
   * quality the user configured for exactly this machine.
   */
  const savedMatch = useMemo((): HostProfile | null => {
    if (savedById) return savedById;
    if (!parsed.ok) return null;
    const { address, port, explicitPort, protocol } = parsed.target;
    const normalized = normalizeQuickAddress(address);
    // A bare hostname means "that machine", not "that machine on 5900", so it
    // should still find a host saved on 5901 rather than sit above it in the
    // list as a near-identical second row.
    //
    // When the input NAMED a protocol, only a host of that protocol matches:
    // typing `rdp://box` must not connect through a VNC profile saved at that
    // address, which would dial the wrong thing at the wrong port.
    return (
      index.byAddress.get(normalized)?.find(
        (h) =>
          (!explicitPort || h.port === port) &&
          ((protocol ?? choice) === null || hostProtocol(h) === (protocol ?? choice)),
      ) ?? null
    );
  }, [parsed, index, choice, savedById]);

  const resolved = savedMatch ? hostProtocol(savedMatch)
    : parsed.ok ? parsed.target.protocol ?? choice ?? presetProtocol(parsed.target)
    : choice ?? "vnc";
  const resolvedPort = savedMatch?.port ?? (parsed.ok ? parsed.target.port : DEFAULT_PORT[resolved]);
  const locked = Boolean(savedById || (parsed.ok && parsed.target.protocol));
  const clear = (): void => {
    setValue("");
    setAttempted(false);
    setChoice(null);
    setOpen(false);
  };

  /**
   * Was the number a DISPLAY number rather than a port?
   *
   * `box:22` is display 22 on port 5922. The chip says so, because the number
   * the person typed and the port that will be dialled are not the same
   * thing, and that is the whole reason a person who meant SSH can end up on
   * the wrong port.
   */
  const displayNumber: boolean = useMemo(
    () => parsed.ok && resolved === "vnc" && isDisplayNumber(value, parsed.target.port),
    [parsed, resolved, value],
  );

  const connectTyped = (): void => {
    if (savedMatch) {
      onConnectHost(savedMatch);
    } else if (parsed.ok) {
      const { address } = parsed.target;
      onConnectAddress(resolved, address, resolvedPort);
      // The shell prompts for credentials. Store only a round-trippable endpoint.
      onRemember(resolved === "boundary" ? address : formatTarget(resolved, address, resolvedPort));
    } else {
      setAttempted(true);
      return;
    }
    clear();
  };

  const suggestions = useMemo((): Suggestion[] => {
    if (!open || embeddedPassword(trimmed)) return [];
    const out: Suggestion[] = [];

    if (savedMatch) {
      out.push({
        key: "typed", kind: "host", group: "typed",
        label: t("quick.connectTo", { target: savedMatch.friendlyName }),
        sub: t("quick.savedHost"), protocol: hostProtocol(savedMatch), run: connectTyped,
      });
    } else if (trimmed && parsed.ok) {
      const address = parsed.target.address;
      const label = resolved === "boundary" ? address : formatTarget(resolved, address, resolvedPort);
      out.push({
        key: "typed", kind: "address", group: "typed",
        label: t("quick.connectTo", { target: label }),
        sub: resolvedPort === DEFAULT_PORT[resolved] ? "" : t("quick.port", { port: resolvedPort }),
        protocol: resolved, run: connectTyped,
      });
    }

    if (trimmed !== "") {
      for (const { host: h } of topHosts(index.rows, trimmed, savedMatch?.id, MAX_HOST_SUGGESTIONS)) {
        out.push({
          key: `host-${h.id}`,
          group: "hosts",
          kind: "host",
          label: h.friendlyName,
          sub: formatTarget(hostProtocol(h), h.address, h.port),
          protocol: hostProtocol(h),
          run: () => {
            onConnectHost(h);
            clear();
          },
        });
      }

      const nearby = discovered
        .filter((d) => !index.endpoints.has(`${normalizeQuickAddress(d.address)}:${d.port}`))
        .filter((d) => fuzzyMatch(trimmed, `${d.name} ${d.address}`) !== null)
        .slice(0, MAX_NEARBY_SUGGESTIONS);
      for (const d of nearby) {
        const kind = d.protocol ?? "vnc";
        const label = formatTarget(kind, d.address, d.port);
        out.push({
          key: `nearby-${d.id}`,
          group: "nearby",
          kind: "nearby",
          label: d.name,
          sub: label,
          protocol: kind,
          run: () => {
            onConnectAddress(kind, d.address, d.port);
            onRemember(label);
            clear();
          },
        });
      }
    }

    // With an empty field the recents ARE the menu; while typing they are just
    // one more source, and the address row above already covers an exact retype.
    const recentPool = recents.filter((r) => typeof r === "string" && r !== trimmed && !embeddedPassword(r));
    const recentMatches = (
      trimmed === "" ? recentPool : recentPool.filter((r) => fuzzyMatch(trimmed, r) !== null)
    ).slice(0, MAX_RECENT_SUGGESTIONS);
    for (const r of recentMatches) {
      const p = parseQuickEntry(r, null);
      if (!p.ok) continue;
      // A recent round trips through `formatTarget`, so its own text says
      // which protocol it was. Anything that does not re-parse to itself
      // would connect somewhere the user never went.
      const kind = p.target.protocol ?? presetProtocol(p.target);
      const label = kind === "boundary" ? p.target.address : formatTarget(kind, p.target.address, p.target.port);
      out.push({
        key: `recent-${r}`,
        group: "recent",
        kind: "recent",
        label,
        sub: t("quick.recent"),
        protocol: kind,
        run: () => {
          onConnectAddress(kind, p.target.address, p.target.port);
          onRemember(label);
          clear();
        },
      });
    }

    return out;
  }, [open, trimmed, parsed, resolved, resolvedPort, savedMatch, index, discovered, recents, onConnectHost, onConnectAddress, onRemember, t]);

  useEffect(() => {
    setSelected(-1);
  }, [value, choice]);

  // Discovery arriving or a host being saved can shorten the list under a
  // highlight that is already past its new end, which would leave Enter
  // pointing at nothing while a row still looked chosen.
  useEffect(() => {
    setSelected((s) => Math.min(s, suggestions.length - 1));
  }, [suggestions]);

  useEffect(() => {
    listRef.current?.querySelector(`[data-index="${selected}"]`)?.scrollIntoView({ block: "nearest" });
  }, [selected]);

  const showList = open && suggestions.length > 0;

  const onKeyDown = (e: React.KeyboardEvent<HTMLInputElement>): void => {
    if (e.nativeEvent.isComposing) return;
    if (e.key === "Escape" && resolving) {
      e.preventDefault();
      cancelLookup?.();
      return;
    }
    if (e.key === "ArrowDown") {
      e.preventDefault();
      setOpen(true);
      setSelected((s) => Math.min(suggestions.length - 1, s + 1));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setSelected((s) => Math.max(0, s - 1));
    } else if (e.key === "Enter") {
      e.preventDefault();
      if (e.repeat) return;
      const entry = showList && selected >= 0 ? suggestions[selected] : undefined;
      if (entry) entry.run();
      // The mode only ever decides THIS: connect mode dials whatever is
      // typed, search mode dials only a saved host's exact address.
      else if (enterAction(mode, value, savedMatch !== null) === "connect") connectTyped();
    } else if (e.key === "Escape") {
      e.preventDefault();
      // First Escape dismisses the list, a second one abandons the address.
      if (showList) setOpen(false);
      else {
        clear();
        inputRef.current?.focus();
      }
    }
  };

  const invalid = trimmed !== "" && !parsed.ok && !savedMatch;
  const feedbackId = useId();
  const showError = !searchMode && invalid;

  return (
    <div className={classNames(
      embedded && !searchMode && "quick-dial",
      embedded ? "flex min-w-0 flex-1 items-center gap-2" : "flex items-center gap-2 border-b border-subtle bg-surface/40 px-4 py-2",
      (!searchMode || resolving) && "flex-wrap",
    )}>
      {showSupport ? <BoundaryConnect /> : null}
      {showSupport ? <GetHelp /> : null}
      <div className={embedded ? "relative min-w-0 flex-1 basis-44" : "relative min-w-[17rem] flex-1 md:max-w-xl"}>
        {searchMode ? (
          <IconSearch
            size={15}
            className="pointer-events-none absolute start-2.5 top-1/2 -translate-y-1/2 text-tertiary"
          />
        ) : (
          <IconMonitor
            size={15}
            className="pointer-events-none absolute start-2.5 top-1/2 -translate-y-1/2 text-tertiary"
          />
        )}
        <input
          ref={inputRef}
          className={classNames("field min-h-10", searchMode ? "!pe-20 !ps-8" : "mono",
            !searchMode && (lang === "ar" ? "!pl-10 !pr-8 text-right" : "!pr-10 !pl-8"))}
          placeholder={resolving ? t("library.lookingUpNumber", { number: resolving }) :
            searchMode
              ? t("library.searchPlaceholder", { chord: modKeyLabel })
              : t("quick.placeholder", { shortcut })
          }
          aria-label={searchMode ? t("library.searchAria") : t("quick.label")}
          title={searchMode ? undefined : shortcut}
          spellCheck={false}
          autoComplete="off"
          // An address is not a sentence, and the layout is right-to-left by
          // default in this app: without this, the bidi algorithm reorders
          // the parts of `192.168.1.20:1` and `rdp://frontdesk`, and the
          // text ends up somewhere other than where it was typed.
          dir={searchMode ? undefined : "ltr"}
          style={searchMode ? undefined : { unicodeBidi: "isolate" }}
          role="combobox"
          aria-expanded={showList}
          aria-controls={showList ? "quick-connect-list" : undefined}
          aria-autocomplete="list"
          /*
            The option the arrow keys have reached.

            The combobox pattern keeps the DOM focus in the text field and
            points at the active option with `aria-activedescendant`, so a
            screen reader says which row is highlighted. Without it the field
            announced only what was typed, and the person had no idea which
            of the suggestions Enter would take.
          */
          aria-activedescendant={
            showList && selected >= 0 ? `quick-connect-option-${selected}` : undefined
          }
          aria-invalid={showError || undefined}
          aria-describedby={showError ? feedbackId : undefined}
          value={value}
          onChange={(e) => {
            if (resolving) cancelLookup?.();
            const next = e.target.value;
            setValue(next);
            setAttempted(false);
            setOpen(true);
            if (searchMode && looksLikeAddress(next)) setConnectMode();
          }}
          onFocus={() => setOpen(true)}
          onBlur={() => setOpen(false)}
          onKeyDown={onKeyDown}
        />
        {/* Keep the return-to-search control distinct from the dial action. */}
        <button
          type="button"
          className="absolute end-1 top-1/2 -translate-y-1/2 rounded-sm bg-inset px-1.5 py-1 text-2xs font-medium text-secondary hover:bg-raised hover:text-primary"
          title={t(toggle.hintKey)}
          aria-label={searchMode ? undefined : t(toggle.hintKey)}
          aria-pressed={toggle.pressed}
          onMouseDown={(event) => event.preventDefault()}
          onClick={() => {
            if (searchMode) setConnectMode();
            else setSearchMode();
            inputRef.current?.focus();
          }}
        >
          {searchMode ? t("quick.modeConnect") : <IconSearch size={16} />}
        </button>
        {showList ? (
          <div
            ref={listRef}
            id="quick-connect-list"
            role="listbox"
            aria-label={t("quick.suggestions")}
            className="fade-in absolute start-0 end-0 top-full z-30 mt-1 max-h-80 overflow-y-auto rounded-md border border-subtle bg-raised p-1.5 shadow-(--shadow-pop)"
          >
            {suggestions.map((s, i) => (
              <div key={s.key}>
                {/*
                  A heading per group. The list used to be one flat wall of up
                  to thirteen rows, so a person who typed a single character
                  got a screen of recents with no way to tell them from their
                  own computers.
                */}
                {i === 0 || suggestions[i - 1].group !== s.group ? (
                  <p className="px-3 pb-1 pt-2 text-2xs font-semibold uppercase tracking-wide text-tertiary">
                    {t(GROUP_HEADINGS[s.group])}
                  </p>
                ) : null}
                <button
                  data-index={i}
                  id={`quick-connect-option-${i}`}
                  type="button"
                  role="option"
                  aria-selected={i === selected}
                  /*
                    Out of the tab order.

                    The options live inside a listbox, and the combobox
                    pattern says the list is reached with the arrow keys
                    while the focus stays in the field. A focusable option
                    puts every row in the tab order, so a keyboard user
                    tabbed through the whole list instead of through the
                    field, and the highlight the field had nothing to do
                    with.
                  */
                  tabIndex={-1}
                  className={classNames(
                    "flex w-full items-center gap-3 rounded-md px-3 py-2 text-start",
                    i === selected ? "bg-accent text-accent-fg" : "text-primary hover:bg-inset",
                  )}
                  onPointerMove={() => setSelected(i)}
                  // Keeping focus in the field means the blur that closes this
                  // list cannot land before the click that uses it, which would
                  // unmount this button mid-gesture and swallow the click.
                  // Both events are suppressed because WebKit, which is what
                  // this ships on, has not always honoured the pointer one.
                  onPointerDown={(e) => e.preventDefault()}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={s.run}
                >
                  <span className={i === selected ? "opacity-90" : "text-tertiary"}>
                    <SuggestionIcon kind={s.kind} />
                  </span>
                  <bdi className="min-w-0 flex-1 truncate text-sm font-medium">{s.label}</bdi>
                  <span
                    className={classNames(
                      "mono shrink-0 rounded-sm px-1.5 py-0.5 text-[10px] font-semibold tracking-wide",
                      i === selected ? "bg-black/15" : "bg-inset text-tertiary",
                    )}
                  >
                    {protocolLabel(s.protocol)}
                  </span>
                  {s.sub ? (
                    <span
                      className={classNames(
                        "mono truncate text-xs",
                        i === selected ? "opacity-75" : "text-tertiary",
                      )}
                    >
                      <bdi>{s.sub}</bdi>
                    </span>
                  ) : null}
                </button>
              </div>
            ))}
          </div>
        ) : null}
      </div>
      {resolving ? (
        <>
          <span className="sr-only" role="status">{t("library.lookingUpNumber", { number: resolving })}</span>
          <button type="button" className="btn-secondary shrink-0" onClick={() => {
            cancelLookup?.();
            inputRef.current?.focus();
          }}>{t("support.cancel")}</button>
        </>
      ) : !searchMode ? (
        <>
      {locked ? (
        <span className="rounded-sm bg-inset px-2 py-1.5 text-xs font-semibold text-secondary"
          title={savedMatch ? t("quick.viaSaved", { name: savedMatch.friendlyName }) : protocolName(resolved, t)}>
          {resolved === "boundary" ? t("host.protocolBoundary") : protocolLabel(resolved)}
        </span>
      ) : (
        <Select
          aria-label={t("host.protocolAria")}
          wrapperClassName="shrink-0"
          className="!w-auto !py-2 !text-xs"
          value={choice ?? ""}
          onChange={(event) => {
            setChoice(PROTOCOLS.find(p => p === event.target.value) ?? null);
            inputRef.current?.focus();
          }}
        >
          <option value="">{copy.auto}{trimmed && parsed.ok ? " · " + protocolLabel(resolved) : ""}</option>
          {PROTOCOLS.map((p) => <option key={p} value={p}>{protocolLabel(p)}</option>)}
        </Select>
      )}
      <button
        type="button"
        className="btn-primary shrink-0"
        disabled={trimmed === ""}
        onClick={connectTyped}
      >{t("quick.connect")}</button>
      {invalid ? (
        <span
          id={feedbackId}
          className={classNames("min-w-0 basis-full break-words text-xs", attempted ? "text-danger" : "text-secondary")}
          role={attempted ? "alert" : undefined}
        >
          {embeddedPassword(trimmed) ? copy.credentials
            : /^sftp:\/\//i.test(trimmed) ? copy.sftp
            : parsed.ok ? null : addressErrorText(parsed, t)}
        </span>
      ) : displayNumber ? (
        <span className="basis-full text-xs text-secondary">
          {t("quick.chipDisplay", { protocol: "VNC", display: (resolvedPort - DEFAULT_PORT.vnc).toString() })}
          {" · "}{t("quick.port", { port: resolvedPort })}
        </span>
      ) : null}
        </>
      ) : null}
    </div>
  );
}

function SuggestionIcon({ kind }: { kind: Suggestion["kind"] }): ReactNode {
  switch (kind) {
    case "address":
      return <IconArrowRight size={16} />;
    case "nearby":
      return <IconZap size={16} />;
    case "recent":
      return <IconClock size={16} />;
    default:
      return <IconMonitor size={16} />;
  }
}
