/**
 * Connecting / reconnecting / disconnected overlays for a session window.
 *
 * Pulled out of `Session.tsx` so `SshSession.tsx` can render the exact same
 * panels over a terminal that `SessionView` renders over the framebuffer
 * canvas, rather than a second copy that drifts from the original the next
 * time the wording or the reconnect countdown changes. Nothing in here is
 * VNC/RDP specific; the only per-protocol shaping (auth method labels, the
 * "security settings" deep link) already lives behind props the caller
 * supplies.
 */
import { useEffect, useRef, useState, type ReactNode } from "react";
import { authMethodLabel } from "../hooks/useSession";
import { diagnoseConnection, INVITATION_SPENT, isAuthFailure, opensSecuritySettings } from "../lib/diagnose";
import { useLocalOffline } from "../hooks/useLocalOffline";
import { useLang, useT, type Translate } from "../lib/i18n";
import type { SessionState } from "../lib/types";
import { usePaneVisible } from "./Pane";

// -------------------------------------------------------- connecting overlay

const STAGES = ["resolving", "connecting", "authenticating", "negotiating"] as const;

/**
 * The name of each stage, as a key in the catalogue.
 *
 * The stage list shows all four, with the one in flight spelled out. The
 * stage in flight is the one that carries the method, so the plain name is
 * what the other three rows use.
 */
const STAGE_LABELS = {
  resolving: "overlay.stageResolving",
  connecting: "overlay.stageConnecting",
  authenticating: "overlay.stageAuthenticating",
  negotiating: "overlay.stageNegotiating",
} as const;

/**
 * How long the connecting panel waits before it says something more.
 *
 * Ten seconds is long enough that a normal handshake never sees the extra
 * line, and short enough that a person whose machine is off is not left
 * staring at "Connecting" with nothing to act on.
 */
const SLOW_CONNECT_MS = 10_000;

function stageLabel(t: Translate, st: SessionState): string {
  switch (st.state) {
    case "resolving":
      return t("overlay.stageResolving");
    case "connecting":
      return t("overlay.stageConnecting");
    case "authenticating":
      if (st.method === "Waiting for the person to approve sharing") return t("overlay.boundaryWaitingApproval");
      if (st.method === "Finding the computer") return t("overlay.boundaryFinding");
      if (st.method === "Establishing secure connection") return t("overlay.boundaryTransport");
      if (st.method === "Checking authorization on the remote computer") return t("overlay.boundaryChecking");
      if (st.method === "Connecting to the person needing help") return t("overlay.stageConnecting");
      // The wire value is a stable identifier, so the copy is the UI's own.
      // An unrecognised one comes back verbatim rather than as a blank.
      return `${t("overlay.stageAuthenticating")} (${authMethodLabel(st.method)})`;
    case "negotiating":
      return t("overlay.stageNegotiating");
    default:
      return t("overlay.stagePreparing");
  }
}

