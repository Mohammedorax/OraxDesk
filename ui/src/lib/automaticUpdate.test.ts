// @vitest-environment node
import { beforeEach, afterEach, expect, it, vi } from "vitest";
const { check, invoke } = vi.hoisted(() => ({ check: vi.fn(), invoke: vi.fn() }));
vi.mock("@tauri-apps/plugin-updater", () => ({ check }));
const relaunch = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/plugin-process", () => ({ relaunch }));
vi.mock("./tauri", () => ({ inTauri: () => true, mustInvoke: invoke }));
const pkg = { version: "1.4.1", download: vi.fn(), install: vi.fn(), close: vi.fn() };
let updater: typeof import("./updater");
beforeEach(async () => {
  vi.resetModules();
  vi.resetAllMocks();
  vi.stubGlobal("navigator", { userAgent: "Windows NT 10.0" });
  vi.stubGlobal("window", { location: new URL("http://tauri.localhost"), confirm: () => true });
  check.mockResolvedValue(pkg);
  pkg.close.mockResolvedValue(undefined);
  invoke.mockResolvedValue([]);
  updater = await import("./updater");
});
afterEach(() => { vi.unstubAllGlobals(); });
it("downloads once, waits for consent and blocks installation during sessions", async () => {
  expect(await Promise.all([updater.prepareUpdate(pkg.version), updater.prepareUpdate(pkg.version)])).toEqual([true,true]);
  expect(pkg.download).toHaveBeenCalledTimes(1);
  expect(pkg.install).not.toHaveBeenCalled();
  window.confirm = () => false;
  expect(await updater.installPreparedUpdate(pkg.version, "Install?")).toBe("cancelled");
  window.confirm = () => true;
  invoke.mockResolvedValueOnce([{}]);
  expect(await updater.installPreparedUpdate(pkg.version, "Install?")).toBe("sessions");
  expect(pkg.install).not.toHaveBeenCalled();
  expect(await updater.installPreparedUpdate(pkg.version, "Install?")).toBe("installed");
  expect(pkg.install).toHaveBeenCalledTimes(1);
  expect(relaunch).not.toHaveBeenCalled();
});
it.each(["X11; Linux x86_64", "Macintosh; Intel Mac OS X"])("relaunches after a verified install on %s", async userAgent => {
  vi.stubGlobal("navigator", { userAgent });
  vi.stubGlobal("window", { location: new URL("tauri://localhost/"), confirm: () => true });
  expect(await updater.prepareUpdate(pkg.version)).toBe(true);
  expect(await updater.installPreparedUpdate(pkg.version, "Install?")).toBe("installed");
  expect(pkg.install).toHaveBeenCalledBefore(relaunch);
});
it("rejects a different manifest version or a failed signature", async () => {
  expect(await updater.prepareUpdate("1.4.2")).toBe(false);
  expect(pkg.download).not.toHaveBeenCalled();
  pkg.download.mockRejectedValueOnce(new Error("signature"));
  expect(await updater.prepareUpdate(pkg.version)).toBe(false);
  expect(pkg.close).toHaveBeenCalledTimes(2);
  expect(await updater.installPreparedUpdate(pkg.version, "Install?")).toBe("busy");
  expect(pkg.install).not.toHaveBeenCalled();
});
it("retries a failed daily check after five minutes", async () => {
  const clock = vi.spyOn(Date, "now").mockReturnValue(1000000);
  try {
    invoke.mockRejectedValueOnce(new Error("offline")).mockResolvedValueOnce(pkg.version);
    await expect(updater.checkDailyUpdate()).rejects.toThrow();
    expect(await updater.checkDailyUpdate()).toBeNull();
    clock.mockReturnValue(1300000);
    expect(await updater.checkDailyUpdate()).toBe(pkg.version);
  } finally { clock.mockRestore(); }
});
