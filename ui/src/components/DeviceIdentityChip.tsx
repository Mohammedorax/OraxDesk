import { useCallback, useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { useI18n } from "../lib/i18n";
import { mustInvoke, writeClipboard } from "../lib/tauri";
import { support, unattendedIssue, useSupport } from "../lib/support";
import { classNames, describeError } from "../lib/util";
import {
  checkDeviceStatus,
  deviceStatusLook,
  DEVICE_TONE_CLASS,
  type DeviceStatus,
} from "../lib/deviceStatus";
import { groupDigits } from "./DeviceNumber";
import { IconCheck, IconClipboard, IconMonitor, IconRefresh } from "./icons";

interface Identity {
  id: string;
  number: string;
}

/**
 * The reachability check, shared by the two chips on this machine: the Library
 * header one and the one inside Help. This is a subscribed store, not just a
 * cached value: a chip that is already mounted must re-render when the other
 * one finishes a check, or the two would disagree. `checking` is shared too,
 * so a second chip cannot spend another rate-limited request while one is in
 * flight.
 */
interface SharedDeviceState {
  identity: Identity | null;
  status: DeviceStatus;
  asked: boolean;
  checking: boolean;
}
let shared: SharedDeviceState = {
  identity: null,
  status: "unchecked",
  asked: false,
  checking: false,
};
let checkGeneration = 0;
const uncheckedStatus = { status: "unchecked", asked: false, checking: false } as const;
const subscribers = new Set<() => void>();
function publish(patch: Partial<SharedDeviceState>): void {
  shared = { ...shared, ...patch };
  for (const listener of subscribers) listener();
}
function subscribe(listener: () => void): () => void {
  subscribers.add(listener);
  return () => {
    subscribers.delete(listener);
  };
}
function snapshot(): SharedDeviceState {
  return shared;
}

/**
 * This computer's nine-digit number, in the top bar, where a person is when
 * somebody asks them for it.
 *
 * It used to be a full-width card on a row of its own under the bar: a whole
 * band of the window for nine digits, and one more thing to scan before
 * reaching the library. The number is a fact about the MACHINE, like the
 * window title, so it belongs beside the name at the top rather than in a
 * section of its own.
 *
 * It now also says whether anybody can reach this number, because "read out
 * your number" is only half of the exchange: the person asking needs the
 * registry to have an address for this computer, and the person reading it out
 * has no other way to find that out.
 *
 * That state is asked for ONCE PER CLICK and never polled. The registry is
 * rate limited and its free plan has a daily request budget, so a card that
 * refreshed itself in the background would spend that budget on a screen
 * nobody is reading. The strip and the sentence are two carriers of the same
 * fact, deliberately: colour alone is unreadable to some people.
 */
export function DeviceIdentityChip({ toolbar = false }: { toolbar?: boolean }): ReactNode {
  const { t } = useI18n();
  const view = useSupport();
  const [enabling, setEnabling] = useState(false);
  const [error, setError] = useState("");
  const { identity, status, asked, checking } = useSyncExternalStore(subscribe, snapshot, snapshot);
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | null>(null);

  useEffect(() => {
    let alive = true;
    // Two chips are mounted on the Library screen (header and Help). Ask for
    // the machine's number once and let both read the same answer.
    if (shared.identity === null) {
      void mustInvoke<Identity>("machine_identity")
        .then((value) => {
          if (alive && value?.number && !shared.identity) publish({ identity: value });
        })
        .catch(() => undefined);
    }
    // The registry can assign a different number than the one derived from
    // the key (a collision is disambiguated), so the chip follows whatever
    // the registration settled on. What the last check said was about the OLD
    // number, so it is discarded rather than shown against the new one.
    const onNumber = (event: Event): void => {
      const next = (event as CustomEvent<string>).detail;
      if (!next || !shared.identity || next === shared.identity.number) return;
      checkGeneration++;
      publish({
        identity: { ...shared.identity, number: next },
        ...uncheckedStatus,
      });
    };
    window.addEventListener("oraxdesk:registry-number", onNumber);
    return () => {
      alive = false;
      window.removeEventListener("oraxdesk:registry-number", onNumber);
      if (timer.current !== null) window.clearTimeout(timer.current);
    };
  }, []);

  const copy = useCallback((): void => {
    if (!identity) return;
    void writeClipboard(identity.number).then((ok) => {
      if (!ok) return;
      setCopied(true);
      if (timer.current !== null) window.clearTimeout(timer.current);
      timer.current = window.setTimeout(() => setCopied(false), 1600);
    });
  }, [identity]);

  const check = useCallback((): void => {
    const number = shared.identity?.number;
    if (!number || shared.checking) return;
    const generation = ++checkGeneration;
    publish({ checking: true });
    void checkDeviceStatus(number).then((status) => {
      if (generation !== checkGeneration) return;
      publish({ status, asked: true, checking: false });
    });
  }, []);

  if (identity === null) return null;

  const receiving = view?.unattended;
  const issue = unattendedIssue(receiving);
  const off = receiving?.enabled === false;
  const look = deviceStatusLook(off && status !== "revoked" ? "no-address" : status);
  const tone = issue && status !== "revoked" ? (issue.recoverable ? "warn" : "bad") : look.tone;
  const sentence = status === "revoked" ? t(look.labelKey) :
    off ? t("device.receivingOff") :
    issue ? t(issue.label) :
    receiving?.reachable ? t("device.receivingReady") :
    receiving?.enabled && !asked ? t("device.receivingStarting") : t(look.labelKey);

  async function enable() {
    setEnabling(true);
    setError("");
    try {
      await support.setUnattended(true);
      checkGeneration++;
      publish(uncheckedStatus);
    } catch (err) {
      setError(describeError(err));
    } finally {
      setEnabling(false);
    }
  }

  return (
    <div
      className={classNames(
        "flex min-w-0 flex-wrap items-stretch overflow-hidden rounded-md border border-subtle bg-inset/50",
        toolbar ? "max-w-full" : "mx-auto w-fit max-w-full justify-center",
      )}
      aria-busy={checking || undefined}
    >
      {/* The inline-start edge states the colour. It is the second carrier,
          never the only one: the sentence below the digits says the same
          thing in words. */}
      <span aria-hidden="true" className={classNames("w-[3px] shrink-0", DEVICE_TONE_CLASS[tone])} />
      <button
        type="button"
        onClick={copy}
        // The name carries the action, the digits and the state, so a screen
        // reader hears the whole card from the one control that copies it.
        aria-label={`${t("device.copyNumber")}: ${groupDigits(identity.number)}. ${sentence}`}
        title={`${t("device.numberHint")} ${t("device.copyNumber")}`}
        // The number is the one thing on this bar a person reads aloud to
        // somebody else, so it is the largest text in the header rather than a
        // label beside an icon. The vertical padding is what keeps the two
        // lines (digits, state) inside a 48-pixel bar without clipping.
        className={classNames("group flex min-w-0 flex-col items-center gap-1 bg-inset/40 py-1.5 text-center transition-colors hover:bg-inset",
          toolbar ? "px-2.5" : "px-4")}
      >
        <span className={classNames("flex items-center", toolbar ? "gap-1.5" : "gap-2.5")}>
          <IconMonitor size={toolbar ? 14 : 18} className="shrink-0 text-accent" />
          {/*
            The spaces between the groups are bidi neutrals: in an Arabic
            paragraph "123 456 789" would be laid out right to left. The run is
            isolated and pinned LTR so the digits stay in the order they are
            in, tabular figures keep each digit in its own column, and the
            number is never truncated: it is the thing a person reads aloud.
          */}
          <span
            dir="ltr"
            style={{ unicodeBidi: "isolate" }}
            className={classNames("mono shrink-0 whitespace-nowrap font-extrabold leading-none tabular-nums tracking-[0.04em] text-primary",
              toolbar ? "text-xl" : "text-[clamp(1.375rem,5vw,2.25rem)]")}
          >
            {groupDigits(identity.number)}
          </span>
          {copied ? (
            <IconCheck size={toolbar ? 14 : 18} className="shrink-0 text-success" />
          ) : (
            <IconClipboard
              size={toolbar ? 14 : 18}
              className="shrink-0 text-tertiary group-hover:text-primary"
            />
          )}
        </span>
        <span
          className={toolbar ? "w-full max-w-48 truncate text-xs text-secondary" : "max-w-[22rem] text-xs text-secondary"}
          title={sentence}
        >
          {sentence}
        </span>
      </button>
      {/* The one way to ask. Named, because an icon on its own is a guess, and
          disabled while asking so a second click cannot spend a second lookup
          on the same answer. */}
      <button
        type="button"
        onClick={check}
        disabled={checking}
        aria-label={t("device.status.check")}
        title={t("device.status.check")}
        className="shrink-0 border-s border-subtle px-1.5 text-tertiary transition-colors hover:bg-inset hover:text-primary disabled:opacity-60"
      >
        <IconRefresh size={13} className={checking ? "animate-spin" : undefined} />
      </button>
      {off && (
        <button type="button" className="min-h-9 border-s border-subtle px-2 text-xs font-medium text-accent hover:bg-inset"
          disabled={enabling} onClick={() => void enable()}>
          {t(enabling ? "device.receivingStarting" : "device.enableReceiving")}
        </button>
      )}
      <span className="sr-only" role="status">{asked || off === false ? sentence : ""}</span>
      {error ? (
        <p role="alert" className="basis-full break-words px-3 py-1 text-xs text-danger">{error}</p>
      ) : issue && (
        <p role={issue.recoverable ? "status" : "alert"}
          className={classNames("basis-full break-words px-3 py-1 text-xs", issue.recoverable ? "text-warning" : "text-danger")}>
          {t(issue.detail)}
        </p>
      )}
    </div>
  );
}
