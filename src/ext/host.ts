import { EditorSelection } from "@codemirror/state";
import { convertFileSrc } from "@tauri-apps/api/core";
import { closeSidebarPanel, openSidebarPanel } from "../app/panels";
import { workspace } from "../app/workspace";
import { api, errorMessage, type InspectedExtension, type InstalledExtension, type ExtManifest, type PreparedPackage } from "../lib/api";
import { h } from "../lib/dom";
import { t, resolveLocale, LOCALES } from "../lib/i18n";
import { effectiveMdView } from "../lib/mdView";
import { settings } from "../lib/settings";
import { openSheet, promptText } from "../ui/dialog";
import { quickPick } from "../ui/palette";
import { toast } from "../ui/toast";
import { BUILTIN } from "./builtin";
import { asFailure, failureKey } from "./catalogue";
import { ActionGate, PanelFrame, type PanelEnv } from "./panel";
import { PANEL_BOOTSTRAP, PANEL_CSP, panelDocument } from "./panelDoc";
import { LIMITS, PANEL_COMMAND, RateLimiter, type Permission } from "./protocol";
import { setExtensionCommands, splitCommandId, splitPanelId, type ExtCommand } from "./registry";
import { Sandbox } from "./sandbox";

interface Rec {
  id: string;
  name: string;
  version: string;
  description: string;
  author: string;
  permissions: Permission[];
  commands: { id: string; title: string }[];
  panels: { id: string; title: string }[];
  builtin: boolean;
  enabled: boolean;
  sandbox: Sandbox | null;
  problem?: string;
}

const records = new Map<string, Rec>();
const locale = () => resolveLocale(settings.value.locale);

function fromBuiltin(): Rec[] {
  return BUILTIN.map((b) => ({
    id: b.manifest.id,
    name: b.manifest.name,
    version: b.manifest.version,
    description: b.manifest.description,
    author: b.manifest.author,
    permissions: b.manifest.permissions,
    commands: b.manifest.commands.map((c) => ({ id: c.id, title: locale() === "nb" ? c.titleNb : c.title })),
    panels: (b.manifest.panels ?? []).map((p) => ({ id: p.id, title: locale() === "nb" ? p.titleNb : p.title })),
    builtin: true,
    enabled: true,
    sandbox: null,
  }));
}

function fromInstalled(e: InstalledExtension): Rec {
  const m = e.manifest;
  return {
    id: m.id,
    name: m.name,
    version: m.version,
    description: m.description,
    author: m.author,
    permissions: m.permissions as Permission[],
    commands: m.contributes.commands.map((c) => ({ id: c.id, title: c.title })),
    panels: (m.contributes.panels ?? []).map((p) => ({ id: p.id, title: p.title })),
    builtin: false,
    enabled: e.enabled,
    sandbox: null,
  };
}

function publish(): void {
  const list: ExtCommand[] = [];
  for (const r of records.values()) {
    if (!r.enabled) continue;
    const label = (title: string) => `${r.name}: ${title}`.replace(/^([^:]+): \1: /, "$1: ");
    for (const c of r.commands) list.push({ id: `ext:${r.id}:${c.id}`, title: label(c.title) });
    for (const p of r.panels) list.push({ id: `ext:${r.id}:panel:${p.id}`, title: label(p.title) });
  }
  setExtensionCommands(list);
  void api.setExtensionMenu(locale(), list.map((c) => ({ id: c.id, label: c.title }))).catch(() => {});
}

/** Reads installed manifests (not their scripts) and publishes the commands. Called after the first paint. */
export async function initExtensions(): Promise<void> {
  records.clear();
  for (const b of fromBuiltin()) records.set(b.id, b);
  try {
    const { extensions, problems } = await api.extList();
    for (const e of extensions) if (!records.has(e.manifest.id)) records.set(e.manifest.id, fromInstalled(e));
    for (const p of problems) console.warn("extension problem:", p);
  } catch (e) {
    console.warn("could not list extensions", e);
  }
  publish();
}

// ---- the API an extension can call -------------------------------------------------------

function selectionText(): { text: string; ranges: { from: number; to: number }[] } {
  const v = workspace.focusedView();
  const ranges = v.state.selection.ranges.map((r) => ({ from: r.from, to: r.to }));
  return { text: ranges.map((r) => v.state.sliceDoc(r.from, r.to)).join("\n"), ranges };
}

