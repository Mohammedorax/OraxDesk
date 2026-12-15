import { expect, test, type Page } from "@playwright/test";
import { blankHostProfile } from "../src/lib/types";

type ConnectionFixture = Window & {
  connectionEvents: string[];
  finishLookup: () => void;
  finishOpen: () => void;
};

async function delayedShell(page: Page) {
  await page.addInitScript((hosts) => {
    localStorage.setItem("deskvnc.language", "en");
    localStorage.setItem("deskvnc.settings.v1", JSON.stringify({ onboarded: true, windowMode: "windows" }));
    localStorage.setItem("deskvnc.library.favorites", JSON.stringify(["desk", "build"]));
    const connectionEvents: string[] = [];
    const fixture = window as unknown as ConnectionFixture;
    let id = 0;
    const lookup = new Promise<void>(resolve => { fixture.finishLookup = resolve; });
    const open = new Promise<void>(resolve => { fixture.finishOpen = resolve; });
    Object.assign(window, {
      isTauri: true, connectionEvents,
      __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener() {} },
      __TAURI_INTERNALS__: {
        metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
        transformCallback() { return ++id; },
        async invoke(command: string, args: Record<string, unknown> = {}) {
          switch (command) {
            case "plugin:event|listen": return args.handler;
            case "list_hosts": return hosts;
            case "machine_identity": return { id: "a".repeat(64), number: "123456789" };
            case "registry_lookup_number":
              connectionEvents.push("lookup/" + args.number);
              await lookup;
              return { id: "b".repeat(64) };
            case "open_session_window":
              connectionEvents.push("open/" + (args.profileId ?? args.address));
              await open;
              return { sessionId: "test", target: "window", reused: false };
            case "touch_connected": connectionEvents.push("touch/" + args.hostId); return null;
            default: return command.startsWith("list_") || command === "inbox_list" ? [] : null;
          }
        },
      },
    });
  }, [
    { ...blankHostProfile("rdp"), id: "desk", address: "desk.test", friendlyName: "Front desk", lastConnected: 100 },
    { ...blankHostProfile("ssh"), id: "build", address: "build.test", friendlyName: "Build server", lastConnected: 200 },
  ]);
  await page.goto("/");
  await expect(page.getByRole("button", { name: "Connect to Front desk", exact: true })).toBeVisible();
  return () => page.evaluate(() => (window as unknown as ConnectionFixture).connectionEvents);
}

test("two rapid clicks open one saved device, then the action is reusable", async ({ page }) => {
  const events = await delayedShell(page);
  const action = page.getByRole("button", { name: "Connect to Front desk", exact: true });
  await action.dblclick();
  expect(await events()).toEqual(["open/desk"]);
  await page.evaluate(() => (window as unknown as ConnectionFixture).finishOpen());
  await expect.poll(events).toEqual(["open/desk", "touch/desk"]);
  await action.press("Enter");
  await expect.poll(events).toEqual(["open/desk", "touch/desk", "open/desk", "touch/desk"]);
});

test("Escape cancels number resolution and a late reply cannot launch a session", async ({ page }) => {
  const events = await delayedShell(page);
  await page.getByRole("button", { name: "Connect", description: "Switch to connect", exact: true }).click();
  const input = page.getByRole("combobox", { name: "Address to connect to" });
  await input.fill("135790246");
  await input.press("Enter");
  const cancel = page.locator(".support-search").getByRole("button", { name: "Cancel" });
  await expect(cancel).toBeVisible();
  await input.press("Escape");
  await expect(cancel).toBeHidden();
  await page.evaluate(async () => {
    (window as unknown as ConnectionFixture).finishLookup();
    await new Promise(resolve => requestAnimationFrame(resolve));
  });
  expect(await events()).toEqual(["lookup/135790246"]);
});

test("last-device shortcut respects text input and targets the most recent saved profile", async ({ page }) => {
  const events = await delayedShell(page);
  const input = page.getByRole("combobox").first();
  await input.focus();
  await input.press("Control+Shift+Enter");
  expect(await events()).toEqual([]);
  await input.blur();
  await page.keyboard.press("Control+Shift+Enter");
  await expect.poll(events).toEqual(["open/build"]);
});
