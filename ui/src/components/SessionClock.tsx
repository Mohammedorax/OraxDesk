import { useEffect, useState } from "react";
import { elapsedLabel } from "../lib/supportHealth";
import { useT } from "../lib/i18n";
import { usePaneVisible } from "./Pane";

// Only the visible timer repaints, never the renderer or the full toolbar.
export function SessionClock({ since, title }: { since: number | null; title?: string }) {
  const t = useT();
  const visible = usePaneVisible();
  const [now, setNow] = useState(() => performance.now());
  useEffect(() => {
    if (since === null || !visible) return;
    setNow(performance.now());
    const timer = window.setInterval(() => setNow(performance.now()), 1000);
    return () => window.clearInterval(timer);
  }, [since, visible]);
  return since === null ? null : (
    <bdi dir="ltr" className="tabular-nums" title={title ?? t("session.elapsed")} role="timer" aria-label={title ?? t("session.elapsed")}>
      {elapsedLabel(now - since)}
    </bdi>
  );
}
