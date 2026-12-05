import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { blankHostProfile, type DiscoveryEventPayload } from "../src/lib/types";

async function openLibrary(page: Page, lang: "ar" | "en", theme: "dark" | "light") {
  await page.addInitScript(({ lang, theme }) => {
    localStorage.setItem("deskvnc.language", lang);
    localStorage.setItem("deskvnc.settings.v1", JSON.stringify({ theme, onboarded: true }));
  }, { lang, theme });
  await page.goto("/");
}

test("Arabic preferences expands search and opens compact layout under appearance", async ({ page }) => {
  await page.setViewportSize({ width: 1150, height: 740 });
  await openLibrary(page, "ar", "dark");
  await page.getByRole("button", { name: "التفضيلات", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "التفضيلات" });
  const search = dialog.getByRole("searchbox");
  expect((await search.boundingBox())!.width).toBeGreaterThan((await dialog.boundingBox())!.width * 0.7);
  await search.fill("عرض مدمج");
  await search.press("Enter");
  await expect(dialog.getByRole("heading", { name: "المظهر" })).toBeVisible();
  await expect(dialog.getByText("عرض مدمج للمكتبة", { exact: true })).toBeVisible();
  await search.fill("الضغط");
  await search.press("Enter");
  await expect(dialog.getByText("صورة الجلسة والضغط", { exact: true })).toBeVisible();
});

test("custom quick-connect shortcut opens connection mode while find opens search mode", async ({ page }) => {
  await openLibrary(page, "en", "dark");
  await page.getByRole("button", { name: "Preferences", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Preferences" });
  await dialog.getByRole("button", { name: "Input", exact: true }).click();
  const shortcuts = dialog.getByRole("radiogroup", { name: "Focus Quick Connect shortcut" });
  await expect(dialog.getByRole("radiogroup", { name: "Show or hide session toolbar shortcut" })).toBeVisible();
  await shortcuts.getByRole("radio").last().click();
  await page.keyboard.press("Escape");
  const field = page.getByRole("combobox").filter({ visible: true }).first();
  await page.keyboard.press("Control+Shift+J");
  await expect(field).toBeFocused();
  await expect(field).toHaveAttribute("placeholder", /Enter a device name/);
  await page.keyboard.press("Control+f");
  await expect(field).toHaveAttribute("placeholder", /^Search/);
  await page.keyboard.press("Control+t");
  await expect(field).toHaveAttribute("placeholder", /^Search/);
});

test("Arabic onboarding labels the theme controls and keeps actions reachable in a short window", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 320 });
  await page.addInitScript(() => { localStorage.setItem("deskvnc.language", "ar"); });
  await page.goto("/");
  const theme = page.getByRole("radiogroup", { name: "السمة" });
  await expect(theme.getByRole("radio", { name: "فاتح" })).toBeVisible();
  await theme.getByRole("radio", { name: "داكن" }).click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await page.getByRole("button", { name: "متابعة" }).click();
  await page.getByRole("button", { name: "تخطّي" }).click();
  await expect(page.getByRole("button", { name: "المساعدة والطلبات", exact: true })).toBeInViewport();
});

test("preferences and help stay visible when library groups fill a short sidebar", async ({ page }) => {
  await page.setViewportSize({ width: 640, height: 440 });
  await page.addInitScript(() => {
    let callbackId = 0;
    Object.assign(window, {
      isTauri: true,
      __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener: () => {} },
      __TAURI_INTERNALS__: {
        metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
        transformCallback: () => ++callbackId,
        invoke: async (command: string) => {
          if (command === "list_groups") {
            return Array.from({ length: 28 }, (_, i) => ({ id: `group-${i}`, name: `Group ${i}`, parentId: null, sort: i }));
          }
          if (command.startsWith("list_") || command === "inbox_list") return [];
          if (command === "plugin:event|listen") return ++callbackId;
          return null;
        },
      },
    });
  });
  await openLibrary(page, "en", "light");
  const groups = page.getByRole("navigation", { name: "Library sections" });
  await expect(groups.getByText("Group 27", { exact: true })).toBeAttached();
  expect(await groups.evaluate((nav) => nav.scrollHeight > nav.clientHeight)).toBe(true);
  const prefs = page.getByRole("button", { name: "Preferences", exact: true });
  const help = page.getByRole("button", { name: "Help & requests", exact: true });
  await expect(prefs).toBeInViewport();
  await expect(help).toBeInViewport();
  await prefs.press("Enter");
  await expect(page.getByRole("dialog", { name: "Preferences" })).toBeVisible();
  await page.keyboard.press("Escape");
  await help.press("Enter");
  await expect(page.getByRole("dialog", { name: "Help & requests center" })).toBeVisible();
});

