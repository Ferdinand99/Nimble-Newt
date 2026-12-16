import { SearchQuery } from "@codemirror/search";
import { currentTab, replaceInOpenTabs, searchOpenTabs, type TabSearch } from "../app/openTabSearch";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { folderState } from "../app/folderState";
import { workspace } from "../app/workspace";
import { api, errorMessage, type SearchOptions, type SearchReport } from "../lib/api";
import { debounce, h, icon } from "../lib/dom";
import { t } from "../lib/i18n";
import { basename, dirname } from "../lib/logic";
import { confirmSheet } from "./dialog";
import { toast } from "./toast";

const MAX_ROWS = 1500;
const PREVIEW_EDGE = 48;

function visibleWhitespace(text: string, multiline = false): string {
  const markers: Record<string, string> = { "\u00a0": "⍽", "\t": "⇥", "\r": "␍", "\n": multiline ? "↵\n" : "↵" };
  return text.replace(/[\u00a0\t\r\n]/g, (character) => markers[character]);
}

function previewText(length: number, slice: (from: number, to: number) => string): string {
  const text = length > 2 * PREVIEW_EDGE
    ? `${slice(0, PREVIEW_EDGE)}…${slice(length - PREVIEW_EDGE, length)}`
    : slice(0, length);
  return visibleWhitespace(text);
}

let built = false;
let root = "";
let seq = 0;
let report: SearchReport | null = null;
let tabReport: TabSearch | null = null;
let openTabs = false;
let replaceMode = false;
const flags = { caseSensitive: false, wholeWord: false, regex: false, gitignore: true };
const unchecked = new Set<string>();

let queryIn: HTMLInputElement, replaceIn: HTMLInputElement, includeIn: HTMLInputElement, excludeIn: HTMLInputElement;
let rootBtn: HTMLButtonElement, summary: HTMLElement, results: HTMLElement, replaceRow: HTMLElement, replaceBtn: HTMLButtonElement;
let panel: HTMLElement, scopeIn: HTMLSelectElement, folderRow: HTMLElement, ignoreBtn: HTMLButtonElement;

function options(): SearchOptions {
  return {
    root,
    query: queryIn.value,
    regex: flags.regex,
    caseSensitive: flags.caseSensitive,
    wholeWord: flags.wholeWord,
    include: includeIn.value,
    exclude: excludeIn.value,
    respectGitignore: flags.gitignore,
    includeHidden: false,
  };
}

const search = debounce(async (mine: number) => {
  const q = queryIn.value;
  if (!q || (!root && !openTabs)) {
    summary.textContent = !openTabs && !root ? t("fif.chooseFolder") : "";
    return;
  }
  summary.textContent = t("fif.searching");
  try {
    if (openTabs) {
      const query = new SearchQuery({ search: q, replace: replaceIn.value, caseSensitive: flags.caseSensitive, wholeWord: flags.wholeWord, regexp: flags.regex });
      if (!query.valid) {
        summary.textContent = t("find.invalid");
        return;
      }
      const tabs = await searchOpenTabs(workspace, query, replaceMode, () => mine === seq);
      if (mine !== seq) return;
      tabReport = tabs;
      renderTabs();
    } else {
      const r = await api.searchFolder(options(), replaceMode ? replaceIn.value : null);
      if (mine !== seq) return;
      report = r;
      renderResults();
    }
  } catch (e) {
    if (mine === seq) summary.textContent = errorMessage(e);
  }
}, 300);

function run(): void {
  const mine = ++seq;
  report = null;
  tabReport = null;
  unchecked.clear();
  results.replaceChildren();
  replaceBtn.disabled = true;
  summary.textContent = "";
  search(mine);
}

function stalePreview(): void {
  toast(t("fif.staleTabs"), "warning");
  run();
  search.flush();
}

