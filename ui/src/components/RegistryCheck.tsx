import { useRef, useState } from "react";
import { diagnose } from "../lib/diagnose";
import { useT, type MessageKey } from "../lib/i18n";
import { registry } from "../lib/support";
import { inTauri } from "../lib/tauri";
import { describeError } from "../lib/util";

export function RegistryCheck() {
  const t = useT();
  const inFlight = useRef(false);
  const [checking, setChecking] = useState(false);
  const [result, setResult] = useState<MessageKey[]>([]);

  async function check() {
    if (inFlight.current) return;
    if (!inTauri()) {
      setResult(["prefs.registryCheckDesktop"]);
      return;
    }
    inFlight.current = true;
    setChecking(true);
    setResult([]);
    try {
      const url = await registry.origin();
      if (!url) {
        setResult(["prefs.registryCheckUnconfigured"]);
        return;
      }
      const health = await registry.health(url);
      if (health.status === "ok") {
        setResult(["prefs.registryCheckOk"]);
        return;
      }
      const issues: MessageKey[] = [];
      if (health.db && health.db !== "ok") issues.push("prefs.registryCheckDatabase");
      if (health.invitation_key && health.invitation_key !== "ok") issues.push("prefs.registryCheckKey");
      setResult(issues.length ? issues : ["prefs.registryCheckDegraded"]);
    } catch (error) {
      const { key } = diagnose(describeError(error));
      setResult([key === "diagnose.tlsUnverified" ? "prefs.registryCheckTls" : "prefs.registryCheckFailed"]);
    } finally {
      inFlight.current = false;
      setChecking(false);
    }
  }

  return (
    <div data-pref-label={t("prefs.registryCheckTitle")} className="border-t border-subtle pt-5">
      <h4 className="text-sm font-semibold">{t("prefs.registryCheckTitle")}</h4>
      <p className="mt-1 text-xs text-secondary">{t("prefs.registryCheckHint")}</p>
      <button type="button" className="btn-secondary mt-3" disabled={checking} onClick={() => void check()}>
        {t("prefs.registryCheckAction")}
      </button>
      <div role="status" className="space-y-1 pt-2 text-xs text-secondary">
        {checking ? t("prefs.registryCheckPending") : result.map((message) => <p key={message}>{t(message)}</p>)}
      </div>
    </div>
  );
}
