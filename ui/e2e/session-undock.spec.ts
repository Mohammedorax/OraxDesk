import { expect, test, type Page } from "@playwright/test";
import { blankHostProfile } from "../src/lib/types";

const sessionId = "undock-test";
const host = { ...blankHostProfile(), id: "h-desktop", friendlyName: "Test desktop", address: "desktop.test" };

async function installIpcFixture(
  page: Page,
  label: string,
  terminal?: { restore?: string },
  toolbarShortcut?: "shift-m" | "shift-b",
) {
  await page.addInitScript(({ host, label, sessionId, terminal, toolbarShortcut }) => {
    localStorage.setItem("deskvnc.language", "en");
    localStorage.setItem("deskvnc.settings.v1", JSON.stringify({ onboarded: true, sessionToolbarShortcut: toolbarShortcut }));
    if (toolbarShortcut) {
      localStorage.setItem("deskvnc.pref.toolbarVisibilityRepaired", "1");
      localStorage.setItem("deskvnc.pref.hideToolbar", "1");
      localStorage.setItem("deskvnc.pref.autoHideToolbar", "0");
    }
    const calls: string[] = [];
    const callbacks = new Map<number, (event: unknown) => void>();
    const listeners = new Map<number, string>();
    let nextCallback = 0;
    let ptyChannel = 0;
    let ptyIndex = 0;
    let checkpointContent = "";
    let finishHandoff: ((ok: boolean) => void) | undefined;
    const connected = () => {
      for (const [id, event] of listeners) {
        if (event === "session://event") {
          callbacks.get(id)?.({ event, id, payload: { sessionId, type: "state-changed", state: { state: "connected" } } });
        }
      }
    };
    function pty(stream: number, content: string) {
      const encoded = new TextEncoder().encode(content);
      const frame = new Uint8Array(8 + encoded.length);
      frame[0] = 3;
      frame[1] = stream;
      new DataView(frame.buffer).setUint32(4, encoded.length, true);
      frame.set(encoded, 8);
      callbacks.get(ptyChannel)?.({ index: ptyIndex++, message: frame.buffer });
    }
    if (terminal) {
      const getContext = HTMLCanvasElement.prototype.getContext;
      Object.defineProperty(HTMLCanvasElement.prototype, "getContext", {
        value(this: HTMLCanvasElement, kind: string, ...args: unknown[]) {
          if (kind.startsWith("webgl")) return null;
          return Reflect.apply(getContext, this, [kind, ...args]);
        },
      });
    }
    Object.assign(window, {
      ipcCalls: calls,
      readCheckpoint: () => checkpointContent,
      finishHandoff: (ok: boolean) => finishHandoff?.(ok),
      returnToTabs: () => {
        for (const [id, event] of listeners) {
          if (event === "session://return-to-tabs") callbacks.get(id)?.({ event, id, payload: {
            sessionId, profileId: host.id, address: host.address, port: 5900,
            name: host.friendlyName, protocol: "vnc",
          } });
        }
      },
      isTauri: true,
      __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener: () => {} },
      __TAURI_INTERNALS__: {
        metadata: { currentWindow: { label }, currentWebview: { label, windowLabel: label } },
        transformCallback: (callback: (event: unknown) => void) => {
          const id = ++nextCallback;
          callbacks.set(id, callback);
          return id;
        },
        invoke: async (command: string, args: Record<string, unknown> = {}) => {
          calls.push(command);
          switch (command) {
            case "list_hosts": return [host];
            case "machine_identity": return { id: "local-machine", number: "975310864" };
            case "set_local_clipboard":
              if (args.text !== "975310864") throw new Error("not a plain device number");
              return null;
            case "capture_status": return { state: "inactive" };
            case "plugin:event|listen":
              listeners.set(Number(args.handler), String(args.event));
              return Number(args.handler);
            case "open_session_window":
              return { sessionId, reused: false, target: "tab", params: {
                profileId: host.id, address: host.address, port: terminal ? 22 : 5900,
                name: host.friendlyName, protocol: terminal ? "ssh" : "vnc",
              } };
            case "connect_session":
            case "attach_session_view":
              ptyChannel = Number((args.onEvent as { id?: number }).id);
              window.setTimeout(() => {
                connected();
                if (terminal?.restore !== undefined) {
                  pty(3, "\x50\0\x18\0" + terminal.restore + "\r\nwhile moving");
                  pty(0, "\r\nafter move");
                } else if (terminal) {
                  pty(0, "\x1b[32mexisting output\x1b[0m");
                }
              }, 0);
              return { status: "started", sessionId };
            case "submit_terminal_checkpoint":
              if (args.checkpointId === "test-checkpoint") checkpointContent = String(args.content);
              return null;
            case "undock_session":
              if (terminal) {
                pty(2, "test-checkpoint");
                pty(0, "\r\nwhile moving");
              }
              await new Promise<void>((resolve, reject) => {
                finishHandoff = (ok) => ok ? resolve() : reject(new Error("attachment failed"));
              });
              return null;
            default: return command.startsWith("list_") ? [] : null;
          }
        },
      },
    });
  }, {
    host: { ...host, wolMac: "02:00:00:00:00:01", ...(terminal ? { protocol: "ssh" } : {}) },
    label, sessionId, terminal, toolbarShortcut,
  });
}

