// End-to-end check of EditorConfig in Chromium and WebKit (the engines behind WebView2 and WKWebView).
//
// The real front end is built with Vite and served with the app's real content security policy. The Tauri backend is
// stood in by a small `invoke` that serves two files and says what an .editorconfig would say about one of them, and
// records every call. It checks that a file takes its indentation and line ending from the config, that the status
// bar says so, that a save writes the text without trailing whitespace and with a final newline (and that the text in
// the editor is the text that was written), and that the switch in the settings turns it all off.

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
  "/work/proj/main.py": "def f():\n    return 1\n",
  "/work/proj/plain.txt": "no config here\n",
};
const CONFIG = {
  indentStyle: "space",
  indentSize: 2,
  eol: "CRLF",
  charset: null,
  trimTrailingWhitespace: true,
  insertFinalNewline: true,
  files: ["/work/proj/.editorconfig"],
  warnings: [],
};
const NOTHING = { indentStyle: null, indentSize: null, eol: null, charset: null, trimTrailingWhitespace: null, insertFinalNewline: null, files: [], warnings: [] };

/** Runs in the page before the app: a stand-in for Tauri's IPC. */
function tauriStub({ files, config, nothing }: { files: Record<string, string>; config: unknown; nothing: unknown }): void {
  type Call = { cmd: string; args: Record<string, unknown> };
  const w = window as unknown as Record<string, unknown> & { __nn: { calls: Call[] } };
  const calls: Call[] = [];
  w.__nn = { calls };
  let next = 1;
  const infoFor = (path: string) => (path === "/work/proj/main.py" ? config : nothing);
  const tab = (id: string, path: string) => ({
    id, path, title: path.split("/").pop(), encoding: "UTF-8", eol: "LF", language: null, dirty: false,
    selectionAnchor: 0, selectionHead: 0, scrollTop: 0, scrollLeft: 0, savedMtimeMs: 1, bookmarks: [], buffer: null,
  });
  const handlers: Record<string, (a: Record<string, unknown>) => unknown> = {
    session_load: () => ({ tabs: [tab("main", "/work/proj/main.py"), tab("plain", "/work/proj/plain.txt")], active: "main" }),
    take_pending_paths: () => [],
    list_encodings: () => [{ label: "UTF-8", group: "Unicode" }],
    file_meta: (a) => ({ size: files[a.path as string]?.length ?? 0, large: false }),
    open_file: (a) => {
      const text = files[a.path as string];
      if (text === undefined) throw "not found";
      // The backend reports the line ending the file has, whatever the config says.
      const info = a.editorconfig ? infoFor(a.path as string) : undefined;
      return { path: a.path, text, encoding: "UTF-8", eol: "LF", lossy: false, mtimeMs: 1, size: text.length, ...(info ? { editorconfig: info } : {}) };
    },
    editorconfig_for: (a) => infoFor(a.path as string),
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
      const dir = mkdtempSync(join(tmpdir(), "nn-ec-e2e-"));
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
    await page.addInitScript(tauriStub, { files: FILES, config: CONFIG, nothing: NOTHING });
    await page.goto(built.url);
    await expect(page.locator(".cm-content")).toContainText("def f()", { timeout: 30_000 });
    await use({ url: built.url });
  },
});

test.describe.configure({ mode: "serial" });

const calls = (page: Page, cmd: string) => page.evaluate((c) => (window as unknown as { __nn: { calls: { cmd: string; args: Record<string, unknown> }[] } }).__nn.calls.filter((x) => x.cmd === c).map((x) => x.args), cmd);
const mod = async (page: Page) => ((await page.evaluate(() => /Mac|iPhone|iPad/.test(navigator.userAgent))) ? "Meta" : "Control");
const pill = (page: Page) => page.locator("#statusbar .status-item.editorconfig");
const convert = (page: Page) => page.locator("#statusbar .status-item.editorconfig-convert");
const status = (page: Page, cls: string) => page.locator(`#statusbar .status-item.${cls}`);

