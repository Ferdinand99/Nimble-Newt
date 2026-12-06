import { defineConfig } from "@playwright/test";

// The end-to-end checks (e2e/): the extension sandbox and the Markdown view. Chromium and WebKit are the engines behind WebView2 and WKWebView.
export default defineConfig({
  testDir: "e2e",
  testMatch: "*.spec.ts",
  timeout: 120_000,
  retries: 0,
  // The app is built once, before any spec runs (the specs that need it serve that build).
  globalSetup: "./e2e/globalSetup.ts",
  fullyParallel: true,
  reporter: [["list"]],
  projects: [
    { name: "chromium", use: { browserName: "chromium" } },
    { name: "webkit", use: { browserName: "webkit" } },
  ],
});
