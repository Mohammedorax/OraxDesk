import { defineConfig } from "@playwright/test";

const before = process.env.SUPPORT_BASELINE === "1";
const port = before ? 5196 : 5201;
const baseURL = `http://127.0.0.1:${port}`;
const build = process.env.SUPPORT_BUILD ?? "support-header-ui";
if (!/^support-[a-z0-9-]+(?:\/ui\d+)?$/.test(build)) throw new Error("Invalid test build directory");
const out = before ? "../target/support-before" : "../target/" + build;
// Workers re-read the config, so share the run ID created by the parent.
process.env.SUPPORT_RUN ??= String(Date.now());

export default defineConfig({
  testDir: "./e2e",
  outputDir: `../target/support-tests-${process.env.SUPPORT_RUN}`,
  workers: 1,
  timeout: 60_000,
  expect: { timeout: 12_000 },
  use: { baseURL, channel: "chrome", trace: "off", video: "off" },
  webServer: {
    command: `node node_modules/vite/bin/vite.js preview --host 127.0.0.1 --outDir ${out} --port ${port} --strictPort`,
    url: baseURL, timeout: 120_000,
  },
});
