import { expect, test, type Page } from "@playwright/test";

const number = "135790246";
const localNumber = "975310864";
const deviceId = "d".repeat(64);
const defaultOrigin = "https://orax-registry.oraxhome.workers.dev";
const customOrigin = "https://registry.example";

async function installRegistryFixture(page: Page, lookupError?: string, windowMode?: "windows", lang = "en", failInitialSession = false, recentHistory = false) {
  await page.addInitScript(({ deviceId, defaultOrigin, lookupError, windowMode, localNumber, lang, failInitialSession, recentHistory }) => {
      localStorage.setItem("deskvnc.language", lang);
      const savedHosts: unknown[] = [];
      let recentEntries = recentHistory ? [
        { id: "direct", name: "Device from history", address: deviceId, port: 0, protocol: "boundary", connectedAt: 1760000000 },
        { id: "attended", name: "Old invitation", address: null, port: 0, protocol: "boundary", connectedAt: 1760000000 },
      ] : [];
      const storedSettings = JSON.parse(localStorage.getItem("deskvnc.settings.v1") ?? "{}");
      localStorage.setItem("deskvnc.settings.v1", JSON.stringify({ ...storedSettings, onboarded: true, windowMode }));
      localStorage.setItem("deskvnc.pref.autoHideToolbar", "0");
      const registryCalls: { command: string; args: Record<string, unknown> }[] = [];
      const discoveryCalls: string[] = [];
      let configuredOrigin = defaultOrigin;
      let clipboardText: string | null = null;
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
      function disconnectSession() {
        emitSessionEvent({
          type: "state-changed",
          state: { state: "disconnected", reason: "Connection timed out", can_retry: true },
        });
      }
      Object.assign(window, {
        registryCalls,
        discoveryCalls,
        showOrigin,
        disconnectSession,
        discoverNearbyHost: () => {
          for (const [id, event] of listeners) {
            if (event === "discovery://event") callbacks.get(id)?.({ event, id, payload: {
              type: "found",
              host: {
                id: "192.0.2.20:5900", name: "Nearby workstation", address: "192.0.2.20", port: 5900,
                protocol: "vnc", osHint: "unknown", serverHint: "VNC", securityHint: null,
                security: "unencrypted", securityTypes: [], source: "scan", savedHostId: null,
              },
            } });
          }
        },
        setClipboardTextForPaste: (text: string) => { clipboardText = text; },
        showSupportApproval: (inputPermission: boolean, audioAvailable: boolean) => {
          for (const [id, event] of listeners) {
            if (event === "support://state") callbacks.get(id)?.({ event, id, payload: {
              inputPermission, audioAvailable, sharing: false, connected: false,
              unattended: { enabled: true, active: [], ask: {
                name: "Test helper", peer: "test-peer", tools: true, separateGrants: true,
              } },
            } });
          }
        },
        showReceivedFiles: (receivedFiles: number) => {
          for (const [id, event] of listeners) {
            if (event === "support://state") callbacks.get(id)?.({ event, id, payload: {
              receivedFiles, sharing: false, connected: false, unattended: { active: [], ask: null },
            } });
          }
        },
        progressCopiedFile: (payload: Record<string, unknown>) => {
          for (const [id, event] of listeners) {
            if (event === "files://event") callbacks.get(id)?.({ event, id, payload: {
              sessionId: "test-device-number", id: "upload-1", ...payload,
            } });
          }
        },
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
              case "registry_check_receiver":
                registryCalls.push({ command, args });
                return true;
              case "support_received_files":
                registryCalls.push({ command, args });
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
                  if (failInitialSession) {
                    disconnectSession();
                    return;
                  }
                  emitSessionEvent({ type: "desktop-name", name: "Boundary support" });
                  emitSessionEvent({ type: "state-changed", state: { state: "connected" } });
                }, 0);
                return { status: "started", sessionId: "test-device-number" };
              case "start_discovery":
              case "stop_discovery":
              case "scan_network": discoveryCalls.push(command); return null;
              case "machine_identity": return { id: deviceId, number: localNumber };
              case "get_thumbnail":
                if (recentHistory && args.hostId === `discovered:${deviceId}:0`) {
                  const png = atob("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jB1sAAAAASUVORK5CYII=");
                  return Array.from(png, (byte) => byte.charCodeAt(0));
                }
                return null;
              case "set_local_clipboard":
                registryCalls.push({ command, args });
                return null;
              case "get_app_setting":
                if (args.key === "library.recent_connections" && recentHistory) return JSON.stringify(recentEntries);
                return null;
              case "edit_recent_connection":
                registryCalls.push({ command, args });
                if (args.name === null) recentEntries = recentEntries.filter((entry) => entry.id !== args.recentId);
                else recentEntries = recentEntries.map((entry) => entry.id === args.recentId ? { ...entry, name: String(args.name) } : entry);
                return null;
              case "save_recent_connection": {
                registryCalls.push({ command, args });
                const recent = recentEntries.find((entry) => entry.id === args.recentId);
                if (!recent?.address) throw new Error("Recent connection not available");
                const saved = {
                  id: "saved-history-device", friendlyName: recent.name, address: recent.address,
                  port: recent.port, protocol: recent.protocol, lastConnected: recent.connectedAt,
                  tags: [], groupId: null, thumbnailAt: null, connectCount: 1, favorite: false,
                };
                savedHosts.push(saved);
                return saved;
              }
              case "list_hosts": return savedHosts;
              case "save_host":
                savedHosts.push(args.profile);
                return args.profile;
              case "inbox_list": return [];
              case "capture_status": return { state: "inactive" };
              case "files_connect":
                return { status: "connected", host: "Boundary support", username: "", home: "/test-remote", peer: deviceId };
              case "files_local_home": return "/test-local";
              case "read_local_clipboard": return clipboardText;
              case "files_clipboard_paths": return ["/test-local/copied.txt"];
              case "support_answer_ask":
                registryCalls.push({ command, args });
                return null;
              case "files_upload":
                registryCalls.push({ command, args });
                return ["upload-1"];
              case "files_list":
              case "files_local_list": return [];
              case "plugin:event|listen":
                listeners.set(Number(args.handler), String(args.event));
                return Number(args.handler);
              default: return command.startsWith("list_") ? [] : null;
            }
          },
        },
      });
  }, { deviceId, defaultOrigin, lookupError, windowMode, localNumber, lang, failInitialSession, recentHistory });
  await page.goto("/");
  return {
    readDiscoveryCalls: () => page.evaluate(() => (window as unknown as { discoveryCalls: string[] }).discoveryCalls),
    readRegistrySetting: () => page.evaluate(() => localStorage.getItem("deskvnc.support.registryUrl")),
    readCalls: () => page.evaluate(() => (window as unknown as { registryCalls: unknown[] }).registryCalls),
    disconnect: () => page.evaluate(() => (window as unknown as { disconnectSession: () => void }).disconnectSession()),
  };
}

