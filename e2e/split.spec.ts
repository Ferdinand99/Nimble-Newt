// End-to-end check of two different tabs side by side, in Chromium and WebKit (the engines behind WebView2 and WKWebView).
//
// The real front end is built with Vite and served with the app's real content security policy. The Tauri backend is stood in by a
// small `invoke` that serves three files and keeps the session (tabs, split and unsaved text) in the page's session storage, so a
// reload of the page is a restart of the app. It checks dragging a tab to the right half, the keyboard (focus the other side, move a
// tab, close the split, resize), that the side that has the focus drives the status bar, that one tab on both sides is one text, that
// Save All writes the text of both sides, and that a restart brings back both sides with the text that was not saved.

import { readFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test as base, type Page } from "@playwright/test";
import { appDist } from "./appBuild";

const root = fileURLToPath(new URL("..", import.meta.url));
const APP_CSP = (JSON.parse(readFileSync(join(root, "src-tauri/tauri.conf.json"), "utf8")) as { app: { security: { csp: string } } }).app.security.csp;

/** Runs in the page before the app: a stand-in for Tauri's IPC. The session lives in `sessionStorage`, so it survives a reload. */
function tauriStub(): void {
  type Call = { cmd: string; args: Record<string, unknown> };
  const w = window as unknown as Record<string, unknown> & { __nn: { calls: Call[] } };
  const calls: Call[] = [];
  w.__nn = { calls };
  let next = 1;
  const files: Record<string, string> = { "/work/s/a.txt": "alpha one\nalpha two\n", "/work/s/b.js": "const b = 1;\n", "/work/s/c.txt": "charlie\n" };
  const store = (k: string, v?: string | null): string | null => {
    if (v === null) sessionStorage.removeItem(k);
    else if (v !== undefined) sessionStorage.setItem(k, v);
    return sessionStorage.getItem(k);
  };
  const tab = (id: string, path: string) => ({
    id, path, title: path.split("/").pop(), encoding: "UTF-8", eol: "LF", language: null, dirty: false,
    selectionAnchor: 0, selectionHead: 0, scrollTop: 0, scrollLeft: 0, savedMtimeMs: 1, bookmarks: [], buffer: null as string | null,
  });
  const handlers: Record<string, (a: Record<string, unknown>) => unknown> = {
    session_load: () => {
      const saved = store("nn-session");
      if (!saved) return { tabs: [tab("a", "/work/s/a.txt"), tab("b", "/work/s/b.js"), tab("c", "/work/s/c.txt")], active: "a" };
      const meta = JSON.parse(saved) as { tabs: ReturnType<typeof tab>[]; active: string | null; split?: unknown };
      return { ...meta, tabs: meta.tabs.map((t) => ({ ...t, buffer: store(`nn-buf-${t.id}`) })) };
    },
    session_save: (a) => void store("nn-session", JSON.stringify(a.meta)),
    buffer_write: (a) => void store(`nn-buf-${a.id as string}`, a.text as string),
    buffer_delete: (a) => void store(`nn-buf-${a.id as string}`, null),
    take_pending_paths: () => [],
    list_encodings: () => [{ label: "UTF-8", group: "Unicode" }],
    file_meta: (a) => ({ size: files[a.path as string]?.length ?? 0, large: false }),
    open_file: (a) => {
      const text = files[a.path as string];
      if (text === undefined) throw "not found";
      return { path: a.path, text, encoding: "UTF-8", eol: "LF", lossy: false, mtimeMs: 1, size: text.length };
    },
    editorconfig_for: () => ({ indentStyle: null, indentSize: null, eol: null, charset: null, trimTrailingWhitespace: null, insertFinalNewline: null, files: [], warnings: [] }),
    save_file: (a) => {
      files[a.path as string] = a.text as string;
      return { mtimeMs: 2, lossy: false };
    },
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
      // Built once for all specs (globalSetup.ts).
      const dir = appDist();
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
    },
    { scope: "worker", timeout: 240_000 },
  ],
  app: async ({ page, built }, use) => {
    await page.addInitScript(tauriStub);
    await page.goto(built.url);
    await expect(page.locator("#editor .cm-content")).toContainText("alpha one", { timeout: 30_000 });
    await use({ url: built.url });
  },
});