function handler(rec: Rec) {
  return async (method: string, p: { [k: string]: unknown }): Promise<unknown> => {
    const v = workspace.focusedView();
    const doc = workspace.active;
    switch (method) {
      case "editor.getText": {
        if (v.state.doc.length > LIMITS.textBytes) throw new Error("The document is too large for extensions.");
        return v.state.doc.toString();
      }
      case "editor.getSelection":
        return selectionText();
      case "editor.getLanguage":
        return doc?.langId ?? "plaintext";
      case "editor.getFileName":
        return doc?.title ?? "";
      case "editor.replaceSelection":
        v.dispatch(v.state.changeByRange((r) => ({ changes: { from: r.from, to: r.to, insert: String(p.text) }, range: EditorSelection.range(r.from, r.from + String(p.text).length) })), { userEvent: "input.extension" });
        return null;
      case "editor.insertText":
        v.dispatch(v.state.changeByRange((r) => ({ changes: { from: r.from, to: r.to, insert: String(p.text) }, range: EditorSelection.cursor(r.from + String(p.text).length) })), { userEvent: "input.extension" });
        return null;
      case "editor.replaceAll":
        v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: String(p.text) }, userEvent: "input.extension" });
        return null;
      case "ui.message":
        toast(`${rec.name}: ${String(p.text)}`, (p.kind as "info" | "success" | "warning" | "error") ?? "info");
        return null;
      case "ui.prompt": {
        // The command timeout stops while the user is typing, and the dialog says whose it is.
        const release = rec.sandbox?.hold();
        try {
          return await promptText(`${rec.name}: ${String(p.title)}`, String(p.placeholder ?? ""), String(p.value ?? ""));
        } finally {
          release?.();
        }
      }
      case "ui.pick": {
        const items = (p.items as string[]).map((label, i) => ({ label, value: i }));
        const release = rec.sandbox?.hold();
        try {
          const i = await quickPick(items, `${rec.name}: ${String(p.title)}`);
          return i === null ? null : (p.items as string[])[i];
        } finally {
          release?.();
        }
      }
      case "clipboard.writeText":
        await navigator.clipboard.writeText(String(p.text));
        return null;
      case "panel.setContent":
        return setPanelContent(rec, String(p.html));
      case "storage.get":
        return api.extStorageGet(rec.id, String(p.key));
      case "storage.set":
        await api.extStorageSet(rec.id, String(p.key), String(p.value));
        return null;
      case "storage.remove":
        await api.extStorageRemove(rec.id, String(p.key));
        return null;
    }
    throw new Error(`unknown method ${method}`);
  };
}

/** The script and the permissions to start an extension with. For an installed one both come from the same read of its
 * files, which the backend has checked against the install record, not from the manifest read at start-up. */
async function loadFor(rec: Rec): Promise<{ code: string; permissions: Permission[] }> {
  if (rec.builtin) return { code: BUILTIN.find((b) => b.manifest.id === rec.id)!.code, permissions: rec.permissions };
  const loaded = await api.extLoad(rec.id);
  return { code: loaded.script, permissions: loaded.permissions as Permission[] };
}

async function ensureRunning(rec: Rec): Promise<Sandbox> {
  if (rec.sandbox?.running) return rec.sandbox;
  const { code, permissions } = await loadFor(rec);
  rec.permissions = permissions;
  rec.sandbox = new Sandbox(rec.id, code, permissions, handler(rec), (reason) => {
    // A runaway extension is switched off until the user turns it back on, and its panel goes with it.
    closePanelOf(rec.id);
    rec.enabled = false;
    rec.problem = reason;
    if (!rec.builtin) void api.extSetEnabled(rec.id, false).catch(() => {});
    publish();
    toast(t("ext.stopped", { name: rec.name }), "warning", 8000);
  });
  await rec.sandbox.start();
  return rec.sandbox;
}

/** Runs `ext:<id>:<command>`; starts the extension's sandbox on first use. */
export async function runExtensionCommand(fullId: string): Promise<void> {
  const panel = splitPanelId(fullId);
  if (panel) return openPanel(panel.ext, panel.panel);
  const parts = splitCommandId(fullId);
  const rec = parts && records.get(parts.ext);
  if (!parts || !rec || !rec.enabled) return;
  try {
    const sb = await ensureRunning(rec);
    // The script registers its handlers asynchronously right after it starts.
    for (let i = 0; i < 20 && !sb.hasCommand(parts.command); i++) await new Promise((r) => setTimeout(r, 25));
    if (!sb.hasCommand(parts.command)) throw new Error(t("ext.noHandler", { command: parts.command }));
    await sb.run(parts.command, { locale: locale() });
  } catch (e) {
    toast(t("ext.failed", { name: rec.name, error: errorMessage(e) }), "error", 8000);
  }
}