for (const failInitialSession of [true, false]) {
  test(`labels a timeout ${failInitialSession ? "before" : "after"} the session connects`, async ({ page }) => {
    const fixture = await installRegistryFixture(page, undefined, undefined, "en", failInitialSession);
    await page.getByRole("button", { name: "Help & requests", exact: true }).click();
    const help = page.getByRole("dialog", { name: "Help & requests center" });
    await help.getByRole("textbox", { name: "Device number or invitation code" }).fill(number);
    await help.getByRole("button", { name: "Connect", exact: true }).click();
    if (!failInitialSession) {
      await expect(page.getByRole("tab", { name: /\bconnected\b/i })).toBeVisible();
      await fixture.disconnect();
    }
    const title = failInitialSession ? /^Could not connect to / : /^Disconnected from /;
    await expect(page.getByRole("dialog", { name: title })).toBeVisible();
  });
}

test("adds a saved device from within the Help Center", async ({ page }) => {
  await page.setViewportSize({ width: 1120, height: 720 });
  await installRegistryFixture(page);

  const library = page.locator("#pane-library");
  const search = library.getByRole("combobox", { name: "Search hosts" });
  await expect(search).toBeVisible();
  await expect(library.getByRole("button", { name: "Add a device manually" })).toHaveCount(0);

  await page.getByRole("button", { name: "Help & requests", exact: true }).click();
  const help = page.getByRole("dialog", { name: "Help & requests center" });
  await help.getByRole("button", { name: "Add a device manually" }).click();
  await expect(page.getByRole("dialog")).toHaveCount(1);
  await expect(help.getByRole("heading", { name: "Add a device manually" })).toBeVisible();
  await expect(help.getByRole("button", { name: "Add device", exact: true })).toBeInViewport();
  await help.getByRole("button", { name: "Back to help & requests" }).click();
  await expect(help.getByRole("textbox", { name: "Device number or invitation code" })).toBeVisible();

  await help.getByRole("button", { name: "Add a device manually" }).click();
  await help.getByPlaceholder("Living Room Mac").fill("QA Office");
  await help.getByPlaceholder("192.168.1.42 or hostname").fill("192.168.1.42");
  await help.getByRole("button", { name: "Add device", exact: true }).click();
  await expect(help).toBeHidden();
  await expect(page.getByRole("main").getByText("QA Office", { exact: true })).toBeVisible();
  await search.fill("elsewhere");
  await expect(page.getByRole("main").getByText("QA Office", { exact: true })).toBeHidden();
  await search.fill("qa office");
  await expect(page.getByRole("main").getByText("QA Office", { exact: true })).toBeVisible();
});