const calls = (page: Page, cmd: string) => page.evaluate((c) => (window as unknown as { __nn: { calls: { cmd: string; args: Record<string, unknown> }[] } }).__nn.calls.filter((x) => x.cmd === c).map((x) => x.args), cmd);
const mod = async (page: Page) => ((await page.evaluate(() => /Mac|iPhone|iPad/.test(navigator.userAgent))) ? "Meta" : "Control");
const first = (page: Page) => page.locator("#editor .cm-content");
const second = (page: Page) => page.locator(".split-pane .cm-content");
const lang = (page: Page) => page.locator(".statusbar .lang");
const tabOf = (page: Page, name: string) => page.locator(".tab", { hasText: name });

/** Drags a tab down out of the strip and drops it on the right half of the editor area. */
async function dragToRight(page: Page, name: string): Promise<void> {
  const tab = (await tabOf(page, name).boundingBox())!;
  const area = (await page.locator(".editor-col").boundingBox())!;
  await page.mouse.move(tab.x + tab.width / 2, tab.y + tab.height / 2);
  await page.mouse.down();
  await page.mouse.move(tab.x + tab.width / 2, tab.y + tab.height + 40, { steps: 5 });
  await page.mouse.move(area.x + area.width * 0.75, area.y + area.height / 2, { steps: 8 });
  await page.mouse.up();
}

async function runFromPalette(page: Page, query: string): Promise<void> {
  const m = await mod(page);
  await page.keyboard.press(`${m}+Shift+P`);
  const input = page.locator(".palette-input");
  await expect(input).toBeVisible();
  await input.fill(query);
  await expect(page.locator(".palette-item").first()).toBeVisible();
  await page.keyboard.press("Enter");
  await expect(input).toBeHidden();
}

/** Waits for the unsaved text to reach the session store: the page writes it after a short pause. */
const savedSession = (page: Page) =>
  page.evaluate(() => JSON.parse(sessionStorage.getItem("nn-session") ?? "null") as { active: string; split: { orientation: string; first: string; second: string; focus: number } | null } | null);

test.describe.configure({ mode: "serial" });

test("dragging a tab to the right half shows two different tabs, and both can be edited", async ({ page, app }) => {
  void app;
  await dragToRight(page, "b.js");
  await expect(second(page)).toContainText("const b = 1;");
  await expect(first(page)).toContainText("alpha one");
  // The side that got the tab has the focus, so the status bar describes it.
  await expect(lang(page)).toHaveText("JavaScript");
  await expect(page.locator(".split-pane.side-focused")).toHaveCount(1);

  await second(page).click();
  await page.keyboard.press("Control+Home");
  await page.keyboard.press("End");
  await page.keyboard.type(" // right");
  await first(page).locator(".cm-line").first().click();
  await page.keyboard.press("End");
  await page.keyboard.type(" (left)");
  await expect(first(page)).toContainText("alpha one (left)");
  await expect(second(page)).toContainText("const b = 1; // right");
  await expect(lang(page)).toHaveText("Plain Text");
  // Both tabs show a mark for unsaved changes.
  await expect(page.locator(".tab.dirty")).toHaveCount(2);
  // The tab on the other side is marked in the strip.
  await expect(page.locator(".tab.other-side")).toHaveCount(1);
});

test("the drop zones show while a tab is dragged over the editor area, and dropping in the strip changes nothing", async ({ page, app }) => {
  void app;
  const tab = (await tabOf(page, "c.txt").boundingBox())!;
  const area = (await page.locator(".editor-col").boundingBox())!;
  await page.mouse.move(tab.x + tab.width / 2, tab.y + tab.height / 2);
  await page.mouse.down();
  await page.mouse.move(area.x + area.width * 0.25, area.y + 80, { steps: 8 });
  await expect(page.locator(".split-drop-zone.on")).toHaveText("Left side");
  await page.mouse.move(area.x + area.width * 0.75, area.y + 80, { steps: 4 });
  await expect(page.locator(".split-drop-zone.on")).toHaveText("Right side");
  await page.mouse.move(tab.x + tab.width / 2, tab.y + tab.height / 2, { steps: 6 });
  await expect(page.locator(".split-drop-zone.on")).toHaveCount(0);
  await page.mouse.up();
  await expect(page.locator(".split-pane")).toHaveCount(0);
  await expect(page.locator(".split-drop")).toHaveCount(0);
});