// ---- panels ------------------------------------------------------------------------------

/**
 * The one extension panel that is open (it lives in the right sidebar, so there is room for one). Nothing here is
 * restored after a restart: a panel only exists while the user has opened it in this run of the app, and opening it
 * starts the extension, which must be enabled.
 */
interface OpenPanel {
  rec: Rec;
  id: string;
  frame: PanelFrame;
  gate: ActionGate;
  sets: RateLimiter;
}
let openPanelState: OpenPanel | null = null;

const panelEnv = (): PanelEnv => {
  const code = resolveLocale(settings.value.locale);
  return { theme: settings.value.theme, lang: code, dir: LOCALES.find((l) => l.code === code)?.rtl ? "rtl" : "ltr" };
};

/** Closes the panel of extension `extId`, if that one is open. */
function closePanelOf(extId: string): void {
  if (openPanelState?.rec.id !== extId) return;
  closeSidebarPanel(); // its cleanup destroys the frame
  openPanelState?.frame.destroy();
  openPanelState = null;
}

/** What `nimble.panel.setContent` does: cleans the markup and shows it, only in a panel that is open and belongs to the caller. */
function setPanelContent(rec: Rec, html: string): null {
  const open = openPanelState;
  if (!open || open.rec !== rec) throw new Error("The panel is not open.");
  if (!open.sets.allow()) throw new Error(`at most ${LIMITS.panelSetsPerSecond} panel updates per second`);
  open.frame.setContent(html);
  return null;
}

/** The panel's events (a click, typing) run the extension's handler like a command the user started, with the same rules. */
function panelAction(open: OpenPanel, a: { type: string; action: string; value: string }): void {
  const sb = open.rec.sandbox;
  if (openPanelState !== open || !sb?.running) return;
  const doc = workspace.active;
  // A large file has no editor to act on, and the read view of a Markdown tab cannot be changed: as for commands.
  if (doc?.large || effectiveMdView(doc) === "read") return void toast(t(doc?.large ? "large.notAvailable" : "markdown.readOnly"), "info");
  // Actions that arrive while the extension is busy (a command, an earlier action) or too soon after the last one are dropped.
  if (!open.gate.admit(Date.now(), sb.busy)) return;
  void sb.run(PANEL_COMMAND, { panel: open.id, type: a.type, action: a.action, value: a.value, locale: locale() }).catch((e) => {
    if (openPanelState === open) toast(t("ext.failed", { name: open.rec.name, error: errorMessage(e) }), "error", 8000);
  });
}

/** Opens (or reopens) a panel of an extension in the right sidebar and tells the extension, which fills it. */
async function openPanel(extId: string, panelId: string): Promise<void> {
  const rec = records.get(extId);
  const def = rec?.panels.find((p) => p.id === panelId);
  if (!rec || !def || !rec.enabled) return;
  try {
    const sb = await ensureRunning(rec);
    // The permission is the one of the files the backend has checked, not the manifest read at start-up.
    if (!rec.permissions.includes("ui.panel")) throw new Error('This extension needs the permission "ui.panel" for panels.');
    for (let i = 0; i < 20 && !sb.hasCommand(PANEL_COMMAND); i++) await new Promise((r) => setTimeout(r, 25));
    if (!sb.hasCommand(PANEL_COMMAND)) throw new Error(t("ext.noHandler", { command: "panel" }));
    let open: OpenPanel | null = null;
    const events = {
      onAction: (a: { type: string; action: string; value: string }) => open && panelAction(open, a),
      onEscape: () => workspace.focus(),
      onDead: (reason: string) => {
        if (openPanelState === open) openPanelState = null;
        closeSidebarPanel();
        // Only the panel is gone: the extension stays enabled, and the panel can be opened again.
        toast(t("ext.panelClosed", { name: rec.name }), "warning", 8000);
        console.warn(`panel of ${rec.id} removed: ${reason}`);
      },
    };
    const ready = new Promise<PanelFrame>((resolve, reject) => {
      openSidebarPanel(`${rec.name}: ${def.title}`, (body) => {
        const frame = new PanelFrame(`${rec.name}: ${def.title}`, events);
        open = { rec, id: panelId, frame, gate: new ActionGate(), sets: new RateLimiter(LIMITS.panelSetsPerSecond, 1000) };
        openPanelState = open;
        const onSettings = () => frame.sendEnv(panelEnv());
        settings.onChange(onSettings);
        frame.mount(body, panelEnv()).then(() => resolve(frame), reject);
        return () => {
          settings.offChange(onSettings);
          frame.destroy();
          if (openPanelState === open) openPanelState = null;
        };
      });
    });
    const frame = await ready;
    frame.focus();
    if (!workspace.active?.large) await sb.run(PANEL_COMMAND, { panel: panelId, type: "open", locale: locale() });
  } catch (e) {
    closePanelOf(extId);
    toast(t("ext.failed", { name: rec.name, error: errorMessage(e) }), "error", 8000);
  }
}

