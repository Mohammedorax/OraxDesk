import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { blankHostProfile } from "../src/lib/types";

async function openLibrary(page: Page, lang: "ar" | "en", theme: "dark" | "light") {
  await page.addInitScript(({ lang, theme }) => {
    localStorage.setItem("deskvnc.language", lang);
    localStorage.setItem("deskvnc.settings.v1", JSON.stringify({ theme, onboarded: true }));
  }, { lang, theme });
  await page.goto("/");
}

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
    await dialog.getByRole("switch", { name: proxy }).click();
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
  await dialog.getByRole("button", { name: "General", exact: true }).click();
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
  await openLibrary(page, "en", "dark");
  await expect(page.getByRole("button", { name: "Runbooks", exact: true })).toBeHidden();
  await page.getByRole("button", { name: "Preferences", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Preferences" });
  await expect(dialog.getByRole("group", { name: "Language" })).toBeHidden();
  await dialog.getByRole("button", { name: "Appearance", exact: true }).click();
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

test("session menus start hidden and bare Alt reveals them", async ({ page }) => {
  await page.addInitScript(() => {
    const menuStates: boolean[] = [];
    let callbackId = 0;
    Object.assign(window, {
      menuStates,
      isTauri: true,
      __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener: () => {} },
      __TAURI_INTERNALS__: {
        metadata: {
          currentWindow: { label: "session-e2e" },
          currentWebview: { label: "session-e2e", windowLabel: "session-e2e" },
        },
        transformCallback: () => ++callbackId,
        invoke: async (command: string, args?: { visible: boolean }) => {
          if (command === "set_session_menu_visible" && args) menuStates.push(args.visible);
          if (command === "plugin:event|listen") return ++callbackId;
          return null;
        },
      },
    });
  });
  await page.goto("/?sessionId=e2e");
  const states = () => page.evaluate(() => (window as unknown as { menuStates: boolean[] }).menuStates);
  await expect.poll(async () => (await states()).at(-1)).toBe(false);
  await page.keyboard.press("Alt+x");
  expect((await states()).at(-1)).toBe(false);
  await page.keyboard.press("Alt");
  await expect.poll(async () => (await states()).at(-1)).toBe(true);
  await page.keyboard.press("Alt");
  await expect.poll(async () => (await states()).at(-1)).toBe(false);
});
