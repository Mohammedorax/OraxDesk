import { expect, test, type Page } from "@playwright/test";
import AxeBuilder from "@axe-core/playwright";
import { blankHostProfile } from "../src/lib/types";

const baseline = process.env.SUPPORT_BASELINE === "1";
const hosts = [
  { ...blankHostProfile("rdp"), id: "desk", friendlyName: "Front desk", osHint: "windows", groupId: "lab" },
  { ...blankHostProfile("ssh"), id: "build", friendlyName: "Build server", osHint: "linux", groupId: "qa" },
  { ...blankHostProfile("vnc"), id: "display", friendlyName: "شاشة العرض 03", osHint: "macos", groupId: "lab" },
  { ...blankHostProfile("rdp"), id: "office", friendlyName: "Studio 04", osHint: "windows", groupId: "qa" },
].map((h, i) => ({ ...h, address: h.id + ".test", lastConnected: Math.floor(Date.now()/1000) - (i+1)*7200 }));
const groups = [{ id: "lab", name: "Demo Lab", sort: 0, parentId: null },
  { id: "qa", name: "QA", sort: 1, parentId: null }];

async function fixture(page: Page, lang = "en", theme = "light", scenario = "normal") {
  await page.addInitScript(({ lang, theme, hosts, groups, scenario }) => {
    localStorage.setItem("deskvnc.language", lang);
    localStorage.setItem("deskvnc.settings.v1", JSON.stringify({ onboarded: true, theme }));
    localStorage.setItem("deskvnc.library.favorites", JSON.stringify(["desk","build","display"]));
    let next = 0;
    const listeners = new Map<number,string>();
    const callbacks = new Map<number,(event: unknown) => void>();
    const calls: string[] = [];
    let attempts = 0;
    let registryReads = 0;
    let identityReads = 0;
    Object.assign(window, {
      isTauri: true, calls,
      sendSupport(payload: unknown) {
        for (const [id, event] of listeners) {
          if (event === "sessions://event") callbacks.get(id)?.({ id, event, payload });
        }
      },
      __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener() {} },
      __TAURI_INTERNALS__: {
        metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
        transformCallback(fn: (event: unknown) => void) { callbacks.set(++next, fn); return next; },
        async invoke(command: string, args: Record<string, unknown> = {}) {
          switch (command) {
            case "machine_identity":
              if (scenario === "identityError" && ++identityReads === 1) return null;
              if (scenario === "assignment") {
                window.dispatchEvent(new CustomEvent("oraxdesk:registry-number", { detail: "012345678" }));
                await new Promise(resolve => window.setTimeout(resolve, 100));
              }
              return { id: "d".repeat(64), number: "123456789" };
            case "set_local_clipboard":
              calls.push("copy/" + args.text);
              return null;
            case "plugin:event|listen": listeners.set(Number(args.handler), String(args.event)); return args.handler;
            case "list_hosts":
              if (scenario === "loading") return new Promise(() => {});
              if (scenario === "error" && ++attempts === 1) throw new Error("fixture read unavailable");
              return scenario === "empty" ? [] : hosts;
            case "list_groups":
              return scenario === "removedGroup" && attempts > 0 ? groups.slice(1) : groups;
            case "list_tags":
              if (scenario === "removedGroup" && ++attempts === 1) throw new Error("tags unavailable");
              return [];
            case "import_rdp_files":
              calls.push("import");
              return [{ path: "fixture.rdp", import: {
                profile: { ...hosts[0], id: "import", friendlyName: "Imported desktop" },
                username: null, warnings: [], mapped: [], ignored: [], unparseable: 0, desktopSize: null,
              } }];
            case "save_host": {
              const profile = args.profile as typeof hosts[number];
              hosts.push(profile);
              calls.push([profile.protocol, profile.address, profile.port].join("/"));
              return profile;
            }
            case "list_active_sessions":
              if (scenario === "registryError" && ++registryReads === 1) throw new Error("fixture registry unavailable");
              return scenario === "normal" ?
              [{ ...hosts[1], protocol: "ssh", profileId: "build", sessionId: "live-1", state: "connected", elapsedS: 64 }] : [];
            case "list_history": return scenario === "normal" ? [2, 0].map((i, n) => ({
              id: n+1, hostId: hosts[i].id, connectedAt: hosts[i].lastConnected,
              durationS: 205 + n*93, protocol: hosts[i].protocol, securityType: null, disconnectReason: null,
            })) : [];
            case "capture_status": return { state: "inactive" };
            case "open_session_window":
              calls.push(String(args.profileId ?? [args.protocol, args.address, args.port].join("/")));
              return { sessionId: "test", target: "window", reused: false };
            case "inbox_list": return [];
            default: return command.startsWith("list_") ? [] : null;
          }
        },
      },
    });
  }, { lang, theme, hosts, groups, scenario });
  await page.goto("/");
  await expect(page.locator("main")).toBeVisible();
}

