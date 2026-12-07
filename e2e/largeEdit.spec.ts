// End-to-end check of editing in the large-file viewer, in Chromium and WebKit (the engines behind WebView2 and WKWebView).
//
// The real front end is built with Vite and served with the app's real content security policy. Its calls for the large
// file go to the real Rust code: `lf_bridge` (crates/core/examples/lf_bridge.rs) runs the same functions the app's
// `lf_*` commands run (nimble_core::largeedit::registry) over standard input and output; only the thin Tauri wrappers are
// not in the loop. The rest of the backend is a small stand-in. A file is generated for every test (NN_E2E_LARGE_MB MiB,
// 8 by default; set it above 256 to run with a file above the limit), edited through the viewer, saved, and read back from
// disk here.

import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { createWriteStream, existsSync, mkdtempSync, readFileSync, rmSync, appendFileSync, createReadStream, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { extname, join, normalize } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { expect, test as base, type Page } from "@playwright/test";
import { appDist } from "./appBuild";

const root = fileURLToPath(new URL("..", import.meta.url));
const APP_CSP = (JSON.parse(readFileSync(join(root, "src-tauri/tauri.conf.json"), "utf8")) as { app: { security: { csp: string } } }).app.security.csp;
const BRIDGE = process.env.NN_LF_BRIDGE ?? join(root, "target/debug/examples", process.platform === "win32" ? "lf_bridge.exe" : "lf_bridge");
const MB = Number(process.env.NN_E2E_LARGE_MB ?? "8");

/** Line `i` of the generated file. Every 997th line has the word "rare" in it, for a replace that touches few lines. */
const lineOf = (i: number) => `${String(i).padStart(9, "0")} INFO request served by worker ${i % 13}${i % 997 === 5 ? " rare" : ""}`;

async function generate(dir: string): Promise<{ path: string; lines: number }> {
  const path = join(dir, "big.log");
  const out = createWriteStream(path);
  let size = 0;
  let lines = 0;
  const target = MB * 1024 * 1024;
  while (size < target) {
    let chunk = "";
    for (let k = 0; k < 2000; k++) {
      const l = lineOf(lines++) + "\n";
      chunk += l;
      size += l.length;
    }
    if (!out.write(chunk)) await new Promise((r) => out.once("drain", r));
  }
  await new Promise<void>((r) => out.end(r));
  return { path, lines };
}

/** The lines of a file on disk, read in a stream (the file may be bigger than a string can hold). */
async function linesOnDisk(path: string, wanted: number[]): Promise<{ count: number; at: Map<number, string>; endsWithNewline: boolean }> {
  const at = new Map<number, string>();
  const set = new Set(wanted);
  let count = 0;
  const rl = createInterface({ input: createReadStream(path), crlfDelay: Infinity });
  for await (const l of rl) {
    if (set.has(count)) at.set(count, l);
    count++;
  }
  const buf = readFileSync(path).subarray(-1);
  return { count, at, endsWithNewline: buf[0] === 10 };
}

/** Runs in the page before the app: a stand-in for Tauri's IPC. Large-file calls go to the bridge through `nnBridge`. */
function tauriStub({ path, exportDir }: { path: string; exportDir: string }): void {
  type Call = { cmd: string; args: Record<string, unknown> };
  const w = window as unknown as Record<string, unknown> & { __nn: { calls: Call[] }; nnBridge: (cmd: string, args: unknown) => Promise<{ ok?: unknown; err?: unknown }> };
  const calls: Call[] = [];
  w.__nn = { calls };
  let next = 1;
  const tab = { id: "big", path, title: "big.log", encoding: "UTF-8", eol: "LF", language: null, dirty: false, selectionAnchor: 0, selectionHead: 0, scrollTop: 0, scrollLeft: 0, savedMtimeMs: 1, bookmarks: [], buffer: null };
  const handlers: Record<string, (a: Record<string, unknown>) => unknown> = {
    session_load: () => ({ tabs: [tab], active: "big" }),
    take_pending_paths: () => [],
    list_encodings: () => [{ label: "UTF-8", group: "Unicode" }],
    file_mtimes: (a) => (a.paths as string[]).map(() => 1),
    ext_list: () => ({ extensions: [], problems: [] }),
    app_ready: () => false,
    // The save dialog (Export Edits) picks the name it suggests, in the test's folder.
    "plugin:dialog|save": (a) => `${exportDir}/${String((a.options as { defaultPath?: string } | undefined)?.defaultPath ?? "out").split(/[\\/]/).pop()}`,
    "plugin:event|listen": () => next++,
    // An update is on offer; installing it and restarting only record the call.
    "plugin:app|version": () => "0.5.0",
    check_update: () => ({ version: "9.9.9", notes: "" }),
    install_update: () => null,
    restart_app: () => null,
  };
  w.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { windowLabel: "main", label: "main" } },
    invoke: async (cmd: string, args: Record<string, unknown> = {}) => {
      calls.push({ cmd, args: cmd === "buffer_write" ? {} : args });
      if (cmd.startsWith("lf_") || cmd === "file_meta") {
        const r = await w.nnBridge(cmd, args);
        if ("err" in r) throw r.err;
        return r.ok;
      }
      const h = handlers[cmd];
      return h ? h(args) : null;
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

/** The bridge process, one per test, answering requests by sequence number. */
class Bridge {
  private proc: ChildProcessWithoutNullStreams;
  private seq = 0;
  private waiting = new Map<number, (v: unknown) => void>();
  constructor() {
    this.proc = spawn(BRIDGE, [], { stdio: ["pipe", "pipe", "pipe"] });
    createInterface({ input: this.proc.stdout }).on("line", (l) => {
      const m = JSON.parse(l) as { seq: number };
      this.waiting.get(m.seq)?.(m);
      this.waiting.delete(m.seq);
    });
  }
  call(cmd: string, args: unknown): Promise<unknown> {
    const seq = ++this.seq;
    return new Promise((r) => {
      this.waiting.set(seq, r);
      this.proc.stdin.write(JSON.stringify({ seq, cmd, args }) + "\n");
    });
  }
  close(): void {
    this.proc.kill();
  }
}

const TYPES: Record<string, string> = { ".html": "text/html; charset=utf-8", ".js": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml", ".png": "image/png", ".woff2": "font/woff2", ".json": "application/json", ".txt": "text/plain" };

const test = base.extend<{ big: { dir: string; path: string; lines: number } }, { built: { server: Server; url: string } }>({
  built: [
    // eslint-disable-next-line no-empty-pattern
    async ({}, use) => {
      const dir = appDist();
      const server = createServer((req, res) => {
        const p = normalize(decodeURIComponent((req.url ?? "/").split("?")[0])).replace(/^(\.\.[/\\])+/, "");
        const file = join(dir, p === "/" || p === "\\" ? "index.html" : p);
        try {
          const body = readFileSync(file);
          res.writeHead(200, { "Content-Type": TYPES[extname(file)] ?? "application/octet-stream", "Content-Security-Policy": APP_CSP, "Cache-Control": "no-store" }).end(body);
        } catch {
          res.writeHead(404, { "Content-Security-Policy": APP_CSP }).end();
        }
      });
      await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
      await use({ server, url: `http://127.0.0.1:${(server.address() as AddressInfo).port}/` });
      await new Promise<void>((r) => server.close(() => r()));
    },
    { scope: "worker", timeout: 240_000 },
  ],
  big: async ({ page, built }, use) => {
    if (!existsSync(BRIDGE)) {
      // CI builds the bridge first; elsewhere the check is skipped with the reason.
      if (process.env.CI) throw new Error(`the large-file bridge is missing: ${BRIDGE} (cargo build -p nimble-core --example lf_bridge)`);
      test.skip(true, `build the bridge first: cargo build -p nimble-core --example lf_bridge (looked for ${BRIDGE})`);
    }
    const dir = mkdtempSync(join(tmpdir(), "nn-large-"));
    const { path, lines } = await generate(dir);
    const bridge = new Bridge();
    await page.exposeFunction("nnBridge", (cmd: string, args: unknown) => bridge.call(cmd, args));
    await page.addInitScript(tauriStub, { path, exportDir: dir });
    await page.goto(built.url);
    await expect(page.locator(".lv-row").first()).toBeVisible({ timeout: 30_000 });
    // Editing starts once the whole file is indexed.
    await expect(page.locator(".lv-banner")).toContainText("Double-click a line", { timeout: 60_000 });
    await use({ dir, path, lines });
    bridge.close();
    rmSync(dir, { recursive: true, force: true });
  },
});

test.describe.configure({ mode: "serial", timeout: 300_000 });

const mod = async (page: Page) => ((await page.evaluate(() => /Mac|iPhone|iPad/.test(navigator.userAgent))) ? "Meta" : "Control");
const row = (page: Page, n: number) => page.locator(`.lv-row[data-line="${n}"]`);
const rowText = (page: Page, n: number) => row(page, n).locator(".lv-text");

test("edits lines in place, saves, and the file on disk has exactly those edits", async ({ page, big }) => {
  const m = await mod(page);
  await row(page, 2).dblclick();
  const input = page.locator(".lv-input");
  await expect(input).toHaveValue(lineOf(2));
  await input.fill("EDITED LINE");
  await page.keyboard.press("End");
  await page.keyboard.press("Enter"); // splits at the caret: a new empty line below
  await expect(page.locator(".lv-input")).toHaveValue("");
  await page.keyboard.type("inserted line");
  await page.keyboard.press("ArrowDown"); // keeps it, and edits the next line
  await expect(page.locator(".lv-input")).toHaveValue(lineOf(3));
  await page.keyboard.press("Escape");
  await expect(page.locator(".lv-input")).toHaveCount(0);
  await expect(rowText(page, 2)).toHaveText("EDITED LINE");
  await expect(rowText(page, 3)).toHaveText("inserted line");
  await expect(row(page, 3)).toHaveClass(/lv-edited/);
  await expect(page.locator(".tab.dirty")).toHaveCount(1);
  await expect(page.locator(".lv-banner")).toContainText("not saved");

  // Join two lines with Backspace at the start of the second, then delete a line.
  await row(page, 6).dblclick();
  await expect(page.locator(".lv-input")).toHaveValue(lineOf(5));
  await page.keyboard.press("Home");
  await page.keyboard.press("Backspace");
  await expect(page.locator(".lv-input")).toHaveValue(lineOf(4) + lineOf(5));
  await page.keyboard.press("Escape");
  await row(page, 8).dblclick();
  await expect(page.locator(".lv-input")).toHaveValue(lineOf(8));
  await page.keyboard.press(`${m}+Shift+K`);
  // Lines 4 and 5 of the file are one line now: line 8 showed line 8 of the file, and line 9 of the file moved up.
  await expect(rowText(page, 8)).toHaveText(lineOf(9));

  await page.keyboard.press(`${m}+s`);
  await expect(page.locator(".tab.dirty")).toHaveCount(0, { timeout: 120_000 });
  await expect(page.locator(".lv-banner")).toContainText("Double-click a line");

  const want = new Map<number, string>([[0, lineOf(0)], [1, lineOf(1)], [2, "EDITED LINE"], [3, "inserted line"], [4, lineOf(3)], [5, lineOf(4) + lineOf(5)], [6, lineOf(6)], [7, lineOf(7)], [8, lineOf(9)]]);
  const disk = await linesOnDisk(big.path, [...want.keys(), big.lines - 2]);
  for (const [n, text] of want) expect(disk.at.get(n), `line ${n}`).toBe(text);
  // One line in, one joined, one deleted: one fewer line than before; the last line is the file's own.
  expect(disk.count).toBe(big.lines - 1);
  expect(disk.at.get(big.lines - 2)).toBe(lineOf(big.lines - 1));
  expect(disk.endsWithNewline).toBe(true);
  // The view reads the saved file.
  await expect(rowText(page, 3)).toHaveText("inserted line");
  await expect(row(page, 3)).not.toHaveClass(/lv-edited/);
});

test("undo and redo, and Replace All over the whole file in one step", async ({ page, big }) => {
  const m = await mod(page);
  await row(page, 0).dblclick();
  await page.locator(".lv-input").fill("first line changed");
  await page.keyboard.press("Escape"); // Escape drops what was typed
  await expect(rowText(page, 0)).toHaveText(lineOf(0));
  await row(page, 0).dblclick();
  await page.locator(".lv-input").fill("first line changed");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Escape");
  await expect(rowText(page, 0)).toHaveText("first line changed");
  await page.keyboard.press(`${m}+z`);
  await expect(rowText(page, 0)).toHaveText(lineOf(0));
  await expect(page.locator(".tab.dirty")).toHaveCount(0);
  await page.keyboard.press(`${m}+Shift+z`);
  await expect(rowText(page, 0)).toHaveText("first line changed");

  await page.keyboard.press(m === "Meta" ? "Alt+Meta+f" : "Control+h");
  await page.locator(".lv .find input").first().fill("rare");
  await page.locator(".lv .find input").nth(1).fill("RARE");
  await page.locator(".lv-replace-all").click();
  const n = Math.floor((big.lines - 5 - 1) / 997) + 1;
  await expect(page.locator(".toast")).toContainText(`Replaced ${n.toLocaleString("en-US")} matches`, { timeout: 120_000 });
  await expect(rowText(page, 5)).toHaveText(lineOf(5).replace("rare", "RARE"));
  // One undo takes the whole replacement back, the earlier edit stays.
  await page.keyboard.press("Escape");
  await page.keyboard.press(`${m}+z`);
  await expect(rowText(page, 5)).toHaveText(lineOf(5));
  await expect(rowText(page, 0)).toHaveText("first line changed");
  await page.keyboard.press(`${m}+Shift+z`);
  await expect(rowText(page, 5)).toHaveText(lineOf(5).replace("rare", "RARE"));
  await page.keyboard.press(`${m}+s`);
  await expect(page.locator(".tab.dirty")).toHaveCount(0, { timeout: 120_000 });
  const disk = await linesOnDisk(big.path, [0, 5, 1002, 6]);
  expect(disk.at.get(0)).toBe("first line changed");
  expect(disk.at.get(5)).toBe(lineOf(5).replace("rare", "RARE"));
  expect(disk.at.get(1002)).toBe(lineOf(1002).replace("rare", "RARE"));
  expect(disk.at.get(6)).toBe(lineOf(6));
  expect(disk.count).toBe(big.lines);
});

test("a file changed by another program is not overwritten without asking", async ({ page, big }) => {
  const m = await mod(page);
  await row(page, 1).dblclick();
  await page.locator(".lv-input").fill("mine");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Escape");
  await expect(page.locator(".lv-input")).toHaveCount(0);
  appendFileSync(big.path, "written by another program\n");
  await page.keyboard.press(`${m}+s`);
  await expect(page.locator("dialog[open]")).toContainText("changed on disk");
  await page.getByRole("button", { name: "Cancel" }).click();
  // Nothing was written, and the edit is still there.
  let disk = await linesOnDisk(big.path, [1, big.lines]);
  expect(disk.at.get(1)).toBe(lineOf(1));
  expect(disk.at.get(big.lines)).toBe("written by another program");
  await expect(page.locator(".tab.dirty")).toHaveCount(1);

  await page.locator(".lv-viewport").focus();
  await page.keyboard.press(`${m}+s`);
  await page.getByRole("button", { name: "Overwrite" }).click();
  await expect(page.locator(".tab.dirty")).toHaveCount(0, { timeout: 120_000 });
  disk = await linesOnDisk(big.path, [1, big.lines - 1]);
  expect(disk.at.get(1)).toBe("mine");
  // Overwriting saves the version that was edited: the file as it was opened, with the edit.
  expect(disk.count).toBe(big.lines);
  expect(disk.at.get(big.lines - 1)).toBe(lineOf(big.lines - 1));
});

test("a file rewritten in place by another program: the edits cannot be saved into it, but can be exported as a patch", async ({ page, big }) => {
  const m = await mod(page);
  await row(page, 1).dblclick();
  await page.locator(".lv-input").fill("kept as a patch");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Escape");
  await expect(page.locator(".lv-input")).toHaveCount(0);
  // Another program rewrites the file in place (same file, new content of the same length).
  const rewritten = readFileSync(big.path).toString("latin1").replace(/INFO/g, "WARN");
  writeFileSync(big.path, rewritten, "latin1");
  await page.keyboard.press(`${m}+s`);
  await page.getByRole("button", { name: "Overwrite" }).click();
  await expect(page.locator("dialog[open]")).toContainText("changed the file in place");
  await page.locator("dialog[open]").getByRole("button", { name: "Export Edits…" }).click();
  await page.locator("dialog[open]").getByRole("button", { name: "As a Patch (ed Script)" }).click();
  await expect(page.locator(".toast")).toContainText("big.log.ed");
  // Nothing was written into the file, the view says why, and the patch turns the opened version into the edited one.
  expect(readFileSync(big.path).toString("latin1")).toBe(rewritten);
  await expect(page.locator(".lv-banner")).toContainText("changed in place");
  expect(readFileSync(join(big.dir, "big.log.ed"), "utf8")).toBe("2c\nkept as a patch\n.\n");
  expect(readFileSync(join(big.dir, "big.log.ed.base.txt"), "utf8")).toContain(`${big.lines} lines`);
  // The same edits as text, from the button in the banner.
  await page.locator(".lv-export").click();
  await page.locator("dialog[open]").getByRole("button", { name: "As Text" }).click();
  await expect(page.locator(".toast").last()).toContainText("big.log.edits.txt");
  expect(readFileSync(join(big.dir, "big.log.edits.txt"), "utf8")).toContain("Change 1: replace line 2 with 1 line:\n> kept as a patch\n");
  await expect(page.locator(".tab.dirty")).toHaveCount(1);
});

test("installing an update asks about unsaved edits of a large file first", async ({ page, big }) => {
  const m = await mod(page);
  const count = (cmd: string) => page.evaluate((c) => (window as unknown as { __nn: { calls: { cmd: string }[] } }).__nn.calls.filter((x) => x.cmd === c).length, cmd);
  await row(page, 1).dblclick();
  await page.locator(".lv-input").fill("unsaved edit");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Escape");
  await expect(page.locator(".tab.dirty")).toHaveCount(1);

  const offerUpdate = async () => {
    await page.keyboard.press(`${m}+Shift+P`);
    await page.locator(".palette-input").fill("Check for Updates");
    await expect(page.locator(".palette-item").first()).toBeVisible();
    await page.keyboard.press("Enter");
    await page.getByRole("button", { name: "Download and Install" }).click();
  };

  // Cancel: the question is the one of the window close, and nothing is installed.
  await offerUpdate();
  const ask = page.locator("dialog[open]");
  await expect(ask).toContainText("Quit and lose the edits in large files?");
  await ask.getByRole("button", { name: "Cancel" }).click();
  await expect(ask).toHaveCount(0);
  expect(await count("install_update")).toBe(0);
  await expect(page.locator(".tab.dirty")).toHaveCount(1);

  // Save All: the edit reaches the file before the update is installed.
  await offerUpdate();
  await expect(ask).toContainText("Quit and lose the edits in large files?");
  await ask.getByRole("button", { name: "Save All" }).click();
  await expect(page.getByRole("button", { name: "Restart to Update" })).toBeVisible({ timeout: 120_000 });
  expect(await count("install_update")).toBe(1);
  await expect(page.locator(".tab.dirty")).toHaveCount(0);
  const disk = await linesOnDisk(big.path, [1]);
  expect(disk.at.get(1)).toBe("unsaved edit");

  // Nothing is unsaved any more, so the restart goes ahead.
  await page.getByRole("button", { name: "Restart to Update" }).click();
  await expect.poll(() => count("restart_app")).toBe(1);
});
