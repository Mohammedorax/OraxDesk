import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    // The input layer talks to real DOM events, so it needs a DOM.
    environment: "jsdom",
    include: ["src/**/*.test.ts"],
    // Reuse one jsdom per worker instead of building it for every test file.
    // Keeps per-file isolation while cutting test time substantially.
    pool: "vmThreads",
  },
});
