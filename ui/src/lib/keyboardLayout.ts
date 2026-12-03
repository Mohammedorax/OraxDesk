/**
 * Best-effort detection of a non-Latin system keyboard layout.
 *
 * OraxDesk puts either scancodes ("the remote layout decides what this key
 * means") or keysyms ("this computer decides") on the wire. Scancodes are the
 * better default while the two layouts agree — remote shortcuts and games
 * behave — but they are wrong for somebody typing on an Arabic, Hebrew,
 * Cyrillic, Greek or CJK layout into a machine whose layout is Latin: every
 * letter lands as a Latin one. Those are exactly the people for whom "match my
 * local layout" should be on before they ever open Preferences.
 *
 * `navigator.keyboard.getLayoutMap()` is Chromium's view of the current layout
 * (and WebView2 is Chromium). A handful of physical letter keys is enough: a
 * Latin layout keeps them ASCII even when it adds accents, while a non-Latin
 * script maps them to a character above U+007F. Detection is asynchronous and
 * cached — it runs once, and a missing or failing API simply keeps the old
 * conservative default rather than getting in the way of starting the app.
 */

const SAMPLE_CODES = ["KeyA", "KeyQ", "KeyW", "KeyZ", "KeyM"] as const;

interface LayoutMap {
  get(code: string): string | undefined;
}

interface KeyboardWithLayout {
  getLayoutMap?: () => Promise<LayoutMap>;
}

let nonLatin = false;
let detection: Promise<boolean> | undefined;

async function runDetection(): Promise<boolean> {
  try {
    const keyboard = (navigator as Navigator & { keyboard?: KeyboardWithLayout }).keyboard;
    if (typeof keyboard?.getLayoutMap !== "function") return false;
    const map = await keyboard.getLayoutMap();
    nonLatin = SAMPLE_CODES.some((code) => {
      const key = map.get(code);
      return typeof key === "string" && key.length === 1 && (key.codePointAt(0) ?? 0) > 0x7f;
    });
  } catch {
    // Detection is a convenience, never a gate. Keep the old default.
    nonLatin = false;
  }
  return nonLatin;
}

/** Start (or reuse) the one layout detection for this window. */
export function detectKeyboardLayout(): Promise<boolean> {
  detection ??= runDetection();
  return detection;
}

/**
 * The value to use when the person has never touched the preference. Reads the
 * cached result, so it is synchronous and safe to call from a render or from
 * the session's mount/focus refresh.
 */
export function defaultMatchLocalLayout(): boolean {
  return nonLatin;
}
