import { expect, test, type Page } from "@playwright/test";

const number = "135790246";
const deviceId = "d".repeat(64);
const defaultOrigin = "https://orax-registry.oraxhome.workers.dev";
const customOrigin = "https://registry.example";

async function installRegistryFixture(page: Page, lookupError?: string, windowMode?: "windows", active = false) {
  await page.addInitScript(({ deviceId, defaultOrigin, lookupError, windowMode, active }) => {
      localStorage.setItem("deskvnc.language", "en");
      localStorage.setItem("deskvnc.settings.v1", JSON.stringify({ onboarded: true, windowMode }));
      localStorage.setItem("deskvnc.pref.autoHideToolbar", "0");
      const registryCalls: { command: string; args: Record<string, unknown> }[] = [];
      let configuredOrigin = defaultOrigin;
      let callbackId = 0;
      const callbacks = new Map<number, (value: unknown) => void>();
      const listeners = new Map<number, string>();
      let showOrigin!: () => void;
      const origin = new Promise<void>((resolve) => { showOrigin = resolve; });
      function emitSessionEvent(payload: Record<string, unknown>) {
        for (const [id, event] of listeners) {
          if (event === "session://event") {
            callbacks.get(id)?.({ event, id, payload: { ...payload, sessionId: "test-device-number" } });
          }
        }
      }
      Object.assign(window, {
        registryCalls,
        showOrigin,
        emitSessionEvent,
        inputCount: 0,
        updateTransferGrants: ({ files, clipboard }: { files: boolean; clipboard: boolean }) => {
          emitSessionEvent({ type: "boundary-control", control: true, files, clipboard, audio: false });
        },
        isTauri: true,
        __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener: () => {} },
        __TAURI_INTERNALS__: {
          metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
          transformCallback: (callback: (value: unknown) => void) => {
            callbacks.set(++callbackId, callback);
            return callbackId;
          },
          invoke: async (command: string, args: Record<string, unknown> = {}) => {
            switch (command) {
              case "registry_origin": await origin; return defaultOrigin;
              case "registry_set_origin":
                registryCalls.push({ command, args });
                configuredOrigin = String(args.url);
                return null;
              case "registry_lookup_number":
                registryCalls.push({ command, args: { ...args, effectiveOrigin: args.url || configuredOrigin } });
                if (lookupError) throw lookupError;
                return { id: deviceId };
              case "open_session_window":
                registryCalls.push({ command, args });
                return {
                  sessionId: "test-device-number",
                  reused: false,
                  target: args.asTab ? "tab" : "window",
                  params: args.asTab ? {
                    profileId: null, address: deviceId, port: 0, protocol: "boundary",
                    name: String(args.title ?? args.address),
                  } : undefined,
                };
              case "send_input":
                (window as unknown as {inputCount: number}).inputCount++;
                return null;
              case "connect_session":
                Object.assign(window, {
                  markPicture: (epoch: number) => {
                    const marker = new Uint8Array([6, epoch, 0, 0, 0]);
                    (args.onEvent as {onmessage: (f: ArrayBuffer) => void}).onmessage(marker.buffer);
                  },
                  testFrame: () => {
                  emitSessionEvent({ type: "desktop-resize", width: 2, height: 2 });
                  const frame = new ArrayBuffer(42);
                  const header = new DataView(frame);
                  header.setUint8(0, 1);
                  header.setUint16(2, 1, true);
                  for (const offset of [8, 10, 16, 18]) header.setUint16(offset, 2, true);
                  header.setUint32(22, 16, true);
                  new Uint8Array(frame, 26).fill(200);
                  (args.onEvent as { onmessage: (f: ArrayBuffer) => void }).onmessage(frame);
                } });
                window.setTimeout(() => {
                  emitSessionEvent({ type: "desktop-name", name: "Boundary support" });
                  (window as unknown as {markPicture: (n: number) => void}).markPicture(1);
                  emitSessionEvent({ type: "state-changed", state: { state: "connected" }, pictureEpoch:1 });
                }, 0);
                return { status: "started", sessionId: "test-device-number" };
              case "start_discovery": registryCalls.push({ command, args }); return null;
              case "inbox_list": return [];
              case "machine_identity": return { id: "a".repeat(64), number: "246801357" };
              case "support_state": return {
                displays: [{ id: 1, name: "Test display" }], display: 1, screenPermission: true,
                inputPermission: true, sharing: false, connected: false, error: false, status: "",
                codesAvailable: true, codeService: "", codeBusy: false, code: null, codeMessage: "",
                invitation: null, control: false, helper: null, pending: null, activity: [],
                grants: { files: false, clipboard: false, tools: false, audio: false },
                network: { mode: "Automatic" }, networkLabel: "", networkError: null,
                unattended: { enabled: false, reachable: false, machineId: "a".repeat(64),
                  active: active ? [{
                    id: "test", name: "DeskQA", control: true, activity: ["Audio unavailable"],
                    grants: { files: true, clipboard: true, tools: false, audio: false },
                  }] : [], helpers: [], ask: null, hasPassword: false, autostart: false,
                  minPassword: 12, message: "", error: false },
              };
              case "capture_status": return { state: "inactive" };
              case "files_local_home": return "/test-local";
              case "files_local_list": return [];
              case "plugin:event|listen":
                listeners.set(Number(args.handler), String(args.event));
                return Number(args.handler);
              default: return command.startsWith("list_") ? [] : null;
            }
          },
        },
      });
  }, { deviceId, defaultOrigin, lookupError, windowMode, active });
  await page.goto("/");
  return {
    readRegistrySetting: () => page.evaluate(() => localStorage.getItem("deskvnc.support.registryUrl")),
    readCalls: () => page.evaluate(() => (window as unknown as { registryCalls: unknown[] }).registryCalls),
  };
}