test("the keyboard: Move to the Other Side, Focus the Other Side, Close Split View", async ({ page, app }) => {
  void app;
  await first(page).click();
  await runFromPalette(page, "Move to the Other Side");
  // The tab moved to the right; the next tab (b.js) took its place on the left.
  await expect(second(page)).toContainText("alpha one");
  await expect(first(page)).toContainText("const b = 1;");
  await expect(page.locator(".split-pane.side-focused")).toHaveCount(1);
  await expect(lang(page)).toHaveText("Plain Text");
  await expect.poll(() => page.evaluate(() => !!document.activeElement?.closest(".split-pane"))).toBe(true);

  const pressedAt = await page.evaluate(() => performance.now());
  await page.keyboard.press("F6");
  await expect(lang(page)).toHaveText("JavaScript");
  await expect(page.locator("#editor.side-focused")).toHaveCount(1);
  await expect.poll(() => page.evaluate(() => !!document.activeElement?.closest("#editor"))).toBe(true);
  // The app ignores the same command twice within 80 ms (a key that is held down): wait until that time has passed.
  await page.waitForFunction((t) => performance.now() - t > 120, pressedAt);
  await page.keyboard.press("F6");
  await expect(lang(page)).toHaveText("Plain Text");

  await runFromPalette(page, "Close Split View");
  await expect(page.locator(".split-pane")).toHaveCount(0);
  // The tab that had the focus stays; the other one is still open.
  await expect(first(page)).toContainText("alpha one");
  await expect(page.locator(".tab")).toHaveCount(3);
});

test("a click that drifts a little downwards is still a click: the tab is shown and no split opens", async ({ page, app }) => {
  void app;
  const tab = (await tabOf(page, "c.txt").boundingBox())!;
  await page.mouse.move(tab.x + tab.width / 2, tab.y + tab.height / 2);
  await page.mouse.down();
  await page.mouse.move(tab.x + tab.width / 2 + 1, tab.y + tab.height / 2 + 8, { steps: 3 });
  await expect(page.locator(".split-drop-zone")).toHaveCount(0);
  await page.mouse.up();
  await expect(tabOf(page, "c.txt")).toHaveAttribute("aria-selected", "true");
  await expect(first(page)).toContainText("charlie");
  await expect(page.locator(".split-pane")).toHaveCount(0);
});

test("with one tab on both sides, a tab dragged to the right half is shown there", async ({ page, app }) => {
  void app;
  await runFromPalette(page, "Split View: Side by Side");
  await expect(second(page)).toContainText("alpha one");
  await dragToRight(page, "c.txt");
  await expect(second(page)).toContainText("charlie");
  await expect(first(page)).toContainText("alpha one");
  await expect(page.locator(".toast")).toHaveCount(0);
});

test("the divider is reachable by keyboard and moves with the arrow keys", async ({ page, app }) => {
  void app;
  await runFromPalette(page, "Split View: Side by Side");
  const handle = page.locator(".split-handle");
  await expect(handle).toHaveAttribute("role", "separator");
  await handle.focus();
  await expect(handle).toHaveAttribute("aria-valuenow", "50");
  await page.keyboard.press("ArrowRight");
  await expect(handle).toHaveAttribute("aria-valuenow", "55");
  await page.keyboard.press("Home");
  await expect(handle).toHaveAttribute("aria-valuenow", "15");
  await page.keyboard.press("Enter");
  await expect(handle).toHaveAttribute("aria-valuenow", "50");
});

test("one tab on both sides is one text with one undo history", async ({ page, app }) => {
  void app;
  const m = await mod(page);
  await runFromPalette(page, "Split View: Side by Side");
  await expect(second(page)).toContainText("alpha one");
  await second(page).click();
  await page.keyboard.press("Control+Home");
  await page.keyboard.type("R ");
  await expect(first(page)).toContainText("R alpha one");
  await first(page).click();
  await page.keyboard.press("Control+End");
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("End");
  await page.keyboard.type("L");
  await expect(second(page)).toContainText("alpha twoL");
  // Undo from the right side takes back the last change, which was typed on the left.
  await second(page).click();
  await page.keyboard.press(`${m}+z`);
  await expect(first(page)).not.toContainText("alpha twoL");
  await expect(second(page)).not.toContainText("alpha twoL");
  await expect(first(page)).toContainText("R alpha one");
  await expect(page.locator(".tab.dirty")).toHaveCount(1);
});

