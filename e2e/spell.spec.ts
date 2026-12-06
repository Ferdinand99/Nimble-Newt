// End-to-end check of spell checking, in Chromium and WebKit (the engines behind WebView2 and WKWebView).
//
// The real front end is built with Vite and served with the app's real content security policy. The Tauri backend is
// stood in by a small `invoke` with a tiny word list (the real checker and its dictionaries are tested in Rust), and
// records every call. It checks that misspelled words in Markdown get a wavy underline that is really drawn, that code
// in the Markdown is left alone, that the menu on a word offers corrections and "Add to dictionary", that code files are
// not checked until the setting says so, that the language in the status bar can be changed, and that the setting
// turns it all off.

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
  "/work/notes.md": "A teh test with recieve in it, and `inline teh` code.\n\n```\nteh in a block\n```\n\nThe end.\n",
  "/work/code.js": "// a teh comment\nconst x = 1;\n",
};

/** Runs in the page before the app: a stand-in for Tauri's IPC. */
function tauriStub({ files }: { files: Record<string, string> }): void {
  type Call = { cmd: string; args: Record<string, unknown> };
  const w = window as unknown as Record<string, unknown> & { __nn: { calls: Call[] } };
  const calls: Call[] = [];
  w.__nn = { calls };
  let next = 1;
  /** The words this stand-in says are misspelled; adding a word to the dictionary takes it off. */
  const bad = new Set(["teh", "recieve"]);
  const tab = (id: string, path: string) => ({
    id, path, title: path.split("/").pop(), encoding: "UTF-8", eol: "LF", language: null, dirty: false,
    selectionAnchor: 0, selectionHead: 0, scrollTop: 0, scrollLeft: 0, savedMtimeMs: 1, bookmarks: [], buffer: null,
  });
  const settingsDoc: Record<string, unknown> = {};
  const handlers: Record<string, (a: Record<string, unknown>) => unknown> = {
    session_load: () => ({ tabs: [tab("md", "/work/notes.md"), tab("js", "/work/code.js")], active: "md" }),
    take_pending_paths: () => [],
    list_encodings: () => [{ label: "UTF-8", group: "Unicode" }],
    file_meta: (a) => ({ size: files[a.path as string]?.length ?? 0, large: false }),
    open_file: (a) => {
      const text = files[a.path as string];
      if (text === undefined) throw "not found";
      return { path: a.path, text, encoding: "UTF-8", eol: "LF", lossy: false, mtimeMs: 1, size: text.length };
    },
    editorconfig_for: () => ({ indentStyle: null, indentSize: null, eol: null, charset: null, trimTrailingWhitespace: null, insertFinalNewline: null, files: [], warnings: [] }),
    git_refresh: () => ({ state: "noRepo", branch: null, detached: false, unborn: false }),
    doc_read: (a) => (a.name === "settings" && Object.keys(settingsDoc).length ? JSON.stringify(settingsDoc) : null),
    doc_write: (a) => {
      if (a.name === "settings") Object.assign(settingsDoc, JSON.parse(a.json as string));
      return null;
    },
    spell_languages: () => [{ id: "en-US", name: "English (US)" }, { id: "nb", name: "Norsk bokmål" }],
    spell_check: (a) => {
      const text = a.text as string;
      const misses = [...text.matchAll(/[A-Za-z]+/g)].filter((m) => bad.has(m[0])).map((m) => ({ start: m.index!, end: m.index! + m[0].length }));
      return { misses, truncated: false };
    },
    spell_suggest: (a) => ({ teh: ["the", "tech"], recieve: ["receive"] })[a.word as string] ?? [],
    spell_add: (a) => {
      bad.delete(a.word as string);
      return true;
    },
    spell_ignore: () => null,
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
      const dir = mkdtempSync(join(tmpdir(), "nn-spell-e2e-"));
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
    await page.addInitScript(tauriStub, { files: FILES });
    await page.goto(built.url);
    await expect(page.locator(".cm-content")).toContainText("A teh test", { timeout: 30_000 });
    await use({ url: built.url });
  },
});

test.describe.configure({ mode: "serial" });

const calls = (page: Page, cmd: string) => page.evaluate((c) => (window as unknown as { __nn: { calls: { cmd: string; args: Record<string, unknown> }[] } }).__nn.calls.filter((x) => x.cmd === c).map((x) => x.args), cmd);
const underlined = (page: Page) => page.locator(".cm-content .cm-misspelled");
const words = (page: Page) => underlined(page).allTextContents();
const status = (page: Page) => page.locator("#statusbar .status-item.spell");

test("misspelled words in Markdown get a wavy underline that is drawn, and code in the Markdown does not", async ({ page, app }) => {
  void app;
  await expect(underlined(page)).toHaveCount(2);
  expect(await words(page)).toEqual(["teh", "recieve"]);
  const style = await underlined(page).first().evaluate((el) => {
    const s = getComputedStyle(el);
    return { line: s.textDecorationLine, kind: s.textDecorationStyle };
  });
  expect(style).toEqual({ line: "underline", kind: "wavy" });
  const box = await underlined(page).first().boundingBox();
  expect(box && box.width > 8 && box.height > 8).toBe(true);
  // The inline code and the code block have a "teh" too: the text that was sent has them blanked out.
  const sent = (await calls(page, "spell_check"))[0] as { lang: string; text: string };
  expect(sent.lang).toBe("en-US");
  expect(sent.text.match(/teh/g)).toHaveLength(1);
  expect(sent.text).toContain("The end.");
  await expect(status(page)).toHaveText("English (US)");
});

