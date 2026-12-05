import { useEffect, useRef, useState } from "react";
import { BoundaryProviderSetup } from "./BoundaryProviderSetup";
import { Dialog } from "./primitives";
import { mustInvoke, openSessionWindow, readClipboard, safeListen, type OpenSessionOptions, type SessionWindowOutcome } from "../lib/tauri";
import { rememberRegistryUrl, rememberedRegistryUrl, registry } from "../lib/support";
import { diagnose } from "../lib/diagnose";
import { isLocalOffline } from "../hooks/useLocalOffline";
import {
  helpCodeFromText,
  classifyBoundaryTarget,
  deviceNumberFromHelpTarget,
  isLegacyInvitation,
  registryErrorKind,
} from "../lib/help";
import { describeError } from "../lib/util";
import { useI18n } from "../lib/i18n";
import { useHosts } from "../state/HostsContext";

const NAME_KEY = "deskvnc.boundary.helperName";
const HELP_EVENT = "oraxdesk://help-code";

/**
 * One bridge for deep links, outside React.
 *
 * StrictMode runs an effect twice: the first run asks Rust for the pending
 * code, is cleaned up, and its promise resolves after it is no longer allowed
 * to touch state. The code was then consumed and lost. The bridge has one
 * consumer for the whole window, caches the code until a dialog subscribes,
 * and hands it to the current subscriber rather than to a dead effect.
 */
const helpCodeHandlers = new Set<(code: string) => void>();
let pendingHelpCode: string | null = null;
let helpCodeBridgeStarted = false;

function deliverHelpCode(code: string): void {
    const value = code.trim();
    if (value === "") return;
    pendingHelpCode = value;
    for (const handler of helpCodeHandlers) handler(value);
    // A code is a one-shot handoff. Keep it briefly for a subscriber that is
    // mounting right now, then stop offering a stale dialog on every remount.
    window.setTimeout(() => {
        if (pendingHelpCode === value) pendingHelpCode = null;
    }, 5_000);
}

function startHelpCodeBridge(): void {
    if (helpCodeBridgeStarted) return;
    helpCodeBridgeStarted = true;
    void safeListen<string>(HELP_EVENT, deliverHelpCode);
    void mustInvoke<string | null>("take_pending_help_code")
        .then((code) => {
            if (code) deliverHelpCode(code);
        })
        .catch(() => undefined);
}

function subscribeHelpCode(handler: (code: string) => void): () => void {
    helpCodeHandlers.add(handler);
    if (pendingHelpCode) handler(pendingHelpCode);
    startHelpCodeBridge();
    return () => {
        helpCodeHandlers.delete(handler);
    };
}

function rememberedName(fallback: string): string {
  try {
    const value = localStorage.getItem(NAME_KEY)?.trim() ?? "";
    return value && !/^\d{6,12}$/.test(value) ? value : fallback;
  } catch {
    return fallback;
  }
}

export interface BoundaryConnectProps {
  variant?: "toolbar" | "hero";
  acceptDeepLinks?: boolean;
  autoOpen?: boolean;
  onClosed?: () => void;
  openMachine?: (options: OpenSessionOptions, title: string) => Promise<unknown>;
  openInvitationTab?: (outcome: SessionWindowOutcome) => void;
  /** Render only the form, for the unified help screen. No button, no dialog. */
  embedded?: boolean;
}

