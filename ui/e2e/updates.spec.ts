import { expect, test, type Page } from "@playwright/test";

async function openApp(page: Page, baseURL: string | undefined, failures: number, language = "en") {
  await page.route("http://tauri.localhost/**", async (route) => {
    const request = new URL(route.request().url());
    const response = await route.fetch({ url: new URL(request.pathname + request.search, baseURL).href, maxRetries: 2 });
    await route.fulfill({ response });
  });
  await page.addInitScript(({ failures, language }) => {
    localStorage.setItem("deskvnc.language", language);
    if (!localStorage.getItem("deskvnc.settings.v1")) {
      localStorage.setItem("deskvnc.settings.v1", JSON.stringify({ onboarded: true }));
    }
    let callbackId = 0;
    let releaseChecks = 0;
    const calls: { command: string; args: unknown }[] = [];
    Object.assign(window, {
      updateCalls: calls,
      isTauri: true,
      __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener: () => {} },
      __TAURI_INTERNALS__: {
        metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main", windowLabel: "main" } },
        transformCallback: () => ++callbackId,
        invoke: async (command: string, args: unknown) => {
          if (command === "plugin:event|listen") return ++callbackId;
          if (command === "check_latest_release") {
            calls.push({ command, args });
            if (++releaseChecks <= failures) throw new Error("Network offline");
            return "0.31.12";
          }
          if (command === "open_about_link") calls.push({ command, args });
          return command.startsWith("list_") || command === "inbox_list" ? [] : null;
        },
      },
    });
  }, { failures, language });
  await page.clock.install({ time: new Date("2026-12-03T10:00:00Z") });
  await page.goto("http://tauri.localhost/");
}

const callsFor = (page: Page) => page.evaluate(() =>
  (window as unknown as { updateCalls: { command: string; args: unknown }[] }).updateCalls);

test("a failed daily check leaves a same-day manual retry available", async ({ page, baseURL }) => {
  await openApp(page, baseURL, 2);
  await page.getByRole("button", { name: "Preferences", exact: true }).waitFor();
  const readCalls = () => callsFor(page);
  await page.clock.runFor(3500);
  await expect.poll(readCalls).toHaveLength(1);

  await page.getByRole("button", { name: "Preferences", exact: true }).click();
  await page.getByRole("button", { name: "Other settings", exact: true }).click();
  await page.getByRole("button", { name: "About and help", exact: true }).click();
  const about = page.getByRole("dialog", { name: "About OraxDesk" });
  const check = about.getByRole("button", { name: "Check for updates" });
  await check.click();
  await expect(about.getByRole("status")).toHaveText(/Could not check for updates/);
  await check.click();
  await expect(about.getByRole("status")).toHaveText("OraxDesk 0.31.12 is available.");
  await about.getByRole("button", { name: "View release on GitHub" }).click();
  const calls = await readCalls();
  expect(calls.map(({ command }) => command)).toEqual([
    "check_latest_release", "check_latest_release", "check_latest_release", "open_about_link",
  ]);
  expect(calls.at(-1)?.args).toEqual({ target: "releases" });
});

for (const language of ["en", "ar"]) {
  test(`shows a side update notice on startup in ${language}, once per day`, async ({ page, baseURL }) => {
    await page.setViewportSize({ width: 1000, height: 720 });
    await openApp(page, baseURL, 0, language);
    await page.getByRole("button", {
      name: language === "ar" ? "التفضيلات" : "Preferences", exact: true,
    }).waitFor();
    await page.clock.runFor(3500);
    const action = page.getByRole("button", { name: language === "ar" ? "تنزيل التحديث" : "Get update" });
    const notice = page.getByRole("status").filter({ has: action });
    await expect(notice).toContainText("0.31.12");
    const card = (await action.boundingBox())!;
    if (language === "ar") expect(card.x).toBeLessThan(420);
    else expect(card.x).toBeGreaterThan(650);
    await action.click();
    await expect.poll(() => callsFor(page)).toEqual([
      { command: "check_latest_release", args: {} },
      { command: "open_about_link", args: { target: "releases" } },
    ]);
    await page.reload();
    await page.getByRole("button", {
      name: language === "ar" ? "التفضيلات" : "Preferences", exact: true,
    }).waitFor();
    await page.clock.runFor(3500);
    await expect(action).toHaveCount(0);
    expect(await callsFor(page)).toEqual([]);
  });
}