function renderTabs(): void {
  const r = tabReport!;
  const count = r.tabs.reduce((n, tab) => n + tab.matches.length, 0);
  summary.textContent = [
    count ? t("fif.tabSummary", { matches: count, tabs: r.tabs.length }) : t("fif.noMatches"),
    r.skipped ? t("fif.skippedTabs", { n: r.skipped }) : "",
    r.truncated ? t("fif.moreHidden") : "",
  ].filter(Boolean).join(" ");
  let expanded: { button: HTMLButtonElement; content: HTMLElement } | undefined;
  for (const tab of r.tabs) {
    const { doc } = tab;
    const head = h("div", { class: "fif-file" });
    if (replaceMode) {
      const cb = h("input", { class: "fif-check", type: "checkbox", checked: true, "aria-label": t("fif.includeFile", { name: tab.title }) });
      cb.addEventListener("change", () => {
        if (cb.checked) unchecked.delete(doc.id);
        else unchecked.add(doc.id);
        updateReplaceButton();
      });
      head.append(cb);
    }
    head.append(icon("file", "icon-sm"), h("span", {}, tab.title, " ", h("span", { class: "dir" }, tab.path ? dirname(tab.path) : "")), h("span", { class: "count" }, String(tab.matches.length)));
    const li = h("li", {}, head);
    for (const match of tab.matches) {
      const context = (text: string) => h("span", { class: "fif-context" }, text);
      const source = (from: number, to: number) => tab.text.sliceString(match.from + from, match.from + to);
      const length = match.to - match.from;
      const btn = h("button", { class: "fif-match fif-tab-match", type: "button", title: `${tab.path ?? tab.title}:${match.line}` },
        h("span", { class: "ln" }, String(match.line)), context(match.before),
        h("mark", {}, previewText(length, source)), context(match.after));
      btn.addEventListener("click", async () => {
        if (!currentTab(workspace, tab)) return stalePreview();
        const mine = seq;
        await workspace.activate(doc.id);
        if (mine !== seq || workspace.active !== doc) return;
        if (!currentTab(workspace, tab)) return stalePreview();
        workspace.selectRange(match.line, match.from - tab.text.line(match.line).from, match.to - match.from);
      });
      li.append(btn);
      const insert = match.insert;
      if (replaceMode && insert !== null) {
        const row = h("div", { class: "fif-match fif-tab-match" }, h("span", { class: "ln" }, "→"),
          context(match.before), h("ins", {}, insert ? previewText(insert.length, (from, to) => insert.slice(from, to)) :
            h("span", { class: "fif-empty-change" }, t("compare.nothing"))), context(match.after));
        li.append(row);
        if (Math.max(length, insert.length) > 2 * PREVIEW_EDGE) {
          const detail = h("button", { class: "btn btn-plain btn-sm fif-preview-toggle", type: "button",
            "aria-label": `${t("compare.changed")} · ${tab.title}:${match.line}`, "aria-expanded": "false" }, "…");
          row.append(detail);
          detail.addEventListener("click", () => {
            const wasOpen = expanded?.button === detail;
            expanded?.button.setAttribute("aria-expanded", "false");
            expanded?.content.remove();
            expanded = undefined;
            if (wasOpen) return;

            const content = h("div", { class: "fif-preview-detail" },
              h("pre", { tabindex: "0", "aria-label": t("compare.removed") },
                h("del", {}, visibleWhitespace(source(0, length), true) || t("compare.nothing"))),
              h("pre", { tabindex: "0", "aria-label": t("compare.added") },
                h("ins", {}, visibleWhitespace(insert, true) || t("compare.nothing"))));
            row.after(content);
            detail.setAttribute("aria-expanded", "true");
            expanded = { button: detail, content };
          });
        }
      }
    }
    results.append(li);
  }
  updateReplaceButton();
}

function renderResults(): void {
  const r = report;
  results.replaceChildren();
  if (!r) return;
  const extra = r.filesSkippedBinary ? t("fif.skippedBinary", { n: r.filesSkippedBinary }) : "";
  summary.textContent = (r.totalMatches === 0 ? t("fif.noMatches") : t("fif.summary", { matches: r.totalMatches, files: r.files.length })) + (r.truncated ? ` ${t("fif.truncated")}` : "") + extra;
  let rows = 0;
  for (const f of r.files) {
    const li = h("li", {});
    const head = h("div", { class: "fif-file" });
    if (replaceMode) {
      const cb = h("input", { class: "fif-check", type: "checkbox", checked: !unchecked.has(f.path), "aria-label": t("fif.includeFile", { name: basename(f.path) }) });
      cb.addEventListener("change", () => {
        if (cb.checked) unchecked.delete(f.path);
        else unchecked.add(f.path);
        updateReplaceButton();
      });
      head.append(cb);
    }
    const rel = root && f.path.startsWith(root) ? f.path.slice(root.length).replace(/^[\\/]/, "") : f.path;
    head.append(icon("file", "icon-sm"), h("span", {}, basename(rel), " ", h("span", { class: "dir" }, dirname(rel))), h("span", { class: "count" }, String(f.matches.length)));
    li.append(head);
    for (const m of f.matches) {
      if (rows++ >= MAX_ROWS) break;
      const text = h("span", {}, m.preview.slice(0, m.previewOffset), h("mark", {}, m.preview.slice(m.previewOffset, m.previewOffset + m.length)), m.preview.slice(m.previewOffset + m.length));
      const btn = h("button", { class: "fif-match", type: "button", title: `${f.path}:${m.line}` }, h("span", { class: "ln" }, String(m.line)), text);
      btn.addEventListener("click", async () => {
        await workspace.openPaths([f.path]);
        workspace.selectRange(m.line, m.column, m.length);
      });
      li.append(btn);
      if (replaceMode && m.replaced !== null) {
        li.append(h("div", { class: "fif-match" }, h("span", { class: "ln" }, "→"), h("ins", {}, m.replaced)));
      }
    }
    results.append(li);
    if (rows >= MAX_ROWS) {
      results.append(h("li", { class: "fif-summary", style: "padding:8px 12px" }, t("fif.moreHidden")));
      break;
    }
  }
  updateReplaceButton();
}

