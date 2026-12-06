// End-to-end check of the Git markers in the margin and the branch in the status bar, in Chromium and WebKit (the engines
// behind WebView2 and WKWebView).
//
// The real front end is built with Vite and served with the app's real content security policy. The Tauri backend is
// stood in by a small `invoke` that says which files are in a repository, on which branch, and compares the text with
// what the last commit had (line by line: the real comparison is in the Rust tests), and records every call. It checks
// that the status bar names the branch, that changed and added lines get their markers (and that the markers are
// really drawn), that a file outside the last commit gets none, and that the switch in the settings turns it all off.

import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test as base, type Page } from "@playwright/test";
import { build } from "vite";

const root = fileURLToPath(new URL("..", import.meta.url));
const APP_CSP = (JSON.parse(readFileSync(join(root, "src-tauri/tauri.conf.json"), "utf8")) as { app: { security: { csp: string } } }).app.security.csp;

const FILES: Record<string, string> = {
  "/work/repo/a.txt": "one\ntwo\nthree\n",
  "/work/repo/new.txt": "not committed yet\n",
};
/** What the last commit has of the tracked file. */
const HEAD: Record<string, string> = { "/work/repo/a.txt": "one\ntwo\nthree\n" };

/** Runs in the page before the app: a stand-in for Tauri's IPC. */
function tauriStub({ files, head }: { files: Record<string, string>; head: Record<string, string> }): void {
  type Call = { cmd: string; args: Record<string, unknown> };
  const w = window as unknown as Record<string, unknown> & { __nn: { calls: Call[] } };
  const calls: Call[] = [];
  w.__nn = { calls };
  let next = 1;
  const tab = (id: string, path: string) => ({
    id, path, title: path.split("/").pop(), encoding: "UTF-8", eol: "LF", language: null, dirty: false,
    selectionAnchor: 0, selectionHead: 0, scrollTop: 0, scrollLeft: 0, savedMtimeMs: 1, bookmarks: [], buffer: null,
  });
  const handlers: Record<string, (a: Record<string, unknown>) => unknown> = {
    session_load: () => ({ tabs: [tab("a", "/work/repo/a.txt"), tab("new", "/work/repo/new.txt")], active: "a" }),
    take_pending_paths: () => [],
    list_encodings: () => [{ label: "UTF-8", group: "Unicode" }],
    file_meta: (a) => ({ size: files[a.path as string]?.length ?? 0, large: false }),
    open_file: (a) => {
      const text = files[a.path as string];
      if (text === undefined) throw "not found";
      return { path: a.path, text, encoding: "UTF-8", eol: "LF", lossy: false, mtimeMs: 1, size: text.length };
    },
    editorconfig_for: () => ({ indentStyle: null, indentSize: null, eol: null, charset: null, trimTrailingWhitespace: null, insertFinalNewline: null, files: [], warnings: [] }),
    git_refresh: (a) => ({ state: (a.path as string) in head ? "tracked" : "untracked", branch: "feature/x", detached: false, unborn: false }),
    git_marks: (a) => {
      const lines = (s: string) => s.replace(/\n$/, "").split("\n");
      const before = lines(head[a.path as string] ?? "");
      const now = lines(a.text as string);
      const marks: { kind: string; line: number; len: number }[] = [];
      now.forEach((l, i) => {
        if (i >= before.length) marks.push({ kind: "added", line: i + 1, len: 1 });
        else if (l !== before[i]) marks.push({ kind: "changed", line: i + 1, len: 1 });
      });
      return { state: "tracked", marks, timedOut: false };
    },
    git_forget: () => null,
    save_file: () => ({ mtimeMs: 2, lossy: false }),
    file_mtimes: (a) => (a.paths as string[]).map(() => 1),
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
      const dir = mkdtempSync(join(tmpdir(), "nn-git-e2e-"));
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
    await page.addInitScript(tauriStub, { files: FILES, head: HEAD });
    await page.goto(built.url);
    await expect(page.locator(".cm-content")).toContainText("one", { timeout: 30_000 });
    await use({ url: built.url });
  },
});

test.describe.configure({ mode: "serial" });

