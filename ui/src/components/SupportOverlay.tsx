import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { BoundaryPermissions } from "./BoundaryPermissions";
import { useT } from "../lib/i18n";
import { mustInvoke } from "../lib/tauri";
import {
  rememberedCodeService,
  setCodeService,
  support,
  useSupport,
  type SupportView,
  type BoundaryGrants,
} from "../lib/support";

/**
 * What Get help puts in front of the person, wherever they are in the app:
 * the question when a helper asks to be let in, and a banner for as long as
 * one is connected, with a way to end it.
 *
 * Mounted once, in the main window. Rust brings that window forward when a
 * helper knocks or comes in unattended, so neither waits unseen.
 */
/** A refused backend call still reaches the person instead of an unhandled rejection. */
function reportSupportError(err: unknown): void {
  console.error("[support] the action failed:", err);
}

export function SupportOverlay(): ReactNode {
  const t = useT();
  const view = useSupport();
  useEffect(() => {
    const url = rememberedCodeService();
    if (url) void setCodeService(url).catch(() => undefined);
  }, []);
  if (!view) return null;
  return (
    <>
      {view.pending ? (
        <Approval
          key={view.pending.peer}
          asking={view.pending}
          inputPermission={view.inputPermission}
          audioAvailable={view.audioAvailable}
          note={t("support.noteInvited")}
          onDecide={(decision, allowTools, _pair, grants) => support.answer(decision, allowTools, grants)}
        />
      ) : view.unattended.ask ? (
        <Approval
          key={view.unattended.ask.peer}
          asking={view.unattended.ask}
          inputPermission={view.inputPermission}
          audioAvailable={view.audioAvailable}
          note={t("support.noteUnpaired")}
          pairable={view.unattended.enabled}
          onDecide={(decision, allowTools, pair, grants) => support.answerAsk(decision, allowTools, pair, grants)}
        />
      ) : null}
      {view.receivedFiles ? <ReceivedFiles count={view.receivedFiles} /> : null}
      {view.sharing && view.connected ? <SharingBanner view={view} /> : null}
      {view.unattended.active.map((active) => (
        <UnattendedBanner key={active.id} active={active} />
      ))}
    </>
  );
}

