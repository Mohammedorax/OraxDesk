import { defineConfig } from "@playwright/test";

const baseURL = "http://127.0.0.1:5178";

export default defineConfig({
  testDir: "./e2e",
  forbidOnly: Boolean(process.env.CI),
  use: { baseURL, trace: "retain-on-failure" },
  webServer: {
    command: "node node_modules/vite/bin/vite.js preview --host 127.0.0.1 --port 5178 --strictPort",
    url: baseURL,
    timeout: 120_000,
  },
});
