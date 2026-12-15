import { useCallback } from "react";
import { tNow } from "../lib/i18n";
import { installPreparedUpdate } from "../lib/updater";
import { useToasts } from "../state/ToastContext";

export function useInstallUpdate() {
  const { push } = useToasts();
  return useCallback((version: string) => {
    void installPreparedUpdate(version, tNow()("update.confirm", { version })).then(result => {
      if (result === "sessions") push("warning", tNow()("update.sessions"));
      if (result === "restart") push("info", tNow()("update.restart"));
      if (result === "failed" || result === "busy") push("danger", tNow()("update.installFailed"));
    });
  }, [push]);
}