for (const { lang, theme, preferences, network, proxy } of [
  { lang: "ar", theme: "dark", preferences: "التفضيلات", network: "الشبكة", proxy: "الاتصال عبر بروكسي SOCKS5" },
  { lang: "en", theme: "light", preferences: "Preferences", network: "Network", proxy: "Connect through a SOCKS5 proxy" },
] as const) {
  test(`accessible and keyboard reachable network settings in ${lang} ${theme}`, async ({ page }) => {
    await page.setViewportSize({ width: 640, height: 440 });
    await openLibrary(page, lang, theme);
    const opener = page.getByRole("button", { name: preferences, exact: true });
    await opener.focus();
    await opener.press("Enter");
    const dialog = page.getByRole("dialog", { name: preferences });
    await expect(dialog.getByRole("searchbox")).toBeFocused();
    await expect(page.locator("html")).toHaveAttribute("dir", lang === "ar" ? "rtl" : "ltr");
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    await dialog.getByRole("button", { name: network, exact: true }).click();
    const proxySwitch = dialog.getByRole("switch", { name: proxy });
    const thumbX = () => proxySwitch.locator("span").evaluate((thumb) => thumb.getBoundingClientRect().x);
    const off = await thumbX();
    await proxySwitch.click();
    await expect.poll(async () => (await thumbX() - off) * (lang === "ar" ? -1 : 1)).toBeGreaterThan(8);
    const check = await new AxeBuilder({ page }).include('[role="dialog"]')
      .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"]).analyze();
    expect(check.violations.map(({ id, nodes }) => ({ id, elements: nodes.map(({ target }) => target) }))).toEqual([]);
    await expect(dialog).toBeVisible();
    expect(await dialog.evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true);
    await dialog.getByRole("button", { name: lang === "ar" ? "افحص خدمة الأرقام" : "Check number service" }).focus();
    await expect(dialog.getByRole("heading", { name: preferences, exact: true })).toBeInViewport();
    await page.keyboard.press("Tab");
    await expect(dialog.getByRole("button", { name: /close|إغلاق/i }).first()).toBeFocused();
    await page.keyboard.press("Escape");
    await expect(dialog).toBeHidden();
    await expect(opener).toBeFocused();
  });
}

