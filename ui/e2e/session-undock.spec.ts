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
          callbacks.get(id)?.({ event, id, payload: { sessionId, type: "state-changed", state: { state: "connected" }, pictureEpoch: 1 } });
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
      sendFrame: (message: ArrayBuffer) => callbacks.get(ptyChannel)?.({ index: ptyIndex++, message }),
      fileEvent: (payload: Record<string, unknown>) => {
        for (const [id, event] of listeners) {
          if (event === "files://event") callbacks.get(id)?.({ event, id, payload: { ...payload, sessionId } });
        }
      },
      sessionEvent: (payload: Record<string, unknown>) => {
        for (const [id, event] of listeners) {
          if (event === "session://event") callbacks.get(id)?.({ event, id, payload: { ...payload, sessionId } });
        }
      },
      readCheckpoint: () => checkpointContent,
      finishHandoff: (ok: boolean) => finishHandoff?.(ok),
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
            case "files_local_home": return "C:/fixture";
            case "files_connect": return {
              status: "connected", host: "desktop.test", port: 22, username: "fixture", home: "/fixture",
            };
            case "files_local_list":
            case "files_list": return [];
            case "set_local_clipboard":
              Object.assign(window, { diagnosticCopy: args.text });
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
                if (!terminal) callbacks.get(ptyChannel)?.({ index: ptyIndex++, message: new Uint8Array([6,1,0,0,0]).buffer });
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
  }, { host: terminal ? { ...host, protocol: "ssh" } : host, label, sessionId, terminal, toolbarShortcut });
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

async function emitSession(page: Page, payload: Record<string, unknown>) {
  await page.evaluate(payload =>
    (window as unknown as { sessionEvent(event: Record<string, unknown>): void }).sessionEvent(payload), payload);
}

test("previews only measured session diagnostics and expires old routes", async ({ page }) => {
  test.slow();
  await installIpcFixture(page, "session-" + sessionId);
  await page.addInitScript(() => {
    localStorage.setItem("deskvnc.pref.autoHideToolbar", "0");
    localStorage.setItem("deskvnc.pref.hideToolbar", "0");
  });
  await page.setViewportSize({ width: 1280, height: 720 });
  await page.goto("/?sessionId=" + sessionId + "&address=desktop.test&protocol=boundary&name=Test%20desktop");
  // The fixture confirms transport but sends no framebuffer.
  const info = page.getByRole("button", { name: /^Connection info.*Waiting for the first picture/ });
  await expect(info).toBeVisible();
  await emitSession(page, { type: "boundary-control", control: false, clipboard: false, files: true, audio: false });
  const network = { type: "boundary-network", route: "relay", rttMs: 87, receivedFps: 17.5, screenSlow: false };
  await emitSession(page, network);
  await expect(info).toContainText("Via relay");
  await info.click();
  const details = page.getByRole("dialog", { name: "Connection info" });
  await expect(details).toContainText("Good");
  await expect(details).toContainText("View only");
  await expect(details).toContainText("87 ms");
  await expect(details).toContainText("17.5 fps");
  if (process.env.SUPPORT_SHOTS === "1") {
    await page.screenshot({ path: "../docs/support-ux/session-info.png", animations: "disabled" });
  }
  await details.getByRole("button", { name: "Review diagnostics" }).click();
  const preview = page.getByRole("dialog", { name: "Review diagnostics" });
  const report = preview.locator("pre");
  await expect(report).toContainText("Route: relay");
  await expect(report).not.toContainText(/Test desktop|desktop.test|undock-test/);
  expect(await readCalls(page)).not.toContain("set_local_clipboard");
  if (process.env.SUPPORT_SHOTS === "1") {
    await page.screenshot({ path: "../docs/support-ux/session.png", animations: "disabled" });
  }
  await emitSession(page, { ...network, route: "direct", rttMs: 41 });
  await expect(info).toContainText("Direct");
  await expect(report).toContainText("87 ms");
  await preview.getByRole("button", { name: "Copy connection diagnostics" }).click();
  await expect.poll(() => page.evaluate(() => (window as unknown as { diagnosticCopy: string }).diagnosticCopy))
    .toBe(await report.textContent());
  await page.keyboard.press("Escape");
  await expect(preview).toHaveCount(0);
  await expect(info).not.toContainText("Direct", { timeout: 8500 });
  await emitSession(page, { type: "state-changed", state: {
    state: "disconnected", reason: "private host desktop.test", symbol: "timed-out", can_retry: true,
  } });
  await page.setViewportSize({ width: 640, height: 440 });
  await page.getByRole("button", { name: "Review diagnostics" }).click();
  await expect(report).toContainText("Failure code: timed-out");
  await expect(report).not.toContainText(/desktop.test|private host|Route:|RTT:/);
  await page.keyboard.press("Escape");
  await expect(preview).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Reconnect", exact: true })).toBeVisible();
});

