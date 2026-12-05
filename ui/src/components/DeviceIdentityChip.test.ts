import { act, createElement, Fragment } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { DeviceIdentityChip } from "./DeviceIdentityChip";
import { I18nProvider, translatorFor } from "../lib/i18n";
import type { DeviceStatus } from "../lib/deviceStatus";
import type { SupportView } from "../lib/support";

const check = vi.hoisted(() => vi.fn<(number: string) => Promise<DeviceStatus>>());
const supportState = vi.hoisted(() => vi.fn<() => Pick<SupportView, "unattended"> | null>(() => null));

vi.mock("../lib/deviceStatus", async (original) => ({
  ...(await original<typeof import("../lib/deviceStatus")>()), checkDeviceStatus: check,
}));
vi.mock("../lib/support", async (original) => ({
  ...(await original<typeof import("../lib/support")>()), useSupport: supportState,
}));
vi.mock("../lib/tauri", async (original) => ({
  ...(await original<typeof import("../lib/tauri")>()),
  mustInvoke: async () => ({ id: "a".repeat(64), number: "123456789" }),
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

it("keeps both cards on the new number when an old lookup finishes", async () => {
  const t = translatorFor("ar");
  const pending = new Map<string, (status: DeviceStatus) => void>();
  check.mockImplementation((number) => new Promise((resolve) => { pending.set(number, resolve); }));
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () => root.render(createElement(I18nProvider, {
      children: createElement(Fragment, null, createElement(DeviceIdentityChip), createElement(DeviceIdentityChip)),
    })));
    const buttons = () => Array.from(host.querySelectorAll<HTMLButtonElement>("button"));
    const checks = () => buttons().filter((button) => button.getAttribute("aria-label") === t("device.status.check"));
    const labels = () => buttons().filter((button) => button.getAttribute("aria-label")?.startsWith(t("device.copyNumber")))
      .map((button) => button.getAttribute("aria-label"));

    expect(checks()).toHaveLength(2);
    await act(async () => { checks()[0].click(); });
    expect(check).toHaveBeenNthCalledWith(1, "123456789");
    expect(checks().every((button) => button.disabled)).toBe(true);

    await act(async () => {
      window.dispatchEvent(new CustomEvent("oraxdesk:registry-number", { detail: "987654321" }));
    });
    expect(labels()).toEqual(Array(2).fill(`${t("device.copyNumber")}: 987 654 321. ${t("device.status.unchecked")}`));
    expect(checks().every((button) => !button.disabled)).toBe(true);
    await act(async () => { checks()[1].click(); });
    expect(check).toHaveBeenNthCalledWith(2, "987654321");

    await act(async () => { pending.get("123456789")?.("no-address"); });
    expect(checks().every((button) => button.disabled)).toBe(true);
    expect(labels().every((label) => label?.includes(t("device.status.checking")))).toBe(true);

    await act(async () => { pending.get("987654321")?.("published"); });
    expect(checks().every((button) => !button.disabled)).toBe(true);
    expect(labels().every((label) => label?.includes(t("device.status.published")))).toBe(true);
  } finally {
    act(() => root.unmount());
    host.remove();
  }
});

it("shows a localized status when the Support app owns incoming connections", async () => {
  const t = translatorFor("ar");
  const nativeMessage = "OraxDesk Support on this computer is already answering unattended connections.";
  const unattended: SupportView["unattended"] = {
    enabled: true,
    reachable: false,
    machineId: "a".repeat(64),
    autostart: false,
    helpers: [],
    hasPassword: false,
    minPassword: 8,
    message: nativeMessage,
    error: true,
    failureReason: "receiver-busy",
    active: [],
    ask: null,
  };
  const host = document.createElement("div");
  const root = createRoot(host);
  const render = async () => act(async () => {
    root.render(createElement(I18nProvider, { children: createElement(DeviceIdentityChip) }));
  });
  try {
    supportState.mockReturnValue({ unattended });
    await render();
    await act(async () => {
      window.dispatchEvent(new CustomEvent("oraxdesk:registry-number", { detail: "987654322" }));
    });
    expect(host.textContent).toContain(t("device.receivingElsewhere"));
    expect(host.textContent).toContain(t("device.receivingElsewhereHint"));
    expect(host.textContent).not.toContain(nativeMessage);
    expect(host.querySelector('[role="alert"]')).toBeNull();

    supportState.mockReturnValue({ unattended: { ...unattended, error: false, reachable: true, failureReason: undefined } });
    await render();
    expect(host.textContent).toContain(t("device.receivingReady"));
    expect(host.textContent).not.toContain(t("device.receivingElsewhereHint"));

    check.mockResolvedValueOnce("published");
    const checkButton = Array.from(host.querySelectorAll("button"))
      .find((button) => button.getAttribute("aria-label") === t("device.status.check"));
    expect(checkButton).toBeDefined();
    await act(async () => checkButton!.click());
    expect(host.textContent).toContain(t("device.status.published"));

    supportState.mockReturnValue({ unattended: { ...unattended, enabled: false, error: false, failureReason: undefined } });
    await render();
    expect(host.textContent).toContain(t("device.receivingOff"));
    expect(host.textContent).not.toContain(t("device.status.published"));

    const checkButton = host.querySelector<HTMLButtonElement>(`button[aria-label="${t("device.status.check")}"]`)!;
    check.mockResolvedValueOnce("unknown");
    await act(async () => { checkButton.click(); });
    expect(host.textContent).toContain(t("device.status.unknown"));
    check.mockResolvedValueOnce("published");
    await act(async () => { checkButton.click(); });
    expect(host.textContent).toContain(t("device.status.published"));

    supportState.mockReturnValue({ unattended: { ...unattended, failureReason: "no-display" } });
    await act(async () => {
      window.dispatchEvent(new CustomEvent("oraxdesk:registry-number", { detail: "987654323" }));
    });
    await render();
    expect(host.querySelector('[role="alert"]')?.textContent).toBe(t("device.receivingNoDisplay"));
    expect(host.textContent).toContain(t("device.receivingUnavailable"));
  } finally {
    supportState.mockReturnValue(null);
    act(() => root.unmount());
  }
});
