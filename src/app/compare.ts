import { getChunks, goToNextChunk, goToPreviousChunk, MergeView } from "@codemirror/merge";
import { EditorState, type Extension } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { editorExtensions } from "../editor/setup";
import { api, errorMessage, type Comparison, type DiffOptions, type FileStatus, type Hunk } from "../lib/api";
import { debounce, h, icon } from "../lib/dom";
import { t } from "../lib/i18n";
import { basename, type Indent } from "../lib/logic";
import { settings } from "../lib/settings";
import { quickPick } from "../ui/palette";
import { toast } from "../ui/toast";
import { workspace, type Doc } from "./workspace";
import "../styles/compare.css";

/** Above this many characters on either side the comparison runs in Rust and is shown as a hunk list. */
const LARGE_CHARS = 2_000_000;

interface Session {
  root: HTMLElement;
  destroy(): void;
  /** Applies pane edits to the tabs, then tears the view down. */
  close(): void;
  next?(): void;
  prev?(): void;
}
let current: Session | null = null;

export const isComparing = (): boolean => current !== null;
export function closeCompare(): void {
  current?.close();
}
export const nextDifference = (): void => current?.next?.();
export const previousDifference = (): void => current?.prev?.();

workspace.on((kind) => {
  if (kind === "active" && current) closeCompare();
});

function mount(titleText: string): { root: HTMLElement; bar: HTMLElement; body: HTMLElement; stats: HTMLElement } {
  const editorHost = document.getElementById("editor")!;
  const col = editorHost.parentElement!;
  const stats = h("span", { class: "compare-stats", "aria-live": "polite" });
  const bar = h("div", { class: "compare-bar" }, h("span", { class: "compare-title", title: titleText }, titleText), stats);
  const body = h("div", { class: "compare-body" });
  const root = h("section", { class: "compare", "aria-label": t("compare.title") }, bar, body);
  col.append(root);
  editorHost.style.visibility = "hidden";
  return { root, bar, body, stats };
}

function unmount(root: HTMLElement): void {
  root.remove();
  document.getElementById("editor")!.style.visibility = "";
  workspace.focus();
}

const button = (label: string, ic: string, onClick: () => void): HTMLButtonElement =>
  h("button", { class: "btn btn-sm", type: "button", onclick: onClick }, icon(ic), h("span", {}, label));

/** One side of a side-by-side comparison. Without `onEdit` the side is read-only. */
interface Pane {
  text: string;
  language: Extension;
  indent: Indent;
  /** Called, debounced, with the pane's text after it was edited. */
  onEdit?: (text: string) => void;
}

interface SideBySide {
  title: string;
  a: Pane;
  b: Pane;
  /** No diff markers, no apply buttons: two tabs next to each other. */
  plain?: boolean;
  /** Things the user must know about the comparison, shown above it. */
  notices?: string[];
  /** Apply buttons move changes only from the left side to the right one (the left side is not a tab). */
  oneWay?: boolean;
  /** No apply buttons at all (the left side cannot be trusted). */
  noApply?: boolean;
}

const READ_ONLY: Extension = [EditorState.readOnly.of(true), EditorView.editable.of(false)];