function readCalls(page: Page) {
  return page.evaluate(() => (window as unknown as { ipcCalls: string[] }).ipcCalls);
}

function finishHandoff(page: Page, ok: boolean) {
  return page.evaluate((ok) => (window as unknown as { finishHandoff: (ok: boolean) => void }).finishHandoff(ok), ok);
}

for (const shortcut of ["shift-m", "shift-b"] as const) {
  test(`toggles the session toolbar with the configured ${shortcut} shortcut`, async ({ page }) => {
    await installIpcFixture(page, "main", undefined, shortcut);
    await page.goto("/");
    await page.getByRole("button", { name: "Connect to Test desktop", exact: true }).click();
    await expect(page.getByRole("tab", { name: /Test desktop, Connected/i })).toBeVisible();
    const show = page.getByRole("button", { name: /^Show session toolbar/ });
    await expect(show).toBeVisible();

    await expect(page.getByRole("textbox", { name: "Remote desktop keyboard input" })).toBeFocused();
    if (shortcut === "shift-b") {
      await page.keyboard.press("Control+Shift+m");
      await expect(show).toBeVisible();
    }
    const chord = shortcut === "shift-b" ? "Control+Shift+b" : "Control+Shift+m";
    await page.keyboard.press(chord);
    await expect(show).toHaveCount(0);
    await page.keyboard.press(chord);
    await expect(show).toBeVisible();
  });
}

test("wakes a configured host before connecting only after the Network setting is enabled", async ({ page }) => {
  await installIpcFixture(page, "main");
  await page.goto("/");
  await page.getByRole("button", { name: "Preferences", exact: true }).click();
  const prefs = page.getByRole("dialog", { name: "Preferences" });
  await prefs.getByRole("button", { name: "Network", exact: true }).click();
  const wake = prefs.getByRole("switch", { name: "Wake then connect" });
  await expect(wake).toHaveAttribute("aria-checked", "false");
  await wake.click();
  await expect(wake).toHaveAttribute("aria-checked", "true");
  await page.keyboard.press("Escape");
  await expect(prefs).toHaveCount(0);
  await page.getByRole("button", { name: "Connect to Test desktop", exact: true }).click();
  await expect(page.getByText("Wake packet sent to Test desktop. Connecting in 8 seconds.")).toBeVisible();
  expect(await readCalls(page)).not.toContain("open_session_window");
  await expect(page.getByRole("tab", { name: /Test desktop.*connected/i })).toBeVisible({ timeout: 15000 });
  expect((await readCalls(page)).filter((command) =>
    command === "wake_host" || command === "open_session_window",
  )).toEqual(["wake_host", "wake_host", "open_session_window"]);
});

test("copying the device number leaves the active session in the tab strip", async ({ page }) => {
  await installIpcFixture(page, "main");
  await page.goto("/");
  await page.getByRole("button", { name: "Connect to Test desktop", exact: true }).click();
  const session = page.getByRole("tab", { name: /Test desktop.*connected/i });
  await expect(session).toBeVisible();
  await session.click();
  await page.getByRole("tab", { name: "Library" }).click();
  const copy = page.getByRole("button", { name: /Copy number: 975 310 864/ });
  await copy.click();
  await copy.press("Enter");
  const tabBox = (await session.boundingBox())!;
  const copyBox = (await copy.boundingBox())!;
  await page.mouse.move(tabBox.x + 12, tabBox.y + tabBox.height / 2);
  await page.mouse.down();
  await page.mouse.move(copyBox.x + copyBox.width / 2, copyBox.y + copyBox.height / 2, { steps: 6 });
  await page.mouse.up();
  await expect.poll(async () => (await readCalls(page)).filter((cmd) => cmd === "set_local_clipboard")).toHaveLength(2);
  await expect(session).toBeVisible();
  const calls = await readCalls(page);
  expect(calls).not.toContain("undock_session");
  expect(calls.filter((cmd) => cmd === "open_session_window")).toHaveLength(1);
  expect(calls).not.toContain("wake_host");
});