export function ConnectingOverlay({ state, name, onCancel, support, delayed, onRefresh, recovering, onDetails }: {
  recovering?: boolean;
  onDetails?: () => void;
  support?: boolean;
  delayed?: boolean;
  onRefresh?: () => void;
  state: SessionState;
  name: string;
  onCancel: () => void;
}): ReactNode {
  const t = useT();
  const localOffline = useLocalOffline();
  const ar = useLang() === "ar";
  const [requesting,setRequesting] = useState(false);
  useEffect(() => {
    if (!requesting) return;
    const timer = window.setTimeout(() => setRequesting(false), 3000);
    return () => window.clearTimeout(timer);
  }, [requesting]);
  const waiting = state.state === "connected";
  const idx = waiting ? STAGES.length - 1 : STAGES.indexOf(state.state as (typeof STAGES)[number]);
  /**
   * How long the connection has been trying.
   *
   * The panel names the stage and stops there, so a person whose machine is
   * off or asleep waits with nothing but "Connecting" and no idea whether the
   * app is working. After a while it says so, and says what to check.
   */
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    setSlow(false);
    const timer = window.setTimeout(() => setSlow(true), support ? 3000 : SLOW_CONNECT_MS);
    return () => window.clearTimeout(timer);
  }, [support, state.state, state.state === "authenticating" ? state.method : null]);
  const hint = localOffline ? "diagnose.localOffline"
    : state.state === "authenticating" && state.method === "Waiting for the person to approve sharing"
      ? "overlay.askHostToApprove"
      : waiting && support ? null
      : slow && support && state.state === "authenticating" && state.method === "Establishing secure connection"
        ? "overlay.boundaryTransportSlow"
      : slow ? (state.state === "resolving" ? "overlay.slowResolving" : "overlay.stillTrying")
      : null;
  return (
    <div className={"absolute inset-0 flex items-center justify-center " + (recovering ? "bg-scrim" : "bg-canvas")}>
      <div className="session-copy session-steps w-96 max-h-full overflow-y-auto break-words max-w-[calc(100%-1rem)] rounded-lg border border-subtle bg-surface p-5 shadow-(--shadow-pop)">
        <p className="mb-3 text-base font-semibold text-primary">
          {t("library.connectingTo", { address: name })}
        </p>
        <div role="status" aria-live="polite" aria-atomic="true">
          {support && recovering && <p className="mb-2 text-sm font-medium text-warning">
            {ar ? "الصورة متوقفة مؤقتًا. سيعود التحكم بعد استعادة العرض والتأكد من الإذن." :
              "Picture paused. Control will resume after a fresh picture and permission check."}
          </p>}
          {support ? (
            <p className="min-h-8 text-sm text-primary fade-in">
              {waiting ? (delayed ? (ar ? "تأخّر وصول الصورة. التحكم متوقف مؤقتًا." : "Picture delayed. Control paused.")
                : t("overlay.firstPicture")) : stageLabel(t, state)}
            </p>
          ) : <ol className="space-y-0.5">
            {STAGES.map((s, i) => (
              <li key={s} aria-current={i === idx ? "step" : undefined} className="flex items-center gap-2 text-xs">
                <span
                  className={
                    i < idx
                      ? "h-1.5 w-1.5 rounded-full bg-success"
                      : i === idx
                        ? "h-1.5 w-1.5 motion-safe:animate-pulse rounded-full bg-accent"
                        : "h-1.5 w-1.5 rounded-full bg-inset"
                  }
                />
                <span className={i === idx ? "text-primary" : "text-tertiary"}>
                  {i === idx ? (waiting ? t("overlay.firstPicture") : stageLabel(t, state)) : t(STAGE_LABELS[s])}
                </span>
              </li>
            ))}
          </ol>}
          {hint ? (
            <p className="mt-3 border-t border-subtle pt-3 text-xs text-secondary">
              {t(hint)}
            </p>
          ) : null}
        </div>
        <div className="mt-4 flex flex-wrap justify-end gap-2">
          {support && (slow || localOffline || delayed) && onDetails && (
            <button type="button" className="btn-secondary" onClick={onDetails}>{t("session.connectionInfo")}</button>
          )}
          {support && waiting && delayed && onRefresh && (
            <button type="button" className="btn-primary" disabled={requesting || localOffline}
              onClick={() => {setRequesting(true); onRefresh();}}>
              {requesting ? (ar ? "جارٍ تحديث الشاشة…" : "Refreshing…") : ar ? "تحديث الشاشة" : "Refresh screen"}
            </button>
          )}
          <button type="button" className="btn-secondary" onClick={onCancel}>{t("support.cancel")}</button>
        </div>
      </div>
    </div>
  );
}

// --------------------------------------------------------- reconnect overlay

