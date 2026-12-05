import { useState } from "react";
import { useT } from "../lib/i18n";
import { keyEventToIds, type KeyIds } from "../render/keysyms";
import { Dialog } from "./primitives";

const modifiers = [
  ["Ctrl", "Control", "ControlLeft"],
  ["Alt", "Alt", "AltLeft"],
  ["Shift", "Shift", "ShiftLeft"],
  ["Win / ⌘", "Meta", "MetaLeft"],
] as const;

const rows: [string, string, string][][] = [
  Array.from({ length: 12 }, (_, i) => {
    const key = `F${i + 1}`;
    return [key, key, key];
  }),
  ...["1234567890", "QWERTYUIOP", "ASDFGHJKL", "ZXCVBNM"].map((row) =>
    Array.from(row, (key): [string, string, string] => [
      key, key.toLowerCase(), /[0-9]/.test(key) ? `Digit${key}` : `Key${key}`,
    ]),
  ),
  [
    ["`", "`", "Backquote"], ["-", "-", "Minus"], ["=", "=", "Equal"],
    ["[", "[", "BracketLeft"], ["]", "]", "BracketRight"], ["\\", "\\", "Backslash"],
    [";", ";", "Semicolon"], ["'", "'", "Quote"], [",", ",", "Comma"],
    [".", ".", "Period"], ["/", "/", "Slash"],
  ],
  [
    ["Esc", "Escape", "Escape"], ["Tab", "Tab", "Tab"], ["Space", " ", "Space"],
    ["Enter", "Enter", "Enter"], ["⌫", "Backspace", "Backspace"], ["Ins", "Insert", "Insert"],
    ["Del", "Delete", "Delete"], ["Home", "Home", "Home"], ["End", "End", "End"],
    ["PgUp", "PageUp", "PageUp"], ["PgDn", "PageDown", "PageDown"],
    ["←", "ArrowLeft", "ArrowLeft"], ["↑", "ArrowUp", "ArrowUp"],
    ["↓", "ArrowDown", "ArrowDown"], ["→", "ArrowRight", "ArrowRight"],
  ],
];

export function SmartKeyboard({ onClose, onSend }: {
  onClose: () => void;
  onSend: (modifiers: KeyIds[], key: KeyIds) => void;
}) {
  const t = useT();
  const [latched, setLatched] = useState<string[]>([]);
  return (
    <Dialog title={t("session.smartKeyboard")} width={570} onClose={onClose}>
      <p className="mb-3 text-sm text-secondary">{t("session.smartKeyboardHint")}</p>
      <div className="flex flex-col gap-1.5" dir="ltr">
        <div className="flex flex-wrap justify-center gap-1.5">
          {modifiers.map(([label, , code]) => (
            <button key={code} type="button" className="btn-secondary aria-pressed:border-accent aria-pressed:text-accent"
              aria-pressed={latched.includes(code)}
              onClick={() => setLatched((selected) => selected.includes(code)
                ? selected.filter((item) => item !== code) : [...selected, code])}>
              {label}
            </button>
          ))}
        </div>
        {rows.map((row) => (
          <div className="flex flex-wrap justify-center gap-1" key={row[0][2]}>
            {row.map(([label, key, code]) => (
              <button type="button" className="btn-secondary min-w-8 px-2 py-1" aria-label={key === " " ? "Space" : label}
                key={code} onClick={() => {
                  const ids = keyEventToIds({ key, code });
                  if (!ids) return;
                  const held = modifiers.flatMap(([, key, code]) => {
                    const modifier = latched.includes(code) ? keyEventToIds({ key, code }) : null;
                    return modifier ? [modifier] : [];
                  });
                  onSend(held, ids);
                  setLatched([]);
                }}>
                {label}
              </button>
            ))}
          </div>
        ))}
      </div>
    </Dialog>
  );
}
