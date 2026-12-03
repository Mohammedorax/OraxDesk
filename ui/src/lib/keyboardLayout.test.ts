import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const arabic = new Map([
  ["KeyA", "ش"],
  ["KeyQ", "ض"],
  ["KeyW", "ص"],
  ["KeyZ", "ع"],
  ["KeyM", "ة"],
]);
const latin = new Map([
  ["KeyA", "a"],
  ["KeyQ", "q"],
  ["KeyW", "w"],
  ["KeyZ", "z"],
  ["KeyM", "m"],
]);

function setLayoutMap(map: Map<string, string> | undefined): void {
  Object.defineProperty(navigator, "keyboard", {
    configurable: true,
    value: map ? { getLayoutMap: () => Promise.resolve(map) } : undefined,
  });
}

beforeEach(() => {
  localStorage.clear();
  vi.resetModules();
});

afterEach(() => {
  Reflect.deleteProperty(navigator, "keyboard");
});

describe("non-Latin layout detection", () => {
  it("turns the default on for an Arabic keyboard", async () => {
    setLayoutMap(arabic);
    const { detectKeyboardLayout, defaultMatchLocalLayout } = await import("./keyboardLayout");
    expect(await detectKeyboardLayout()).toBe(true);
    expect(defaultMatchLocalLayout()).toBe(true);
  });

  it("keeps scancodes for a Latin keyboard", async () => {
    setLayoutMap(latin);
    const { detectKeyboardLayout, defaultMatchLocalLayout } = await import("./keyboardLayout");
    expect(await detectKeyboardLayout()).toBe(false);
    expect(defaultMatchLocalLayout()).toBe(false);
  });

  it("keeps the old default when the API is missing or fails", async () => {
    setLayoutMap(undefined);
    const missing = await import("./keyboardLayout");
    expect(await missing.detectKeyboardLayout()).toBe(false);

    vi.resetModules();
    Object.defineProperty(navigator, "keyboard", {
      configurable: true,
      value: { getLayoutMap: () => Promise.reject(new Error("blocked")) },
    });
    const failing = await import("./keyboardLayout");
    expect(await failing.detectKeyboardLayout()).toBe(false);
    expect(failing.defaultMatchLocalLayout()).toBe(false);
  });

  it("runs once and returns the same result to every caller", async () => {
    let calls = 0;
    Object.defineProperty(navigator, "keyboard", {
      configurable: true,
      value: {
        getLayoutMap: () => {
          calls += 1;
          return Promise.resolve(arabic);
        },
      },
    });
    const { detectKeyboardLayout } = await import("./keyboardLayout");
    const first = detectKeyboardLayout();
    expect(detectKeyboardLayout()).toBe(first);
    await Promise.all([first, detectKeyboardLayout()]);
    expect(calls).toBe(1);
  });
});

describe("readMatchLocalLayout", () => {
  it("uses the detected default only until the person chooses", async () => {
    setLayoutMap(arabic);
    const { detectKeyboardLayout } = await import("./keyboardLayout");
    const { PREF_MATCH_LOCAL_LAYOUT, readMatchLocalLayout, hasBoolPref, writeBoolPref } =
      await import("./prefs");
    expect(hasBoolPref(PREF_MATCH_LOCAL_LAYOUT)).toBe(false);
    expect(readMatchLocalLayout()).toBe(false); // detection has not resolved yet
    await detectKeyboardLayout();
    expect(readMatchLocalLayout()).toBe(true);
    writeBoolPref(PREF_MATCH_LOCAL_LAYOUT, false);
    expect(readMatchLocalLayout()).toBe(false);
    expect(hasBoolPref(PREF_MATCH_LOCAL_LAYOUT)).toBe(true);
  });
});
