// End-to-end check of "Compare with Saved Version" in Chromium and WebKit (the engines behind WebView2 and WKWebView).
//
// The real front end is built with Vite and served with the app's real content security policy. The Tauri backend is
// stood in by a small `invoke` that serves a file whose content the test can change on "disk", and records every call.
// It checks that the command opens the file on disk against the buffer, that the apply button changes the buffer only,
// that an untitled tab does not offer the command (palette) and that the native menu entry is greyed out for it, and that
// a file that changed or vanished on disk is said so.

import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test as base, type Locator, type Page } from "@playwright/test";
import { build } from "vite";

const root = fileURLToPath(new URL("..", import.meta.url));
const APP_CSP = (JSON.parse(readFileSync(join(root, "src-tauri/tauri.conf.json"), "utf8")) as { app: { security: { csp: string } } }).app.security.csp;

/** Runs in the page before the app: a stand-in for Tauri's IPC, with a "disk" the test can change (`window.__nn.disk`). */
function tauriStub(): void {
  type Call = { cmd: string; args: Record<string, unknown> };
  const w = window as unknown as Record<string, unknown> & { __nn: { calls: Call[]; disk: Record<string, { text: string; mtimeMs: number } | null> } };
  const calls: Call[] = [];
  const disk: Record<string, { text: string; mtimeMs: number } | null> = { "/work/p/a.txt": { text: "one\ntwo\nthree\n", mtimeMs: 1 } };
  w.__nn = { calls, disk };
  let next = 1;
  const tab = (id: string, path: string | null, buffer: string | null) => ({
    id, path, title: path ? path.split("/").pop() : "Untitled", encoding: "UTF-8", eol: "LF", language: null, dirty: buffer !== null && !path,
    selectionAnchor: 0, selectionHead: 0, scrollTop: 0, scrollLeft: 0, savedMtimeMs: path ? 1 : null, bookmarks: [], buffer,
  });
  const read = (path: string) => {
    const f = disk[path];
    if (!f) throw "not found";
    return { path, text: f.text, encoding: "UTF-8", eol: "LF", lossy: false, mtimeMs: f.mtimeMs, size: f.text.length };
  };
  const handlers: Record<string, (a: Record<string, unknown>) => unknown> = {
    session_load: () => ({ tabs: [tab("a", "/work/p/a.txt", null), tab("u", null, "scratch")], active: "a" }),
    take_pending_paths: () => [],
    list_encodings: () => [{ label: "UTF-8", group: "Unicode" }],
    file_meta: (a) => ({ size: disk[a.path as string]?.text.length ?? 0, large: false }),
    open_file: (a) => read(a.path as string),
    open_file_as: (a) => read(a.path as string),
    // The periodic check for outside changes never sees one, so it cannot reload the tab or ask about it while a test runs;
    // the comparison asks `file_status` and reads the file, and sees the real "disk".
    file_mtimes: (a) => (a.paths as string[]).map(() => 1),
    file_status: (a) => (disk[a.path as string] ? { kind: "exists", mtimeMs: disk[a.path as string]!.mtimeMs } : { kind: "missing" }),
    ext_list: () => ({ extensions: [], problems: [] }),
    app_ready: () => false,
    "plugin:event|listen": () => next++,
  };
  w.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { windowLabel: "main", label: "main" } },
    invoke: (cmd: string, args: Record<string, unknown> = {}) => {
      calls.push({ cmd, args: cmd === "buffer_write" ? {} : args });
      const h = handlers[cmd];
      try {
        return Promise.resolve(h ? h(args) : null);
      } catch (e) {
        return Promise.reject(e);
      }
    },
    transformCallback: (cb: unknown) => {
      const id = next++;
      w[`_${id}`] = cb;
      return id;
    },
    convertFileSrc: (p: string) => p,
  };
  w.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
}