async function capture(page: Page, title: string) {
  await page.evaluate(() => document.fonts.ready);
  if (process.env.SUPPORT_SHOTS === "1") await page.screenshot({
    path: "../docs/support-ux/" + title + ".png", animations: "disabled", scale: "css",
  });
}

async function checkPage(page: Page) {
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth &&
    document.querySelector("main")!.scrollWidth <= document.querySelector("main")!.clientWidth + 1)).toBeTruthy();
}

test.describe("technician journeys", () => {
  test.skip(baseline, "These actions are introduced by the dashboard");
  test("RDP file import opens a review while the RDP shortcut focuses a new connection", async ({ page }) => {
    await fixture(page);
    await expect(page.locator(".support-card")).toHaveCount(3);
    await page.getByRole("button", { name: "Import RDP files", exact: true }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog.getByPlaceholder("192.168.1.42 or hostname")).toHaveValue("desk.test");
    await expect(dialog.getByText(/Another host already uses/).first()).toBeVisible();
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "RDP", exact: true }).click();
    await expect(page.getByRole("combobox", { name: "Address to connect to" })).toBeFocused();
    expect(await page.evaluate(() => (window as unknown as { calls: string[] }).calls)).toEqual(["import"]);
  });
  test("a registration that settles before local identity keeps its assigned number", async ({ page }) => {
    await fixture(page, "ar", "dark", "assignment");
    const header = page.locator(".support-home .support-identity");
    await expect(header.getByText("012 345 678", { exact: true })).toBeVisible();
    await expect(header.getByText("123 456 789")).toHaveCount(0);
  });
  test("the local number stays legible and copies only the nine digits after a retry", async ({ page }) => {
    await fixture(page, "en", "light", "identityError");
    const header = page.locator(".support-home .support-identity");
    await expect(header.getByText("123 456 789")).toHaveCount(0);
    await header.getByRole("button", { name: /retry|try again/i }).click();
    const number = header.getByText("123 456 789", { exact: true });
    await expect(number).toBeVisible();
    await expect(header.locator(".support-number-copy svg")).toHaveCount(0);
    await number.click();
    await expect(header.getByRole("status")).toContainText(/copied/i);
    await expect.poll(() => page.evaluate(() => (window as unknown as { calls: string[] }).calls))
      .toEqual(["copy/123456789"]);
    await page.evaluate(() => window.dispatchEvent(new CustomEvent("oraxdesk:registry-number", { detail: "012345678" })));
    await expect(header.getByText("012 345 678", { exact: true })).toBeVisible();
  });
  test("global search, explicit RDP and saved profile launch", async ({ page }) => {
    await fixture(page);
    await expect(page.locator(".support-card")).toHaveCount(3);
    await page.getByRole("combobox", { name: "Search hosts" }).fill("Studio 04");
    await expect(page.locator("main [data-host-id]")).toHaveCount(1);
    await expect(page.locator("main [data-host-id]")).toHaveAttribute("data-host-id", "office");
    await page.getByRole("combobox", { name: "Search hosts" }).fill("");
    await page.locator("nav").getByRole("button", { name: "Dashboard" }).click();
    await page.getByRole("button", { name: "RDP", exact: true }).click();
    const input = page.getByRole("combobox", { name: "Address to connect to" });
    await expect(input).toBeFocused();
    await input.fill("workstation.test");
    await input.press("Enter");
    const calls = () => page.evaluate(() => (window as unknown as { calls: string[] }).calls);
    await expect.poll(calls).toEqual(["rdp/workstation.test/3389"]);
    await input.fill("build");
    await input.press("Enter");
    await expect.poll(calls).toEqual(["rdp/workstation.test/3389", "build"]);
  });

  test("session registry read error recovers separately from saved devices", async ({ page }) => {
    await fixture(page, "en", "dark", "registryError");
    await expect(page.locator(".support-card")).toHaveCount(3);
    const retry = page.getByRole("button", { name: "Try again" });
    await retry.click();
    await expect(retry).toHaveCount(0);
    await expect(page.locator(".support-card")).toHaveCount(3);
  });

  test("local offline state clears without changing remote device reachability", async ({ page, context }) => {
    await fixture(page);
    await expect(page.locator(".support-card")).toHaveCount(3);
    await context.setOffline(true);
    await expect(page.getByText(/offline/i).first()).toBeVisible();
    await expect(page.locator(".support-card").getByText("Status unknown")).toHaveCount(2);
    await context.setOffline(false);
    await expect(page.getByText(/offline/i)).toHaveCount(0);
  });

  for (const [lang, theme] of [["en","light"], ["ar","dark"]]) {
    test("dashboard accessibility " + lang, async ({ page }) => {
      await fixture(page, lang, theme);
      await expect(page.locator("main tbody tr")).toHaveCount(3);
      const result = await new AxeBuilder({ page })
        .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"]).analyze();
      expect(result.violations.map(v => [v.id, v.nodes.map(n => [n.target, n.failureSummary])])).toEqual([]);
    });
  }
  test("one action to a saved viewer, keyboard menu and favorite persistence", async ({ page }) => {
    await fixture(page);
    const button = page.getByRole("button", { name: "Connect to Front desk", exact: true });
    await expect(button).toBeVisible();
    const start = Date.now();
    await button.click();
    expect(await page.evaluate(() => (window as unknown as { calls: string[] }).calls)).toEqual(["desk"]);
    console.log("favorite click to mock window dispatch (1 action)", Date.now() - start, "ms");
    const menu = page.getByRole("button", { name: /More actions.*Front desk/ });
    await menu.focus();
    await page.keyboard.press("Enter");
    await expect(page.getByRole("menu")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(menu).toBeFocused();
    await menu.click();
    await page.getByText("Pin to top", { exact: true }).click();
    await expect(page.locator(".support-card").first()).toHaveAttribute("data-host-id", "desk");
    await page.reload();
    await expect(page.locator(".support-card").first()).toHaveAttribute("data-host-id", "desk");
    await page.getByRole("button", { name: /Remove from Favorites.*Front desk/ }).click();
    await expect(page.locator(".support-card")).toHaveCount(2);
    await page.locator("nav").getByRole("button", { name: /Devices/ }).click();
    await page.getByRole("button", { name: "List view" }).click();
    await page.getByLabel("Protocol", { exact: true }).selectOption("rdp");
    await expect(page.locator("tr[data-host-id]")).toHaveCount(2);
    await capture(page, "list");
  });

  test("short validated address journey, no credentials in preferences", async ({ page }) => {
    await fixture(page);
    const add = page.getByRole("button", { name: "Add device", exact: true }).first();
    await expect(add).toBeVisible();
    await add.click();
    const dialog = page.getByRole("dialog");
    const address = dialog.getByPlaceholder("192.168.1.42 or hostname");
    await address.fill("new-device.test:5901");
    await expect(dialog.getByRole("textbox", { name: "Port", exact: true })).toHaveValue("5901");
    await capture(page, "add-device");
    await dialog.getByRole("button", { name: "Continue" }).click();
    await expect(dialog.getByRole("button", { name: "Add Host", exact: true })).toBeEnabled();
    await dialog.getByRole("button", { name: "Back" }).click();
    await address.fill("vnc://tester:private-fixture@new-device.test");
    await address.press("Enter");
    await expect(dialog.getByText(/Remove the password/).first()).toBeVisible();
    expect(await page.evaluate(() => JSON.stringify(localStorage))).not.toContain("private-fixture");
  });

  test("save a new VNC device exactly once", async ({ page }) => {
    await fixture(page);
    const add = page.getByRole("button", { name: "Add device", exact: true }).first();
    await expect(add).toBeVisible();
    const start = Date.now();
    await add.click();
    const dialog = page.getByRole("dialog");
    await dialog.getByPlaceholder("192.168.1.42 or hostname").fill("new-device.test:5901");
    await dialog.getByRole("button", { name: "Continue" }).click();
    await dialog.getByRole("button", { name: "Add Host", exact: true }).click();
    await expect(dialog).toHaveCount(0);
    expect(await page.evaluate(() => (window as unknown as { calls: string[] }).calls)).toEqual(["vnc/new-device.test/5901"]);
    console.log("add VNC device to saved and closed (4 actions)", Date.now() - start, "ms");
  });

  test("device templates require a distinct endpoint and never write on selection", async ({ page }) => {
    await fixture(page);
    await page.getByRole("button", { name: /More actions.*Front desk/ }).click();
    await page.getByText("Use as new device template", { exact: true }).click();
    const dialog = page.getByRole("dialog");
    const address = dialog.getByPlaceholder("192.168.1.42 or hostname");
    await expect(address).toHaveValue("");
    await address.fill("DESK.test.");
    await dialog.getByRole("button", { name: "Continue" }).click();
    await expect(dialog.getByText(/Another host already uses/).first()).toBeVisible();
    expect(await page.evaluate(() => (window as unknown as { calls: string[] }).calls)).toEqual([]);
  });

  test("multiple active viewers, relay change and confirmed failure", async ({ page }) => {
    await fixture(page);
    await expect(page.locator(".support-card")).toHaveCount(3);
    await page.evaluate(() => {
      const { sendSupport } = window as unknown as { sendSupport: (event: unknown) => void };
      sendSupport({ type: "started", sessionId: "other", protocol: "boundary", profileId: null, address: "", port: 0 });
      sendSupport({ type: "state", sessionId: "other", state: "connected" });
      sendSupport({ type: "route", sessionId: "other", route: "relay" });
    });
    await page.locator("nav").getByRole("button", { name: /Active sessions/ }).click();
    await expect(page.locator("main tbody tr")).toHaveCount(2);
    await page.getByRole("button", { name: /Session details.*One-time session/ }).click();
    await expect(page.getByRole("dialog")).toContainText("Relay");
    await page.keyboard.press("Escape");
    await page.evaluate(() => {
      const { sendSupport } = window as unknown as { sendSupport: (event: unknown) => void };
      sendSupport({ type: "state", sessionId: "other", state: "disconnected", failed: true });
      sendSupport({ type: "ended", sessionId: "other", durationS: 89 });
    });
    await expect(page.locator("main tbody tr")).toHaveCount(1);
    await page.locator("nav").getByRole("button", { name: /Session history/ }).click();
    await expect(page.locator("main")).toContainText("Interrupted");
    await expect(page.locator("main")).toContainText("00:01:29");
  });

  test("Arabic empty dashboard keeps only manual add in the header", async ({ page }) => {
    await page.setViewportSize({ width: 1120, height: 650 });
    await fixture(page, "ar", "dark", "empty");
    await expect(page.getByRole("heading", { name: "لوحة التحكم" })).toBeVisible();
    await expect(page.getByText("أضف جهازك الأول")).toHaveCount(0);
    const group = page.locator(".support-header-actions");
    await expect(page.getByRole("button", { name: "ابحث عن الأجهزة على شبكتي" })).toHaveCount(0);
    await expect(page.getByText(/ابحث عن أجهزتك على الشبكة/)).toHaveCount(0);
    await expect(page.getByText("كيف تريد أن تبدأ؟")).toHaveCount(0);
    await expect(page.locator(".brand-wordmark").first()).toHaveText("أوراكس ديســـك");
    await capture(page, "empty-ar-dark");
    const bar = page.locator(".support-search");
    await bar.getByRole("button", { name: "اتصال", exact: true }).click();
    await expect(bar.getByRole("button", { name: "اتصال", exact: true })).toHaveCount(1);
    await bar.locator("select").selectOption("rdp");
    for (const width of [1120, 640]) {
      await page.setViewportSize({ width, height: 650 });
      await expect.poll(() => bar.evaluate(el => el.clientHeight)).toBeLessThanOrEqual(42);
      if (process.env.HEADER_QA) await page.screenshot({ path: "../target/qa143/header-" + width + ".png" });
    }
    await bar.getByRole("button", { name: "بدّل إلى البحث" }).click();
    await group.getByRole("button", { name: "إضافة جهاز" }).click();
    await expect(page.getByRole("dialog")).toBeVisible();
  });

  for (const scenario of ["loading", "empty", "error"]) {
    test(scenario + " library", async ({ page }) => {
      await fixture(page, "en", "light", scenario);
      if (scenario === "loading") await expect(page.locator("main")).toHaveAttribute("aria-busy", "true");
      if (scenario === "empty") {
        await expect(page.getByRole("heading", { name: "Dashboard" })).toBeVisible();
        await expect(page.locator("main")).not.toContainText("Add your first device");
        const group = page.locator(".support-header-actions");
        await expect(group.getByRole("button", { name: "Add device" })).toBeVisible();
        await capture(page, "empty");
        const home = page.getByRole("button", { name: "Dashboard", exact: true });
        await home.click();
        await expect(home).toHaveAttribute("aria-expanded", "false");
        await home.press("Enter");
        await expect(home).toHaveAttribute("aria-expanded", "true");
      }
      if (scenario === "error") {
        await page.getByRole("button", { name: "Try again" }).click();
        await expect(page.locator(".support-card")).toHaveCount(3);
      }
    });
  }
});

