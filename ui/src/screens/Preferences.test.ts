import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { I18nProvider, translatorFor } from "../lib/i18n";
import { Preferences } from "./Preferences";

const calls = vi.hoisted(() => ({
  push: vi.fn(),
  save: vi.fn(async () => { throw new Error("Disk unavailable"); }),
}));
vi.mock("../state/SettingsContext", () => ({
  useSettings: () => ({ settings: { theme: "system", windowMode: "tabs" }, update: vi.fn() }),
}));
vi.mock("../state/SessionsContext", () => ({
  useLivePreviews: () => ({ livePreviews: false, setLivePreviews: vi.fn() }),
}));
vi.mock("../state/AgentActivityContext", () => ({ useAgentActivity: () => ({ plane: null }) }));
vi.mock("../state/ToastContext", () => ({ useToasts: () => ({ push: calls.push }) }));
vi.mock("../lib/tauri", async (original) => ({
  ...(await original<typeof import("../lib/tauri")>()),
  inTauri: () => true,
  mustInvoke: calls.save,
  safeInvoke: async (command: string, args?: { key?: string }) =>
    command === "get_app_setting" && args?.key === "probe_other_services" ? "false" : null,
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const t = translatorFor("ar");
let root: Root;
let host: HTMLDivElement;

beforeEach(async () => {
  vi.clearAllMocks();
  localStorage.clear();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  await act(async () => {
    root.render(createElement(I18nProvider, { children: createElement(Preferences, {
      onClose: vi.fn(), onOpenAbout: vi.fn(),
    }) }));
  });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  localStorage.clear();
});

async function go(label: string) {
  const button = Array.from(document.querySelectorAll("nav button")).find((item) => item.textContent === label);
  expect(button).toBeDefined();
  await act(async () => { (button as HTMLButtonElement).click(); });
}

function option(label: string): HTMLButtonElement {
  const row = Array.from(document.querySelectorAll<HTMLElement>("[data-pref-label]"))
    .find((item) => item.dataset.prefLabel === label);
  const input = row?.querySelector<HTMLButtonElement>('button[role="switch"]');
  expect(input).toBeTruthy();
  return input!;
}

it("restores the confirmed setting and reports a backend write failure", async () => {
  await go(t("prefs.tabNetwork"));
  const toggle = option(t("prefs.deepNames"));
  expect(toggle.getAttribute("aria-checked")).toBe("false");
  await act(async () => { toggle.click(); });
  expect(calls.save).toHaveBeenCalledWith("set_app_setting", { key: "probe_other_services", value: "true" });
  expect(toggle.getAttribute("aria-checked")).toBe("false");
  expect(calls.push).toHaveBeenCalledWith("danger", t("prefs.saveFailed", { reason: "Disk unavailable" }));
});

it("preserves clipboard sub-options while the master switch is off", async () => {
  await go(t("prefs.tabClipboard"));
  const master = option(t("prefs.clipboardSync"));
  const onPaste = option(t("prefs.clipboardOnPaste"));
  await act(async () => { onPaste.click(); });
  await act(async () => { master.click(); });
  expect(onPaste.disabled).toBe(true);
  expect(onPaste.getAttribute("aria-checked")).toBe("false");
  await act(async () => { master.click(); });
  expect(onPaste.disabled).toBe(false);
  expect(onPaste.getAttribute("aria-checked")).toBe("false");
});