test("Save All writes the text of both sides", async ({ page, app }) => {
  void app;
  const m = await mod(page);
  await dragToRight(page, "b.js");
  await second(page).click();
  await page.keyboard.press("Control+Home");
  await page.keyboard.press("End");
  await page.keyboard.type(" // r");
  await first(page).locator(".cm-line").first().click();
  await page.keyboard.press("End");
  await page.keyboard.type(" (l)");
  await page.keyboard.press(`${m}+Alt+s`);
  await expect.poll(async () => (await calls(page, "save_file")).length).toBe(2);
  const saved = await calls(page, "save_file");
  expect(saved.map((s) => [s.path, s.text])).toEqual(
    expect.arrayContaining([
      ["/work/s/a.txt", "alpha one (l)\nalpha two\n"],
      ["/work/s/b.js", "const b = 1; // r\n"],
    ]),
  );
  await expect(page.locator(".tab.dirty")).toHaveCount(0);
});

test("a restart brings back both sides, the focus and the text that was not saved", async ({ page, app }) => {
  void app;
  await dragToRight(page, "b.js");
  await second(page).click();
  await page.keyboard.press("Control+Home");
  await page.keyboard.press("End");
  await page.keyboard.type(" // unsaved right");
  await first(page).locator(".cm-line").first().click();
  await page.keyboard.press("End");
  await page.keyboard.type(" unsaved left");
  await second(page).click();
  // The session store has the split and both texts.
  await expect.poll(async () => (await savedSession(page))?.split?.focus).toBe(1);
  await expect.poll(() => page.evaluate(() => sessionStorage.getItem("nn-buf-b"))).toContain("// unsaved right");
  await expect.poll(() => page.evaluate(() => sessionStorage.getItem("nn-buf-a"))).toContain("unsaved left");
  const meta = (await savedSession(page))!;
  expect(meta.split).toMatchObject({ orientation: "right", first: "a", second: "b", focus: 1 });

  await page.reload();
  await expect(second(page)).toContainText("const b = 1; // unsaved right", { timeout: 30_000 });
  await expect(first(page)).toContainText("alpha one unsaved left");
  await expect(page.locator(".tab.dirty")).toHaveCount(2);
  await expect(page.locator(".split-pane.side-focused")).toHaveCount(1);
  await expect(lang(page)).toHaveText("JavaScript");
});

test("a narrow open-tabs replacement preview shows the changed text and its distinct endings", async ({ page, app: _app }) => {
  await page.setViewportSize({ width: 420, height: 760 });
  const prefix = "W".repeat(96);
  const source = `old${"x".repeat(512)}`;
  const original = `${prefix}${source}A\n${prefix}${source}B`;
  const replacement = "W".repeat(1024);
  await first(page).press(`${await mod(page)}+a`);
  await page.keyboard.insertText(original);
  await page.keyboard.press(`${await mod(page)}+Shift+F`);
  const panel = page.locator("#fif");
  await panel.getByRole("combobox", { name: "Search scope" }).selectOption("tabs");
  await panel.getByRole("button", { name: "Toggle replace" }).click();
  await panel.getByRole("button", { name: "Regular expression" }).click();
  await panel.getByRole("textbox", { name: "Find in open tabs" }).fill("oldx+([AB])");
  await panel.getByRole("textbox", { name: "Replace with" }).fill(`${replacement}$1`);
  const removed = panel.locator(".fif-tab-match mark");
  const inserted = panel.locator(".fif-tab-match ins");
  const excerpt = (text: string) => `${text.slice(0, 48)}…${text.slice(-48)}`;
  await expect(removed).toHaveText([excerpt(`${source}A`), excerpt(`${source}B`)]);
  await expect(inserted).toHaveText([excerpt(`${replacement}A`), excerpt(`${replacement}B`)]);
  for (const change of [...await removed.all(), ...await inserted.all()]) {
    await change.scrollIntoViewIfNeeded();
    await expect(change).toBeInViewport();
    const clipped = await change.evaluate((element) => {
      const row = element.parentElement!.getBoundingClientRect();
      const range = document.createRange();
      range.selectNodeContents(element);
      const rectangles = [...range.getClientRects()];
      return rectangles.filter((rect) =>
        rect.left < Math.max(0, row.left) - 1 || rect.right > Math.min(innerWidth, row.right) + 1)
        .map((rect) => ({ left: rect.left, right: rect.right, rowWidth: row.width }));
    });
    expect(clipped).toEqual([]);
  }

  const toggles = panel.getByRole("button", { name: /^Changed · a.txt:/ });
  const details = panel.locator(".fif-preview-detail");
  await expect(details).toHaveCount(0);
  await toggles.nth(0).focus();
  await page.keyboard.press("Enter");
  await expect(toggles.nth(0)).toHaveAttribute("aria-expanded", "true");
  await expect(details.locator("del")).toHaveText(`${source}A`);
  await expect(details.locator("ins")).toHaveText(`${replacement}A`);
  await page.keyboard.press("Tab");
  await expect(details.getByLabel("Removed")).toBeFocused();
  await toggles.nth(1).focus();
  await page.keyboard.press("Space");
  await expect(toggles.nth(0)).toHaveAttribute("aria-expanded", "false");
  await expect(details).toHaveCount(1);
  await expect(details.locator("del")).toHaveText(`${source}B`);
  await expect(details.locator("ins")).toHaveText(`${replacement}B`);
  await page.keyboard.press("Enter");
  await expect(details).toHaveCount(0);

  await panel.getByRole("button", { name: "Replace in 1 tabs" }).click();
  await expect(first(page)).toContainText(`${prefix}${replacement}A`);
  await expect(first(page)).toContainText(`${prefix}${replacement}B`);
  await panel.getByRole("button", { name: "Close" }).click();
  await first(page).press(`${await mod(page)}+z`);
  await expect(first(page).locator(".cm-line")).toHaveText(original.split("\n"));
  expect(await calls(page, "save_file")).toEqual([]);
});