export function ReconnectOverlay({
  name,
  attempt,
  nextRetryMs,
  reason,
  symbol,
  onRetryNow,
  picturePaused,
  onDisconnect,
  onCopyDiagnostics,
}: {
  name: string;
  attempt: number;
  nextRetryMs: number;
  reason: string;
  symbol?: string;
  onRetryNow: () => void;
  picturePaused?: boolean;
  onDisconnect: () => void;
  onCopyDiagnostics?: () => void;
}): ReactNode {
  const t = useT();
  const localOffline = useLocalOffline();
  const owns = usePaneVisible();
  const retryButton = useRef<HTMLButtonElement>(null);
  const [secs, setSecs] = useState(() => Math.ceil(nextRetryMs / 1000));
  useEffect(() => {
    if (owns) retryButton.current?.focus();
  }, [owns]);
  useEffect(() => {
    const deadline = performance.now() + nextRetryMs;
    let timer: number | undefined;
    const tick = () => {
      const left = Math.max(0, deadline - performance.now());
      const seconds = Math.ceil(left / 1000);
      setSecs(seconds);
      if (seconds > 0) timer = window.setTimeout(tick, Math.ceil(left - (seconds - 1) * 1000));
    };
    tick();
    return () => window.clearTimeout(timer);
  }, [nextRetryMs, attempt]);

  const diagnosis = diagnoseConnection(reason, symbol, localOffline);

  // Translucent scrim OVER the last known frame, never a blank screen.
  return (
    <div className="fade-in absolute inset-0 z-20 flex items-center justify-center bg-scrim px-4">
      <div
        role="dialog"
        aria-label={t("overlay.reconnectingTo", { name, attempt })}
        className="session-copy session-recovery w-[28rem] min-w-0 max-h-full overflow-y-auto rounded-lg border border-subtle bg-raised p-5 shadow-(--shadow-pop)"
      >
        <div className="mb-1 overflow-hidden rounded-pill bg-inset">
          <div className="indeterminate-bar h-0.5 w-1/3 bg-accent" />
        </div>
        <p className="mt-3 break-words text-sm font-medium text-primary">
          <span role="status">{t("overlay.reconnectingTo", { name, attempt })}</span>
          <span aria-hidden="true">
            {secs > 0 ? t("overlay.retryingIn", { secs }) : t("overlay.retryingNow")}
          </span>
        </p>
        {picturePaused && <p className="mt-1 text-sm text-warning">{t("overlay.picturePaused")}</p>}
        {reason || symbol || localOffline ? (
          <p className="mt-1 break-words text-xs text-secondary" role="status">
            {t(diagnosis.key === "diagnose.endedWith" ? "overlay.connectionInterrupted" : diagnosis.key, diagnosis.args)}
          </p>
        ) : null}
        {diagnosis.key === "diagnose.endedWith" ? <TechnicalDetails reason={reason} /> : null}
        <div className="mt-4 flex flex-wrap justify-end gap-2.5">
          {onCopyDiagnostics ? <button type="button" className="btn-secondary" onClick={onCopyDiagnostics}>
            {t("session.diagnosticsPreview")}
          </button> : null}
          <button type="button" className="btn-secondary" onClick={onDisconnect}>
            {t("overlay.disconnect")}
          </button>
          <button ref={retryButton} type="button" className="btn-primary" onClick={onRetryNow}>
            {t("overlay.retryNow")}
          </button>
        </div>
      </div>
    </div>
  );
}

// ------------------------------------------------------- terminal disconnect
//
// `diagnose` and `isAuthFailure` live in `lib/diagnose.ts`. They are pure
// string-to-string functions with no React in them, and the vitest include
// pattern does not collect `.tsx`, so while they were here the branch
// ordering everything below depends on could not be tested at all.