test("the menu on a misspelled word offers corrections, and choosing one replaces the word", async ({ page, app }) => {
  void app;
  await underlined(page).filter({ hasText: "recieve" }).click({ button: "right" });
  const items = page.locator(".menu .menu-item");
  await expect(items.first()).toHaveText("receive");
  await expect(items.filter({ hasText: "Add to dictionary" })).toHaveCount(1);
  await items.first().click();
  await expect(page.locator(".cm-content")).toContainText("with receive in it");
  await expect(underlined(page)).toHaveCount(1);
  expect(await words(page)).toEqual(["teh"]);
});

test("Add to dictionary sends the word to the backend and the underline goes", async ({ page, app }) => {
  void app;
  await underlined(page).filter({ hasText: "teh" }).click({ button: "right" });
  await page.locator(".menu .menu-item").filter({ hasText: "Add to dictionary" }).click();
  await expect(underlined(page)).toHaveCount(1);
  expect(await words(page)).toEqual(["recieve"]);
  expect(await calls(page, "spell_add")).toEqual([{ lang: "en-US", word: "teh" }]);
});

test("typing a misspelled word underlines it after a pause, not on every key", async ({ page, app }) => {
  void app;
  await page.locator(".cm-content").click();
  await page.keyboard.press("Control+End");
  const before = (await calls(page, "spell_check")).length;
  await page.keyboard.type("recieve and ", { delay: 20 });
  await expect(underlined(page).filter({ hasText: "recieve" })).toHaveCount(2);
  expect((await calls(page, "spell_check")).length - before).toBeLessThan(6);
});

test("a code file is not checked until the setting for code is on, and then only its comments", async ({ page, app }) => {
  void app;
  await page.locator('.tab[title="/work/code.js"]').click();
  await expect(page.locator(".cm-content")).toContainText("a teh comment");
  await page.waitForTimeout(700);
  await expect(underlined(page)).toHaveCount(0);
  await expect(status(page)).toBeHidden();
  const asked = (await calls(page, "spell_check")).length;
  await page.locator("#open-settings").click();
  await page.getByRole("switch", { name: "Also check code" }).check();
  await page.getByRole("button", { name: "Done" }).click();
  await expect(underlined(page)).toHaveCount(1);
  expect(await words(page)).toEqual(["teh"]);
  expect((await calls(page, "spell_check")).length).toBeGreaterThan(asked);
  // The code itself was blanked out of the text that was sent.
  const sent = (await calls(page, "spell_check")).at(-1) as { text: string };
  expect(sent.text).not.toContain("const");
  await expect(status(page)).toHaveText("English (US)");
});

test("the language of a tab is picked in the status bar", async ({ page, app }) => {
  void app;
  await status(page).click();
  const entries = page.locator(".menu .menu-item");
  await expect(entries.first()).toHaveText("English (US)");
  await expect(entries.nth(1)).toHaveText("Norsk bokmål");
  await entries.nth(1).click();
  await expect(status(page)).toHaveText("Norsk bokmål");
  await expect.poll(async () => (await calls(page, "spell_check")).at(-1)?.lang).toBe("nb");
  // Off for this tab removes the underlines.
  await status(page).click();
  await page.locator(".menu .menu-item").filter({ hasText: "Off for this tab" }).click();
  await expect(underlined(page)).toHaveCount(0);
  await expect(status(page)).toHaveText("Spelling off");
});

test("the setting turns spell checking off, and back on", async ({ page, app }) => {
  void app;
  await expect(underlined(page).first()).toBeVisible();
  await page.locator("#open-settings").click();
  const sw = page.getByRole("switch", { name: "Check spelling" });
  await expect(sw).toBeChecked();
  await sw.uncheck();
  await expect(underlined(page)).toHaveCount(0);
  await expect(status(page)).toBeHidden();
  await sw.check();
  await expect(underlined(page).first()).toBeVisible();
});

test.describe("an interface language without a dictionary", () => {
  test.use({ locale: "de-DE" });

  test("nothing is checked until a dictionary is picked in the status bar", async ({ page, app }) => {
    void app;
    await expect(status(page)).toHaveText("Spelling off");
    await expect(status(page)).toHaveAttribute("title", /no dictionary for the interface language/);
    await page.waitForTimeout(700);
    await expect(underlined(page)).toHaveCount(0);
    expect(await calls(page, "spell_check")).toEqual([]);
    await status(page).click();
    await page.locator(".menu .menu-item").filter({ hasText: "English (US)" }).click();
    await expect(underlined(page)).toHaveCount(2);
    await expect(status(page)).toHaveText("English (US)");
  });
});