test("validates the proxy address and port and explains browser availability", async ({ page }) => {
  await openLibrary(page, "en", "dark");
  await page.getByRole("button", { name: "Preferences", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Preferences" });
  await dialog.getByRole("button", { name: "Network", exact: true }).click();
  await dialog.getByRole("switch", { name: "Connect through a SOCKS5 proxy" }).click();
  const host = dialog.getByRole("textbox", { name: "Proxy address", exact: true });
  const port = dialog.getByRole("textbox", { name: "Port", exact: true });
  const check = dialog.getByRole("button", { name: "Test proxy" });
  await check.click();
  await expect(host).toBeFocused();
  await expect(host).toHaveAccessibleDescription(/Enter a hostname/);
  await host.fill("socks5://demo:sample@localhost");
  await expect(host).toHaveValue("");
  await expect(host).toHaveAccessibleDescription(/cleared because it contained a URL or credentials/);
  await host.fill("127.0.0.1");
  await port.fill("65536");
  await check.click();
  await expect(port).toBeFocused();
  await expect(port).toHaveAttribute("aria-invalid", "true");
  await port.fill("1080");
  await check.click();
  await expect(dialog.getByRole("status").filter({ hasText: "Open the desktop app to test the proxy." })).toBeVisible();
  await host.fill("[::1]");
  await expect(dialog.getByText("Open the desktop app to test the proxy.")).toBeHidden();
  await check.click();
  await expect(dialog.getByText("Open the desktop app to test the proxy.")).toBeVisible();
});

test("keeps preferences search in the header and focuses the selected result", async ({ page }) => {
  await page.setViewportSize({ width: 800, height: 550 });
  await openLibrary(page, "en", "dark");
  await page.getByRole("button", { name: "Preferences", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Preferences" });
  const title = dialog.getByRole("heading", { name: "Preferences", exact: true });
  const search = dialog.getByRole("searchbox", { name: "Search settings" });
  const sharesTitleRow = async () => {
    const heading = (await title.boundingBox())!;
    const input = (await search.boundingBox())!;
    return heading.y < input.y + input.height && input.y < heading.y + heading.height;
  };
  await expect(search).toBeFocused();
  expect(await sharesTitleRow()).toBe(true);
  await search.fill("does not match any preference");
  await expect(dialog.getByRole("status")).toContainText("No results");
  await search.fill("theme");
  await expect(dialog.getByRole("button", { name: "Theme Appearance" })).toBeVisible();
  await search.press("Enter");
  const activeTheme = dialog.getByRole("radiogroup", { name: "Theme", exact: true })
    .getByRole("radio", { checked: true });
  await expect(activeTheme).toBeFocused();
  await activeTheme.press("ArrowLeft");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await page.setViewportSize({ width: 360, height: 440 });
  expect(await sharesTitleRow()).toBe(false);
  await expect(search).toBeInViewport();
  expect(await dialog.evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true);
  await dialog.getByRole("combobox").selectOption("Other");
  await expect(dialog.getByRole("switch", { name: "Show runbooks" })).toBeInViewport();
});

test("drops a late proxy success and explains a refused SOCKS5 authentication method", async ({ page }) => {
  await openLibrary(page, "en", "dark");
  await page.getByRole("button", { name: "Preferences", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Preferences" });
  await dialog.getByRole("button", { name: "Network", exact: true }).click();
  await dialog.getByRole("switch", { name: "Connect through a SOCKS5 proxy" }).click();
  const host = dialog.getByRole("textbox", { name: "Proxy address", exact: true });
  await host.fill("127.0.0.1");
  await page.evaluate(() => {
    let requests = 0;
    Object.assign(window, {
      isTauri: true,
      __TAURI_INTERNALS__: {
        invoke: async (command: string) => {
          if (command !== "test_socks5_proxy") return null;
          if (++requests === 1) {
            return new Promise((resolve) => {
              Object.assign(window, { completeProxyProbe: () => resolve("ok") });
            });
          }
          throw new Error("the proxy requires authentication method 2");
        },
      },
    });
  });
  const check = dialog.getByRole("button", { name: "Test proxy" });
  await check.click();
  await expect(check).toBeDisabled();
  await host.fill("[::1]");
  await host.fill("127.0.0.1");
  await page.evaluate(() => (window as unknown as { completeProxyProbe: () => void }).completeProxyProbe());
  await expect(check).toBeEnabled();
  await expect(dialog.getByText(/proxy accepted a SOCKS5 handshake/)).toBeHidden();
  await check.click();
  await expect(dialog.getByRole("status").filter({ hasText: /rejected the no-authentication method/ })).toBeVisible();
});

test("explains registry degradation and makes only read-only checks on demand", async ({ page }) => {
  await openLibrary(page, "en", "light");
  await page.getByRole("button", { name: "Preferences", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Preferences" });
  await dialog.getByRole("button", { name: "Network", exact: true }).click();
  const check = dialog.getByRole("button", { name: "Check number service" });
  await check.click();
  await expect(dialog.getByRole("status")).toHaveText("Open the desktop app to check the number service.");
  await page.evaluate(() => {
    const registryRequests: string[] = [];
    Object.assign(window, {
      isTauri: true,
      registryRequests,
      __TAURI_INTERNALS__: {
        invoke: async (command: string) => {
          registryRequests.push(command);
          if (command === "registry_origin") return "https://registry.example";
          if (command === "registry_health") return { status: "degraded", db: "unavailable", invitation_key: "missing" };
          throw new Error("Unexpected command");
        },
      },
    });
  });
  await check.click();
  const status = dialog.getByRole("status");
  await expect(status).toContainText("database is unavailable");
  await expect(status).toContainText("needs to configure the invitation key");
  expect(await page.evaluate(() => (window as unknown as { registryRequests: string[] }).registryRequests))
    .toEqual(["registry_origin", "registry_health"]);
});

test("associates a quick-connect error with the address and keeps it readable", async ({ page }) => {
  await page.setViewportSize({ width: 640, height: 440 });
  await openLibrary(page, "en", "light");
  await page.getByRole("button", { name: "Connect", description: "Switch to connect", exact: true }).click();
  const address = page.getByRole("combobox", { name: "Address to connect to" });
  await address.fill("localhost:65536");
  await expect(address).toHaveAttribute("aria-invalid", "true");
  await expect(address).toHaveAccessibleDescription(/port/i);
  const fits = await address.evaluate((input) => {
    const id = input.getAttribute("aria-describedby");
    const message = id ? document.getElementById(id) : null;
    return !!message && message.scrollWidth <= message.clientWidth;
  });
  expect(fits).toBe(true);
});

test("saved host cards expose distinct keyboard actions", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 720 });
  await page.addInitScript((host) => {
    let callbackId = 0;
    Object.assign(window, {
      isTauri: true,
      __TAURI_INTERNALS__: {
        metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
        transformCallback: () => ++callbackId,
        invoke: async (command: string) => {
          if (command === "list_hosts") return [host];
          if (command.startsWith("list_")) return [];
          if (command === "plugin:event|listen") return ++callbackId;
          return null;
        },
      },
    });
  }, { ...blankHostProfile(), id: "h-e2e", friendlyName: "Studio Mac", address: "host.test" });
  await openLibrary(page, "en", "dark");
  const card = page.getByRole("group", { name: /Studio Mac/ });
  const connect = card.getByRole("button", { name: "Connect to Studio Mac" });
  const edit = card.getByRole("button", { name: "Edit Studio Mac" });
  const options = card.locator('button[aria-haspopup="menu"]');
  await expect(options).toBeVisible();
  await options.focus();
  await options.press("Enter");
  const menu = page.getByRole("menu");
  const actions = menu.getByRole("menuitem", { disabled: false });
  await expect(actions.first()).toBeFocused();
  await page.keyboard.press("End");
  await expect(actions.last()).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(options).toBeFocused();
  await expect(page.getByRole("tab", { name: /Studio Mac/ })).toHaveCount(0);
  await page.getByRole("button", { name: "List view", exact: true }).click();
  const row = page.getByRole("row").filter({ hasText: "Studio Mac" });
  await row.locator('button[aria-haspopup="menu"]').click();
  await expect(menu).toBeVisible();
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Grid view", exact: true }).click();
  await expect(connect).toBeAttached();
  await edit.focus();
  await expect(edit).toBeFocused();
  const scan = await new AxeBuilder({ page }).include("[data-host-id]").withRules(["nested-interactive"]).analyze();
  expect(scan.violations).toEqual([]);
  await edit.press("Enter");
  await expect(page.getByRole("dialog")).toBeVisible();
});

test("reports only verified credential storage and exposes vault unlock when locked", async ({ page }) => {
  await openLibrary(page, "en", "dark");
  await page.getByRole("button", { name: "Preferences", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Preferences" });
  const security = dialog.getByRole("button", { name: "Security", exact: true });
  await security.click();
  await expect(dialog.getByRole("status")).toHaveText("Open the desktop app to see where credentials are stored.");
  await dialog.getByRole("button", { name: "Other settings", exact: true }).click();
  await page.evaluate(() => {
    Object.assign(window, {
      isTauri: true,
      __TAURI_INTERNALS__: {
        invoke: async (command: string) => command === "credential_backend" ? "Locked" : null,
      },
    });
  });
  await security.click();
  await expect(dialog.getByRole("status")).toContainText("locked until the master password is entered");
  await expect(dialog.getByRole("button", { name: "Unlock…" })).toBeVisible();
});

test("language lives in Appearance and runbooks remain opt-in across restarts", async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "userAgent", { get: () => "OraxDesk Linux test" });
  });
  await openLibrary(page, "en", "dark");
  await expect(page.getByRole("button", { name: "Runbooks", exact: true })).toBeHidden();
  await page.getByRole("button", { name: "Preferences", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Preferences" });
  await expect(dialog.getByRole("button", { name: "General", exact: true })).toHaveCount(0);
  await expect(dialog.getByRole("switch", { name: "Compact library density" })).toBeVisible();
  await expect(dialog.getByRole("group", { name: "Language" })).toBeVisible();
  await dialog.getByRole("button", { name: "Other settings", exact: true }).click();
  const runbooks = dialog.getByRole("switch", { name: "Show runbooks" });
  await expect(runbooks).not.toBeChecked();
  await runbooks.click();
  await dialog.getByRole("switch", { name: "Keep the menu bar visible during sessions" }).click();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("button", { name: "Runbooks", exact: true })).toBeVisible();
  const saved = await page.evaluate(() => JSON.parse(localStorage.getItem("deskvnc.settings.v1")!));
  expect(saved).toMatchObject({ showRunbooks: true, showSessionMenu: true });
});

for (const autostartAvailable of [true, false]) {
  test(`Windows startup controls match the installation identity (${autostartAvailable ? "primary" : "QA"})`, async ({ page }) => {
    await page.addInitScript((available) => {
      Object.defineProperty(navigator, "userAgent", { get: () => "OraxDesk Windows test" });
      let callbackId = 0;
      Object.assign(window, {
        isTauri: true,
        __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener: () => {} },
        __TAURI_INTERNALS__: {
          metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
          transformCallback: () => ++callbackId,
          invoke: async (command: string) => {
            if (command === "support_state") {
              return { unattended: { autostartAvailable: available, autostart: available, active: [], ask: null } };
            }
            if (command === "plugin:event|listen") return ++callbackId;
            return command.startsWith("list_") || command === "inbox_list" ? [] : null;
          },
        },
      });
    }, autostartAvailable);
    await openLibrary(page, "en", "dark");
    await page.getByRole("button", { name: "Preferences", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Preferences" });
    await dialog.getByRole("button", { name: "Other settings", exact: true }).click();
    await expect(dialog.getByRole("switch", { name: "Keep the menu bar visible during sessions" })).toHaveCount(0);
    const toggle = dialog.getByRole("switch", { name: "Start with Windows" });
    if (autostartAvailable) {
      await expect(toggle).toBeChecked();
    } else {
      await expect(toggle).toHaveCount(0);
      await dialog.getByRole("searchbox").fill("Start with Windows");
      await expect(dialog.getByRole("status")).toContainText("No results");
    }
    await dialog.getByRole("searchbox").fill("keep the menu bar visible");
    await expect(dialog.getByRole("status")).toContainText("No results");
  });
}

for (const detached of [false, true]) {
  test(`Windows ${detached ? "detached session" : "library"} menu is transient`, async ({ page }) => {
    await page.addInitScript((detached) => {
      Object.defineProperty(navigator, "userAgent", { get: () => "OraxDesk Windows test" });
      const label = detached ? "session-e2e" : "main";
      const menuStates: boolean[] = [];
      const callbacks = new Map<number, (event: { payload: null }) => void>();
      let callbackId = 0;
      let dismissHandler: number | undefined;
      let fullscreen = false;
      localStorage.setItem("deskvnc.settings.v1", JSON.stringify({ onboarded: true, showSessionMenu: true }));
      Object.assign(window, {
        menuStates,
        simulateFullscreen: () => { fullscreen = true; },
        dismissMenu: () => {
          if (dismissHandler !== undefined) callbacks.get(dismissHandler)?.({ payload: null });
        },
        isTauri: true,
        __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener: () => {} },
        __TAURI_INTERNALS__: {
          metadata: {
            currentWindow: { label },
            currentWebview: { label, windowLabel: label },
          },
          transformCallback: (callback: (event: { payload: null }) => void) => {
            const id = ++callbackId;
            callbacks.set(id, callback);
            return id;
          },
          invoke: async (command: string, args?: { visible?: boolean; event?: string; handler?: number; target?: { kind: string; label: string } }) => {
            if (command === "set_session_menu_visible" && typeof args?.visible === "boolean") {
              menuStates.push(args.visible);
              return args.visible && !fullscreen;
            }
            if (command === "plugin:event|listen") {
              if (args?.event === "menu://dismiss" && args.target?.kind === "Window" && args.target.label === label) {
                dismissHandler = args.handler;
              }
              return ++callbackId;
            }
            return command.startsWith("list_") || command === "inbox_list" ? [] : null;
          },
        },
      });
    }, detached);
    await page.goto(detached ? "/?sessionId=e2e" : "/");
    const visible = () => page.evaluate(() => (window as unknown as { menuStates: boolean[] }).menuStates.at(-1));
    await expect.poll(visible).toBe(false);
    await page.keyboard.press("Alt+x");
    await page.keyboard.press("Alt+Tab");
    await page.keyboard.press("Control+Alt");
    await page.keyboard.down("x");
    await page.keyboard.press("Alt");
    await page.keyboard.up("x");
    expect(await visible()).toBe(false);
    await page.keyboard.press("Alt");
    await expect.poll(visible).toBe(true);
    await page.keyboard.press("Escape");
    await expect.poll(visible).toBe(false);
    await page.keyboard.press("Alt");
    await expect.poll(visible).toBe(true);
    await page.evaluate(() => (window as unknown as { dismissMenu: () => void }).dismissMenu());
    await expect.poll(visible).toBe(false);
    await page.keyboard.press("Alt");
    await expect.poll(visible).toBe(true);
    await page.keyboard.press("Alt");
    await expect.poll(visible).toBe(false);
    const beforeFullscreen = await page.evaluate(() => {
      const state = window as unknown as { simulateFullscreen: () => void; menuStates: boolean[] };
      state.simulateFullscreen();
      return state.menuStates.length;
    });
    await page.keyboard.press("Alt");
    await expect.poll(() => page.evaluate((index) =>
      (window as unknown as { menuStates: boolean[] }).menuStates.slice(index), beforeFullscreen)).toEqual([true, false]);
  });
}

test("Nearby follows unsaved discoveries or the saved Network preference", async ({ page }) => {
  await page.addInitScript(() => {
    const callbacks = new Map<number, (event: { payload: DiscoveryEventPayload }) => void>();
    let callbackId = 0;
    let discoveryHandler: number | undefined;
    localStorage.setItem("deskvnc.language", "en");
    if (!localStorage.getItem("deskvnc.settings.v1")) {
      localStorage.setItem("deskvnc.settings.v1", JSON.stringify({ onboarded: true }));
    }
    Object.assign(window, {
      emitDiscovery: (payload: DiscoveryEventPayload) => {
        if (discoveryHandler !== undefined) callbacks.get(discoveryHandler)?.({ payload });
      },
      isTauri: true,
      __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener: () => {} },
      __TAURI_INTERNALS__: {
        metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
        transformCallback: (callback: (event: { payload: DiscoveryEventPayload }) => void) => {
          const id = ++callbackId;
          callbacks.set(id, callback);
          return id;
        },
        invoke: async (command: string, args?: { event: string; handler: number }) => {
          if (command === "plugin:event|listen") {
            if (args?.event === "discovery://event") discoveryHandler = args.handler;
            return ++callbackId;
          }
          return command.startsWith("list_") ? [] : null;
        },
      },
    });
  });
  await page.goto("/");
  const nearby = page.getByRole("button", { name: /^Nearby(?: |$)/ });
  const all = page.getByRole("button", { name: /^All Hosts(?: |$)/ });
  await expect(page.getByRole("heading", { name: "Could not read your library" })).toHaveCount(0);
  await expect(nearby).toHaveCount(0);
  const emit = (payload: DiscoveryEventPayload) => page.evaluate((payload) => {
    (window as unknown as { emitDiscovery: (value: DiscoveryEventPayload) => void }).emitDiscovery(payload);
  }, payload);
  await expect.poll(async () => {
    await emit({ type: "found", host: {
      id: "local-discovery", name: "Studio Relay", address: "192.0.2.40", port: 5900,
      osHint: "unknown", serverHint: "", securityHint: null, security: "unknown",
      securityTypes: [], source: "mdns", savedHostId: null,
    } });
    return nearby.count();
  }).toBe(1);
  await nearby.click();
  await expect(page.getByText("Studio Relay", { exact: true })).toBeVisible();
  await emit({ type: "lost", id: "local-discovery" });
  await expect(nearby).toHaveCount(0);
  await expect(all).toBeVisible();

  await page.getByRole("button", { name: "Preferences", exact: true }).click();
  const prefs = page.getByRole("dialog", { name: "Preferences" });
  await prefs.getByRole("button", { name: "Network", exact: true }).click();
  await prefs.getByRole("switch", { name: "Always show Nearby" }).click();
  await page.keyboard.press("Escape");
  await nearby.click();
  await expect(page.getByRole("heading", { name: "Nothing discovered yet" })).toBeVisible();
  await page.reload();
  await expect(nearby).toBeVisible();
});