function sideBySide(spec: SideBySide): void {
  // One comparison at a time: a second one started while the first is still being set up replaces it, never piles up.
  closeCompare();
  const opts = { plain: spec.plain };
  const m = mount(spec.title);
  m.root.classList.toggle("plain", !!opts.plain);
  if (spec.notices?.length) m.root.insertBefore(noticeBox(spec.notices), m.body);
  let direction: "a-to-b" | "b-to-a" = "a-to-b";

  const syncA = debounce(() => spec.a.onEdit?.(view.a.state.doc.toString()), 250);
  const syncB = debounce(() => spec.b.onEdit?.(view.b.state.doc.toString()), 250);
  const refreshStats = debounce(() => {
    const n = getChunks(view.b.state)?.chunks.length ?? 0;
    m.stats.textContent = n === 0 ? t("compare.identical") : t("compare.differences", { n });
  }, 120);
  const listen = (sync: () => void) =>
    EditorView.updateListener.of((u) => {
      if (u.docChanged) {
        sync();
        refreshStats();
      }
    });
  const pane = (p: Pane, sync: () => void) => ({ doc: p.text, extensions: [editorExtensions(workspace.viewOptions(p.indent), p.language), p.onEdit ? listen(sync) : READ_ONLY] });

  const view = new MergeView({
    a: pane(spec.a, syncA),
    b: pane(spec.b, syncB),
    parent: m.body,
    revertControls: opts.plain || spec.noApply ? undefined : direction,
    highlightChanges: !opts.plain,
    gutter: !opts.plain,
    collapseUnchanged: opts.plain ? undefined : { margin: 3, minSize: 6 },
    diffConfig: { scanLimit: 500, timeout: 1500 },
  });

  const dirBtn = button(t("compare.moveRight"), "arrow-down", () => {
    direction = direction === "a-to-b" ? "b-to-a" : "a-to-b";
    view.reconfigure({ revertControls: direction });
    dirBtn.lastElementChild!.textContent = direction === "a-to-b" ? t("compare.moveRight") : t("compare.moveLeft");
  });
  const next = () => {
    goToNextChunk({ state: view.b.state, dispatch: (tr) => view.b.dispatch(tr) });
    view.b.focus();
  };
  const prev = () => {
    goToPreviousChunk({ state: view.b.state, dispatch: (tr) => view.b.dispatch(tr) });
    view.b.focus();
  };
  m.bar.append(
    ...(opts.plain ? [] : [button(t("compare.previous"), "arrow-up", prev), button(t("compare.next"), "arrow-down", next), ...(spec.oneWay || spec.noApply ? [] : [dirBtn])]),
    h("button", { class: "btn btn-sm btn-primary", type: "button", onclick: closeCompare }, t(opts.plain ? "split.closeTabs" : "compare.close")),
  );
  if (opts.plain) m.stats.textContent = "";
  else refreshStats();

  const destroy = () => {
    syncA.flush();
    syncB.flush();
    view.destroy();
    unmount(m.root);
    current = null;
  };
  current = { root: m.root, destroy, close: destroy, next, prev };
}

/** Compares two open tabs side by side. Edits in either pane go straight into the tab. */
export async function compareTabs(a: Doc, b: Doc, opts: { plain?: boolean } = {}): Promise<void> {
  closeCompare();
  if (!(await workspace.ensureLoaded(a)) || !(await workspace.ensureLoaded(b))) return;
  const ta = workspace.textOf(a);
  const tb = workspace.textOf(b);
  if (!opts.plain && (ta.length > LARGE_CHARS || tb.length > LARGE_CHARS)) return compareLarge(a.title, b.title, ta, tb, a, b);

  const [la, lb] = await Promise.all([workspace.languageExtensionFor(a), workspace.languageExtensionFor(b)]);
  sideBySide({
    title: `${a.title}  ↔  ${b.title}`,
    plain: opts.plain,
    a: { text: ta, language: la, indent: a.indent, onEdit: (text) => workspace.applyText(a, text) },
    b: { text: tb, language: lb, indent: b.indent, onEdit: (text) => workspace.applyText(b, text) },
  });
}

// ---- large comparisons ---------------------------------------------------------------

interface HunkSource {
  title: string;
  /** Things the user must know about the comparison, shown above it. */
  notices?: string[];
  /** Names of the two sides; "First" and "Second" when missing. */
  sides?: [string, string];
  comparison: Comparison;
  preview(side: "a" | "b", start: number, len: number): Promise<string[]>;
  /** `line` is the 1-based first line of the block on `side`; `hunk` has both positions. */
  jump?(side: "a" | "b", line: number, hunk: Hunk): void | Promise<void>;
}

const noticeBox = (texts: string[]): HTMLElement =>
  h("div", { class: "compare-notice", role: "status" }, icon("alert"), h("div", { class: "compare-notice-text" }, ...texts.map((x) => h("p", {}, x))));