const TYPES: Record<string, string> = { ".html": "text/html; charset=utf-8", ".js": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml", ".png": "image/png", ".woff2": "font/woff2", ".json": "application/json", ".txt": "text/plain" };

const test = base.extend<{ app: { url: string } }, { built: { dir: string; server: Server; url: string } }>({
  built: [
    // eslint-disable-next-line no-empty-pattern
    async ({}, use) => {
      const dir = mkdtempSync(join(tmpdir(), "nn-cmp-e2e-"));
      await build({ root, configFile: join(root, "vite.config.ts"), logLevel: "error", build: { outDir: dir, emptyOutDir: true } });
      const server = createServer((req, res) => {
        const path = normalize(decodeURIComponent((req.url ?? "/").split("?")[0])).replace(/^(\.\.[/\\])+/, "");
        const file = join(dir, path === "/" || path === "\\" ? "index.html" : path);
        try {
          const body = readFileSync(file);
          res.writeHead(200, { "Content-Type": TYPES[extname(file)] ?? "application/octet-stream", "Content-Security-Policy": APP_CSP, "Cache-Control": "no-store" }).end(body);
        } catch {
          res.writeHead(404, { "Content-Security-Policy": APP_CSP }).end();
        }
      });
      await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
      await use({ dir, server, url: `http://127.0.0.1:${(server.address() as AddressInfo).port}/` });
      await new Promise<void>((r) => server.close(() => r()));
      rmSync(dir, { recursive: true, force: true });
    },
    { scope: "worker", timeout: 240_000 },
  ],
  app: async ({ page, built }, use) => {
    await page.addInitScript(tauriStub);
    await page.goto(built.url);
    await expect(page.locator(".cm-content")).toContainText("one", { timeout: 30_000 });
    await use({ url: built.url });
  },
});

test.describe.configure({ mode: "serial" });

const calls = (page: Page, cmd: string) => page.evaluate((c) => (window as unknown as { __nn: { calls: { cmd: string; args: Record<string, unknown> }[] } }).__nn.calls.filter((x) => x.cmd === c).map((x) => x.args), cmd);
const mod = async (page: Page) => ((await page.evaluate(() => /Mac|iPhone|iPad/.test(navigator.userAgent))) ? "Meta" : "Control");
const left = (page: Page) => page.locator(".cm-mergeViewEditors > div").first().locator(".cm-content");
const right = (page: Page) => page.locator(".cm-mergeViewEditors > div").last().locator(".cm-content");
const lines = (loc: Locator) => loc.locator(".cm-line").allTextContents();
const bufferText = (page: Page) => page.locator("#editor .cm-line").allTextContents();

/** Opens the palette from the editor and types `query`; waits for the list to show either items or "no results". */
async function searchPalette(page: Page, query: string): Promise<void> {
  const m = await mod(page);
  // Keys go to the editor: wait until it has the focus instead of sleeping.
  await page.locator(".cm-content").click();
  await expect(page.locator("#editor .cm-editor.cm-focused")).toBeVisible();
  await page.keyboard.press(`${m}+Shift+P`);
  const input = page.locator(".palette-input");
  await expect(input).toBeVisible();
  await input.fill(query);
  await expect(page.locator(".palette-item, .palette-empty").first()).toBeVisible();
}

/** Runs a command that the palette must offer. */
async function runFromPalette(page: Page, query: string): Promise<void> {
  await searchPalette(page, query);
  await expect(page.locator(".palette-item").first()).toBeVisible();
  await page.keyboard.press("Enter");
}

/** Checks that the palette does not offer a command, then closes it. */
async function expectNotInPalette(page: Page, query: string): Promise<void> {
  await searchPalette(page, query);
  await expect(page.locator(".palette-item")).toHaveCount(0);
  await expect(page.locator(".palette-empty")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.locator(".palette-input")).toBeHidden();
}

test("compares the file on disk with the buffer; the apply button changes the buffer only", async ({ page, app }) => {
  void app;
  await page.locator(".cm-line", { hasText: "two" }).click();
  await page.keyboard.press("End");
  await page.keyboard.type("!!");
  await runFromPalette(page, "Compare with Saved");
  await expect(left(page)).toBeVisible();
  expect(await lines(left(page))).toEqual(["one", "two", "three", ""]);
  expect(await lines(right(page))).toEqual(["one", "two!!", "three", ""]);
  await expect(left(page)).toHaveAttribute("contenteditable", "false");
  await expect(page.locator(".compare-notice")).toHaveCount(0);

  await page.locator(".cm-merge-revert button").first().click();
  expect(await lines(right(page))).toEqual(["one", "two", "three", ""]);
  await page.locator(".compare-bar button", { hasText: "Close" }).click();
  await expect(page.locator(".compare")).toHaveCount(0);
  await expect.poll(() => bufferText(page)).toEqual(["one", "two", "three", ""]);
  // The apply button never writes anything.
  expect(await calls(page, "save_file")).toEqual([]);
});

test("an untitled tab does not offer the command, and the menu entry is greyed out for it", async ({ page, app }) => {
  void app;
  await expect.poll(async () => (await calls(page, "set_menu_item_enabled")).at(-1)).toEqual({ id: "compare.saved", enabled: true });
  await page.locator(".tab", { hasText: "Untitled" }).click();
  await expect(page.locator(".cm-content")).toContainText("scratch");
  await expect.poll(async () => (await calls(page, "set_menu_item_enabled")).at(-1)).toEqual({ id: "compare.saved", enabled: false });
  await expectNotInPalette(page, "Compare with Saved");
  await page.locator(".tab", { hasText: "a.txt" }).click();
  await expect.poll(async () => (await calls(page, "set_menu_item_enabled")).at(-1)).toEqual({ id: "compare.saved", enabled: true });
  await runFromPalette(page, "Compare with Saved");
  await expect(left(page)).toBeVisible();
});

test("says so when the file changed on disk, and when it is gone", async ({ page, app }) => {
  void app;
  await page.evaluate(() => {
    (window as unknown as { __nn: { disk: Record<string, unknown> } }).__nn.disk["/work/p/a.txt"] = { text: "one\nTWO from another program\nthree\n", mtimeMs: 2 };
  });
  await runFromPalette(page, "Compare with Saved");
  await expect(page.locator(".compare-notice")).toContainText("changed on disk");
  expect(await lines(left(page))).toEqual(["one", "TWO from another program", "three", ""]);
  await page.locator(".compare-bar button", { hasText: "Close" }).click();

  await page.evaluate(() => {
    (window as unknown as { __nn: { disk: Record<string, unknown> } }).__nn.disk["/work/p/a.txt"] = null;
  });
  await runFromPalette(page, "Compare with Saved");
  await expect(page.locator(".compare-notice")).toContainText("no longer exists on disk");
  expect(await lines(left(page))).toEqual(["one", "two", "three", ""]);
});