function selectedFiles(): { path: string; mtimeMs: number }[] {
  return (report?.files ?? []).filter((f) => !unchecked.has(f.path)).map((f) => ({ path: f.path, mtimeMs: f.mtimeMs }));
}

function selectedTabs(): TabSearch["tabs"] {
  return (tabReport?.tabs ?? []).filter((tab) => !unchecked.has(tab.doc.id) &&
    tab.matches.some(({ from, to, insert }) => insert !== null && tab.text.sliceString(from, to) !== insert));
}

function updateReplaceButton(): void {
  if (openTabs) {
    const n = selectedTabs().length;
    replaceBtn.disabled = n === 0 || !replaceMode || tabReport?.truncated === true;
    replaceBtn.textContent = t("fif.replaceInTabs", { n });
    return;
  }
  const n = selectedFiles().length;
  replaceBtn.disabled = n === 0 || !replaceMode;
  replaceBtn.textContent = t("fif.replaceIn", { n });
}

async function doReplace(): Promise<void> {
  if (openTabs) {
    const tabs = selectedTabs();
    if (!tabReport || tabReport.truncated || !tabs.length) return;
    if (!replaceInOpenTabs(workspace, tabs)) return stalePreview();
    toast(t("fif.replacedTabs", { n: tabs.length }), "success");
    run();
    return;
  }
  const snapshot = report;
  const searchOptions = options();
  const replacement = replaceIn.value;
  const files = selectedFiles();
  if (!report || !files.length) return;
  const picked = new Set(files.map((f) => f.path));
  const matches = report.files.filter((f) => picked.has(f.path)).reduce((n, f) => n + f.matches.length, 0);
  const ok = await confirmSheet(t("fif.confirmTitle"), t("fif.confirmMessage", { matches, files: files.length }), t("fif.confirmOk"), true);
  if (!ok || report !== snapshot) return;
  try {
    const r = await api.replaceInFolder(searchOptions, replacement, files);
    toast(t("fif.replaced", { n: r.replacements, files: r.filesChanged }), r.errors.length || r.skipped.length ? "warning" : "success");
    for (const e of r.skipped) toast(e, "warning");
    for (const e of r.errors) toast(e, "error");
    await workspace.checkExternal();
    run();
  } catch (e) {
    toast(errorMessage(e), "error");
  }
}

function toggleBtn(labelKey: string, ic: string, key: keyof typeof flags): HTMLButtonElement {
  const b = h("button", { class: "btn btn-icon btn-plain btn-sm", type: "button", title: t(labelKey), "aria-label": t(labelKey), "aria-pressed": String(flags[key]) }, icon(ic));
  b.addEventListener("click", () => {
    flags[key] = !flags[key];
    b.setAttribute("aria-pressed", String(flags[key]));
    run();
  });
  return b;
}