for (const [width, height, deviceScaleFactor, lang, theme] of [
  [1366,768,1,"en","light"], [1600,900,1.25,"ar","dark"],
  [1440,900,1,"ar","light"],
  [1920,1080,1.5,"en","dark"], [1280,720,2,"ar","light"], [640,440,2,"ar","dark"],
] as const) {
  test.describe(`${width}×${height} ${lang} ${theme}`, () => {
    test.use({ viewport: { width, height }, deviceScaleFactor });
    test("support layout", async ({ page }) => {
      const exceptions: string[] = [];
      page.on("pageerror", err => exceptions.push(err.name));
      await fixture(page, lang, theme);
      await expect(page.locator('[data-host-id="desk"]').first()).toBeVisible();
      await expect(page.locator("html")).toHaveAttribute("dir", lang === "ar" ? "rtl" : "ltr");
      await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
      if (!baseline) await expect(page.locator(".support-card")).toHaveCount(3);
      if (!baseline) {
        const geometry = await page.locator(".support-header").evaluate(node => {
          const controls = Array.from(node.querySelectorAll<HTMLElement>('input[role="combobox"], button'))
            .filter(control => !control.hasAttribute("aria-pressed") && control.offsetWidth);
          const word = node.querySelector<HTMLElement>(".brand-wordmark")!;
          const token = (name: string) => {
            const marker = document.createElement("span");
            marker.style.color = "var(" + name + ")";
            node.appendChild(marker);
            const value = getComputedStyle(marker).color;
            marker.remove();
            return value;
          };
          return {
            colors: [word, word.querySelector(".brand-x")!, word.querySelector(".brand-desk")!]
              .map(el => getComputedStyle(el).color),
            expected: [token("--brand-blue"), token("--brand-blue"), token("--brand-red")],
            boxes: controls.map(el => {
              const rect = el.getBoundingClientRect();
              return { y: rect.y, height: rect.height };
            }),
          };
        });
        expect(geometry.colors).toEqual(geometry.expected);
        // Search, manual add and RDP import.
        expect(geometry.boxes).toHaveLength(3);
        for (const box of geometry.boxes) {
          expect(box.height).toBe(40);
          expect(Math.abs(box.y - geometry.boxes[0].y)).toBeLessThan(2);
        }
      }
      const number = page.getByText("123 456 789", { exact: true });
      await expect(number).toHaveCount(1);
      await expect(number).toBeInViewport();
      expect(await number.evaluate(el => getComputedStyle(el).direction === "ltr"
        && el.scrollWidth <= el.clientWidth + 1)).toBe(true);
      if (!baseline && width >= 1280) {
        await expect(number).toHaveCSS("font-size", "48px");
        expect(await number.evaluate(el => {
          const rect = el.getBoundingClientRect();
          const panel = el.closest(".support-identity")!.getBoundingClientRect();
          return rect.left >= panel.left && rect.right <= panel.right;
        })).toBe(true);
        const heading = (await page.locator("main h1").boundingBox())!;
        const identity = (await page.locator("main .support-identity").boundingBox())!;
        const shortcuts = (await page.locator("main").getByRole("button", { name: "RDP", exact: true })
          .locator("..").boundingBox())!;
        const [left, right] = lang === "ar" ? [shortcuts, heading] : [heading, shortcuts];
        expect(identity.x).toBeGreaterThan(left.x + left.width);
        expect(identity.x + identity.width).toBeLessThan(right.x);
        expect(Math.abs((identity.y + identity.height / 2) - (heading.y + heading.height / 2))).toBeLessThan(5);
        expect(Math.abs((identity.x + identity.width / 2) - (left.x + left.width + right.x) / 2)).toBeLessThan(6);
      }
      await checkPage(page);
      if ([1366,1600,1440,640].includes(width)) await capture(page, `${baseline ? "before" : "after"}-${lang}-${width}`);
      if (!baseline) {
        for (const name of (lang === "ar" ? ["الأجهزة","الجلسات النشطة","سجل الجلسات"] :
          ["Devices","Active sessions","Session history"])) {
          await page.locator("nav").getByRole("button", { name: new RegExp(name) }).first().click();
          await expect(page.locator("main")).toContainText(name);
          await checkPage(page);
          if (width === 1366 && name === "Devices") await capture(page, "devices");
        }
      }
      expect(exceptions).toEqual([]);
    });
  });
}