test("open-tabs replacement keeps 1,500 collapsed previews bounded", async ({ page, app: _app }) => {
  await first(page).press(`${await mod(page)}+a`);
  await page.keyboard.insertText("x".repeat(1500));
  await page.keyboard.press(`${await mod(page)}+Shift+F`);
  const panel = page.locator("#fif");
  await panel.getByRole("combobox", { name: "Search scope" }).selectOption("tabs");
  await panel.getByRole("button", { name: "Toggle replace" }).click();
  const replacement = "W".repeat(65536);
  await panel.getByRole("textbox", { name: "Replace with" }).fill(replacement);
  await panel.getByRole("textbox", { name: "Find in open tabs" }).fill("x");
  const changes = panel.locator(".fif-tab-match :is(mark, ins)");
  await expect(changes).toHaveCount(3000);
  const mountedLength = await changes.evaluateAll((elements) =>
    elements.reduce((total, element) => total + (element.textContent?.length ?? 0), 0));
  expect(mountedLength).toBe(1500 * (1 + 97));
  await expect(panel.locator(".fif-preview-detail")).toHaveCount(0);
  await panel.getByRole("button", { name: /^Changed · a.txt:/ }).first().press("Enter");
  const full = panel.locator(".fif-preview-detail ins");
  await expect(full).toHaveCount(1);
  expect(await full.textContent()).toBe(replacement);
});

test("open-tabs replacement distinguishes deletion, hard space and a trailing line break", async ({ page, app: _app }) => {
  await first(page).press(`${await mod(page)}+a`);
  await page.keyboard.insertText("axb");
  await page.keyboard.press(`${await mod(page)}+Shift+F`);
  const panel = page.locator("#fif");
  await panel.getByRole("combobox", { name: "Search scope" }).selectOption("tabs");
  await panel.getByRole("button", { name: "Toggle replace" }).click();
  await panel.getByRole("textbox", { name: "Find in open tabs" }).fill("x");
  const changed = panel.locator(".fif-tab-match ins");
  await expect(changed).toHaveText("(nothing)");
  const replacement = panel.getByRole("textbox", { name: "Replace with" });
  await replacement.fill("\u00a0");
  await expect(changed).toHaveText("⍽");
  await replacement.fill("z\\n");
  await expect(changed).toHaveText("z↵");
  await panel.getByRole("button", { name: "Replace in 1 tabs" }).click();
  await expect(first(page).locator(".cm-line")).toHaveText(["az", "b"]);
  await panel.getByRole("button", { name: "Close" }).click();
  await first(page).press(`${await mod(page)}+z`);
  await expect(first(page).locator(".cm-line")).toHaveText(["axb"]);
  expect(await calls(page, "save_file")).toEqual([]);
});
