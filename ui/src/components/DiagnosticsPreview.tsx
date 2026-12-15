import { useEffect, useState } from "react";
import { useT } from "../lib/i18n";
import { safeInvoke, writeClipboard } from "../lib/tauri";
import { useToasts } from "../state/ToastContext";
import { Dialog } from "./primitives";
import { sessionReport } from "../lib/sessionReport";

type Snapshot = Parameters<typeof sessionReport>[0];

/** Freeze the report as the review opens. A later telemetry tick cannot
 * change the text between inspection and the explicit clipboard action. */
export function DiagnosticsPreview({ snapshot, onClose }: { snapshot: Snapshot; onClose: () => void }) {
  const t = useT();
  const { push } = useToasts();
  const [report, setReport] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    const finish = (osVersion?: string) => {
      if (cancelled) return;
      cancelled = true;
      setReport(sessionReport({ ...snapshot, osVersion }));
    };
    const timeout = window.setTimeout(() => finish(), 800);
    void safeInvoke<{ osVersion?: string } | null>("about_info", undefined, null)
      .then(info => finish(info?.osVersion));
    return () => {
      cancelled = true;
      window.clearTimeout(timeout);
    };
  }, [snapshot]);

  return (
    <Dialog title={t("session.diagnosticsPreview")} onClose={onClose} width={480}>
      <p className="session-copy text-sm text-secondary">{t("session.diagnosticsHint")}</p>
      <pre dir="ltr" tabIndex={0} className="mono mt-3 select-text whitespace-pre-wrap break-words rounded-md bg-inset p-3 text-start text-xs text-primary">
        {report ?? t("files.loading")}
      </pre>
      <div className="mt-4 flex flex-wrap justify-end gap-2">
        <button type="button" data-autofocus className="btn-secondary" onClick={onClose}>
          {t("common.done")}
        </button>
        <button type="button" className="btn-primary" disabled={!report} onClick={async () => {
          if (!report) return;
          const copied = await writeClipboard(report);
          push(copied ? "success" : "warning", t(copied ? "session.diagnosticsCopied" : "session.diagnosticsCopyFailed"));
        }}>{t("session.copyDiagnostics")}</button>
      </div>
    </Dialog>
  );
}

export function useDiagnosticsPreview() {
  const [snapshot, review] = useState<Snapshot | null>(null);
  return {
    review,
    reviewing: snapshot !== null,
    preview: snapshot ? <DiagnosticsPreview snapshot={snapshot} onClose={() => review(null)} /> : null,
  };
}