for (const width of [360, 1120]) {
  test(`centers the Arabic device number and aligns search with the first sidebar row at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 720 });
    await installRegistryFixture(page, undefined, undefined, "ar");
    const library = page.locator("#pane-library");
    const header = library.locator("header").first();
    const number = header.getByText("975 310 864", { exact: true });
    await expect(number).toBeVisible();
    await expect(number).toHaveAttribute("dir", "ltr");
    const location = await header.evaluate((element) => {
      const digits = element.querySelector('[dir="ltr"]')!;
      const rect = digits.getBoundingClientRect();
      const bar = element.getBoundingClientRect();
      return {
        offset: Math.abs(rect.left + rect.width / 2 - (bar.left + bar.width / 2)),
        fontSize: parseFloat(getComputedStyle(digits).fontSize),
        overflowing: element.scrollWidth > element.clientWidth,
      };
    });
    expect(location.offset).toBeLessThanOrEqual(2);
    expect(location.fontSize).toBeGreaterThan(22);
    expect(location.overflowing).toBe(false);
    expect((await page.getByRole("main").boundingBox())!.width).toBeGreaterThan(width / 2);
    const search = library.getByRole("combobox", { name: "البحث في الأجهزة" });
    await expect(search).toBeInViewport();
    const numberBox = (await number.boundingBox())!;
    const brand = header.getByText("أوراكـــس", { exact: true });
    const secondLine = header.getByText("ديســـــك", { exact: true });
    await expect(brand).toBeInViewport();
    await expect(secondLine).toBeInViewport();
    const brandBox = (await brand.boundingBox())!;
    const secondLineBox = (await secondLine.boundingBox())!;
    expect(brandBox.x).toBeGreaterThan(numberBox.x + numberBox.width);
    expect(secondLineBox.y).toBeGreaterThanOrEqual(brandBox.y + brandBox.height);
    const searchBox = (await search.boundingBox())!;
    expect(searchBox.y - (numberBox.y + numberBox.height)).toBeGreaterThanOrEqual(20);
    const navigation = library.getByRole("navigation", { name: "أقسام المكتبة" });
    const firstRow = navigation.getByRole("button", { name: "كل المضيفين", exact: true });
    await expect(firstRow).toBeVisible();
    const rowBox = (await firstRow.boundingBox())!;
    expect(searchBox.x + searchBox.width).toBeLessThan(rowBox.x);
    expect(Math.abs(searchBox.y + searchBox.height / 2 - (rowBox.y + rowBox.height / 2))).toBeLessThanOrEqual(1);
    await expect(library.getByRole("button", { name: "إضافة جهاز يدويًا" })).toHaveCount(0);
    const toggle = library.getByRole("button", { name: "اتصال", description: "بدّل إلى الاتصال" });
    await toggle.click();
    const address = library.getByRole("combobox", { name: "العنوان الذي تريد الاتصال به" });
    await expect(address).toBeFocused();
    await expect(address).toHaveAttribute("dir", "ltr");
    const inputBox = (await address.boundingBox())!;
    await expect(library.getByRole("button", { name: "اتصال", exact: true })).toHaveCount(1);
    const toggleBox = (await library.getByRole("button", { name: "بدّل إلى البحث" }).boundingBox())!;
    expect(toggleBox.x + toggleBox.width).toBeLessThanOrEqual(inputBox.x);
  });
}

test("changes the display of reusable history, remembers it after reload, and filters by search", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 720 });
  await installRegistryFixture(page, undefined, undefined, "en", false, true);
  const remembered = page.getByRole("button", { name: /^Device from history/ });
  await expect(remembered).toBeVisible();
  await expect(page.getByText(/new invitation required/)).toHaveCount(0);
  const history = page.getByRole("list").filter({ has: remembered });
  const preview = history.locator("img");
  await expect(preview).toBeVisible();
  await expect.poll(() => preview.evaluate((img: HTMLImageElement) => img.naturalWidth)).toBe(1);
  const listView = page.getByRole("button", { name: "List view", exact: true });
  const gridView = page.getByRole("button", { name: "Grid view", exact: true });
  await expect(gridView).toHaveAttribute("aria-pressed", "true");
  await expect(history).toHaveCSS("display", "grid");
  expect(await remembered.evaluate((entry) => entry.scrollWidth - entry.clientWidth)).toBe(0);
  await listView.focus();
  await page.keyboard.press("Enter");
  await expect(history).toHaveCSS("display", "block");
  await page.reload();
  await expect(listView).toHaveAttribute("aria-pressed", "true");
  await expect(history).toHaveCSS("display", "block");
  await expect(preview).toBeVisible();
  await gridView.click();
  await expect(history).toHaveCSS("display", "grid");
  const search = page.getByRole("combobox", { name: "Search hosts" });
  await search.fill("not present");
  await expect(remembered).toHaveCount(0);
  await search.fill("from history");
  await expect(remembered).toBeVisible();
  await remembered.click();
  await expect(page.getByRole("tab", { name: /Device from history/ })).toBeVisible();
});

test("renames, saves and clears history from the recent connection menu", async ({ page }) => {
  await page.setViewportSize({ width: 1120, height: 720 });
  const { readCalls } = await installRegistryFixture(page, undefined, undefined, "en", false, true);
  const actions = page.getByRole("button", { name: "Actions for Device from history" });
  await expect(page.getByText("723943787", { exact: true })).toBeVisible();
  await actions.click();
  await page.getByRole("menuitem", { name: "Copy number", exact: true }).click();
  await expect.poll(readCalls).toContainEqual({ command: "set_local_clipboard", args: { text: "723943787" } });
  await actions.focus();
  await actions.press("Enter");
  let menu = page.getByRole("menu");
  await menu.getByRole("menuitem", { name: "Rename…" }).click();
  const rename = page.getByRole("dialog", { name: "Rename recent connection" });
  await expect(rename.getByRole("textbox", { name: "Name" })).toHaveValue("Device from history");
  await rename.getByRole("textbox", { name: "Name" }).fill("Support workstation");
  await rename.getByRole("button", { name: "Save Changes" }).click();
  await expect(rename).toBeHidden();
  await expect.poll(readCalls).toContainEqual({ command: "edit_recent_connection", args: { recentId: "direct", name: "Support workstation" } });

  const renamed = page.getByRole("button", { name: "Actions for Support workstation" });
  await renamed.click();
  await menu.getByRole("menuitem", { name: "Save to library" }).click();
  await expect.poll(readCalls).toContainEqual({ command: "save_recent_connection", args: { recentId: "direct" } });
  await expect(renamed).toHaveCount(0);
  await expect(page.getByText("Support workstation", { exact: true })).toBeVisible();
  const savedCopy = page.getByRole("button", { name: "Copy number 723943787", exact: true });
  await expect(savedCopy).toBeVisible();
  await page.getByRole("button", { name: "List view", exact: true }).click();
  await savedCopy.focus();
  await savedCopy.press("Enter");
  await expect.poll(async () => (await readCalls()).filter(({ command }) =>
    command === "set_local_clipboard")).toHaveLength(2);
  expect(await readCalls()).not.toContainEqual(expect.objectContaining({ command: "open_session_window" }));


  await page.getByRole("button", { name: /^Recent/ }).click();
  const invitation = page.getByRole("button", { name: /^Actions for Previous support session/ });
  await invitation.click();
  await expect(menu.getByRole("menuitem", { name: "Rename…" })).toHaveCount(0);
  await expect(menu.getByRole("menuitem", { name: "Save to library" })).toHaveCount(0);
  await menu.getByRole("menuitem", { name: "Remove from history" }).click();
  const remove = page.getByRole("dialog", { name: "Remove recent connection" });
  await remove.getByRole("button", { name: "Remove from history" }).click();
  await expect(remove).toBeHidden();
  await expect(invitation).toHaveCount(0);
  await expect.poll(readCalls).toContainEqual({ command: "edit_recent_connection", args: { recentId: "attended", name: null } });
});

test("opens an Arabic-Indic device number directly from search", async ({ page }) => {
  const { readCalls } = await installRegistryFixture(page, undefined, undefined, "ar");
  await page.getByRole("combobox", { name: "البحث في الأجهزة" }).fill("١٣٥ ٧٩٠ ٢٤٦");
  const address = page.getByRole("combobox", { name: "العنوان الذي تريد الاتصال به" });
  await expect(address).toBeFocused();
  await address.press("Enter");
  await expect.poll(readCalls).toContainEqual({
    command: "registry_lookup_number",
    args: { url: "", number, effectiveOrigin: defaultOrigin },
  });
  await expect(page.getByRole("tab", { name: new RegExp(number) })).toHaveAttribute("aria-selected", "true");
});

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

for (const decision of ["control", "view", "deny"] as const) {
  test(`keeps one explicit approval action for ${decision} and exposes all available grants`, async ({ page }) => {
    const { readCalls } = await installRegistryFixture(page);
    await page.evaluate((decision) => {
      (window as unknown as { showSupportApproval: (input: boolean, audio: boolean) => void })
        .showSupportApproval(decision !== "view", decision !== "view");
    }, decision);
    const dialog = page.getByRole("dialog", { name: "Connection request" });
    await expect(dialog).toBeVisible();
    const control = dialog.getByRole("checkbox", { name: "Full mouse and keyboard control" });
    if (decision === "view") {
      await expect(control).toBeDisabled();
      await expect(control).not.toBeChecked();
    } else {
      await expect(control).toBeChecked();
    }
    for (const name of ["Allow text clipboard sharing", "Allow file transfer and management", "Allow running commands"]) {
      await expect(dialog.getByRole("checkbox", { name })).toBeChecked();
    }
    const pair = dialog.getByRole("checkbox", { name: /any time/i });
    await expect(pair).not.toBeChecked();
    await expect.poll(async () => (await readCalls()).filter((call) => call.command === "support_answer_ask")).toHaveLength(0);
    await dialog.getByRole("button", { name: decision === "deny" ? "Decline" : "Accept", exact: true }).click();
    await expect.poll(readCalls).toContainEqual({
      command: "support_answer_ask",
      args: expect.objectContaining({
        decision, pair: false, allowTools: decision !== "deny",
        ...(decision === "deny" ? {} : { grants: { tools: true, files: true, clipboard: true, audio: decision !== "view" } }),
      }),
    });
  });
}

test("sends copied files to the remote home without choosing a destination", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 820 });
  const { readCalls } = await installRegistryFixture(page);
  await page.getByRole("button", { name: "Help & requests", exact: true }).click();
  const help = page.getByRole("dialog", { name: "Help & requests center" });
  await help.getByRole("textbox", { name: "Device number or invitation code" }).fill(number);
  await help.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(page.getByRole("tab", { name: new RegExp(`${number}.*connected`, "i") })).toBeVisible();
  await page.evaluate(() => {
    (window as unknown as { updateTransferGrants: (grants: { files: boolean; clipboard: boolean }) => void })
      .updateTransferGrants({ files: true, clipboard: false });
  });
  await page.getByRole("button", { name: "Send a file", exact: true }).click();
  await page.getByRole("button", { name: "Send copied files", exact: true }).click();
  await expect.poll(readCalls).toContainEqual({
    command: "files_upload",
    args: expect.objectContaining({ localPaths: ["/test-local/copied.txt"], remoteDir: "/test-remote" }),
  });
  const emit = (payload: Record<string, unknown>) => page.evaluate((payload) =>
    (window as unknown as { progressCopiedFile: (event: Record<string, unknown>) => void }).progressCopiedFile(payload),
  payload);
  const total = 32 * 1024 * 1024;
  await emit({ type: "started", name: "copied.txt", total, direction: "upload" });
  await emit({ type: "progress", transferred: total / 2, total, bytesPerSec: 8 * 1024 * 1024 });
  await expect(page.getByRole("progressbar", { name: "copied.txt" })).toHaveAttribute("aria-valuenow", "50");
  await emit({ type: "completed" });
  await expect(page.getByText(/100%/)).toBeVisible();
});

test("switches file browser panes in a narrow session and shows both when widened", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 820 });
  await installRegistryFixture(page);
  await page.getByRole("button", { name: "Help & requests", exact: true }).click();
  const help = page.getByRole("dialog", { name: "Help & requests center" });
  await help.getByRole("textbox", { name: "Device number or invitation code" }).fill(number);
  await help.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(page.getByRole("tab", { name: new RegExp(`${number}.*connected`, "i") })).toBeVisible();
  await page.evaluate((peer) => {
    const id = "598ee1e8-bafb-49bf-b85b-4b61015aebaa";
    const record = { id, resumeId: id, direction: "download", path: "/recover.bin", dir: "/test-local", savedAt: Date.now() };
    localStorage.setItem(`deskvnc.transfer-recovery.quick.v1.${peer}`, JSON.stringify([record]));
    localStorage.setItem(`deskvnc.transfer-recovery.quick.v1.${"b".repeat(64)}`, JSON.stringify([{ ...record, path: "/other-peer.bin" }]));
    (window as unknown as { updateTransferGrants: (grants: { files: boolean; clipboard: boolean }) => void })
      .updateTransferGrants({ files: true, clipboard: false });
  }, deviceId);
  await page.getByRole("button", { name: "Send a file", exact: true }).click();
  await expect(page.getByText("recover.bin", { exact: true })).toBeVisible();
  await expect(page.getByText("other-peer.bin", { exact: true })).toHaveCount(0);
  await page.getByRole("button", { name: "File manager", exact: true }).click();

  const browser = page.getByRole("dialog", { name: /^Files,/ });
  const local = browser.getByRole("region", { name: "Local", exact: true });
  const remote = browser.getByRole("region", { name: /^Remote,/ });
  await expect(local).toBeVisible();
  await expect(remote).toBeVisible();

  await page.setViewportSize({ width: 480, height: 690 });
  const panes = browser.getByRole("group", { name: "File browser panes" });
  await expect(local).toBeVisible();
  await expect(remote).toBeHidden();
  await panes.getByRole("button", { name: /^Remote,/ }).click();
  await expect(local).toBeHidden();
  await expect(remote).toBeVisible();
  await expect(panes.getByRole("button", { name: /^Remote,/ })).toHaveAttribute("aria-pressed", "true");
  await expect(browser.getByRole("button", { name: "Modified", exact: true })).toHaveCount(0);
  await expect(browser.getByRole("button", { name: "Rename (F2)" })).toBeInViewport();

  await page.setViewportSize({ width: 1440, height: 820 });
  await expect(local).toBeVisible();
  await expect(remote).toBeVisible();
  await expect(panes).toBeHidden();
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

test("keeps Nearby visibility and automatic discovery independent", async ({ page }) => {
  const { readCalls, readDiscoveryCalls } = await installRegistryFixture(page);
  await expect(page.getByRole("button", { name: "Nearby", exact: true })).toHaveCount(0);
  await page.getByRole("button", { name: "Help & requests", exact: true }).click();
  await expect(page.getByRole("dialog", { name: "Help & requests center" })).toBeVisible();
  expect(await readCalls()).toEqual([]);
  expect(await readDiscoveryCalls()).toEqual([]);
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Preferences", exact: true }).click();
  const prefs = page.getByRole("dialog", { name: "Preferences" });
  await prefs.getByRole("button", { name: "Network", exact: true }).click();
  await prefs.getByRole("switch", { name: "Always show Nearby" }).click();
  expect(await readDiscoveryCalls()).toEqual([]);
  const discovery = prefs.getByRole("switch", { name: "Discover devices on the local network" });
  await discovery.click();
  await expect.poll(readDiscoveryCalls).toEqual(["start_discovery"]);
  await discovery.click();
  await expect.poll(readDiscoveryCalls).toEqual(["start_discovery", "stop_discovery"]);
  await page.keyboard.press("Escape");
  await expect(page.getByRole("button", { name: "Nearby", exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Find computers on my network" }).click();
  await expect.poll(readDiscoveryCalls).toEqual(["start_discovery", "stop_discovery", "scan_network"]);
  await page.evaluate(() => (window as unknown as { discoverNearbyHost: () => void }).discoverNearbyHost());
  const nearby = page.getByRole("region", { name: "Nearby, not yet saved" });
  const results = nearby.locator(":scope > div");
  await expect(nearby.getByText("Nearby workstation")).toBeVisible();
  await expect(results).toHaveCSS("display", "grid");
  await page.getByRole("button", { name: "List view", exact: true }).click();
  await expect(results).toHaveCSS("display", "flex");
  await expect(results).toHaveCSS("flex-direction", "column");
  await page.getByRole("button", { name: /^Nearby/ }).click();
  await expect(nearby.getByRole("button", { name: "Connect", exact: true })).toBeVisible();
  await expect(nearby.getByRole("button", { name: "Edit", exact: true })).toBeVisible();
  await nearby.getByRole("button", { name: "Add", exact: true }).click();
  await expect(nearby).toHaveCount(0);
  await page.getByRole("button", { name: /^All Hosts/ }).click();
  const savedHost = page.getByText("Nearby workstation", { exact: true });
  await expect(page.getByRole("table").filter({ has: savedHost })).toBeVisible();
  await page.getByRole("button", { name: "Grid view", exact: true }).click();
  await expect(page.getByRole("table")).toHaveCount(0);
  await expect(savedHost).toBeVisible();
});

test("checks readiness without sending a connection request", async ({ page }) => {
  const { readCalls } = await installRegistryFixture(page);
  await page.getByRole("button", { name: "Help & requests", exact: true }).click();
  const help = page.getByRole("dialog", { name: "Help & requests center" });
  const target = help.getByRole("textbox", { name: "Device number or invitation code" });
  await target.fill(number);
  await help.getByRole("button", { name: "Check device readiness" }).click();
  const ready = help.getByText("The device responded and can be asked to connect.");
  await expect(ready).toBeVisible();
  expect(await readCalls()).toContainEqual({ command: "registry_check_receiver", args: { number, url: "" } });
  expect(await readCalls()).not.toContainEqual(expect.objectContaining({ command: "open_session_window" }));
  await target.fill("123456789");
  await expect(ready).toBeHidden();
});

test("offers the receiver a local copy action only after a file arrives", async ({ page }) => {
  const { readCalls } = await installRegistryFixture(page);
  await expect(page.getByRole("button", { name: "Help & requests", exact: true })).toBeVisible();
  const copy = page.getByRole("button", { name: "Copy files to paste" });
  await expect(copy).toBeHidden();
  await page.evaluate(() => (window as unknown as { showReceivedFiles: (count: number) => void }).showReceivedFiles(2));
  await expect(page.getByText("Received files (2)", { exact: true })).toBeVisible();
  expect(await readCalls()).not.toContainEqual(expect.objectContaining({ command: "support_received_files" }));
  await copy.click();
  await expect.poll(readCalls).toContainEqual({ command: "support_received_files", args: { copy: true } });
});

test("pastes copied files ahead of a simultaneous text clipboard format", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 820 });
  const { readCalls } = await installRegistryFixture(page);
  await page.getByRole("button", { name: "Help & requests", exact: true }).click();
  const help = page.getByRole("dialog", { name: "Help & requests center" });
  await help.getByRole("textbox", { name: "Device number or invitation code" }).fill(number);
  await help.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(page.getByRole("tab", { name: new RegExp(`${number}.*connected`, "i") })).toBeVisible();
  await page.evaluate(() => {
    const state = window as unknown as {
      updateTransferGrants: (grants: { files: boolean; clipboard: boolean }) => void;
      setClipboardTextForPaste: (text: string) => void;
    };
    state.updateTransferGrants({ files: true, clipboard: true });
    state.setClipboardTextForPaste("text representation of the copied files");
  });
  await expect(page.getByRole("button", { name: "Send clipboard to remote", exact: true })).toBeEnabled();
  await page.locator("canvas.session-canvas").focus();
  await page.keyboard.press("Control+v");
  await expect.poll(readCalls).toContainEqual({
    command: "files_upload",
    args: expect.objectContaining({ localPaths: ["/test-local/copied.txt"], remoteDir: "/test-remote" }),
  });
});
