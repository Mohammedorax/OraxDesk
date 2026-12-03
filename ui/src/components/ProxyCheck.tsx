import { useId, useRef, useState } from "react";
import { isIpv6Literal } from "../lib/address";
import { diagnose } from "../lib/diagnose";
import { useT, type MessageKey } from "../lib/i18n";
import { inTauri, mustInvoke } from "../lib/tauri";
import { describeError } from "../lib/util";

type Props = {
  host: string;
  port: string;
  setHost: (value: string) => void;
  setPort: (value: string) => void;
};

type Result = {
  host: string;
  port: string;
  message: MessageKey;
  elapsed?: number;
};

export function ProxyCheck({ host, port, setHost, setPort }: Props) {
  const t = useT();
  const id = useId();
  const hostInput = useRef<HTMLInputElement>(null);
  const portInput = useRef<HTMLInputElement>(null);
  const revision = useRef(0);
  const inFlight = useRef(false);
  const [checking, setChecking] = useState(false);
  const [attempted, setAttempted] = useState(false);
  const [rejectedAddress, setRejectedAddress] = useState(false);
  const [result, setResult] = useState<Result | null>(null);
  const hostname = host.trim().replace(/^\[([^\]]+:[^\]]*)\]$/, "$1");
  const portNumber = port.trim();
  const ipv6Invalid = hostname.includes(":") && !isIpv6Literal(hostname);
  const hostInvalid = !hostname || /[\s/\\?#@\[\]]/.test(hostname)
    || ipv6Invalid;
  const portInvalid = !/^\d+$/.test(portNumber) || Number(portNumber) < 1 || Number(portNumber) > 65535;
  const current = result?.host === host && result.port === port ? result : null;

  function edit(setValue: (value: string) => void, value: string) {
    revision.current++;
    setResult(null);
    setValue(value);
  }

  function editHost(value: string) {
    const containsUrlOrCredentials = value.includes("://") || value.includes("@");
    setRejectedAddress(containsUrlOrCredentials);
    edit(setHost, containsUrlOrCredentials ? "" : value);
  }

  async function check() {
    if (inFlight.current) return;
    setAttempted(true);
    if (hostInvalid || portInvalid) {
      (hostInvalid ? hostInput : portInput).current?.focus();
      return;
    }
    if (!inTauri()) {
      setResult({ host, port, message: "prefs.socks5TestUnavailable" });
      return;
    }

    const checkedRevision = revision.current;
    inFlight.current = true;
    setChecking(true);
    setResult(null);
    const started = performance.now();
    let outcome: Result;
    try {
      await mustInvoke("test_socks5_proxy", { host: hostname, port: portNumber }, 10_000);
      outcome = { host, port, message: "prefs.socks5TestOk", elapsed: Math.round(performance.now() - started) };
    } catch (error) {
      const reason = describeError(error);
      const diagnosis = diagnose(reason).key;
      let message: MessageKey = "prefs.socks5TestFailed";
      if (reason.includes("proxy requires authentication method")) message = "prefs.socks5AuthRequired";
      else if (reason.includes("proxy answered greeting version")) message = "prefs.socks5WrongProtocol";
      else if (diagnosis === "diagnose.dns") message = "prefs.socks5Dns";
      else if (diagnosis === "diagnose.refused") message = "prefs.socks5Refused";
      else if (diagnosis === "diagnose.timedOut") message = "prefs.socks5Timeout";
      outcome = { host, port, message };
    } finally {
      inFlight.current = false;
      setChecking(false);
    }
    if (checkedRevision === revision.current) setResult(outcome);
  }

  const hostError = rejectedAddress || (attempted && hostInvalid);
  const portError = attempted && portInvalid;
  return (
    <div className="mt-4 flex flex-col gap-3">
      <div>
        <label data-pref-label={t("prefs.socks5Host")} htmlFor={`${id}-host`} className="text-sm">
          {t("prefs.socks5Host")}
        </label>
        <input
          id={`${id}-host`} ref={hostInput} dir="ltr" spellCheck={false} autoComplete="off"
          value={host} onChange={(event) => editHost(event.target.value)}
          aria-invalid={hostError || undefined}
          aria-describedby={hostError ? `${id}-host-error` : undefined}
          placeholder="127.0.0.1"
          className="mt-1 w-full rounded border border-subtle bg-inset p-2 aria-invalid:border-danger"
        />
        {hostError && (
          <p id={`${id}-host-error`} className="mt-1 text-xs text-danger">
            {t(rejectedAddress ? "prefs.socks5HostRejected" : "prefs.socks5HostError")}
          </p>
        )}
      </div>
      <div>
        <label data-pref-label={t("prefs.socks5Port")} htmlFor={`${id}-port`} className="text-sm">
          {t("prefs.socks5Port")}
        </label>
        <input
          id={`${id}-port`} ref={portInput} dir="ltr" inputMode="numeric" autoComplete="off"
          value={port} onChange={(event) => edit(setPort, event.target.value)}
          aria-invalid={portError || undefined}
          aria-describedby={`${id}-port-hint`}
          placeholder="1080"
          className="mt-1 w-full rounded border border-subtle bg-inset p-2 aria-invalid:border-danger"
        />
        <p id={`${id}-port-hint`} className={portError ? "mt-1 text-xs text-danger" : "mt-1 text-xs text-secondary"}>
          {t("prefs.socks5PortHint")}
        </p>
      </div>
      <p className="text-xs text-secondary">{t("prefs.socks5Scope")}</p>
      <button type="button" className="btn-secondary self-start" disabled={checking} onClick={() => void check()}>
        {t("prefs.socks5Test")}
      </button>
      <div role="status" className={current && current.elapsed === undefined ? "text-xs text-warning" : "text-xs text-secondary"}>
        {checking ? t("prefs.socks5Testing")
          : current ? t(current.message, current.elapsed === undefined ? undefined : { ms: String(current.elapsed) })
            : null}
      </div>
    </div>
  );
}