const calls = (page: Page, cmd: string) => page.evaluate((c) => (window as unknown as { __nn: { calls: { cmd: string; args: Record<string, unknown> }[] } }).__nn.calls.filter((x) => x.cmd === c).map((x) => x.args), cmd);
const branch = (page: Page) => page.locator("#statusbar .status-item.status-git");
const strip = (page: Page) => page.locator(".cm-git-gutter");
/** The markers on lines (the gutter also has one hidden marker that gives it its width). */
const marks = (page: Page, kind = "") => page.locator(`.cm-git-gutter .cm-gutterElement:not([style*="hidden"]) .cm-git-mark${kind ? `.cm-git-${kind}` : ""}`);

test("the status bar names the branch, and a file in the last commit gets a strip in the margin without markers", async ({ page, app }) => {
  void app;
  await expect(branch(page)).toBeVisible();
  await expect(branch(page)).toHaveText("feature/x");
  await expect(branch(page)).toHaveAttribute("title", /Git branch[\s\S]*Changes since the last commit are marked/);
  await expect(strip(page)).toHaveCount(1);
  await expect(marks(page)).toHaveCount(0);
  expect((await calls(page, "git_refresh"))[0]).toEqual({ path: "/work/repo/a.txt", encoding: "UTF-8" });
});

test("changed and added lines get markers that are drawn, and they follow the text", async ({ page, app }) => {
  void app;
  await page.locator(".cm-line").nth(1).click();
  await page.keyboard.press("End");
  await page.keyboard.type("!");
  await expect(marks(page, "changed")).toHaveCount(1);
  const box = await marks(page, "changed").boundingBox();
  expect(box && box.width >= 2 && box.height >= 8).toBe(true);
  // The marker sits at the height of the second line.
  const line = await page.locator(".cm-line").nth(1).boundingBox();
  expect(box && line && Math.abs(box.y - line.y) < 4).toBe(true);
  await page.locator(".cm-line").nth(2).click();
  await page.keyboard.press("End");
  await page.keyboard.press("Enter");
  await page.keyboard.type("four");
  await expect(marks(page, "added")).toHaveCount(1);
  await expect(marks(page, "changed")).toHaveCount(1);
  // Typing sends the text to the backend after a pause, not on every key: the last text is the one that was typed, and
  // there are fewer sends than the six keys typed (the last send is waited for, a slow machine may need more than one).
  await expect.poll(async () => (await calls(page, "git_marks")).at(-1)?.text).toBe("one\ntwo!\nthree\nfour\n");
  expect((await calls(page, "git_marks")).length).toBeLessThan(6);
  // Taking the changes back takes the markers away.
  for (let i = 0; i < 5; i++) await page.keyboard.press("Backspace");
  await page.locator(".cm-line").nth(1).click();
  await page.keyboard.press("End");
  await page.keyboard.press("Backspace");
  await expect(page.locator(".cm-content")).toHaveText("onetwothree");
  await expect(marks(page)).toHaveCount(0);
});

test("a file that is not in the last commit shows the branch but no markers", async ({ page, app }) => {
  void app;
  await page.locator('.tab[title="/work/repo/new.txt"]').click();
  await expect(page.locator(".cm-content")).toContainText("not committed yet");
  await expect(branch(page)).toHaveText("feature/x");
  await expect(branch(page)).toHaveAttribute("title", /not in the last commit/);
  await expect(strip(page)).toHaveCount(0);
  await page.keyboard.type("x");
  await page.waitForTimeout(600);
  expect((await calls(page, "git_marks")).filter((a) => a.path === "/work/repo/new.txt")).toEqual([]);
});

test("the setting turns the markers and the branch off, and back on", async ({ page, app }) => {
  void app;
  await expect(branch(page)).toBeVisible();
  await page.locator("#open-settings").click();
  const sw = page.getByRole("switch", { name: "Show Git changes" });
  await expect(sw).toBeChecked();
  await sw.uncheck();
  await expect(branch(page)).toBeHidden();
  await expect(strip(page)).toHaveCount(0);
  await page.getByRole("button", { name: "Done" }).click();
  expect((await calls(page, "git_forget")).map((a) => a.path)).toContain("/work/repo/a.txt");
  const before = (await calls(page, "git_marks")).length;
  await page.locator(".cm-content").click();
  await page.keyboard.type("x");
  await page.waitForTimeout(600);
  expect((await calls(page, "git_marks")).length).toBe(before);
  await page.locator("#open-settings").click();
  await page.getByRole("switch", { name: "Show Git changes" }).check();
  await expect(branch(page)).toBeVisible();
  await expect(strip(page)).toHaveCount(1);
});
