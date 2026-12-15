import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { BoundaryConnect } from "./BoundaryConnect";
import { I18nProvider } from "../lib/i18n";

const calls = vi.hoisted(() => ({
  open: vi.fn(async () => undefined),
  save: vi.fn(async () => ({ id: "profile", friendlyName: "910002600" })),
  clipboard: vi.fn(async () => "٩١٠ ٠٠٢-٦٠٠"),
  lookup: vi.fn(async () => ({ id: "d".repeat(64) })),
  origin: vi.fn(async () => "https://registry.example"),
  remember: vi.fn(async (_url: string) => undefined),
}));

vi.mock("../state/HostsContext", () => ({
  useHosts: () => ({ hosts: [], saveHost: calls.save }),
}));
vi.mock("../lib/tauri", async (original) => ({
  ...(await original<typeof import("../lib/tauri")>()),
  readClipboard: calls.clipboard,
}));
vi.mock("../lib/support", async (original) => ({
  ...(await original<typeof import("../lib/support")>()),
  rememberedRegistryUrl: () => "",
  rememberRegistryUrl: calls.remember,
  registry: { origin: calls.origin, lookupNumber: calls.lookup },
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root;
let host: HTMLDivElement;

beforeEach(async () => {
  vi.clearAllMocks();
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});

async function render(embedded = false) {
  await act(async () => {
    const dialog = createElement<NonNullable<Parameters<typeof BoundaryConnect>[0]>>(BoundaryConnect, {
      autoOpen: !embedded, embedded, acceptDeepLinks: false, openMachine: calls.open,
    });
    root.render(createElement(I18nProvider, { children: dialog }));
  });
}

afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

async function pasteNumber() {
  const target = document.querySelector<HTMLInputElement>("#help-target")!;
  const paste = target.parentElement!.querySelector("button")!;
  await act(async () => { paste.click(); });
  expect(target.value).toBe("٩١٠ ٠٠٢-٦٠٠");
}

async function submit() {
  const button = document.querySelector<HTMLButtonElement>('button[type="submit"]')!;
  expect(button.disabled).toBe(false);
  await act(async () => { button.click(); });
}

it("opens a pasted device through the registry without saving it by default", async () => {
  await render();
  await pasteNumber();
  await submit();
  expect(calls.lookup).toHaveBeenCalledWith("", "910002600", true);
  expect(calls.save).not.toHaveBeenCalled();
  expect(calls.open).toHaveBeenCalledWith(
    { address: "d".repeat(64), port: 0, protocol: "boundary", title: "910002600" },
    "910002600",
  );
});

it("saves a device only after the user opts in", async () => {
  await render();
  await pasteNumber();
  const choices = document.querySelectorAll<HTMLInputElement>('fieldset input[type="checkbox"]');
  await act(async () => { choices[1]?.click(); });
  await submit();
  expect(calls.save).toHaveBeenCalledWith({
    friendlyName: "910002600", address: "d".repeat(64), protocol: "boundary", port: 0,
  });
  expect(calls.open).toHaveBeenCalledWith({ profileId: "profile" }, "910002600");
});

it("opens a device from the embedded form while its registry field is still loading", async () => {
  let showOrigin!: (url: string) => void;
  calls.origin.mockImplementationOnce(() => new Promise((resolve) => { showOrigin = resolve; }));
  await render(true);
  expect(document.querySelector<HTMLInputElement>('input[type="url"]')?.value).toBe("");
  await pasteNumber();
  await submit();
  expect(calls.lookup).toHaveBeenCalledExactlyOnceWith("", "910002600", true);
  expect(calls.open).toHaveBeenCalledOnce();
  expect(calls.remember).not.toHaveBeenCalled();
  await act(async () => { showOrigin("https://registry.example"); });
  expect(document.querySelector<HTMLInputElement>('input[type="url"]')?.value).toBe("https://registry.example");
});