function showHunks(src: HunkSource): void {
  closeCompare();
  const m = mount(src.title);
  if (src.notices?.length) m.root.insertBefore(noticeBox(src.notices), m.body);
  const [nameA, nameB] = src.sides ?? [t("compare.sideA"), t("compare.sideB")];
  const c = src.comparison;
  m.stats.textContent = c.identical ? t("compare.identical") : t("compare.largeSummary", { hunks: c.hunks.length, added: c.addedLines, removed: c.removedLines }) + (c.timedOut ? ` ${t("compare.timedOut")}` : "");
  m.bar.append(h("button", { class: "btn btn-sm btn-primary", type: "button", onclick: closeCompare }, t("compare.close")));

  const list = h("ul", { class: "hunk-list", role: "listbox", "aria-label": t("compare.hunks") });
  const titleA = h("div", { class: "hunk-side-title" });
  const titleB = h("div", { class: "hunk-side-title" });
  const sideA = h("pre", { class: "hunk-side" }, titleA);
  const sideB = h("pre", { class: "hunk-side" }, titleB);
  m.body.append(h("div", { class: "hunks" }, list, h("div", { class: "hunk-preview" }, sideA, sideB)));

  const KIND = { added: t("compare.added"), removed: t("compare.removed"), changed: t("compare.changed") };
  let selected: HTMLElement | null = null;
  const choose = async (hunk: Hunk, li: HTMLElement) => {
    selected?.removeAttribute("aria-current");
    li.setAttribute("aria-current", "true");
    selected = li;
    titleA.textContent = `${nameA} · ${t("compare.lines", { from: hunk.aStart + 1, to: hunk.aStart + hunk.aLen })}`;
    titleB.textContent = `${nameB} · ${t("compare.lines", { from: hunk.bStart + 1, to: hunk.bStart + hunk.bLen })}`;
    const [a, b] = await Promise.all([src.preview("a", hunk.aStart, Math.min(hunk.aLen, 200)), src.preview("b", hunk.bStart, Math.min(hunk.bLen, 200))]);
    sideA.replaceChildren(titleA, a.join("\n") || t("compare.nothing"));
    sideB.replaceChildren(titleB, b.join("\n") || t("compare.nothing"));
  };
  const MAX_ROWS = 3000;
  c.hunks.slice(0, MAX_ROWS).forEach((hk, i) => {
    const btn = h("button", { class: "hunk-item", type: "button", role: "option" },
      h("span", { class: `hunk-kind ${hk.kind}` }, KIND[hk.kind]), " ", h("span", { class: "muted" }, `A ${hk.aStart + 1} · B ${hk.bStart + 1}`));
    const li = h("li", {}, btn);
    btn.addEventListener("click", () => void choose(hk, btn));
    btn.addEventListener("dblclick", () => void src.jump?.(hk.kind === "added" ? "b" : "a", (hk.kind === "added" ? hk.bStart : hk.aStart) + 1, hk));
    list.append(li);
    if (i === 0) void choose(hk, btn);
  });
  if (c.hunks.length > MAX_ROWS) list.append(h("li", { class: "muted", style: "padding:8px 10px" }, t("compare.moreHidden", { n: c.hunks.length - MAX_ROWS })));
  current = { root: m.root, destroy: () => unmount(m.root), close: () => { unmount(m.root); current = null; } };
}