export function DisconnectedOverlay({
  name,
  reason,
  canRetry,
  symbol,
  profileId,
  onEditSecurity,
  onReconnect,
  onNewInvitation,
  onClose,
  onCopyDiagnostics,
}: {
  name: string;
  reason: string;
  canRetry: boolean;
  /** The protocol''s own name for the failure, when it has one. */
  symbol?: string;
  /** Null for an ad-hoc session: there is no profile to open in the editor. */
  profileId: string | null;
  onEditSecurity: (() => void) | null;
  onReconnect: (options?: { reprompt?: boolean }) => void;
  /**
   * Open the entry for a NEW invitation code, for a session whose code is
   * spent (see `INVITATION_SPENT`). Null where there is none to offer — a
   * terminal beside a session never opens one, and this symbol is never
   * theirs anyway.
   */
  onNewInvitation?: (() => void) | null;
  onClose: () => void;
  onCopyDiagnostics?: () => void;
}): ReactNode {
  const t = useT();
  const localOffline = useLocalOffline();
  const panelRef = useRef<HTMLDivElement>(null);
  const owns = usePaneVisible();
  // Move focus off the canvas: it keeps Enter/Space on the default action and
  // takes the keystrokes out of the remote input hook's reach.
  useEffect(() => {
    if (!owns) return;
    const el = panelRef.current;
    (el?.querySelector<HTMLElement>("[data-autofocus]") ??
      el?.querySelector<HTMLElement>("button"))?.focus();
  }, [owns]);

  const text = typeof reason === "string" ? reason : "";
  const authFailure = isAuthFailure(text, symbol);
  const diagnosis = diagnoseConnection(reason, symbol, localOffline);
  const securityFix = opensSecuritySettings(text, symbol);
  // A spent invitation is never offered a reconnect: the code was single use
  // and is gone, so the only action that can lead anywhere is a NEW one.
  const spentInvitation = symbol === INVITATION_SPENT;
  const invitationCause = spentInvitation ? diagnoseConnection(reason, undefined, localOffline) : null;
  // A rejected password is ALWAYS retryable from the user's side, whatever the
  // core said: `can_retry: false` means "do not reconnect automatically", not
  // "there is nothing this person can do". Offering only a Close button after
  // three wrong attempts is the dead end the report was about.
  const retryable = !spentInvitation && (canRetry || authFailure);
  const identityRisk = diagnosis.key === "diagnose.hostKeyChanged" || diagnosis.key === "diagnose.tlsUnverified"
    || symbol === "ssh-host-key-changed" || symbol === "certificate-changed" || symbol === "certificate-untrusted";

  return (
    <div className="fade-in absolute inset-0 z-30 flex items-center justify-center bg-scrim">
      {/*
        `role="dialog"` is load-bearing, not decoration: the remote keyboard hook
        (render/input.ts `LOCAL_UI_SELECTOR`) uses it to tell our own overlays
        from the remote desktop, so without it every keystroke in here would be
        forwarded and preventDefault-ed.
      */}
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-label={t("overlay.disconnectedFrom", { name })}
        className="session-copy session-recovery w-[28rem] min-w-0 max-h-full overflow-y-auto max-w-[calc(100%-16px)] rounded-lg border border-subtle bg-raised p-5 shadow-(--shadow-pop)"
      >
        {/*
          Both lines break inside a word, which for once is the right kind of
          ugly. A machine name can be a long unbroken string, and a disconnect
          reason can carry an SSH fingerprint: forty-odd characters with no
          space, no hyphen and nowhere for the browser to wrap, which is
          exactly what ran off the side of this panel.
        */}
        <p className="text-base font-semibold break-words text-primary">
          {t("overlay.disconnectedFrom", { name })}
        </p>
        <p className="mt-2 text-sm break-words text-secondary" role="alert">
          {t(diagnosis.key === "diagnose.endedWith" ? "diagnose.ended" : diagnosis.key, diagnosis.args)}
        </p>
        {diagnosis.key === "diagnose.endedWith" ? <TechnicalDetails reason={reason} /> : null}
        {invitationCause?.key === "diagnose.endedWith" ? <TechnicalDetails reason={reason} />
          : invitationCause && invitationCause.key !== "diagnose.ended" ? (
            <p className="mt-1.5 break-words text-xs text-secondary">
              {t(invitationCause.key, invitationCause.args)}
            </p>
          ) : null}
        {!spentInvitation && !authFailure ? (
          <p className="mt-2 rounded-md bg-inset px-3 py-2 text-xs text-secondary">
            {t(identityRisk ? "session.retryIdentity" : retryable ? "session.retryAfterCheck" : "session.retryUnavailable")}
          </p>
        ) : null}
        {authFailure ? (
          <p className="mt-1.5 text-xs text-tertiary">
            {t("overlay.reconnectAsksPassword")}
          </p>
        ) : null}
        {/*
          The message above names a setting, so the panel offers the way to
          it rather than making the user find the host in the library first.
          An ad-hoc session has no profile to edit, so it gets the sentence
          that says what to do instead.
        */}
        {securityFix ? (
          profileId && onEditSecurity ? (
            <button
              type="button"
              className="mt-2.5 text-xs font-medium text-accent underline underline-offset-2"
              onClick={onEditSecurity}
            >
              {t("overlay.openSecurity")}
            </button>
          ) : (
            <p className="mt-1.5 text-xs text-tertiary">
              {t("overlay.saveFirst")}
            </p>
          )
        ) : null}
        <div className="mt-4 flex flex-wrap justify-end gap-2.5">
          {onCopyDiagnostics ? <button type="button" className="btn-secondary" onClick={onCopyDiagnostics}>
            {t("session.diagnosticsPreview")}
          </button> : null}
          <button type="button" className="btn-secondary" onClick={onClose}>
            {t("about.close")}
          </button>
          {retryable ? (
            <button
              type="button"
              data-autofocus
              className="btn-primary"
              onClick={() => onReconnect(authFailure ? { reprompt: true } : undefined)}
            >
              {t("overlay.reconnect")}
            </button>
          ) : null}
          {/*
            A spent code's only way back in is a NEW one, so this opens the
            same entry the library opens from its "Help someone" button,
            rather than a reconnect the single-use code cannot survive.
          */}
          {spentInvitation && onNewInvitation ? (
            <button
              type="button"
              data-autofocus
              className="btn-primary"
              onClick={onNewInvitation}
            >
              {t("overlay.newCode")}
            </button>
          ) : null}
        </div>
        <p className="mt-2 text-end text-2xs text-tertiary">{t("overlay.pressEsc")}</p>
      </div>
    </div>
  );
}

function TechnicalDetails({ reason }: { reason: string }): ReactNode {
  const t = useT();
  return (
    <details className="mt-2 text-xs text-secondary">
      <summary className="cursor-pointer">{t("overlay.technicalDetails")}</summary>
      <p dir="auto" className="mt-1 break-words">{reason}</p>
    </details>
  );
}