function ReceivedFiles({ count }: { count: number }) {
  const t = useT();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  async function finish(copy: boolean) {
    setBusy(true);
    setFailed(false);
    try {
      await mustInvoke("support_received_files", { copy });
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  }
  return (
    <div className="fixed bottom-4 end-4 z-40 max-w-[calc(100%-2rem)] rounded-lg border border-subtle bg-surface p-3 shadow-lg">
      <p role="status" className="text-sm">{t("support.receivedFiles", { count })}</p>
      {failed && <p role="alert" className="mt-1 text-xs text-danger">{t("support.receivedFilesFailed")}</p>}
      <div className="mt-2 flex flex-wrap gap-2">
        <button type="button" className="btn-primary" disabled={busy} onClick={() => void finish(true)}>
          {t("support.receivedFilesCopy")}
        </button>
        <button type="button" className="btn-ghost" disabled={busy} onClick={() => void finish(false)}>
          {t("support.receivedFilesDismiss")}
        </button>
      </div>
    </div>
  );
}


type Decision = "control" | "view" | "deny";

/**
 * Asks the person whether to let a helper in. The same question for an
 * invited helper and for one connecting by this computer's ID; only the
 * second can be paired from here.
 */
function Approval({
  asking,
  inputPermission,
  audioAvailable,
  note,
  pairable = false,
  onDecide,
}: {
  asking: { name: string; peer: string; tools: boolean; separateGrants: boolean };
  inputPermission: boolean;
  audioAvailable: boolean;
  note: string;
  pairable?: boolean;
  onDecide: (decision: Decision, allowTools: boolean, pair: boolean, grants?: BoundaryGrants) => Promise<unknown>;
}): ReactNode {
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const [control, setControl] = useState(true);
  const [allowTools, setAllowTools] = useState(true);
  const [grants, setGrants] = useState<BoundaryGrants>({
    tools: true, clipboard: true, files: true, audio: true,
  });
  const [pair, setPair] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const t = useT();
  useEffect(() => {
    const el = dialog.current;
    if (el && !el.open) el.showModal();
    return () => el?.close();
  }, []);
  const pending = asking;
  const initial = pending.name.trim().slice(0, 1) || "?";
  const decide = (decision: Decision) => {
    setError("");
    if (busy) return;
    setBusy(true);
    const selectedGrants = decision === "deny" || !pending.tools ? undefined : {
      ...grants, audio: audioAvailable && grants.audio,
    };
    onDecide(decision, decision !== "deny" && pending.tools && allowTools,
      decision !== "deny" && pair, pending.separateGrants ? selectedGrants : undefined)
      .catch((err) => setError(String(err))).finally(() => setBusy(false));
  };
  return (
    <dialog
      ref={dialog}
      aria-labelledby={titleId}
      // Escape is not an answer. The helper waits until the person chooses.
      onCancel={(event) => event.preventDefault()}
      className="m-auto w-full max-w-lg rounded-lg border border-subtle bg-raised p-6 text-primary shadow-lg backdrop:bg-black/50"
    >
      <div className="flex items-start gap-3">
        <div className="grid size-12 shrink-0 place-items-center rounded-full bg-accent text-lg font-semibold text-accent-fg">
          {initial}
        </div>
        <div>
          <h2 id={titleId} className="text-lg font-semibold">{t("support.approveTitle")}</h2>
          <p className="mt-1 text-base">{t("support.wantsToSee", { name: pending.name })}</p>
        </div>
      </div>
      <p className="mt-3 text-sm text-secondary">{t("support.approveSafety")}</p>
      <p className="mt-1 text-xs text-secondary">{note}</p>
      <details className="mt-3 text-xs text-secondary">
        <summary className="cursor-pointer">{t("support.showIdentity")}</summary>
        <p className="mt-1 text-xs">{t("support.connectionIdentity")}</p>
        <p className="mono break-all text-xs">{pending.peer}</p>
      </details>
      <label className="mt-4 flex min-h-8 items-center gap-2 text-sm">
        <input type="checkbox" checked={control && inputPermission}
          disabled={!inputPermission || busy} onChange={(event) => setControl(event.target.checked)} />
        {t("support.allowControl")}
      </label>
      {pending.tools && pending.separateGrants ? (
        <div className="mt-4">
          <BoundaryPermissions grants={grants} audioAvailable={audioAvailable} onChange={setGrants} />
        </div>
      ) : pending.tools ? (
        <div className="mt-4">
          <label className="flex items-start gap-2 text-sm">
            <input
              type="checkbox"
              className="mt-1"
              checked={allowTools}
              onChange={(event) => setAllowTools(event.target.checked)}
            />
            <span>{t("gethelp.allowTools")}</span>
          </label>
          <p className="mt-1 text-xs text-secondary">{t("support.toolsExplain")}</p>
        </div>
      ) : null}
      {pairable ? (
        <label className="mt-4 flex items-start gap-2 text-sm">
          <input
            type="checkbox"
            className="mt-1"
            checked={pair}
            onChange={(event) => setPair(event.target.checked)}
          />
          <span>{t("support.pairAnyTime")}</span>
        </label>
      ) : null}
      <div className="mt-5 flex flex-wrap gap-2">
        <button
          type="button"
          className="btn-success"
          disabled={busy}
          onClick={() => decide(control && inputPermission ? "control" : "view")}
        >
          {t("support.acceptRequest")}
        </button>
        <button type="button" className="btn-danger" disabled={busy} onClick={() => decide("deny")}>
          {t("support.decline")}
        </button>
      </div>
      {!inputPermission ? (
        <p className="mt-2 text-xs text-secondary">
          {t("support.controlNeedsAccessibility")}
        </p>
      ) : null}
      {error ? <p role="alert" className="mt-2 text-sm text-danger">{error}</p> : null}
    </dialog>
  );
}

function Activity({ lines }: { lines: string[] }): ReactNode {
  const t = useT();
  if (lines.length === 0) return null;
  return (
    <details className="mt-1">
      <summary className="cursor-pointer text-xs">{t("support.sessionActivity")}</summary>
      {lines.map((line, index) => (
        <p key={index} className="mono truncate text-2xs opacity-90">
          {line}
        </p>
      ))}
    </details>
  );
}

function Banner({ children }: { children: ReactNode }): ReactNode {
  return (
    <div role="status" className="border-b border-danger bg-danger px-4 py-2 text-sm text-white">
      {children}
    </div>
  );
}

/** A helper this person let in, in this session. */
function SharingBanner({ view }: { view: SupportView }): ReactNode {
  const t = useT();
  const name = view.helper?.name || t("support.yourHelper");
  return (
    <Banner>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-semibold">
          {view.control
            ? t("support.canSeeAndControl", { name })
            : t("support.canSeeScreen", { name })}
        </span>
        <div className="ms-auto flex gap-2">
          {view.control ? (
            <button type="button" className="btn-secondary px-3 py-1 text-xs" onClick={() => void support.setControl(false).catch(reportSupportError)}>
              {t("support.stopControl")}
            </button>
          ) : null}
          {Object.values(view.grants ?? {}).some(Boolean) ? (
            <button type="button" className="btn-secondary px-3 py-1 text-xs" onClick={() => void support.setTools(false).catch(reportSupportError)}>
              {t("support.stopAdditionalPermissions")}
            </button>
          ) : null}
          <button type="button" className="btn-secondary px-3 py-1 text-xs" onClick={() => void support.stop().catch(reportSupportError)}>
            {t("gethelp.endSession")}
          </button>
        </div>
      </div>
      {view.separateGrants && (
        <GrantedPermissions grants={view.grants} onRevoke={(permission) => {
          const next = { ...view.grants, [permission]: false };
          return support.setTools(next.tools, next);
        }} />
      )}
      <Activity lines={view.activity.slice(-3)} />
      {view.grants?.clipboard && view.clipboardTooLong ? <ClipboardSizeNotice /> : null}
    </Banner>
  );
}

/** A paired helper who came in with nobody's approval. One per helper. */
function UnattendedBanner({ active }: { active: SupportView["unattended"]["active"][number] }): ReactNode {
  const t = useT();
  return (
    <Banner>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-semibold">
          {active.control
            ? t("support.isConnectedControl", { name: active.name })
            : t("support.isConnectedWatching", { name: active.name })}
        </span>
        <div className="ms-auto flex gap-2">
          {Object.values(active.grants ?? {}).some(Boolean) ? (
            <button type="button" className="btn-secondary px-3 py-1 text-xs" onClick={() => void support.stopUnattendedTools(active.id).catch(reportSupportError)}>
              {t("support.stopAdditionalPermissions")}
            </button>
          ) : null}
          <button type="button" className="btn-secondary px-3 py-1 text-xs" onClick={() => void support.endUnattended(active.id).catch(reportSupportError)}>
            {t("support.endTheirSession")}
          </button>
        </div>
      </div>
      <GrantedPermissions grants={active.grants} onRevoke={(permission) => support.stopUnattendedTools(active.id, permission)} />
      <Activity lines={active.activity} />
      {active.grants?.clipboard && active.clipboardTooLong ? <ClipboardSizeNotice /> : null}
    </Banner>
  );
}

function ClipboardSizeNotice(): ReactNode {
  const t = useT();
  return <p role="status" className="text-xs text-warning">{t("session.clipboardTooLong")}</p>;
}

function GrantedPermissions({ grants, onRevoke }: {
  grants: BoundaryGrants;
  onRevoke: (key: keyof BoundaryGrants) => Promise<unknown>;
}): ReactNode {
  const t = useT();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const labels = {
    files: "session.fileTransfer", clipboard: "session.sendClipboard",
    audio: "gethelp.allowAudio", tools: "gethelp.allowCommands",
  } as const;
  const active = (Object.keys(labels) as (keyof BoundaryGrants)[]).filter((key) => grants[key]);
  if (!active.length && !error) return null;
  return (
    <div className="space-y-1">
      <div className="flex flex-wrap items-center gap-1.5 text-xs">
        <span>{t("support.currentPermissions")}</span>
        {active.map((key) => (
          <button key={key} type="button" className="btn-secondary min-h-8 px-2 text-xs" disabled={busy}
            onClick={() => {
              setBusy(true);
              setError("");
              void onRevoke(key).catch((err) => setError(String(err))).finally(() => setBusy(false));
            }}>
            {t("support.revokePermission", { permission: t(labels[key]) })}
          </button>
        ))}
      </div>
      {error && <p role="alert">{error}</p>}
    </div>
  );
}
