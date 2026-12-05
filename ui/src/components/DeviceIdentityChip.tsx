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

export function DeviceIdentityChip({ prominent = false }: { prominent?: boolean }): ReactNode {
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
  const lostAddress = status === "published" && receiving?.reachable === false;
  const look = deviceStatusLook(lostAddress || (off && !asked) ? "no-address" : status);
  const tone = issue && status !== "revoked" ? (issue.recoverable ? "warn" : "bad") : look.tone;
  const sentence = checking ? t("device.status.checking") :
    status === "revoked" ? t(look.labelKey) :
    off ? t("device.receivingOff") :
    issue ? t(issue.label) :
    asked ? t(look.labelKey) :
    receiving?.reachable ? t("device.receivingReady") :
    receiving?.enabled ? t("device.receivingStarting") : t(look.labelKey);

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
        "relative mx-auto grid min-w-0 overflow-hidden rounded-md border border-subtle bg-inset/50",
        prominent
          ? "w-full max-w-[27rem] grid-cols-[1.25rem_minmax(0,1fr)_1.25rem] sm:grid-cols-[2rem_minmax(0,1fr)_2rem]"
          : "w-fit max-w-full grid-cols-[2rem_minmax(0,1fr)_2rem]",
      )}
      aria-busy={checking || undefined}
    >
      <span aria-hidden="true" className={classNames("absolute inset-y-0 start-0 w-[3px]", DEVICE_TONE_CLASS[tone])} />
      <button
        type="button"
        onClick={(event) => { event.stopPropagation(); copy(); }}
        aria-label={`${t("device.copyNumber")}: ${groupDigits(identity.number)}. ${sentence}`}
        title={`${t("device.numberHint")} ${t("device.copyNumber")}`}
        className={classNames("group col-start-2 row-start-1 flex min-w-0 flex-col items-center gap-1 rounded-md text-center transition-colors hover:bg-inset",
          prominent ? "px-1 py-2.5" : "px-1.5 py-2")}
      >
        {prominent && <span className="text-xs font-medium text-secondary">{t("helpCenter.device")}</span>}
        <span className={classNames("flex items-center sm:gap-2.5", prominent ? "gap-1" : "gap-1.5")}>
          <IconMonitor size={16} className={classNames("shrink-0 text-accent", prominent && "size-3 sm:size-4")} />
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
            className={classNames("mono shrink-0 whitespace-nowrap font-extrabold leading-none tabular-nums text-primary",
              prominent
                ? "text-[clamp(1.5rem,7vw,2.625rem)] tracking-normal max-[359px]:text-lg sm:tracking-[0.04em]"
                : "text-[clamp(1.25rem,5vw,2.25rem)] tracking-[0.04em]")}
          >
            {groupDigits(identity.number)}
          </span>
          {copied ? (
            <IconCheck size={16} className={classNames("shrink-0 text-success", prominent && "size-3 sm:size-4")} />
          ) : (
            <IconClipboard
              size={16}
              className={classNames("shrink-0 text-tertiary group-hover:text-primary", prominent && "size-3 sm:size-4")}
            />
          )}
        </span>
        <span
          className="max-w-[22rem] text-xs text-secondary"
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
        className="col-start-3 row-start-1 grid min-w-0 place-items-center border-s border-subtle text-tertiary transition-colors hover:bg-inset hover:text-primary disabled:opacity-60"
      >
        <IconRefresh size={13} className={checking ? "animate-spin" : undefined} />
      </button>
      {off && (
        <button type="button" className="col-span-full min-h-9 border-t border-subtle px-2 text-xs font-medium text-accent hover:bg-inset"
          disabled={enabling} onClick={() => void enable()}>
          {t(enabling ? "device.receivingStarting" : "device.enableReceiving")}
        </button>
      )}
      <span className="sr-only" role="status">{checking || asked || off === false ? sentence : ""}</span>
      {error ? (
        <p role="alert" className="col-span-full break-words px-3 py-1 text-xs text-danger">{error}</p>
      ) : issue && (
        <p role={issue.recoverable ? "status" : "alert"}
          className={classNames("col-span-full break-words px-3 py-1 text-xs", issue.recoverable ? "text-warning" : "text-danger")}>
          {t(issue.detail)}
        </p>
      )}
    </div>
  );
}