test("retry returns to Devices when the selected group has disappeared", async ({ page }) => {
  await fixture(page, "en", "light", "removedGroup");
  const main = page.locator("main");
  await page.locator('[data-drop="group:lab"]').click();
  await expect(main.locator("h1")).toContainText("Demo Lab");
  await expect(main).toContainText("Front desk");
  await expect(main).not.toContainText("Build server");
  await expect(main).toContainText("Could not refresh groups or tags");
  await main.getByRole("button", { name: "Try again" }).click();
  await expect(main.locator("h1")).toContainText("Devices");
  await expect(main).toContainText("Build server");
  await expect(main).not.toContainText("Could not refresh groups or tags");
});

test("a previous name filter does not survive a number or Escape", async ({page})=>{
  await fixture(page);
  const field = page.locator(".support-search input");
  await field.fill("Build");
  await expect(page.locator("main")).not.toContainText("Front desk");
  await field.fill("135790246");
  await expect(page.locator("main")).toContainText("Front desk");
  await field.press("Escape");
  await field.press("Escape");
  await expect(field).toHaveValue("");
  await expect(page.locator("main")).toContainText("Front desk");
});

test("View all includes devices outside favorites", async ({ page }) => {
  await fixture(page);
  await expect(page.locator(".support-card")).toHaveCount(3);
  await page.getByRole("button", { name: "View all (4)", exact: true }).click();
  await expect(page.locator("main h1")).toContainText("Devices");
  await expect(page.locator("main")).toContainText("Studio 04");
});