export function BoundaryConnect({
  variant = "toolbar",
  acceptDeepLinks = true,
  autoOpen = false,
  onClosed,
  openMachine = openSessionWindow,
  openInvitationTab,
  embedded = false,
}: BoundaryConnectProps = {}) {
  const { t } = useI18n();
  const { hosts, saveHost } = useHosts();
  const [open, setOpen] = useState(autoOpen);
  const [target, setTarget] = useState("");
  const [registryUrl, setRegistryUrl] = useState(rememberedRegistryUrl);
  const [codeService, setCodeService] = useState("");
  const [name, setName] = useState(() => rememberedName(t("support.defaultHelperName")));
  const [machineName, setMachineName] = useState("");
  const [save, setSave] = useState(false);
  const [usePassword, setUsePassword] = useState(false);
  const [password, setPassword] = useState("");
  const [error, setError] = useState("");
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [receiverCheck, setReceiverCheck] = useState<{
    number: string;
    url: string;
    result: "checking" | "ready" | "unconfirmed";
  } | null>(null);
  const checkingReceiver = useRef(false);
  const input = useRef<HTMLInputElement>(null);
  const submitting = useRef(false);
  const registryEdited = useRef(false);
  const mode = classifyBoundaryTarget(target);
  const number = deviceNumberFromHelpTarget(target);
  const effectiveUrl = registryEdited.current ? registryUrl.trim() : "";
  const receiverStatus = receiverCheck?.number === number && receiverCheck.url === effectiveUrl
    ? receiverCheck.result : null;
  const needsRegistry = number !== null || (mode === "invite" && !isLegacyInvitation(target));

  useEffect(() => {
    if (receiverCheck?.result !== "ready") return;
    const timeout = window.setTimeout(() => {
      setReceiverCheck((current) => current === receiverCheck ? null : current);
    }, 20_000);
    return () => window.clearTimeout(timeout);
  }, [receiverCheck]);

  useEffect(() => {
    if (!open && !embedded) return;
    let alive = true;
    void registry.origin().then((url) => {
      if (alive && url && !registryEdited.current) setRegistryUrl(url);
    }).catch(() => undefined);
    return () => { alive = false; };
  }, [embedded, open]);

  useEffect(() => {
    if (!acceptDeepLinks) return;
    return subscribeHelpCode((code) => {
      if (submitting.current) return;
      setTarget(code);
      setError("");
      setOpen(true);
    });
  }, [acceptDeepLinks]);

  function close() {
    if (submitting.current) return;
    setOpen(false);
    setTarget("");
    setReceiverCheck(null);
    setError("");
    setPassword("");
    setUsePassword(false);
    setSave(false);
    setMachineName("");
    setAdvancedOpen(false);
    onClosed?.();
  }

  async function paste() {
    const value = (await readClipboard())?.trim() ?? "";
    if (submitting.current || !input.current) return;
    if (!classifyBoundaryTarget(value)) {
      setError(t("support.invalidTarget"));
    } else {
      setTarget(value);
      setError("");
    }
    input.current?.focus();
  }

  async function checkReceiver() {
    if (!number || submitting.current || checkingReceiver.current) return;
    checkingReceiver.current = true;
    const check = { number, url: effectiveUrl, result: "checking" } as const;
    setReceiverCheck(check);
    try {
      const ready = await mustInvoke<boolean>("registry_check_receiver", { number, url: effectiveUrl });
      setReceiverCheck((current) => current === check ? { ...check, result: ready ? "ready" : "unconfirmed" } : current);
    } catch {
      setReceiverCheck((current) => current === check ? { ...check, result: "unconfirmed" } : current);
    } finally {
      checkingReceiver.current = false;
    }
  }

  async function submit() {
    if (submitting.current || !mode) return;
    // An empty URL asks the native command to use the effective registry.
    // The preview field can still be loading when the person submits.
    const url = registryEdited.current ? registryUrl.trim() : "";
    if (mode === "machine" && usePassword && !password) {
      setError(t("support.enterSessionPassword"));
      return;
    }
    submitting.current = true;
    setBusy(true);
    setError("");
    try {
      const helperName = name.trim() || t("support.defaultHelperName");
      try {
        localStorage.setItem(NAME_KEY, helperName);
      } catch {
        // The current connection does not depend on local storage.
      }
      if (needsRegistry && url) await rememberRegistryUrl(url);
      if (mode === "invite") {
        let invitation = target.trim();
        if (!isLegacyInvitation(invitation)) {
          invitation = await registry.resolveCode(url, helpCodeFromText(invitation));
        }
        const outcome = await mustInvoke<SessionWindowOutcome>("connect_boundary", {
          invitation,
          helperName,
          codeService: codeService.trim() || null,
          asTab: openInvitationTab !== undefined,
        });
        if (outcome?.target === "tab") openInvitationTab?.(outcome);
      } else {
        const address = number === null ? target.trim().toLowerCase() : (await registry.lookupNumber(url, number)).id;
        const title = machineName.trim() || number || t("support.defaultMachineName");
        const boundaryPassword = usePassword ? password : undefined;
        if (save) {
          const existing = hosts.find((host) => host.protocol === "boundary" && host.address.toLowerCase() === address);
          const profile = existing ?? await saveHost({ friendlyName: title, protocol: "boundary", address, port: 0 });
          if (!profile) throw new Error(t("support.saveMachineFailed"));
          await openMachine({ profileId: profile.id, boundaryPassword }, profile.friendlyName);
        } else {
          await openMachine({ address, port: 0, protocol: "boundary", title, boundaryPassword }, title);
        }
      }
      submitting.current = false;
      close();
    } catch (err) {
      const kind = registryErrorKind(err);
      if (kind === "clock") setError(t("support.hostClock"));
      else if (kind === "revoked") setError(t("support.numberRevoked"));
      else if (kind === "notFound") setError(t(mode === "machine" ? "support.numberNotRegistered" : "support.codeInvalid"));
      else if (kind === "network") {
        const diagnosis = diagnose(describeError(err));
        if (isLocalOffline()) setError(t("diagnose.localOffline"));
        else if (diagnosis.key === "diagnose.timedOut") setError(t("support.registrySlow"));
        else if (diagnosis.key === "diagnose.dns") setError(t("support.registryDns"));
        else setError(t("support.registryUnavailable"));
      }
      else {
        console.warn("support session failed to open", describeError(err));
        const diagnosis = diagnose(err);
        setError(diagnosis.key === "diagnose.endedWith" || diagnosis.key === "diagnose.ended"
          ? t("support.openSessionFailed")
          : t(diagnosis.key, diagnosis.args));
      }
    } finally {
      submitting.current = false;
      setBusy(false);
    }
  }

  const help = mode === "machine" ? "support.targetMachineHint" : mode === "invite" ? "support.targetInviteHint" : "support.targetHint";
  const form = (
          <form onSubmit={(event) => { event.preventDefault(); void submit(); }} className="space-y-4" aria-busy={busy}>
            <fieldset disabled={busy} className="min-w-0 space-y-4">
              <div className="space-y-1.5">
                <label htmlFor="help-target" className="block text-sm font-medium">{t("support.targetLabel")}</label>
                <div className="flex items-center gap-2">
                  <input id="help-target" ref={input} required dir="ltr" spellCheck={false} autoComplete="off"
                    aria-describedby="help-target-hint" aria-invalid={target.trim() !== "" && mode === null}
                    className="field min-w-0 flex-1 tabular-nums" maxLength={16384} value={target}
                    onChange={(event) => { setTarget(event.target.value); setReceiverCheck(null); setError(""); }} />
                  <button type="button" className="btn-secondary min-h-9 shrink-0" onClick={() => void paste()}>{t("support.paste")}</button>
                </div>
                <p id="help-target-hint" className="text-xs text-secondary" aria-live="polite">
                  {t(target.trim() && !mode ? "support.invalidTarget" : help)}
                </p>
              </div>
              {number && (
                <div className="flex min-h-9 flex-wrap items-center gap-x-3 gap-y-1">
                  <button type="button" className="btn-secondary min-h-9"
                    disabled={receiverStatus === "checking"} onClick={() => void checkReceiver()}>
                    {t("support.checkReceiver")}
                  </button>
                  <span role="status" className="text-xs text-secondary">
                    {receiverStatus === "checking" ? t("support.checkingReceiver") :
                      receiverStatus === "ready" ? t("support.receiverVerified") :
                      receiverStatus === "unconfirmed" ? t("support.receiverUnconfirmed") : ""}
                  </span>
                </div>
              )}
              {mode === "machine" && (
                <div className="space-y-3 rounded-md border border-subtle bg-inset/50 p-3">
                  <label className="flex min-h-8 items-center gap-2 text-sm">
                    <input type="checkbox" checked={usePassword} onChange={(e) => { setUsePassword(e.target.checked); setPassword(""); setError(""); }} />
                    {t("support.useSessionPassword")}
                  </label>
                  {usePassword && (
                    <label className="block text-sm">{t("support.unattendedPassword")}
                      <input className="field mt-1" type="password" autoComplete="off" required maxLength={1024} value={password} onChange={(e) => setPassword(e.target.value)} />
                      <span className="mt-1 block text-xs text-secondary">{t("support.sessionPasswordHint")}</span>
                    </label>
                  )}
                  <label className="flex min-h-8 items-center gap-2 text-sm">
                    <input type="checkbox" checked={save} onChange={(e) => setSave(e.target.checked)} />
                    {t("support.saveInLibrary")}
                  </label>
                  {save && (
                    <label className="block text-sm">{t("support.libraryName")}
                      <input className="field mt-1" maxLength={80} value={machineName} onChange={(e) => setMachineName(e.target.value)} />
                    </label>
                  )}
                </div>
              )}
              <details className="rounded-md border border-subtle px-3 py-2 text-sm" open={advancedOpen} onToggle={(e) => setAdvancedOpen(e.currentTarget.open)}>
                <summary className="cursor-pointer text-secondary">{t("support.advanced")}</summary>
                <div className="mt-3 grid gap-3">
                  <label>{t("support.registryUrl")}
                    <input className="field mt-1" type="url" dir="ltr" value={registryUrl} onChange={(e) => { registryEdited.current = true; setRegistryUrl(e.target.value); }} />
                  </label>
                  <label>{t("support.yourName")}
                    <input className="field mt-1" maxLength={80} value={name} onChange={(e) => setName(e.target.value)} />
                  </label>
                  {mode !== "machine" && (
                    <>
                      <label>{t("support.codeServiceUrl")}
                        <input className="field mt-1" type="url" dir="ltr" value={codeService} onChange={(e) => setCodeService(e.target.value)} />
                      </label>
                      {advancedOpen && <BoundaryProviderSetup active={open} />}
                    </>
                  )}
                </div>
              </details>
            </fieldset>
            {error && <p role="alert" className="break-words rounded-md bg-danger/10 px-3 py-2 text-sm text-danger">{error}</p>}
            <div className="flex flex-wrap justify-end gap-2">
              <button type="button" className="btn-secondary min-h-9" disabled={busy} onClick={close}>{t("support.cancel")}</button>
              <button type="submit" className="btn-primary min-h-9" disabled={busy || mode === null}>{busy ? t("support.opening") : t("support.connect")}</button>
            </div>
  </form>
  );
  if (embedded) return form;
  return (
    <>
      {!autoOpen && (
        <button type="button" className={variant === "hero" ? "btn-primary px-6 py-3" : "btn-primary min-h-9"} onClick={() => setOpen(true)}>
          {t("support.connectDevice")}
        </button>
      )}
      {open && (
        <Dialog title={t("support.connectDevice")} onClose={close} width={512} initialFocusSelector="#help-target">
          {form}
        </Dialog>
      )}
    </>
  );
}
