import { useRef, useState } from "react";
import { useT } from "../lib/i18n";
import { pickLocalFiles } from "../lib/tauri";
import type { FilesApi } from "../hooks/useFiles";
import { Dialog } from "./primitives";
import { TransferQueue } from "./FilePanel";

export function QuickFilePanel({ files, host, onClose, onManage, paused = false }: {
  files: FilesApi;
  host: string;
  paused?: boolean;
  onClose: () => void;
  onManage: () => void;
}) {
  const t = useT();
  const [paths, setPaths] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const inFlight = useRef(false);
  const destination = files.conn.state === "connected" ? files.remote.path || files.conn.home : "";

  async function send(selected: string[]) {
    if (!selected.length || !destination) return;
    setPaths(selected);
    if (await files.upload(selected, destination)) setPaths([]);
    else setError(t("session.fileQueueFailed"));
  }

  async function action(work: () => Promise<void>) {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setError("");
    try {
      await work();
    } catch {
      setError(t("session.fileSelectionFailed"));
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  }

  if (paused) return null;

  return (
    <Dialog title={t("session.sendFile")} width={480} onClose={onClose}>
      <div className="space-y-3">
        <div className="rounded-md border border-subtle bg-inset/50 px-3 py-2">
          <p className="truncate text-sm font-medium">{host}</p>
          <p className="text-xs text-secondary">{t("session.fileDestination")}</p>
          {destination ? <p dir="ltr" className="mono break-all text-start text-sm">{destination}</p> :
            files.conn.state === "connecting" ? <p role="status" className="text-xs">{t("files.loading")}</p> : null}
        </div>
        {files.conn.state === "error" && <p role="alert" className="text-sm text-danger">{files.conn.message}</p>}
        {files.conn.state === "host-key-prompt" || files.conn.state === "host-key-changed" ? (
          <p role="status" className="text-sm text-secondary">{t("session.verifyFilesHost")}</p>
        ) : null}
        <div className="flex flex-wrap gap-2">
          <button type="button" className="btn-secondary min-h-9" disabled={!destination || busy}
            onClick={() => void action(async () => { await send(await pickLocalFiles()); })}>
            {t("session.selectFiles")}
          </button>
          <button type="button" className="btn-secondary min-h-9" disabled={!destination || busy}
            onClick={() => void action(async () => {
              const copied = await files.readClipboardFiles();
              if (copied === null) setError(t("session.fileSelectionFailed"));
              else if (copied.length === 0) setError(t("files.clipboardEmpty"));
              else await send(copied);
            })}>
            {t("session.selectCopiedFiles")}
          </button>
          <button type="button" className="btn-secondary min-h-9" onClick={onManage}>{t("session.manageFiles")}</button>
        </div>
        {paths.length > 0 && (
          <div className="space-y-2">
            <p role="status" className="text-sm">{t("session.selectedFiles", { count: paths.length })}</p>
            <ul className="max-h-24 overflow-y-auto rounded-md border border-subtle p-2 text-sm">
              {paths.map((path) => <li key={path} dir="auto" className="break-all">{path.split(/[/\\\\]/).at(-1)}</li>)}
            </ul>
            <div className="flex flex-wrap gap-2">
              <button type="button" className="btn-primary min-h-9" disabled={!destination || busy}
                onClick={() => void action(() => send(paths))}>
                {t("session.queueFiles")}
              </button>
              <button type="button" className="btn-secondary min-h-9" disabled={busy} onClick={() => setPaths([])}>
                {t("session.cancelFileSelection")}
              </button>
            </div>
          </div>
        )}
        {(error || files.remote.error) && <p role="alert" className="break-words text-sm text-danger">{error || files.remote.error}</p>}
        <TransferQueue files={files} />
      </div>
    </Dialog>
  );
}