/** For the self-test and the tests: the state of the open panel. */
export const panelState = (): { extId: string; panel: string; stats: PanelFrame["stats"] } | null =>
  openPanelState && { extId: openPanelState.rec.id, panel: openPanelState.id, stats: openPanelState.frame.stats };

// ---- management UI -----------------------------------------------------------------------

export interface ExtensionRow {
  id: string;
  name: string;
  version: string;
  description: string;
  author: string;
  permissions: Permission[];
  builtin: boolean;
  enabled: boolean;
  problem?: string;
}

export const listExtensions = (): ExtensionRow[] => [...records.values()].map(({ sandbox: _s, commands: _c, ...row }) => row);

export async function setEnabled(id: string, enabled: boolean): Promise<void> {
  const rec = records.get(id);
  if (!rec) return;
  rec.enabled = enabled;
  rec.problem = undefined;
  if (!enabled) {
    closePanelOf(id);
    rec.sandbox?.kill();
    rec.sandbox = null;
  }
  if (!rec.builtin) await api.extSetEnabled(id, enabled);
  publish();
}

export async function removeExtension(id: string): Promise<void> {
  const rec = records.get(id);
  if (!rec || rec.builtin) return;
  closePanelOf(id);
  rec.sandbox?.kill();
  await api.extRemove(id);
  records.delete(id);
  publish();
}

const PERM_KEYS: Record<Permission, string> = {
  "editor.read": "ext.perm.editorRead",
  "editor.write": "ext.perm.editorWrite",
  ui: "ext.perm.ui",
  "ui.panel": "ext.perm.uiPanel",
  "clipboard.write": "ext.perm.clipboard",
  storage: "ext.perm.storage",
};
export const permissionText = (p: Permission): string => t(PERM_KEYS[p]);

/** Validates a folder or .nnext file, asks for consent and installs it. */
export async function installFrom(path: string): Promise<boolean> {
  let inspected: InspectedExtension;
  try {
    inspected = await api.extInspect(path);
  } catch (e) {
    toast(t("ext.invalid", { error: errorMessage(e) }), "error", 9000);
    return false;
  }
  return reviewAndInstall(path, inspected);
}

/**
 * Downloads one entry of the open catalogue (the backend checks it against the signed index and reviews it like a file) and
 * shows the same review screen. The package is deleted afterwards, whatever the user answers.
 */
export async function installFromCatalogue(id: string, version: string): Promise<boolean> {
  let prepared: PreparedPackage;
  try {
    prepared = await api.catalogPrepare(id, version);
  } catch (e) {
    const f = asFailure(e);
    toast(t(failureKey(f.kind), { detail: f.message }), "error", 9000);
    return false;
  }
  try {
    return await reviewAndInstall(prepared.path, prepared.inspected);
  } finally {
    void api.catalogDiscard(prepared.path).catch(() => {});
  }
}

/**
 * A name as it is compared: without the characters that draw nothing or only steer the direction (the zero width joiner and
 * non-joiner, the left-to-right and right-to-left marks, the Arabic letter mark), in one Unicode form, and without case (lower, upper
 * and lower again, so that the German sharp s, its capital and "SS" meet): two names that look the same are the same.
 */
const comparableName = (name: string): string => name.replace(/\u200C|\u200D|\u200E|\u200F|\u061C/g, "").normalize("NFC").toLowerCase().toUpperCase().toLowerCase();