test("opens the smart keyboard from additional session options", async ({ page }) => {
  await installIpcFixture(page, "main");
  await page.goto("/");
  await page.getByRole("button", { name: "Connect to Test desktop", exact: true }).click();
  await expect(page.getByRole("tab", { name: /Test desktop.*connected/i })).toBeVisible();
  await page.getByRole("button", { name: "More…", exact: true }).click();
  await page.getByRole("menuitem", { name: "Keyboard", exact: true }).click();
  await page.getByRole("menuitem", { name: "Smart keyboard", exact: true }).click();
  const panel = page.getByRole("dialog", { name: "Smart keyboard" });
  const control = panel.getByRole("button", { name: "Ctrl", exact: true });
  await control.click();
  await expect(control).toHaveAttribute("aria-pressed", "true");
  await panel.getByRole("button", { name: "F4", exact: true }).click();
  await expect(control).toHaveAttribute("aria-pressed", "false");
  await expect.poll(() => readCalls(page)).toContain("send_input");
});

test("keeps the tab on attachment failure and removes it after a new viewer attaches", async ({ page, context }) => {
  await installIpcFixture(page, "main");
  await page.goto("/");
  await page.getByRole("button", { name: "Connect to Test desktop", exact: true }).click();
  const tab = page.getByRole("tab", { name: /Test desktop/ });
  const undock = tab.getByRole("button", { name: "Move Test desktop to its own window" });
  await undock.click();
  await expect.poll(() => readCalls(page)).toContain("undock_session");
  await expect(tab).toBeVisible();
  await finishHandoff(page, false);
  await expect(page.getByText("Could not move the session to a separate window.")).toBeVisible();
  await expect(tab).toBeVisible();

  const bounds = (await tab.boundingBox())!;
  await page.mouse.move(bounds.x + 12, bounds.y + bounds.height / 2);
  await page.mouse.down();
  await page.mouse.move(bounds.x + 12, -30, { steps: 6 });
  await page.mouse.up();
  await expect.poll(async () => (await readCalls(page)).filter((command) => command === "undock_session")).toHaveLength(2);
  await expect(tab).toBeVisible();

  const detached = await context.newPage();
  await installIpcFixture(detached, `session-${sessionId}`);
  await detached.goto(`/?sessionId=${sessionId}&address=${host.address}&handoff=1`);
  await expect.poll(() => readCalls(detached)).toContain("attach_session_view");
  await expect(detached).not.toHaveURL(/handoff=/);
  expect(await readCalls(detached)).not.toContain("connect_session");
  await finishHandoff(page, true);
  await expect(tab).toHaveCount(0);
  await expect.poll(async () => (await readCalls(page)).filter((command) => command === "connect_session")).toHaveLength(1);
  await page.evaluate(() => (window as unknown as { returnToTabs(): void }).returnToTabs());
  await expect(tab).toHaveAttribute("aria-selected", "true");
  await expect.poll(() => readCalls(page)).toContain("attach_session_view");
  expect((await readCalls(page)).filter((command) => command === "connect_session")).toHaveLength(1);
});

test("restores the SSH terminal and replays output without reconnecting", async ({ page, context }) => {
  await installIpcFixture(page, "main", {});
  await page.goto("/");
  await page.getByRole("button", { name: "Connect to Test desktop", exact: true }).click();
  await expect(page.locator(".xterm-rows")).toContainText("existing output");
  const tab = page.getByRole("tab", { name: /Test desktop/ });
  await tab.getByRole("button", { name: "Move Test desktop to its own window" }).click();
  const readCheckpoint = () => page.evaluate(() => (window as unknown as {
    readCheckpoint: () => string;
  }).readCheckpoint());
  await expect.poll(readCheckpoint).toContain("existing output");
  const restore = await readCheckpoint();
  expect(restore).not.toContain("while moving");

  const detached = await context.newPage();
  await installIpcFixture(detached, `session-${sessionId}`, { restore });
  await detached.goto(`/?sessionId=${sessionId}&address=${host.address}&protocol=ssh&handoff=1`);
  await expect(detached.locator(".xterm-rows")).toContainText("existing output");
  await expect(detached.locator(".xterm-rows")).toContainText("while moving");
  await expect(detached.locator(".xterm-rows")).toContainText("after move");
  expect(await readCalls(detached)).toContain("attach_session_view");
  expect(await readCalls(detached)).not.toContain("connect_session");
  await finishHandoff(page, true);
  await expect(tab).toHaveCount(0);
});
