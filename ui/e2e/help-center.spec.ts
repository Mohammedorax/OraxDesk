import { expect, test, type Page } from "@playwright/test";

const number = "135790246";
const deviceId = "d".repeat(64);
const defaultOrigin = "https://orax-registry.oraxhome.workers.dev";
const customOrigin = "https://registry.example";

async function installRegistryFixture(page: Page, lookupError?: string, windowMode?: "windows") {
  await page.addInitScript(({ deviceId, defaultOrigin, lookupError, windowMode }) => {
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
              case "connect_session":
                window.setTimeout(() => {
                  emitSessionEvent({ type: "desktop-name", name: "Boundary support" });
                  emitSessionEvent({ type: "state-changed", state: { state: "connected" } });
                }, 0);
                return { status: "started", sessionId: "test-device-number" };
              case "start_discovery": registryCalls.push({ command, args }); return null;
              case "inbox_list": return [];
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
  }, { deviceId, defaultOrigin, lookupError, windowMode });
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
      { command: "registry_lookup_number", args: { url: override ? customOrigin : "", number, effectiveOrigin: override ? customOrigin : defaultOrigin } },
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
    { command: "registry_lookup_number", args: { url: "", number, effectiveOrigin: defaultOrigin } },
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
  const lookup = { command: "registry_lookup_number", args: { url: "", number, effectiveOrigin: defaultOrigin } };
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
