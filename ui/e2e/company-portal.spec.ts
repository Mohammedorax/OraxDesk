import { expect, test } from "@playwright/test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

// Run the actual portal with isolated identity and API fixtures. No credentials
// or Cloudflare installation are required for the desktop UI job.
test("company metrics, narrow screens and account revalidation", async ({ page }) => {
  const file = (name: string) => readFileSync(resolve("../cloudflare/company", name), "utf8");
  let role = "admin";
  let revoked = false;
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  await page.route("**/*", async route => {
    const path = new URL(route.request().url()).pathname;
    const js = (body: string) => route.fulfill({ contentType: "application/javascript", body });
    switch (path) {
      case "/":
        return route.fulfill({ contentType: "text/html", body: file("public/index.html")
          .replace("script defer", 'script type="module"') });
      case "/style.css":
        return route.fulfill({ contentType: "text/css", body: file("public/style.css") });
      case "/app.js":
        return js(file("portal.js").replace("@auth0/auth0-spa-js", "/auth-fixture.js"));
      case "/metrics.mjs": return js(file("metrics.mjs"));
      case "/auth-fixture.js":
        return js('export class Auth0Client {checkSession(){} isAuthenticated(){return true} getTokenSilently(){return "fixture"}}');
      case "/api/config":
        return route.fulfill({ json: { clientId: "test", domain: "login.invalid", audience: "qa" } });
      case "/api/overview":
        if (revoked) return route.fulfill({ status: 403, json: { error: "disabled" } });
        return route.fulfill({ json: {
          me: { alias: "أحمد علي", role }, roster: [], log: [],
          sessions: [
            { alias: "أحمد علي", started: 1797210000, touched: 1797210073, state: "active", first_ms: 900, route: "direct", recoveries: 0 },
            { alias: "أحمد علي", started: 1797207000, touched: 1797207073, state: "failed", first_ms: null, route: "relay", recoveries: 0 },
          ],
        } });
      default: return route.abort();
    }
  });
  await page.goto("https://portal.invalid/");
  await expect(page.locator("#stats b").filter({hasText: /^50%$/})).toHaveCount(2);
  await page.locator("[data-tab=staff]").click();
  const alias = page.locator("[name=alias]");
  await alias.fill("أحمد علي");
  expect(await alias.evaluate(el => (el as HTMLInputElement).checkValidity())).toBe(true);
  role = "technician";
  await page.locator("#reload").click();
  await expect(page.locator("[data-tab=staff]")).toBeHidden();
  await page.setViewportSize({width: 390, height: 844});
  await expect(page.locator("#sessions")).toBeVisible();
  expect(await page.locator("#sessions .table").evaluate(el =>
    el.scrollWidth <= el.clientWidth && document.body.scrollWidth <= innerWidth)).toBe(true);
  const hide = (hidden: boolean) => page.evaluate(value => {
    Object.defineProperty(document, "hidden", { configurable: true, value });
    document.dispatchEvent(new Event("visibilitychange"));
  }, hidden);
  await hide(true);
  await expect(page.locator(".table tr")).toHaveCount(0);
  revoked = true;
  await hide(false);
  await expect(page.locator("#status")).toContainText("تعذّر التحقق");
  await expect(page.locator("#workspace")).toBeHidden();
  expect(errors).toEqual([]);
});