/** A comparison done in Rust: the diff runs there and the result is a list of changed blocks. `extra` overrides what is shown. */
async function compareLarge(titleA: string, titleB: string, ta: string, tb: string, a?: Doc, b?: Doc, extra: Partial<HunkSource> = {}): Promise<void> {
  toast(t("compare.largeStart"), "info");
  try {
    const options: DiffOptions = { whitespace: "exact", ignoreCase: false, timeoutMs: 20000 };
    const comparison = await api.compareText(ta, tb, options);
    const la = ta.split("\n");
    const lb = tb.split("\n");
    showHunks({
      title: `${titleA}  ↔  ${titleB}  (${t("compare.largeMode")})`,
      comparison,
      preview: async (side, start, len) => (side === "a" ? la : lb).slice(start, start + len),
      jump: async (side, line) => {
        const d = side === "a" ? a : b;
        closeCompare();
        if (d) {
          await workspace.activate(d.id);
          workspace.goTo(line, 0);
        }
      },
      ...extra,
    });
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

/**
 * Whether saving the text in `tab` gives the bytes that are on disk, as far as the encoding goes. Plain ASCII is the same
 * bytes in UTF-8 and ISO-8859-1, so a tab that was set from one to the other (a config may do it for such a file) is no
 * difference worth a notice.
 */
function writesSameBytes(disk: string, tab: string, text: string): boolean {
  if (disk === tab) return true;
  const same = new Set(["UTF-8", "ISO-8859-1"]);
  if (!same.has(disk) || !same.has(tab)) return false;
  for (let i = 0; i < text.length; i++) if (text.charCodeAt(i) > 127) return false;
  return true;
}

interface SavedVersion {
  text: string;
  notices: string[];
  /** The file could not be read cleanly with the encoding it was opened with: the text has damaged characters. */
  lossy: boolean;
}

/**
 * What is on disk for a tab, with notices for everything that makes it differ from what the tab started from: the file
 * changed or is gone, a line ending or encoding that the tab would write differently. `null` when it could not be read
 * (the user has been told why).
 *
 * The file is read with the encoding it had when the tab last read or wrote it (`diskEncoding`: detected when the file
 * was opened, or the one chosen with "Reopen with"), not with the tab's own encoding, which "Convert to" may have
 * changed since.
 */
async function savedVersion(doc: Doc): Promise<SavedVersion | null> {
  const path = doc.path!;
  const status = await api.fileStatus(path).catch((e): FileStatus => ({ kind: "error", message: errorMessage(e) }));
  if (status.kind === "missing") {
    // The best "saved version" left is the text from when the tab last read or wrote the file.
    return { text: doc.savedDoc ? doc.savedDoc.toString() : "", notices: [t("compare.deleted")], lossy: false };
  }
  if (status.kind === "error") {
    toast(t("compare.readFailed", { name: doc.title, error: status.message }), "error");
    return null;
  }
  let f;
  try {
    f = await api.openFileAs(path, doc.diskEncoding, settings.value.defaultEol);
  } catch (e) {
    toast(t("compare.readFailed", { name: doc.title, error: errorMessage(e) }), "error");
    return null;
  }
  const notices: string[] = [];
  if (doc.savedMtime !== null && f.mtimeMs !== doc.savedMtime) notices.push(t("compare.changedOnDisk"));
  if (f.lossy) notices.push(t("compare.lossy", { encoding: doc.diskEncoding }));
  if (/[\r\n]/.test(f.text) && f.eol !== doc.eol) notices.push(t("compare.eolDiffers", { disk: f.eol, tab: doc.eol }));
  if (!writesSameBytes(doc.diskEncoding, doc.encoding, f.text)) notices.push(t("compare.encodingDiffers", { disk: doc.diskEncoding, tab: doc.encoding }));
  return { text: f.text.replace(/\r\n?/g, "\n"), notices, lossy: f.lossy };
}

/** Bumped by every run of {@link compareWithSaved}, so that a run that was overtaken by a newer one stops. */
let savedRun = 0;

/**
 * Compares the active tab with the file on disk: the file on the left (read only), the tab on the right. The apply
 * buttons copy a change from the file into the tab, so nothing is written to disk until the tab is saved. Running it
 * again while a run is still reading replaces that run, and the comparison on screen is always the one `closeCompare`
 * closes.
 */
export async function compareWithSaved(): Promise<void> {
  const doc = workspace.active;
  if (!doc) return;
  if (!doc.path) return void toast(t("compare.needsFile"), "info");
  if (doc.large) return void toast(t("large.notAvailable"), "info");
  const run = ++savedRun;
  const stale = () => run !== savedRun || workspace.active !== doc;
  closeCompare();
  if (!(await workspace.ensureLoaded(doc)) || stale()) return;
  const saved = await savedVersion(doc);
  if (!saved || stale()) return;
  const buffer = workspace.textOf(doc);
  const title = `${doc.title}  ·  ${t("compare.onDisk")}  ↔  ${t("compare.inEditor")}`;
  if (saved.text.length > LARGE_CHARS || buffer.length > LARGE_CHARS) {
    return compareLarge(doc.title, doc.title, saved.text, buffer, undefined, doc, {
      title: `${title}  (${t("compare.largeMode")})`,
      notices: saved.notices,
      sides: [t("compare.onDisk"), t("compare.inEditor")],
      // Both sides' lines are positions in their own text; the editor shows the right one.
      jump: async (_side, _line, hunk) => {
        closeCompare();
        workspace.goTo(hunk.bStart + 1, 0);
      },
    });
  }
  const language = await workspace.languageExtensionFor(doc);
  if (stale()) return;
  sideBySide({
    title,
    notices: saved.notices,
    oneWay: true,
    noApply: saved.lossy,
    a: { text: saved.text, language, indent: doc.indent },
    b: { text: buffer, language, indent: doc.indent, onEdit: (text) => workspace.applyText(doc, text) },
  });
}

/** Compares the active tab with another open tab chosen from a list. */
export async function compareWithTab(): Promise<void> {
  const a = workspace.active;
  if (!a) return;
  const others = workspace.docs.filter((d) => d !== a);
  if (!others.length) return void toast(t("compare.needTwo"), "info");
  const id = await quickPick(others.map((d) => ({ label: d.title, detail: d.path ?? "", value: d.id })), t("compare.pickTab"));
  const b = others.find((d) => d.id === id);
  if (b) await compareTabs(a, b);
}

/** Shows the active tab next to another open tab (no diff markers); edits go straight into the tabs. */
export async function showTabsSideBySide(): Promise<void> {
  const a = workspace.active;
  if (!a) return;
  const others = workspace.docs.filter((d) => d !== a);
  if (!others.length) return void toast(t("compare.needTwo"), "info");
  const id = await quickPick(others.map((d) => ({ label: d.title, detail: d.path ?? "", value: d.id })), t("split.pickTab"));
  const b = others.find((d) => d.id === id);
  if (b) await compareTabs(a, b, { plain: true });
}

/** Compares the active tab with a file chosen on disk (it is opened as a tab). */
export async function compareWithFile(): Promise<void> {
  const a = workspace.active;
  if (!a) return;
  const sel = await openDialog({ multiple: false, directory: false, title: t("compare.pickFile") });
  if (typeof sel !== "string") return;
  await workspace.openPaths([sel]);
  const b = workspace.docs.find((d) => d.path === sel);
  const aStill = workspace.docs.find((d) => d.id === a.id);
  if (b && aStill && b !== aStill) await compareTabs(aStill, b);
}

/** Compares two files on disk without opening them (for very large files); the work happens in Rust. */
export async function compareTwoFiles(): Promise<void> {
  const pick = async (title: string) => {
    const s = await openDialog({ multiple: false, directory: false, title });
    return typeof s === "string" ? s : null;
  };
  const pa = await pick(t("compare.pickFirst"));
  if (!pa) return;
  const pb = await pick(t("compare.pickSecond"));
  if (!pb) return;
  toast(t("compare.largeStart"), "info");
  try {
    const r = await api.compareFiles(pa, pb, { whitespace: "exact", ignoreCase: false, timeoutMs: 60000 });
    showHunks({
      title: `${basename(pa)}  ↔  ${basename(pb)}  (${t("compare.largeMode")})`,
      comparison: r.comparison,
      preview: (side, start, len) => api.compareLines(r.id, side, start, len),
      jump: async (side, line) => {
        closeCompare();
        await workspace.openPaths([side === "a" ? pa : pb], { line, column: 0 });
      },
    });
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}
