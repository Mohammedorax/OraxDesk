import type { Settings } from "../state/SettingsContext";
import { modKeyLabel } from "./util";

export function quickConnectShortcutLabel(shortcut: Settings["quickConnectShortcut"]): string {
  return `${modKeyLabel}${shortcut === "shift-j" ? "⇧J" : "T"}`;
}

export function toolbarShortcutLabel(shortcut: Settings["sessionToolbarShortcut"]): string {
  return `${modKeyLabel}⇧${shortcut === "shift-b" ? "B" : "M"}`;
}
