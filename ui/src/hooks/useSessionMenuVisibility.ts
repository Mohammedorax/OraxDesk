import { getCurrentWindow } from "@tauri-apps/api/window";
import { useEffect, useEffectEvent, useState } from "react";
import { useSettings } from "../state/SettingsContext";
import { inTauri, safeInvoke, safeListen } from "../lib/tauri";
import { isWindows } from "../lib/util";

export function useSessionMenuVisibility(inSession: boolean) {
  const { settings } = useSettings();
  const [revealed, setRevealed] = useState(false);
  const isRevealed = useEffectEvent(() => revealed);
  const temporaryMenu = isWindows || (inSession && !settings.showSessionMenu);
  useEffect(() => {
    if (!temporaryMenu || (isWindows && inTauri())) {
      setRevealed(false);
      return;
    }
    const pressed = new Set<string>();
    let altAlone: string | undefined;
    const reset = () => {
      altAlone = undefined;
      pressed.clear();
    };
    const cancelAlt = () => { altAlone = undefined; };
    const keyDown = (event: KeyboardEvent) => {
      const key = event.code || event.key;
      if (!event.repeat) {
        altAlone = event.key === "Alt" && pressed.size === 0 &&
          !event.ctrlKey && !event.metaKey && !event.shiftKey ? key : undefined;
        pressed.add(key);
      } else if (event.key !== "Alt") {
        cancelAlt();
      }
      if (isWindows && isRevealed() && event.key === "Escape" && !event.altKey &&
        !event.ctrlKey && !event.metaKey && !event.shiftKey) {
        event.preventDefault();
        event.stopImmediatePropagation();
        setRevealed(false);
      }
    };
    const keyUp = (event: KeyboardEvent) => {
      const key = event.code || event.key;
      pressed.delete(key);
      if (key === altAlone && !event.ctrlKey && !event.metaKey && !event.shiftKey) {
        setRevealed((current) => !current);
      }
      cancelAlt();
    };
    window.addEventListener("keydown", keyDown, true);
    window.addEventListener("keyup", keyUp, true);
    window.addEventListener("blur", reset);
    window.addEventListener("pointerdown", cancelAlt, true);
    return () => {
      window.removeEventListener("keydown", keyDown, true);
      window.removeEventListener("keyup", keyUp, true);
      window.removeEventListener("blur", reset);
      window.removeEventListener("pointerdown", cancelAlt, true);
    };
  }, [temporaryMenu]);

  const visible = !temporaryMenu || revealed;
  useEffect(() => {
    if (!isWindows || !inTauri()) return;
    let active = true;
    let cleanup: (() => void) | undefined;
    void getCurrentWindow().listen("menu://dismiss", () => {
      if (active) setRevealed(false);
    }).then((stop) => {
      if (active) cleanup = stop;
      else stop();
    }).catch((error: unknown) => {
      console.warn("[tauri] window menu dismissal listener failed:", error);
    });
    return () => { active = false; cleanup?.(); };
  }, []);
  useEffect(() => {
    if (!inTauri()) return;
    let active = true;
    const apply = () => {
      void safeInvoke<boolean | null>("set_session_menu_visible", { visible }, null).then((allowed) => {
        if (active && isWindows && visible && allowed === false) setRevealed(false);
      });
    };
    apply();
    // Windows dismisses the transient bar on native relabel and fullscreen.
    if (isWindows) return () => { active = false; };
    let cleanup: (() => void) | undefined;
    void Promise.all([safeListen("menu://relabel", apply), safeListen("menu://visibility", apply)]).then((listeners) => {
      const unlisten = () => { for (const stop of listeners) stop(); };
      if (active) cleanup = unlisten;
      else unlisten();
    });
    return () => { active = false; cleanup?.(); };
  }, [visible]);
}