test("a file takes its indentation from the config but keeps its line ending, and the status bar says so", async ({ page, app }) => {
  void app;
  await expect(pill(page)).toBeVisible();
  await expect(pill(page)).toHaveText("EditorConfig");
  await expect(pill(page)).toHaveAttribute("title", /\/work\/proj\/\.editorconfig/);
  await expect(status(page, "indent")).toHaveText("Spaces: 2");
  // The config asks for CRLF, the file has LF: it is left alone and the user is offered the conversion.
  await expect(status(page, "eol")).toHaveText("LF");
  await expect(convert(page)).toBeVisible();
  await expect(convert(page)).toHaveText("Convert to EditorConfig: CRLF");
  // The tab was restored from the session, so there is no message (opening a file shows it; see the workspace tests).
  await expect(page.locator(".toast")).toHaveCount(0);
  // The backend was asked to read the config together with the file.
  expect((await calls(page, "open_file")).map((a) => [a.path, a.editorconfig])).toEqual([["/work/proj/main.py", true]]);
  // A file the config says nothing about has no pill.
  await page.locator('.tab[title="/work/proj/plain.txt"]').click();
  await expect(page.locator(".cm-content")).toContainText("no config here");
  await expect(pill(page)).toBeHidden();
  await expect(convert(page)).toBeHidden();
  await page.locator('.tab[title="/work/proj/main.py"]').click();
  await expect(pill(page)).toBeVisible();
  await expect(convert(page)).toBeVisible();
});

test("the status bar button converts the file, and only then the next save writes the config's line ending", async ({ page, app }) => {
  void app;
  const tab = page.locator('.tab[title="/work/proj/main.py"]');
  await expect(tab).not.toHaveClass(/dirty/);
  await convert(page).click();
  await expect(tab).toHaveClass(/dirty/);
  await expect(status(page, "eol")).toHaveText("CRLF");
  await expect(convert(page)).toBeHidden();
  const m = await mod(page);
  await page.locator(".cm-content").click();
  await page.keyboard.press(`${m}+s`);
  await expect.poll(async () => (await calls(page, "save_file")).length).toBe(1);
  expect((await calls(page, "save_file"))[0].eol).toBe("CRLF");
});

test("a save writes the text without trailing whitespace and with a final newline, and the editor shows the same text", async ({ page, app }) => {
  void app;
  const m = await mod(page);
  await page.locator(".cm-content").click();
  await page.keyboard.press(`${m}+End`);
  await page.keyboard.press("Backspace"); // the last line break
  await page.keyboard.type("   ");
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("End");
  await page.keyboard.type("  \t");
  await page.keyboard.press(`${m}+s`);
  await expect.poll(async () => (await calls(page, "save_file")).length).toBe(1);
  const [save] = await calls(page, "save_file");
  expect(save.path).toBe("/work/proj/main.py");
  expect(save.text).toBe("def f():\n    return 1\n");
  // Not converted: the file had LF, and nobody asked for the conversion.
  expect(save.eol).toBe("LF");
  await expect(page.locator(".cm-line")).toHaveCount(3);
  expect(await page.locator(".cm-content").evaluate((e) => e.textContent)).toBe("def f():    return 1");
});

test("the setting turns EditorConfig off for the open tabs and for saves", async ({ page, app }) => {
  void app;
  await pill(page).click();
  const sw = page.getByRole("switch", { name: "Use EditorConfig" });
  await expect(sw).toBeChecked();
  await sw.uncheck();
  await expect(pill(page)).toBeHidden();
  await page.getByRole("button", { name: "Done" }).click();

  const m = await mod(page);
  await page.locator(".cm-content").click();
  await page.keyboard.press(`${m}+End`);
  await page.keyboard.press("Backspace");
  await page.keyboard.type("  ");
  await page.keyboard.press(`${m}+s`);
  await expect.poll(async () => (await calls(page, "save_file")).length).toBe(1);
  const [save] = await calls(page, "save_file");
  expect(save.text).toBe("def f():\n    return 1  ");
  expect(await calls(page, "editorconfig_for")).toEqual([]);

  // Switched on again, the tab picks the config up without reopening.
  await page.keyboard.press(`${m}+,`);
  await page.getByRole("switch", { name: "Use EditorConfig" }).check();
  await expect(pill(page)).toBeVisible();
});