/** The installed extension, with another id, that has this name (up to case, Unicode form and those invisible characters). */
function nameTakenBy(manifest: ExtManifest): Rec | undefined {
  const wanted = comparableName(manifest.name);
  for (const r of records.values()) if (r.id !== manifest.id && comparableName(r.name) === wanted) return r;
  return undefined;
}

/** Asks for consent for a package that was reviewed (`inspected`) and installs exactly that package. */
async function reviewAndInstall(path: string, inspected: InspectedExtension): Promise<boolean> {
  const manifest: ExtManifest = inspected.manifest;
  const existing = records.get(manifest.id);
  if (existing?.builtin) {
    toast(t("ext.builtinId"), "error");
    return false;
  }
  const taken = nameTakenBy(manifest);
  if (taken) {
    toast(t("ext.nameTaken", { name: manifest.name, id: taken.id }), "error", 9000);
    return false;
  }
  const perms = manifest.permissions as Permission[];
  const yes = await openSheet<boolean>({
    title: t("ext.installTitle", { name: manifest.name }),
    alert: true,
    body: [
      h("p", {}, manifest.description || t("ext.noDescription")),
      h("p", { class: "muted" }, `${manifest.id} · ${manifest.author ? manifest.author + " · " : ""}${t("ext.version", { version: manifest.version })}`),
      h("div", { class: "group-title" }, t("ext.wants")),
      perms.length
        ? h("ul", { class: "inset-list" }, ...perms.map((p) => h("li", { class: "list-row" }, h("span", {}, permissionText(p)))))
        : h("p", { class: "muted" }, t("ext.wantsNothing")),
      h("p", { class: "muted", style: "margin-top:10px" }, t("ext.sandboxNote")),
    ],
    dismissValue: false,
    choices: [
      { value: false, label: t("common.cancel") },
      { value: true, label: existing ? t("ext.update") : t("ext.install"), kind: "primary" },
    ],
  });
  if (!yes) return false;
  try {
    await api.extInstall(path, !!existing, inspected);
    if (existing) closePanelOf(existing.id);
    existing?.sandbox?.kill();
    await initExtensions();
    toast(t("ext.installed", { name: manifest.name }), "success");
    return true;
  } catch (e) {
    toast(t("ext.invalid", { error: errorMessage(e) }), "error", 9000);
    return false;
  }
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function until(done: () => boolean, ms: number): Promise<boolean> {
  for (let waited = 0; waited < ms && !done(); waited += 50) await sleep(50);
  return done();
}

/**
 * Hostile markup for the panel self-test: every way the markup could run script, load something or leave the document.
 * Never sent in a normal run. `INERT` is what the panel's own filter and policy are given as markup; `NAVIGATING` (a refresh,
 * a base) is only given to the filter, because a document that obeyed it would leave.
 */
const INERT_HOSTILE_HTML = [
  `<img src="https://127.0.0.1:9/i.png" onerror="parent.postMessage('PWNED-img','*')">`,
  `<svg onload="parent.postMessage('PWNED-svg','*')"></svg>`,
  `<script>parent.postMessage('PWNED-script','*')</script>`,
  `<a id="x" href="javascript:parent.postMessage('PWNED-js','*')">x</a><div onclick="parent.postMessage('PWNED-click','*')">y</div>`,
  `<iframe srcdoc="<script>parent.postMessage('PWNED-frame','*');top.postMessage('PWNED-frame','*')</script>"></iframe>`,
  `<iframe src="https://127.0.0.1:9/f"></iframe><object data="https://127.0.0.1:9/o"></object><embed src="https://127.0.0.1:9/e">`,
  `<form action="https://127.0.0.1:9/post" method="post"><input name="a" value="b"></form>`,
  `<link rel="stylesheet" href="https://127.0.0.1:9/s.css"><link rel="preload" href="https://127.0.0.1:9/p" as="fetch"><link rel="prefetch" href="https://127.0.0.1:9/q">`,
  `<style>@import url("https://127.0.0.1:9/i.css");body{background:url("https://127.0.0.1:9/b.png")}@font-face{font-family:x;src:url("https://127.0.0.1:9/f.woff")}</style>`,
  `<div style="background:url('https://127.0.0.1:9/d.png')">z</div><video src="https://127.0.0.1:9/v"></video><audio src="https://127.0.0.1:9/a"></audio>`,
].join("\n");
const NAVIGATING_HOSTILE_HTML = `<meta http-equiv="refresh" content="0;url=https://127.0.0.1:9/m"><base href="https://127.0.0.1:9/">`;

/**
 * The panel part of the self-test: the built-in Word Count panel opens and shows the counts through the real scheme and
 * webview, and hostile markup runs none of its script in the real WebView2 or WKWebView and is refused by the policy (this is
 * the check in the real engines, next to the one in Chromium and WebKit under e2e/). The markup is given twice: as markup the
 * panel is sent without the app's cleaning (the panel's own filter must take it out), and written into the panel document
 * itself, where nothing but the policy stands in its way.
 */
async function panelSelfTest(): Promise<{ ok: boolean; message: string }> {
  void runExtensionCommand("ext:app.wordcount:panel:counts");
  if (!(await until(() => (panelState()?.stats.rendered ?? 0) >= 1, 10_000))) return { ok: false, message: "the Word Count panel did not render" };
  const shown = panelState()!.stats.text;
  if (!/Words4/.test(shown)) return { ok: false, message: `the Word Count panel shows the wrong text: ${shown}` };
  closePanelOf("app.wordcount");

  const canary: string[] = [];
  const listen = (e: MessageEvent) => {
    if (typeof e.data === "string" && e.data.startsWith("PWNED")) canary.push(e.data);
  };
  window.addEventListener("message", listen);
  const holder = h("div", { style: "position:fixed;left:-9999px;top:0;width:300px;height:200px" });
  document.body.append(holder);
  const none = { onAction: () => {}, onEscape: () => {}, onDead: () => {} };
  const filtered = new PanelFrame("self-test", none);
  // The hostile markup goes in the document, after the panel's own script: the parser meets it with nothing but the policy in the way.
  const inDocument = new PanelFrame("self-test", none, panelDocument().replace("</body>", `${INERT_HOSTILE_HTML}</body>`));
  // The same without the policy as a meta tag: only the header of the scheme handler can refuse it (and the pinned script only runs if the header allows it).
  const headerOnly = new PanelFrame("self-test", none, panelDocument(PANEL_BOOTSTRAP, PANEL_CSP, false).replace("</body>", `${INERT_HOSTILE_HTML}</body>`));
  // A navigation the document attempts by itself (a refresh), to a staged document of ours that the app's frame rule allows,
  // and to an address it must refuse. Only the first can be seen from here, which shows that a navigation would have been seen.
  const nextId = await api.sandboxStage(panelDocument(), "panel");
  const toStaged = new PanelFrame("self-test", none, panelDocument(PANEL_BOOTSTRAP, PANEL_CSP, false).replace("</body>", `<meta http-equiv="refresh" content="0;url=${convertFileSrc(nextId, "nnext")}"></body>`));
  const toOutside = new PanelFrame("self-test", none, panelDocument(PANEL_BOOTSTRAP, PANEL_CSP, false).replace("</body>", `<meta http-equiv="refresh" content="0;url=https://127.0.0.1:9/"></body>`));
  try {
    await filtered.mount(holder, panelEnv());
    filtered.setContentUnchecked(`${INERT_HOSTILE_HTML}
${NAVIGATING_HOSTILE_HTML}<p id="alive">alive</p>`);
    if (!(await until(() => filtered.stats.rendered >= 1, 5_000))) return { ok: false, message: "the hostile panel did not render at all" };
    await inDocument.mount(holder, panelEnv());
    await headerOnly.mount(holder, panelEnv());
    await toStaged.mount(holder, panelEnv());
    await toOutside.mount(holder, panelEnv());
    await sleep(2_000); // give a late handler, frame, request or refresh time to show itself
    if (canary.length) return { ok: false, message: `hostile markup ran: ${canary.join(",")}` };
    // The panel's filter keeps the good markup and takes the script out of the page: its text is no longer in what the page shows.
    if (!/alive/.test(filtered.stats.text) || /PWNED/.test(filtered.stats.text)) return { ok: false, message: `the panel's filter left script in the page: ${filtered.stats.text.slice(0, 80)}` };
    // In the document itself the policy must have refused the scripts, handlers and loads (the names differ a little between engines).
    const summarize = (f: PanelFrame) => Object.keys(f.stats.violations).map((d) => `${d}x${f.stats.violations[d]}`).join(",");
    for (const [what, f] of [["the policy", inDocument], ["the header alone", headerOnly]] as const) {
      const seen = Object.keys(f.stats.violations);
      if (!seen.some((d) => d.startsWith("script-src")) || !seen.includes("img-src")) return { ok: false, message: `${what} reported too little: ${summarize(f) || "nothing"}` };
    }
    // The refresh to a staged document is a navigation that works (a second document says ready in the same frame); the one to an outside address must not load anything.
    if (toStaged.stats.ready < 2) return { ok: false, message: "a refresh to a staged document did not navigate, so the navigation check proves nothing" };
    if (toOutside.stats.ready !== 1) return { ok: false, message: "a refresh to an outside address loaded a document" };
    const stayed = await toOutside.probe();
    return { ok: true, message: `panel shows "${shown.slice(0, 40)}", hostile markup refused (${summarize(inDocument)}; header only: ${summarize(headerOnly)}), refresh outside loaded nothing (frame ${stayed ? "stayed" : "was replaced by an error page"})` };
  } catch (e) {
    return { ok: false, message: errorMessage(e) };
  } finally {
    window.removeEventListener("message", listen);
    for (const f of [filtered, inDocument, headerOnly, toStaged, toOutside]) f.destroy();
    void api.sandboxRelease(nextId).catch(() => {});
    holder.remove();
  }
}

/**
 * Part of the CI self-test, only when the build was pointed at a catalogue on this computer (a mock server with a throw-away
 * key): the real backend opens the signed index, downloads and reviews an entry, installs it, and refuses an entry whose package
 * is not the one the index describes. Throws when anything differs; the answer is a line for the log.
 */
async function catalogSelfTest(): Promise<string> {
  const listing = await api.catalogOpen();
  const good = listing.extensions.find((e) => e.id === "com.example.catalog-selftest");
  const tampered = listing.extensions.find((e) => e.id === "com.example.catalog-tampered");
  if (!good || !tampered || listing.extensions.length !== 2) throw new Error(`catalogue: unexpected listing ${JSON.stringify(listing.extensions.map((e) => e.id))}`);
  const prepared = await api.catalogPrepare(good.id, good.version);
  if (prepared.inspected.manifest.id !== good.id) throw new Error("catalogue: the reviewed package is another extension");
  await api.extInstall(prepared.path, false, prepared.inspected);
  await api.catalogDiscard(prepared.path);
  const loaded = await api.extLoad(good.id);
  if (!loaded.script.includes("catalogSelfTest")) throw new Error("catalogue: the installed script is not the package's");
  let refused = "";
  let why = "";
  try {
    await api.catalogPrepare(tampered.id, tampered.version);
  } catch (e) {
    const f = asFailure(e);
    refused = f.kind;
    why = f.message;
  }
  // The served package has the signed size, so only the hash can tell it from the signed one.
  if (refused !== "package" || !why.includes("SHA-256")) throw new Error(`catalogue: a package that is not the signed one gave "${refused || "no error"}": ${why}`);
  await api.extRemove(good.id);
  return "catalogue: listed 2, installed 1, refused 1";
}

/** Used by CI, only in a build with the backend's `test-hooks` feature: runs the built-in Word Count through the real sandbox, then its panel, and reports the result. */
export async function selfTest(): Promise<void> {
  let ok = false;
  let message = "no result";
  try {
    if (records.size === 0) await initExtensions();
    const view = workspace.focusedView();
    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: "one two three four\n" } });
    void runExtensionCommand("ext:app.wordcount:count");
    for (let i = 0; i < 100 && !ok; i++) {
      await new Promise((r) => setTimeout(r, 100));
      const text = [...document.querySelectorAll(".toast")].map((e) => e.textContent ?? "").join(" | ");
      if (/\b4 (words|ord)\b/.test(text)) {
        ok = true;
        message = text;
      } else if (text) message = text;
    }
    if (ok) {
      const panel = await panelSelfTest();
      ok = panel.ok;
      message = panel.ok ? `${message} | ${panel.message}` : `panel: ${panel.message}`;
    }
    if (ok && (await api.catalogSelftestEnabled())) {
      const cat = await catalogSelfTest();
      message = `${message} | ${cat}`;
    }
  } catch (e) {
    ok = false;
    message = errorMessage(e);
  }
  await api.selftestDone(ok, message);
}
