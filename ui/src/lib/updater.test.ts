// @vitest-environment node
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn<() => Promise<string | null>>());
const isNative = vi.hoisted(() => vi.fn(() => true));
vi.mock("./tauri", () => ({ inTauri: isNative, mustInvoke: invoke }));

const day = 86_400_000;
const now = Date.UTC(2026, 11, 1);
let updater: typeof import("./updater");

function setLocation(url: string) {
  vi.stubGlobal("window", { location: new URL(url) });
}

beforeEach(async () => {
  vi.resetModules();
  invoke.mockReset().mockResolvedValue("0.31.12");
  isNative.mockReturnValue(true);
  vi.useFakeTimers();
  vi.setSystemTime(now);
  setLocation("http://tauri.localhost/");
  const settings = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => settings.get(key) ?? null,
    setItem: (key: string, value: string) => settings.set(key, value),
  });
  updater = await import("./updater");
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("limits successful checks to once per day and recovers from clock changes", () => {
  const { updateCheckDue } = updater;
  expect(updateCheckDue(now, 0)).toBe(true);
  expect(updateCheckDue(now, now - day + 1)).toBe(false);
  expect(updateCheckDue(now, now - day)).toBe(true);
  expect(updateCheckDue(now, now + day)).toBe(true);
  expect(updateCheckDue(now, NaN)).toBe(true);
});

it.each(["http://tauri.localhost/", "https://tauri.localhost/", "tauri://localhost/"])(
  "checks for compatible updates in a packaged window at %s",
  async (url) => {
    setLocation(url);
    await expect(updater.checkDailyUpdate()).resolves.toBe("0.31.12");
    expect(invoke.mock.calls).toEqual([["check_latest_release"]]);
  },
);

it("does not perform metadata requests from the browser or native development server", async () => {
  setLocation("http://localhost:5173/");
  await expect(updater.checkDailyUpdate()).resolves.toBeNull();
  await expect(updater.checkForUpdate()).resolves.toBeNull();
  isNative.mockReturnValue(false);
  setLocation("http://tauri.localhost/");
  await expect(updater.checkDailyUpdate()).resolves.toBeNull();
  expect(invoke).not.toHaveBeenCalled();
});

it("keeps the daily limit after reopening the app", async () => {
  await expect(updater.checkDailyUpdate()).resolves.toBe("0.31.12");
  vi.resetModules();
  const reopened = await import("./updater");
  vi.setSystemTime(now + day - 1);
  await expect(reopened.checkDailyUpdate()).resolves.toBeNull();
  vi.setSystemTime(now + day);
  await expect(reopened.checkDailyUpdate()).resolves.toBe("0.31.12");
  expect(invoke).toHaveBeenCalledTimes(2);
});

it("allows an immediate manual retry after a failed automatic check", async () => {
  invoke.mockRejectedValueOnce(new Error("Network offline"));
  await expect(updater.checkDailyUpdate()).rejects.toThrow("Network offline");
  await expect(updater.checkDailyUpdate()).resolves.toBeNull();
  await expect(updater.checkForUpdate()).resolves.toBe("0.31.12");
  expect(invoke).toHaveBeenCalledTimes(2);
});

it("retries after a transient failure and keeps the daily interval after success", async () => {
  invoke.mockRejectedValueOnce(new Error("Network offline"));
  await expect(updater.checkDailyUpdate()).rejects.toThrow("Network offline");
  vi.resetModules();
  const reopened = await import("./updater");
  vi.setSystemTime(now + reopened.UPDATE_RETRY_MS - 1);
  await expect(reopened.checkDailyUpdate()).resolves.toBeNull();
  vi.setSystemTime(now + reopened.UPDATE_RETRY_MS);
  await expect(reopened.checkDailyUpdate()).resolves.toBe("0.31.12");
  vi.setSystemTime(now + reopened.UPDATE_RETRY_MS * 2);
  await expect(reopened.checkDailyUpdate()).resolves.toBeNull();
  expect(invoke).toHaveBeenCalledTimes(2);
});

it("shares a pending check rather than making concurrent requests", async () => {
  let finish!: (version: string) => void;
  invoke.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  const manual = updater.checkForUpdate();
  expect(updater.checkForUpdate()).toBe(manual);
  await expect(updater.checkDailyUpdate()).resolves.toBeNull();
  finish("0.31.12");
  await expect(manual).resolves.toBe("0.31.12");
  expect(invoke).toHaveBeenCalledTimes(1);
});