test("keeps session controls usable while JPEG frames and file progress arrive", async ({ page }) => {
  test.slow();
  await installIpcFixture(page, "session-" + sessionId);
  await page.addInitScript(() => {
    localStorage.setItem("deskvnc.pref.autoHideToolbar", "0");
    localStorage.setItem("deskvnc.pref.hideToolbar", "0");
  });
  await page.setViewportSize({ width: 1280, height: 720 });
  await page.goto("/?sessionId=" + sessionId + "&address=desktop.test&protocol=boundary&name=Test%20desktop");
  const info = page.getByRole("button", { name: /^Connection info/ });
  await expect(info).toHaveAccessibleName(/Waiting for the first picture/);
  await emitSession(page, { type: "boundary-control", control: false, clipboard: false, files: true, audio: false });
  await emitSession(page, { type: "desktop-resize", width: 640, height: 360 });
  await page.evaluate(() => {
    const ipc = window as unknown as {
      sendFrame(bytes: ArrayBuffer): void;
      fileEvent(payload: Record<string, unknown>): void;
    };
    // Observe successful native decodes. The renderer still does all the work.
    const load = { decoded: 0, frames: 0, progress: 0 };
    const width = 640;
    const height = 360;
    const canvas = document.createElement("canvas");
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext("2d")!;
    const frames = ["#1958cc", "#4c5361"].map(fill => {
      ctx.fillStyle = fill;
      ctx.fillRect(0, 0, width, height);
      const jpeg = Uint8Array.from(atob(canvas.toDataURL("image/jpeg").split(",")[1]), c => c.charCodeAt(0));
      // frameProtocol.ts: 12-byte damage header and one 14-byte JPEG rect.
      const frame = new Uint8Array(26 + jpeg.length);
      const view = new DataView(frame.buffer);
      frame[0] = 1;
      view.setUint16(2, 1, true);
      for (const offset of [8, 16]) {
        view.setUint16(offset, width, true);
        view.setUint16(offset + 2, height, true);
      }
      frame[20] = 1;
      view.setUint32(22, jpeg.length, true);
      frame.set(jpeg, 26);
      return frame.buffer;
    });
    const decode = window.createImageBitmap;
    window.createImageBitmap = new Proxy(decode, {
      apply(target, self, args) {
        const result = Reflect.apply(target, self, args) as Promise<ImageBitmap>;
        if (args[0] instanceof Blob && args[0].type === "image/jpeg") {
          void result.then(bitmap => {
            if (bitmap.width === width && bitmap.height === height) load.decoded++;
          }, () => {});
        }
        return result;
      },
    });
    const transfer = { id: "test-upload", total: 100_000_000 };
    ipc.fileEvent({ ...transfer, type: "started", direction: "upload", name: "specimen.zip" });
    const timer = window.setInterval(() => {
      ipc.sendFrame(frames[load.frames++ % 2].slice(0));
      if (load.frames % 3 === 0) {
        ipc.fileEvent({ ...transfer, type: "progress", bytesPerSec: 1_000_000,
          transferred: 20_000_000 + 100_000 * ++load.progress });
      }
    }, 33);
    Object.assign(window, { load, stopLoad: () => {
      clearInterval(timer);
      window.createImageBitmap = decode;
      ipc.fileEvent({ ...transfer, type: "completed" });
    } });
  });
  await expect(info).toHaveAccessibleName(/Connected/);
  const counters = () => page.evaluate(() => (window as unknown as {
    load: { decoded: number; progress: number };
  }).load);
  await expect.poll(async () => (await counters()).decoded, { timeout: 15000 }).toBeGreaterThan(1);
  const before = await counters();
  const active = page.getByRole("button", { name: "Open transfers (1 active)" });
  await active.click();
  const progress = page.getByRole("progressbar");
  await expect(progress).toBeVisible();
  await expect(page.getByText("specimen.zip", { exact: true })).toBeVisible();
  await expect.poll(async () => Number(await progress.getAttribute("aria-valuenow"))).toBeGreaterThanOrEqual(20);
  await page.keyboard.press("Escape");
  await info.click();
  await expect(page.getByRole("dialog", { name: "Connection info" })).toBeVisible();
  await expect.poll(async () => (await counters()).decoded).toBeGreaterThan(before.decoded);
  await expect.poll(async () => (await counters()).progress).toBeGreaterThan(before.progress);
  await page.keyboard.press("Escape");
  await page.evaluate(() => (window as unknown as { stopLoad(): void }).stopLoad());
  await expect(active).toHaveCount(0);
});
