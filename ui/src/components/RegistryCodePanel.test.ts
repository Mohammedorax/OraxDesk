import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { I18nProvider } from "../lib/i18n";
import { RegistryCodePanel } from "./RegistryCodePanel";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../lib/tauri", async (original) => ({
  ...(await original<typeof import("../lib/tauri")>()),
  mustInvoke: invoke,
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const key = "deskvnc.support.registryUrl";
const origin = "https://default.example";
let host: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear();
  localStorage.setItem("deskvnc.language", "en");
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  invoke.mockReset().mockImplementation(async (command: string) => {
    if (command === "registry_origin") return origin;
    if (command === "registry_create_code") return { code: "123456789012", expires_at: 2_000_000_000, revoke_token: null };
    return null;
  });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.useRealTimers();
});

async function renderPanel() {
  await act(async () => {
    root.render(createElement(I18nProvider, { children: createElement(RegistryCodePanel, { invitation: "boundary1:test" }) }));
  });
}

it("creates a code using the effective registry without restoring a stale local address", async () => {
  localStorage.setItem(key, "https://stale.example");
  await renderPanel();
  await act(async () => { await vi.advanceTimersByTimeAsync(700); });

  expect(invoke).toHaveBeenCalledWith("registry_create_code", { url: "", invitation: "boundary1:test", ttlSeconds: undefined });
  expect(invoke.mock.calls.some(([command]) => command === "registry_set_origin")).toBe(false);
  expect(host.querySelector<HTMLInputElement>('input[type="url"]')?.value).toBe(origin);
});

it("applies an edited address only on create and keeps the prior setting if the app rejects it", async () => {
  localStorage.setItem(key, origin);
  await renderPanel();
  const input = host.querySelector<HTMLInputElement>('input[type="url"]')!;
  const draft = "https://override.example";
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, draft);
    input.dispatchEvent(new Event("input", { bubbles: true }));
    await vi.advanceTimersByTimeAsync(700);
  });
  expect(invoke.mock.calls.some(([command]) => command === "registry_set_origin")).toBe(false);
  expect(localStorage.getItem(key)).toBe(origin);

  invoke.mockClear().mockRejectedValueOnce("The registry origin is fixed by this deployment");
  const create = Array.from(host.querySelectorAll("button")).find((button) => button.textContent === "Create another code");
  expect(create).toBeDefined();
  await act(async () => { create!.click(); });
  expect(invoke).toHaveBeenCalledExactlyOnceWith("registry_set_origin", { url: draft });
  expect(localStorage.getItem(key)).toBe(origin);
  expect(host.querySelector('[role="alert"]')?.textContent).toContain("The registry origin is fixed by this deployment");
});
