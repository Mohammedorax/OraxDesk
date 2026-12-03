import { useEffect, useState } from "react";
import { useSettings } from "../state/SettingsContext";
import { inTauri, safeInvoke, safeListen } from "../lib/tauri";

export function useSessionMenuVisibility(inSession: boolean) {
  const { settings } = useSettings();
  const [revealed, setRevealed] = useState(false);
  useEffect(() => {
    if (!inSession) setRevealed(false);
    if (!inSession || settings.showSessionMenu) return;
    let altAlone = false;
    const reset = () => { altAlone = false; };
    const keyDown = (event: KeyboardEvent) => {
      if (!event.repeat) altAlone = event.key === "Alt" && !event.ctrlKey && !event.metaKey && !event.shiftKey;
    };
    const keyUp = (event: KeyboardEvent) => {
      if (event.key !== "Alt") return;
      if (altAlone) setRevealed((current) => !current);
      reset();
    };
    window.addEventListener("keydown", keyDown, true);
    window.addEventListener("keyup", keyUp, true);
    window.addEventListener("blur", reset);
    window.addEventListener("pointerdown", reset, true);
    return () => {
      window.removeEventListener("keydown", keyDown, true);
      window.removeEventListener("keyup", keyUp, true);
      window.removeEventListener("blur", reset);
      window.removeEventListener("pointerdown", reset, true);
    };
  }, [inSession, settings.showSessionMenu]);

  const visible = !inSession || settings.showSessionMenu || revealed;
  useEffect(() => {
    if (!inTauri()) return;
    const apply = () => { void safeInvoke("set_session_menu_visible", { visible }, null); };
    apply();
    let active = true;
    let cleanup: (() => void) | undefined;
    void Promise.all([safeListen("menu://relabel", apply), safeListen("menu://visibility", apply)]).then((listeners) => {
      const unlisten = () => { for (const stop of listeners) stop(); };
      if (active) cleanup = unlisten;
      else unlisten();
    });
    return () => { active = false; cleanup?.(); };
  }, [visible]);
}