function build(): void {
  panel = document.getElementById("fif")!;
  queryIn = h("input", { class: "input", type: "text", placeholder: t("fif.find"), "aria-label": t("fif.find"), spellcheck: false });
  replaceIn = h("input", { class: "input", type: "text", placeholder: t("fif.replaceWith"), "aria-label": t("fif.replaceWith"), spellcheck: false });
  includeIn = h("input", { class: "input mono", type: "text", placeholder: t("fif.include"), "aria-label": t("fif.include"), spellcheck: false });
  excludeIn = h("input", { class: "input mono", type: "text", placeholder: t("fif.exclude"), "aria-label": t("fif.exclude"), spellcheck: false });
  rootBtn = h("button", { class: "btn btn-sm", type: "button", title: t("fif.chooseFolder") }, icon("folder"), h("span", {}, ""));
  summary = h("div", { class: "fif-summary", "aria-live": "polite" });
  results = h("ul", { class: "fif-results" });
  replaceBtn = h("button", { class: "btn btn-sm btn-danger", type: "button", disabled: true }, t("fif.replaceIn", { n: 0 }));
  const modeBtn = h("button", { class: "btn btn-icon btn-plain btn-sm", type: "button", title: t("find.toggleReplace"), "aria-label": t("find.toggleReplace"), "aria-pressed": "false" }, icon("replace"));
  const close = h("button", { class: "btn btn-icon btn-plain btn-sm", type: "button", "aria-label": t("common.close") }, icon("x"));
  replaceRow = h("div", { class: "find-row" }, replaceIn, replaceBtn);
  replaceRow.hidden = true;

  scopeIn = h("select", { class: "input", "aria-label": t("fif.scope") },
    h("option", { value: "folder" }, t("folder.title")), h("option", { value: "tabs" }, t("fif.openTabs")));
  ignoreBtn = toggleBtn("fif.useGitignore", "eye", "gitignore");
  folderRow = h("div", { class: "find-row" }, rootBtn, includeIn, excludeIn);
  const form = h("div", { class: "fif-form" },
    h("div", { class: "find-row" }, scopeIn, modeBtn, queryIn, toggleBtn("find.matchCase", "case", "caseSensitive"), toggleBtn("find.wholeWord", "word", "wholeWord"), toggleBtn("find.regex", "regex", "regex"), ignoreBtn, close),
    replaceRow,
    folderRow,
    summary,
  );
  panel.append(form, results);

  modeBtn.addEventListener("click", () => {
    replaceMode = !replaceMode;
    modeBtn.setAttribute("aria-pressed", String(replaceMode));
    replaceRow.hidden = !replaceMode;
    if (replaceMode) replaceIn.focus();
    run();
  });
  scopeIn.addEventListener("change", () => {
    setScope(scopeIn.value === "tabs");
    run();
  });
  close.addEventListener("click", closeFindInFiles);
  rootBtn.addEventListener("click", () => void chooseRoot());
  replaceBtn.addEventListener("click", () => void doReplace());
  for (const el of [queryIn, includeIn, excludeIn]) el.addEventListener("input", run);
  replaceIn.addEventListener("input", () => replaceMode && run());
  panel.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      e.preventDefault();
      closeFindInFiles();
    } else if (openTabs && (e.key === "ArrowDown" || e.key === "ArrowUp") &&
        (e.target === queryIn || e.target === replaceIn ||
          (e.target instanceof HTMLButtonElement && e.target.matches(".fif-match") && results.contains(e.target)))) {
      const buttons = Array.from(results.querySelectorAll<HTMLButtonElement>("button.fif-match"));
      if (!buttons.length) return;
      e.preventDefault();
      const index = buttons.indexOf(e.target as HTMLButtonElement);
      buttons[index < 0 ? 0 : Math.max(0, Math.min(buttons.length - 1, index + (e.key === "ArrowDown" ? 1 : -1)))].focus();
    } else if (openTabs && e.key === "Enter" && e.target instanceof HTMLButtonElement && results.contains(e.target)) {
      e.preventDefault();
      e.target.click();
    } else if (e.key === "Enter" && e.target instanceof HTMLInputElement &&
        e.target.type !== "checkbox" && (openTabs || e.target !== replaceIn)) {
      e.preventDefault();
      run();
      search.flush();
    }
  });
  built = true;
}

function setScope(tabs: boolean): void {
  openTabs = tabs;
  scopeIn.value = tabs ? "tabs" : "folder";
  folderRow.hidden = ignoreBtn.hidden = tabs;
  queryIn.placeholder = queryIn.ariaLabel = t(tabs ? "fif.findTabs" : "fif.find");
}

function setRoot(path: string): void {
  root = path;
  rootBtn.lastElementChild!.textContent = path ? basename(path) : t("fif.chooseFolder");
  rootBtn.title = path || t("fif.chooseFolder");
}

async function chooseRoot(): Promise<void> {
  const sel = await openDialog({ directory: true, multiple: false, defaultPath: root || undefined, title: t("fif.chooseFolder") });
  if (typeof sel === "string") {
    setRoot(sel);
    run();
  }
}

export function openFindInFiles(withReplace = false): void {
  const firstOpen = !built;
  if (firstOpen) build();
  panel.hidden = false;
  if (!root) {
    const p = workspace.active?.path;
    setRoot(folderState().root ?? (p ? dirname(p) : ""));
  }
  if (withReplace && !replaceMode) (panel.querySelector('[aria-label="' + t("find.toggleReplace") + '"]') as HTMLElement | null)?.click();
  const fv = workspace.focusedView();
  const sel = fv.state.sliceDoc(fv.state.selection.main.from, fv.state.selection.main.to);
  if (sel && !sel.includes("\n")) queryIn.value = sel;
  if (firstOpen && !root) setScope(true);
  queryIn.focus();
  queryIn.select();
  run();
}

export function closeFindInFiles(): void {
  if (!built) return;
  panel.hidden = true;
  seq++;
  search.cancel();
  report = null;
  tabReport = null;
  workspace.focus();
}
