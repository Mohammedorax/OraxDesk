import { act, createElement, type ReactNode } from "react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { I18nProvider, translatorFor } from "../lib/i18n";
import { blankHostProfile } from "../lib/types";
import { AgentActivityProvider } from "../state/AgentActivityContext";
import { DiscoveryProvider } from "../state/DiscoveryContext";
import { HostsProvider, useHosts } from "../state/HostsContext";
import { SessionsProvider } from "../state/SessionsContext";
import { SettingsProvider } from "../state/SettingsContext";
import { TabsProvider } from "../state/TabsContext";
import { ToastProvider } from "../state/ToastContext";
import { Library } from "./Library";

const shell = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("../lib/tauri", async (original) => ({
  ...(await original<typeof import("../lib/tauri")>()),
  inTauri: () => true,
  safeInvoke: shell.invoke,
  safeListen: async () => () => undefined,
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const t = translatorFor("ar");
const device = { ...blankHostProfile(), id: "qa-host", friendlyName: "QA computer", address: "qa.local" };
let root: Root;
let host: HTMLDivElement;

function RefreshProbe() {
  const { refresh, hosts } = useHosts();
  return createElement("button", {
    onClick: () => void refresh(),
    "data-testid": "refresh-probe",
  }, hosts.map((item) => item.id).join(","));
}

beforeEach(() => {
  localStorage.clear();
  mockIPC(() => null);
  shell.invoke.mockReset();
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    unobserve() {}
    disconnect() {}
  });
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
  clearMocks();
  localStorage.clear();
});

it.each(["list_hosts", "list_groups", "list_tags"])("keeps devices visible when %s fails and clears the warning after retry", async (failedCommand) => {
  const warning = t(failedCommand === "list_hosts" ? "library.staleList" : "library.staleMetadata");
  let failReads = false;
  shell.invoke.mockImplementation(async (command: string, _args: unknown, fallback: unknown) => {
    if (failReads && command === failedCommand) return null;
    if (command === "list_hosts") return [device];
    if (command === "list_groups" || command === "list_tags") return [];
    return fallback;
  });
  const screen = createElement("div", null,
    createElement(RefreshProbe),
    createElement(Library, { onOpenPreferences: vi.fn(), onOpenAbout: vi.fn() }),
  );
  const providers = [I18nProvider, SettingsProvider, ToastProvider, HostsProvider,
    DiscoveryProvider, SessionsProvider, AgentActivityProvider, TabsProvider];
  await act(async () => root.render(providers.reduceRight<ReactNode>(
    (children, Provider) => createElement(Provider, { children }), screen,
  )));

  const probe = host.querySelector<HTMLButtonElement>('[data-testid="refresh-probe"]')!;
  expect(probe.textContent).toBe(device.id);
  failReads = true;
  await act(async () => probe.click());
  expect(probe.textContent).toBe(device.id);
  expect(host.textContent).toContain(warning);

  failReads = false;
  const retry = [...host.querySelectorAll("main button")].find(
    (button) => button.textContent === t("library.loadFailedRetry"),
  ) as HTMLButtonElement;
  expect(retry).toBeDefined();
  await act(async () => retry.click());
  expect(host.textContent).not.toContain(warning);
  expect(probe.textContent).toBe(device.id);
});