for (const { target, override, description } of [
  { target: number, override: false, description: "the default registry" },
  { target: number, override: true, description: "an explicit override" },
  { target: `oraxdesk://join/${encodeURIComponent("١٣٥ ٧٩٠-٢٤٦")}`, override: false, description: "a shared device link" },
]) {
  test(`connects by number from a clean Help Center with ${description}`, async ({ page }) => {
    const { readRegistrySetting, readCalls } = await installRegistryFixture(page);
    expect(await readRegistrySetting()).toBeNull();
    await page.getByRole("button", { name: "Help & requests", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Help & requests center" });
    await dialog.getByRole("textbox", { name: "Device number or invitation code" }).fill(target);
    if (process.env.SUPPORT_SHOTS === "1" && !override && target === number) {
      await page.evaluate(() => document.fonts.ready);
      await page.screenshot({ path: "../docs/support-ux/help-center.png", animations: "disabled", scale: "css" });
    }
    if (override) {
      await dialog.getByText("Advanced settings", { exact: true }).click();
      await dialog.getByRole("textbox", { name: "Orax registry URL (optional)" }).fill(customOrigin);
      await page.evaluate(() => (window as unknown as { showOrigin: () => void }).showOrigin());
      await expect(dialog.getByRole("textbox", { name: "Orax registry URL (optional)" })).toHaveValue(customOrigin);
    } else {
      await expect(dialog.getByRole("textbox", { name: "Orax registry URL (optional)" })).toBeHidden();
    }
    await dialog.getByRole("button", { name: "Connect", exact: true }).click();
    await expect.poll(readCalls).toEqual([
      ...(override ? [{ command: "registry_set_origin", args: { url: customOrigin } }] : []),
      { command: "registry_lookup_number", args: { url: override ? customOrigin : "", number, prepareConnection: true, effectiveOrigin: override ? customOrigin : defaultOrigin } },
      { command: "open_session_window", args: expect.objectContaining({ address: deviceId, protocol: "boundary", title: number, asTab: true }) },
    ]);
    expect(await readRegistrySetting()).toBe(override ? customOrigin : null);
    await expect(dialog).toBeHidden();
    await expect(page.getByRole("tab", { name: new RegExp(`${number}.*connected`, "i") }))
      .toHaveAttribute("aria-selected", "true");
    await expect(page).toHaveTitle(number);
  });
}

test("quick connect looks up a number without waiting for the registry preview", async ({ page }) => {
  const { readRegistrySetting, readCalls } = await installRegistryFixture(page);
  expect(await readRegistrySetting()).toBeNull();
  await page.getByRole("button", { name: "Connect", description: "Switch to connect", exact: true }).click();
  const address = page.getByRole("combobox", { name: "Address to connect to" });
  await address.fill(number);
  await address.press("Enter");
  await expect.poll(readCalls).toEqual([
    { command: "registry_lookup_number", args: { url: "", number, prepareConnection: true, effectiveOrigin: defaultOrigin } },
    { command: "open_session_window", args: expect.objectContaining({ address: deviceId, protocol: "boundary", title: number, asTab: true }) },
  ]);
  expect(await readRegistrySetting()).toBeNull();
  await expect(page.getByRole("tab", { name: new RegExp(number) })).toHaveAttribute("aria-selected", "true");
});

test("clipboard and file permissions update independently in a connected session", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 820 });
  await installRegistryFixture(page);
  await page.getByRole("button", { name: "Help & requests", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Help & requests center" });
  await dialog.getByRole("textbox", { name: "Device number or invitation code" }).fill(number);
  await dialog.getByRole("button", { name: "Connect", exact: true }).click();
  const session = page.getByRole("tab", { name: new RegExp(`${number}.*connected`, "i") });
  await expect(session).toBeVisible();

  const filesDenied = page.getByRole("button", { name: "The remote computer must allow file transfers" });
  const clipboardDenied = page.getByRole("button", { name: "The remote computer must allow clipboard sharing" });
  const sendFile = page.getByRole("button", { name: "Send a file", exact: true });
  const sendClipboard = page.getByRole("button", { name: "Send clipboard to remote", exact: true });
  const setGrants = (files: boolean, clipboard: boolean) => page.evaluate((grants) => {
    (window as unknown as { updateTransferGrants: (value: typeof grants) => void }).updateTransferGrants(grants);
  }, { files, clipboard });

  await expect(filesDenied).toBeDisabled();
  await expect(clipboardDenied).toBeDisabled();
  await setGrants(false, true);
  await expect(sendClipboard).toBeEnabled();
  await expect(filesDenied).toBeDisabled();
  await setGrants(true, false);
  await expect(sendFile).toBeEnabled();
  await expect(clipboardDenied).toBeDisabled();
  await setGrants(false, false);
  await expect(filesDenied).toBeDisabled();
  await expect(clipboardDenied).toBeDisabled();
  await expect(session).toHaveAttribute("aria-selected", "true");
});

test("respects the separate-window preference for a connection from the Help Center", async ({ page }) => {
  const { readCalls } = await installRegistryFixture(page, undefined, "windows");
  await page.getByRole("button", { name: "Help & requests", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Help & requests center" });
  await dialog.getByRole("textbox", { name: "Device number or invitation code" }).fill(number);
  await dialog.getByRole("button", { name: "Connect", exact: true }).click();

  await expect.poll(readCalls).toContainEqual({
    command: "open_session_window",
    args: expect.objectContaining({ address: deviceId, protocol: "boundary", asTab: false }),
  });
  await expect(dialog).toBeHidden();
  await expect(page.getByRole("tab", { name: new RegExp(number) })).toHaveCount(0);
});

test("explains a revoked device number without opening a session", async ({ page }) => {
  const { readCalls } = await installRegistryFixture(page, `device ${number} has been revoked`);
  await page.getByRole("button", { name: "Help & requests", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Help & requests center" });
  await dialog.getByRole("textbox", { name: "Device number or invitation code" }).fill(number);
  await dialog.getByRole("button", { name: "Connect", exact: true }).click();
  const message = "This device number has been revoked. Ask the other person for their current number.";
  await expect(dialog.getByRole("alert")).toHaveText(message);
  await page.keyboard.press("Escape");

  await page.getByRole("button", { name: "Connect", description: "Switch to connect", exact: true }).click();
  const address = page.getByRole("combobox", { name: "Address to connect to" });
  await address.fill(number);
  await address.press("Enter");
  await expect(page.getByText(message, { exact: true })).toBeVisible();
  const lookup = { command: "registry_lookup_number", args: { url: "", number, effectiveOrigin: defaultOrigin, prepareConnection: true } };
  expect(await readCalls()).toEqual([lookup, lookup]);
});

test("waits until Nearby is opened before starting local network discovery", async ({ page }) => {
  const { readCalls } = await installRegistryFixture(page);
  await page.getByRole("button", { name: "Help & requests", exact: true }).click();
  await expect(page.getByRole("dialog", { name: "Help & requests center" })).toBeVisible();
  expect(await readCalls()).toEqual([]);
  await page.keyboard.press("Escape");
  const nearby = page.getByRole("button", { name: "Nearby", exact: true });
  await nearby.click();
  await expect.poll(readCalls).toEqual([{ command: "start_discovery", args: {} }]);
  await nearby.click();
  expect(await readCalls()).toHaveLength(1);
});

test("shared device name opens controls and can collapse again", async ({ page }) => {
  await installRegistryFixture(page, undefined, undefined, true);
  const device = page.locator("summary").filter({ hasText: "DeskQA" });
  await expect(device).toBeVisible();
  const end = page.getByRole("button", { name: "End their session" });
  await expect(end).toBeHidden();
  await expect(page.getByText("Audio unavailable", { exact: true })).toBeHidden();
  await device.click();
  await expect(end).toBeVisible();
  await expect(page.getByRole("button", { name: "Revoke additional permissions" })).toBeVisible();
  await device.press("Enter");
  await expect(end).toBeHidden();
});

test("device name is optional, persists and can be cleared", async ({ page }) => {
  await page.goto("/");
  const field = page.getByRole("textbox", { name: /اسم هذا الجهاز|Device name shown/ });
  await expect(field).toHaveValue("");
  await field.fill("مكتب الاختبار");
  await page.reload();
  await expect(field).toHaveValue("مكتب الاختبار");
  await field.fill("");
  await page.reload();
  await expect(field).toHaveValue("");
});

test("Boundary waits for a new picture on every connection and keeps cancellation available", async ({ page }) => {
  await page.setViewportSize({width:1060,height:660});
  await installRegistryFixture(page);
  const header = page.locator(".support-header");
  await expect(header).toBeVisible();
  const height = await header.evaluate(h => h.clientHeight);
  await page.getByRole("button", { name:"Connect", description:"Switch to connect", exact:true }).click();
  const field = page.getByRole("combobox", { name:"Address to connect to" });
  await field.pressSequentially(number);
  await expect(page.getByRole("option").first()).toBeVisible();
  expect(await header.evaluate(h => h.clientHeight)).toBe(height);
  await field.press("Enter");
  const overlay = page.locator(".session-steps");
  await expect(overlay).toBeVisible();
  const events = (state: string, pictureEpoch = 1) => page.evaluate(({state,pictureEpoch}) => {
    const win = window as unknown as {emitSessionEvent: (ev: unknown) => void};
    win.emitSessionEvent({type:"state-changed", state:{state}, pictureEpoch});
    if (state === "connected") win.emitSessionEvent({type:"boundary-control", control:true, files:false, clipboard:false, audio:false});
  }, {state,pictureEpoch});
  const counts = () => page.evaluate(() => (window as unknown as {inputCount:number}).inputCount);
  for (let round = 0; round < 2; round++) {
    if (round) {
      // Simulate old in-flight pixels preceding the new confirm event.
      await page.evaluate(() => (window as unknown as {testFrame:()=>void}).testFrame());
    }
    await events("connected", round + 1);
    if (round) {
      // The same previous channel can still deliver data after the JSON event.
      await page.evaluate(() => (window as unknown as {testFrame:()=>void}).testFrame());
      await page.evaluate(() => new Promise<void>(resolve=>requestAnimationFrame(()=>requestAnimationFrame(()=>resolve()))));
    }
    if (!round) await expect(overlay.getByText("Refresh screen")).toBeVisible({timeout:8500});
    await expect(overlay.getByRole("button", {name:"Cancel"})).toBeVisible();
    const before = await counts();
    await page.keyboard.press("x");
    expect(await counts()).toBe(before);
    if (round) await page.evaluate(()=>(window as unknown as {markPicture:(n:number)=>void}).markPicture(2));
    await page.evaluate(() => (window as unknown as {testFrame:()=>void}).testFrame());
    await expect(overlay).toHaveCount(0);
    await page.keyboard.press("x");
    await expect.poll(counts).toBeGreaterThan(before);
    if (!round) {
      await events("connecting");
      await expect(overlay).toBeVisible();
    }
  }
});

test("saving a local support contact and selecting it never initiates a call or stores a password", async ({page}) => {
  const {readCalls}=await installRegistryFixture(page);
  await page.getByRole("button",{name:"Help & requests",exact:true}).click();
  const dialog=page.getByRole("dialog",{name:"Help & requests center"});
  const field=dialog.locator("#help-target");
  await field.fill("١٣٥ ٧٩٠ ٢٤٦");
  await dialog.getByText(/Saved support contacts/).click();
  await dialog.getByLabel("Contact name").fill("فريق الدعم");
  await dialog.getByRole("button",{name:"Save number"}).click();
  await field.fill("");
  await dialog.getByRole("button",{name:/فريق الدعم/}).click();
  await expect(field).toHaveValue(number);
  expect(await readCalls()).toEqual([]);
  expect(await page.evaluate(()=>localStorage.getItem("oraxdesk.localContacts.v1"))).toBe(JSON.stringify([{number,name:"فريق الدعم"}]));
  await dialog.getByRole("button",{name:"Remove",exact:true}).click();
  expect(await page.evaluate(()=>localStorage.getItem("oraxdesk.localContacts.v1"))).toBeNull();
});
