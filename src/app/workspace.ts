import { isolateHistory } from "@codemirror/commands";
import { EditorSelection, EditorState, Text, type Extension, type TransactionSpec } from "@codemirror/state";
import { EditorView, type ViewUpdate } from "@codemirror/view";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { bookmarkedLines, setBookmarkEffect } from "../editor/bookmarks";
import { compartments, languageExtension, makeState, onEditorUpdate, reconfigureEffects, setCompletionExtension, setMinimapExtension, type ViewOptions } from "../editor/setup";
import { api, errorMessage, type Encoding, type Eol, type LargeOpened, type OpenedFile, type RestoredTab } from "../lib/api";
import { debounce, h } from "../lib/dom";
import { adoptable, mergeIndent, pendingConversion, saveChanges, shapeOf, type EditorConfigInfo } from "../lib/editorconfig";
import { t } from "../lib/i18n";
import { guessLanguage } from "../lib/guess";
import { detectFromShebang, detectLanguage, getLanguage, type LanguageDef } from "../lib/languages";
import { basename, detectIndent, nextUntitledName, pushRecent, type Indent } from "../lib/logic";
import { expectedMtime, isConflict } from "../lib/saveConflict";
import { isLossy, lossyPlan, type LossyChoice } from "../lib/saveLossy";
import { parseMdView, type MdView } from "../lib/mdView";
import { parseTabLang } from "../lib/spell";
import { settings } from "../lib/settings";
import { confirmSheet, openSheet } from "../ui/dialog";
import type { LargeViewer } from "../ui/largeView";
import { toast } from "../ui/toast";

export interface Doc {
  id: string;
  path: string | null;
  title: string;
  encoding: Encoding;
  eol: Eol;
  langId: string;
  langManual: boolean;
  indent: Indent;
  /** `null` until a lazily restored clean tab is first shown. */
  state: EditorState | null;
  /** Content equal to what is on disk; `null` for tabs that were never saved. */
  savedDoc: Text | null;
  savedMtime: number | null;
  /** The encoding the file on disk has: as it was detected or chosen when the tab last read the file, or the tab's encoding when it last wrote it. Not changed by "Convert to". */
  diskEncoding: Encoding;
  /** Set when only metadata (encoding, line ending, external edit) makes the tab differ from disk. */
  forceDirty: boolean;
  missing: boolean;
  anchor: number;
  head: number;
  scrollTop: number;
  scrollLeft: number;
  optionsVersion: number;
  /** The document last written to the session store as an unsaved buffer. */
  written: Text | null;
  /** Bookmarked lines, kept here while the tab's editor state is not loaded. */
  bookmarks: number[];
  /** Reload automatically when the file grows or changes on disk, and stay at the end (like `tail -f`). */
  follow: boolean;
  /** Set for files opened in the read-only large-file viewer instead of the editor. */
  large: { opened: LargeOpened; viewer: LargeViewer | null } | null;
  /** How the tab is shown when it is Markdown: editor only, editor and rendered view, or rendered view only. */
  mdView: MdView;
  /** What the `.editorconfig` files said about the file when it was last read or saved; `null` when not used. */
  editorconfig: EditorConfigInfo | null;
  /** The line ending and encoding the file had before a config set them without changing the file (see `adoptable`); put back when EditorConfig is switched off. */
  ecRestore: { eol?: Eol; encoding?: Encoding } | null;
  /** The spell checking dictionary picked for this tab, or "off"; `null` follows the setting. */
  spellLang: string | null;
}

/** "view": the Markdown view (edit / split / read) of the active tab changed. "git": the Git status of a tab (branch, markers) changed. "spell": what is spell checked in a tab changed. */
export type ChangeKind = "tabs" | "active" | "doc" | "selection" | "settings" | "view" | "git" | "spell";
type Listener = (kind: ChangeKind) => void;

const newId = () => (crypto.randomUUID?.() ?? `${Date.now()}${Math.random().toString(16).slice(2)}`).replace(/[^a-zA-Z0-9-]/g, "");
export const toText = (s: string): Text => Text.of(s.split(/\r\n?|\n/));

const langCache = new Map<string, Promise<Extension>>();
function loadLanguage(def: LanguageDef): Promise<Extension> {
  let p = langCache.get(def.id);
  if (!p) {
    p = def.load().then((ext) => languageExtension(def, ext));
    langCache.set(def.id, p);
  }
  return p;
}

export class Workspace {
  docs: Doc[] = [];
  activeId: string | null = null;
  view!: EditorView;
  /** The second editor of a split view, when there is one. */
  secondary: EditorView | null = null;
  private mirrorHook: ((u: ViewUpdate) => void) | null = null;
  recent: string[] = [];
  private closed: { path: string }[] = [];
  private listeners = new Set<Listener>();
  private optionsVersion = 1;
  private checking = false;
  private followTimer: number | undefined;
  private following = false;
  private lastSelectionPersist = 0;
  /** Problems with `.editorconfig` files that were already shown, so that opening many files shows each once. */
  private readonly editorconfigWarned = new Set<string>();
  /** Where focus goes instead of the editor, e.g. the rendered view of a Markdown tab in read view. */
  focusTarget: (() => HTMLElement | null) | null = null;

  readonly persist = debounce(() => void this.persistNow(), 500);
  /** Re-guesses the language of an untitled tab shortly after typing or pasting stops. */
  private readonly guess = debounce(() => void this.autoDetect(), 400);

  /** Listens for changes; returns a function that stops listening. */
  on(fn: Listener): () => void {
    this.listeners.add(fn);
    return () => void this.listeners.delete(fn);
  }
  emit(kind: ChangeKind): void {
    for (const l of this.listeners) l(kind);
  }

  get active(): Doc | null {
    return this.docs.find((d) => d.id === this.activeId) ?? null;
  }

  viewOptions(indent?: Indent): ViewOptions {
    const s = settings.value;
    return {
      wrap: s.wordWrap,
      whitespace: s.showWhitespace,
      completion: s.wordCompletion,
      minimap: s.minimap,
      indent: indent ?? { useTabs: !s.insertSpaces, size: s.tabSize },
    };
  }

  mount(parent: HTMLElement): void {
    this.view = new EditorView({ parent, state: EditorState.create({ doc: "" }) });
    onEditorUpdate((u) => this.onUpdate(u));
    this.view.scrollDOM.addEventListener("scroll", () => this.persist(), { passive: true });
    settings.onChange((_s, changed) => {
      if (changed.includes("editorconfig")) void this.refreshEditorConfig();
      if (changed.includes("minimap") && settings.value.minimap) {
        void this.ensureMinimap();
        return;
      }
      if (changed.includes("wordCompletion") && settings.value.wordCompletion) {
        void this.ensureCompletion();
        return;
      }
      if (changed.some((k) => k === "wordWrap" || k === "showWhitespace" || k === "wordCompletion" || k === "minimap" || k === "tabSize" || k === "insertSpaces")) {
        this.optionsVersion++;
        this.applyOptions(this.active);
        this.emit("settings");
      }
    });
  }

  /** Loads the minimap code on first use and switches it on for the open tabs. */
  async ensureMinimap(): Promise<void> {
    const m = await import("../editor/minimap");
    setMinimapExtension(m.minimap());
    this.optionsVersion++;
    this.applyOptions(this.active);
    this.emit("settings");
  }

  /** Loads word completion (a sizeable part of CodeMirror) after the first paint instead of at start-up. */
  async ensureCompletion(): Promise<void> {
    const m = await import("../editor/wordCompletion");
    setCompletionExtension(m.wordCompletion());
    this.optionsVersion++;
    this.applyOptions(this.active);
  }

  // ---- state helpers ------------------------------------------------------

  /** Current editor state of a doc (the live one for the active tab). */
  stateOf(doc: Doc): EditorState | null {
    if (doc.large) return null;
    return doc.id === this.activeId ? this.view.state : doc.state;
  }

  textOf(doc: Doc): string {
    return this.stateOf(doc)?.doc.toString() ?? "";
  }

  isDirty(doc: Doc): boolean {
    if (doc.large) return false;
    if (doc.forceDirty) return true;
    const st = this.stateOf(doc);
    if (!st) return false;
    if (!doc.savedDoc) return st.doc.length > 0;
    return !st.doc.eq(doc.savedDoc);
  }

  /** Applies a change to a tab's editor state, whether the tab is shown or not. */
  updateState(doc: Doc, spec: TransactionSpec): void {
    if (doc.id === this.activeId) this.view.dispatch(spec);
    else if (doc.state) doc.state = doc.state.update(spec).state;
  }

  private applyOptions(doc: Doc | null): void {
    if (!doc) return;
    this.updateState(doc, { effects: reconfigureEffects(this.viewOptions(doc.indent)) });
    doc.optionsVersion = this.optionsVersion;
  }

  attachSecondary(view: EditorView, mirror: (u: ViewUpdate) => void): void {
    this.secondary = view;
    this.mirrorHook = mirror;
  }
  detachSecondary(): void {
    this.secondary = null;
    this.mirrorHook = null;
  }
  /** The editor that has keyboard focus: the split pane when it is focused, otherwise the main editor. */
  focusedView(): EditorView {
    return this.secondary?.hasFocus ? this.secondary : this.view;
  }

  private onUpdate(u: ViewUpdate): void {
    // Secondary editors (comparison panes) share the extension set but are not the active tab.
    if (u.view === this.secondary && u.selectionSet) this.emit("selection");
    if (u.view !== this.view) return;
    if (u.docChanged) this.mirrorHook?.(u);
    const doc = this.active;
    if (!doc) return;
    if (u.docChanged) {
      doc.missing = false;
      this.emit("doc");
      this.persist();
      if (!doc.path && !doc.langManual) this.guess();
    } else if (u.selectionSet) {
      this.emit("selection");
      if (Date.now() - this.lastSelectionPersist > 1000) {
        this.lastSelectionPersist = Date.now();
        this.persist();
      }
    }
  }

  // ---- creating documents ---------------------------------------------------

  private buildDoc(p: Partial<Doc> & { text: string }): Doc {
    const s = settings.value;
    const path = p.path ?? null;
    const editorconfig = p.editorconfig ?? null;
    // What an .editorconfig sets wins over what the text suggests; what it leaves out is still guessed.
    const indent = p.indent ?? mergeIndent(detectIndent(p.text) ?? { useTabs: !s.insertSpaces, size: s.tabSize }, editorconfig);
    let def = p.langId ? getLanguage(p.langId) : detectLanguage(path);
    if (!p.langId && def.id === "plaintext") {
      const nl = p.text.indexOf("\n");
      def = detectFromShebang(nl < 0 ? p.text : p.text.slice(0, nl)) ?? def;
      // Tabs without a file name: guess from the content (never overrides a language chosen by hand).
      if (!path && def.id === "plaintext") def = getLanguage(guessLanguage(p.text));
    }
    const state = makeState(p.text, this.viewOptions(indent), [], p.anchor !== undefined ? { anchor: p.anchor, head: p.head ?? p.anchor } : undefined);
    const doc: Doc = {
      id: p.id ?? newId(),
      path,
      title: p.title ?? (path ? basename(path) : nextUntitledName(this.docs.map((d) => d.title), t("tab.untitled"))),
      encoding: p.encoding ?? s.defaultEncoding,
      eol: p.eol ?? s.defaultEol,
      langId: def.id,
      langManual: p.langManual ?? false,
      indent,
      state,
      savedDoc: p.savedDoc !== undefined ? p.savedDoc : path ? state.doc : null,
      savedMtime: p.savedMtime ?? null,
      diskEncoding: p.diskEncoding ?? p.encoding ?? s.defaultEncoding,
      forceDirty: p.forceDirty ?? false,
      missing: false,
      anchor: p.anchor ?? 0,
      head: p.head ?? p.anchor ?? 0,
      scrollTop: p.scrollTop ?? 0,
      scrollLeft: p.scrollLeft ?? 0,
      optionsVersion: this.optionsVersion,
      written: null,
      bookmarks: p.bookmarks ?? [],
      follow: false,
      large: null,
      mdView: p.mdView ?? "edit",
      editorconfig,
      ecRestore: null,
      spellLang: p.spellLang ?? null,
    };
    if (doc.bookmarks.length) doc.state = state.update({ effects: setBookmarkEffect(doc.bookmarks) }).state;
    return doc;
  }

  newDoc(text = ""): Doc {
    const doc = this.buildDoc({ text, savedDoc: null });
    this.docs.push(doc);
    this.emit("tabs");
    void this.activate(doc.id);
    return doc;
  }

  async openPaths(paths: string[], at?: { line: number; column: number }, forceLarge = false): Promise<void> {
    let last: string | null = null;
    for (const path of paths) {
      const existing = this.docs.find((d) => d.path === path);
      if (existing) {
        last = existing.id;
        continue;
      }
      try {
        const meta = await api.fileMeta(path);
        let doc: Doc;
        if (meta.large || forceLarge) {
          doc = this.buildDoc({ text: "", path });
          doc.state = null;
          doc.savedDoc = null;
          if (!(await this.openLarge(doc))) continue;
        } else {
          const f = await this.readFile(path);
          if (f.lossy) toast(t("toast.lossyOpen", { name: basename(path) }), "warning");
          doc = this.buildDoc({ text: f.text, path: f.path, encoding: f.encoding, eol: f.eol, savedMtime: f.mtimeMs, editorconfig: f.editorconfig });
          this.reportEditorConfig(f.editorconfig);
          this.adoptEditorConfig(doc, f.text, f.size, true);
        }
        // Replace a pristine "Untitled" tab instead of piling up empty tabs.
        const only = this.docs.length === 1 ? this.docs[0] : null;
        if (only && !only.path && !this.isDirty(only)) {
          const wasActive = only.id === this.activeId;
          this.docs = [];
          if (wasActive) this.activeId = null;
          void api.bufferDelete(only.id).catch(() => {});
        }
        this.docs.push(doc);
        last = doc.id;
        this.addRecent(path);
      } catch (e) {
        toast(`${basename(path)}: ${errorMessage(e)}`, "error");
      }
    }
    this.emit("tabs");
    if (last) {
      await this.activate(last);
      if (at) this.goTo(at.line, at.column);
    }
    this.persist();
  }

  /** Reads a file for a tab; with EditorConfig on, the `.editorconfig` files that apply to it are read too. */
  private readFile(path: string): Promise<OpenedFile> {
    return api.openFile(path, settings.value.defaultEol, settings.value.editorconfig);
  }

  /** Tells the user once when an `.editorconfig` file had to be ignored; the file is never a reason to refuse to open. */
  private reportEditorConfig(ec: EditorConfigInfo | null | undefined): void {
    for (const w of ec?.warnings ?? []) {
      if (this.editorconfigWarned.has(w)) continue;
      this.editorconfigWarned.add(w);
      toast(t("toast.editorconfigIgnored", { detail: w }), "warning");
    }
  }

  /**
   * Takes from the config what changes nothing in the file (see `adoptable`) and tells the user about the rest: a config
   * that asks for another line ending or encoding than the file has never converts it by itself, the status bar offers
   * the conversion. `announce` says it once with a message too.
   */
  private adoptEditorConfig(doc: Doc, text: string, size: number | null, announce: boolean): void {
    const ec = doc.editorconfig;
    if (!ec) return;
    const take = adoptable(ec, doc, shapeOf(text, size));
    if (take.eol || take.encoding) {
      doc.ecRestore = { ...(take.eol ? { eol: doc.eol } : {}), ...(take.encoding ? { encoding: doc.encoding } : {}) };
      if (take.eol) doc.eol = take.eol;
      if (take.encoding) doc.encoding = take.encoding;
    }
    const pending = pendingConversion(ec, doc);
    if (announce && pending) {
      const what = [
        pending.eol && t("editorconfig.eolPart", { want: pending.eol.want, have: pending.eol.have }),
        pending.charset && t("editorconfig.charsetPart", { want: pending.charset.want, have: pending.charset.have }),
      ].filter(Boolean);
      toast(t("toast.editorconfigPending", { name: doc.title, what: what.join(", ") }), "warning", 8000);
    }
  }

  /** The status bar's "Convert to EditorConfig": the one place where a config changes the line ending or encoding of an existing file. The tab becomes modified. */
  convertToEditorConfig(doc: Doc): void {
    const pending = pendingConversion(doc.editorconfig, doc);
    if (!pending || doc.large) return;
    if (pending.eol) this.setEol(doc, pending.eol.want);
    if (pending.charset) this.setEncoding(doc, pending.charset.want);
    doc.ecRestore = null;
    const what = [pending.eol?.want, pending.charset?.want].filter(Boolean).join(", ");
    toast(t("toast.editorconfigConverted", { what }), "info");
  }

  /** The setting was switched on or off: updates what the open tabs know about their `.editorconfig` files. */
  private async refreshEditorConfig(): Promise<void> {
    const on = settings.value.editorconfig;
    for (const doc of [...this.docs]) {
      if (!doc.path || doc.large) continue;
      if (!on) {
        doc.editorconfig = null;
        // What the config set without changing the file goes back to what was detected.
        if (doc.ecRestore?.eol) doc.eol = doc.ecRestore.eol;
        if (doc.ecRestore?.encoding) doc.encoding = doc.ecRestore.encoding;
        doc.ecRestore = null;
        continue;
      }
      try {
        const ec = await api.editorconfigFor(doc.path);
        doc.editorconfig = ec;
        this.reportEditorConfig(ec);
        const indent = mergeIndent(doc.indent, ec);
        if (indent.useTabs !== doc.indent.useTabs || indent.size !== doc.indent.size) {
          doc.indent = indent;
          this.applyOptions(doc);
        }
        // The size of the file is not known here, so an empty text does not count as an empty file.
        if (!this.isDirty(doc)) this.adoptEditorConfig(doc, this.textOf(doc), null, false);
      } catch {
        doc.editorconfig = null;
      }
    }
    this.emit("doc");
  }

  /** A new file that is saved into a folder with a config takes all of it: line ending, encoding and indentation too, there being no file yet to convert. */
  private async adoptForNewFile(doc: Doc): Promise<void> {
    if (!settings.value.editorconfig || !doc.path) return;
    let ec: EditorConfigInfo;
    try {
      ec = await api.editorconfigFor(doc.path);
    } catch {
      return;
    }
    doc.editorconfig = ec;
    this.reportEditorConfig(ec);
    if (ec.eol) doc.eol = ec.eol;
    if (ec.charset) doc.encoding = ec.charset;
    const indent = mergeIndent(doc.indent, ec);
    if (indent.useTabs !== doc.indent.useTabs || indent.size !== doc.indent.size) {
      doc.indent = indent;
      this.applyOptions(doc);
    }
  }

  /**
   * Before a save: re-reads the `.editorconfig` files (they may have changed since the tab was opened) and puts the
   * buffer in the shape they ask for, so that the text on screen is the text that is written. An undoable edit.
   */
  private async applyEditorConfigRules(doc: Doc): Promise<void> {
    if (!settings.value.editorconfig || !doc.path) {
      doc.editorconfig = null;
      return;
    }
    let ec: EditorConfigInfo;
    try {
      ec = await api.editorconfigFor(doc.path);
    } catch {
      return;
    }
    doc.editorconfig = ec;
    this.reportEditorConfig(ec);
    const st = this.stateOf(doc);
    const changes = st ? saveChanges(st.doc, ec) : [];
    // Its own step in the undo history: one undo brings back what the user typed, even right after typing.
    if (changes.length) this.updateState(doc, { changes, annotations: isolateHistory.of("full") });
    this.emit("doc");
  }

  async openDialog(): Promise<void> {
    const sel = await openDialog({ multiple: true, directory: false, title: t("dialog.open") });
    if (!sel) return;
    await this.openPaths(Array.isArray(sel) ? sel : [sel]);
  }

  private addRecent(path: string): void {
    this.recent = pushRecent(this.recent, path);
    void api.docWrite("recent", JSON.stringify(this.recent)).catch(() => {});
  }

  async loadRecent(): Promise<void> {
    try {
      const raw = await api.docRead("recent");
      const v = raw ? JSON.parse(raw) : [];
      this.recent = Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];
    } catch {
      this.recent = [];
    }
  }

  // ---- activation -----------------------------------------------------------

  private captureView(): void {
    const doc = this.active;
    if (!doc || doc.large) return;
    doc.state = this.view.state;
    this.captureLive();
  }

  private captureLive(): void {
    const d = this.active;
    if (!d || d.large) return;
    const m = this.view.state.selection.main;
    d.anchor = m.anchor;
    d.head = m.head;
    d.scrollTop = this.view.scrollDOM.scrollTop;
    d.scrollLeft = this.view.scrollDOM.scrollLeft;
  }

  /** Makes sure a lazily restored tab has its editor state (reads the file when needed). */
  async ensureLoaded(doc: Doc): Promise<boolean> {
    if (doc.state || doc.large) return true;
    if (!doc.path) return false;
    try {
      if ((await api.fileMeta(doc.path)).large) return await this.openLarge(doc);
      const f = await this.readFile(doc.path);
      doc.editorconfig = f.editorconfig ?? null;
      this.reportEditorConfig(doc.editorconfig);
      doc.indent = mergeIndent(detectIndent(f.text) ?? doc.indent, doc.editorconfig);
      doc.state = makeState(f.text, this.viewOptions(doc.indent), [], { anchor: doc.anchor, head: doc.head });
      if (doc.bookmarks.length) doc.state = doc.state.update({ effects: setBookmarkEffect(doc.bookmarks) }).state;
      doc.savedDoc = doc.state.doc;
      doc.encoding = f.encoding;
      doc.diskEncoding = f.encoding;
      doc.eol = f.eol;
      doc.savedMtime = f.mtimeMs;
      // A tab that is only restored from the last session does not repeat the message; the status bar still offers the conversion.
      this.adoptEditorConfig(doc, f.text, f.size, false);
    } catch (e) {
      doc.missing = true;
      doc.state = makeState("", this.viewOptions(doc.indent));
      doc.savedDoc = doc.state.doc;
      toast(`${doc.title}: ${errorMessage(e)}`, "error");
    }
    return true;
  }

  async activate(id: string): Promise<void> {
    const next = this.docs.find((d) => d.id === id);
    if (!next) return;
    if (id !== this.activeId) this.captureView();
    if (!(await this.ensureLoaded(next))) return;
    // Already the tab that is shown: nothing to do. (Setting the stored state again would put back what the tab looked
    // like when it was last left, and drop what was typed since, with its undo history.)
    if (id === this.activeId && !next.large && next.state) return;
    this.activeId = id;
    if (next.large) {
      this.showLarge(next);
      this.emit("tabs");
      this.emit("active");
      this.updateWindowTitle();
      this.persist();
      return;
    }
    this.hideLarge();
    if (next.optionsVersion !== this.optionsVersion) {
      next.state = next.state!.update({ effects: reconfigureEffects(this.viewOptions(next.indent)) }).state;
      next.optionsVersion = this.optionsVersion;
    }
    this.view.setState(next.state!);
    const restoreScroll = () => {
      if (this.activeId !== id) return;
      this.view.scrollDOM.scrollTop = next.scrollTop;
      this.view.scrollDOM.scrollLeft = next.scrollLeft;
    };
    restoreScroll();
    requestAnimationFrame(restoreScroll);
    this.emit("tabs");
    this.emit("active");
    this.updateWindowTitle();
    void this.ensureDocLanguage(next);
    this.persist();
  }

  /** Re-detects the language of open files, e.g. after custom languages were registered. */
  /** Turns "follow file" on or off for a tab. A followed file is reloaded when it changes and the view stays at its end. */
  toggleFollow(doc: Doc): void {
    if (!doc.path) {
      toast(t("follow.needsFile"), "info");
      return;
    }
    doc.follow = !doc.follow;
    if (doc.large) {
      doc.large.viewer?.setFollow(doc.follow);
      this.emit("doc");
      return;
    }
    if (doc.follow) {
      if (this.isDirty(doc)) {
        doc.follow = false;
        toast(t("follow.unsaved"), "warning");
        return;
      }
      this.scrollToEnd(doc);
      this.followTimer ??= window.setInterval(() => void this.followTick(), 1000);
    }
    if (!this.docs.some((d) => d.follow) && this.followTimer !== undefined) {
      clearInterval(this.followTimer);
      this.followTimer = undefined;
    }
    this.emit("doc");
  }

  private scrollToEnd(doc: Doc): void {
    if (doc.id !== this.activeId) return;
    const end = this.view.state.doc.length;
    this.view.dispatch({ selection: EditorSelection.cursor(end), effects: EditorView.scrollIntoView(end, { y: "end" }) });
  }

  private async followTick(): Promise<void> {
    if (this.following) return;
    this.following = true;
    try {
      const docs = this.docs.filter((d) => d.follow && d.path && d.state);
      if (!docs.length) return;
      const mtimes = await api.fileMtimes(docs.map((d) => d.path!));
      for (let i = 0; i < docs.length; i++) {
        const doc = docs[i];
        const m = mtimes[i];
        if (m === null || m === doc.savedMtime) continue;
        if (this.isDirty(doc)) {
          doc.follow = false;
          toast(t("follow.stoppedUnsaved", { name: doc.title }), "warning");
          this.emit("doc");
          continue;
        }
        try {
          this.replaceContents(doc, await this.readFile(doc.path!));
          this.scrollToEnd(doc);
        } catch (e) {
          doc.follow = false;
          toast(`${doc.title}: ${errorMessage(e)}`, "error");
          this.emit("doc");
        }
      }
    } finally {
      this.following = false;
    }
  }

  async redetectLanguages(): Promise<void> {
    for (const d of this.docs) {
      if (!d.path || d.langManual) continue;
      const id = detectLanguage(d.path).id;
      if (id === d.langId) continue;
      d.langId = id;
      if (d.state || d.id === this.activeId) await this.ensureDocLanguage(d);
    }
    this.emit("doc");
  }

  private async autoDetect(): Promise<void> {
    const d = this.active;
    if (!d || d.path || d.langManual) return;
    const id = guessLanguage(this.textOf(d));
    if (id && id !== d.langId) await this.setLanguage(d, id, false);
  }

  // ---- large files -----------------------------------------------------------------

  /** Opens `doc` in the large-file viewer (with `enc` instead of the detected encoding when given). A viewer the tab already has is replaced only once the new one opened. */
  private async openLarge(doc: Doc, enc: Encoding | null = null): Promise<boolean> {
    try {
      await import("../ui/largeView"); // load the viewer code before it is needed synchronously
      const opened = await api.lfOpen(doc.path!, enc);
      this.disposeLarge(doc);
      doc.large = { opened, viewer: null };
      doc.encoding = opened.info.encoding;
      doc.eol = opened.info.eol;
      doc.langId = "plaintext";
      doc.state = null;
      return true;
    } catch (e) {
      toast(`${doc.title}: ${errorMessage(e)}`, "error");
      return false;
    }
  }

  /** The viewer of the active tab, when it is a large file. */
  largeViewer(): LargeViewer | null {
    return this.active?.large?.viewer ?? null;
  }

  private async showLarge(doc: Doc): Promise<void> {
    const { LargeViewer } = await import("../ui/largeView");
    this.hideLarge();
    const l = doc.large!;
    const host = document.getElementById("editor")!.parentElement!;
    l.viewer ??= new LargeViewer(host, l.opened, { onChange: () => this.emit("selection") });
    document.getElementById("editor")!.style.visibility = "hidden";
    l.viewer.setVisible(true);
    this.emit("selection");
  }

  private hideLarge(): void {
    for (const d of this.docs) d.large?.viewer?.setVisible(false);
    document.getElementById("editor")!.style.visibility = "";
  }

  private disposeLarge(doc: Doc): void {
    if (!doc.large) return;
    if (doc.large.viewer) doc.large.viewer.destroy();
    else void api.lfClose(doc.large.opened.id).catch(() => {});
    doc.large = null;
  }

  /** The language extension of a tab (loaded on demand), for editors other than the main one. */
  languageExtensionFor(doc: Doc): Promise<Extension> {
    return loadLanguage(getLanguage(doc.langId));
  }

  /** Replaces the whole content of a tab (one undoable change). No-op when the text is the same. */
  applyText(doc: Doc, text: string): void {
    const st = this.stateOf(doc);
    if (!st || st.doc.toString() === text) return;
    this.updateState(doc, { changes: { from: 0, to: st.doc.length, insert: text }, userEvent: "input.compare" });
    this.emit("tabs");
    this.updateWindowTitle();
    this.persist();
  }

  async ensureDocLanguage(doc: Doc): Promise<void> {
    const ext = await loadLanguage(getLanguage(doc.langId));
    if (!this.docs.includes(doc)) return;
    this.updateState(doc, { effects: compartments.language.reconfigure(ext) });
  }

  focus(): void {
    const other = this.focusTarget?.();
    if (other) other.focus();
    else this.view.focus();
  }

  /** Switches a Markdown tab between edit, split and read view (remembered per tab and in the session). */
  setMdView(doc: Doc, view: MdView): void {
    if (doc.mdView === view) return;
    doc.mdView = view;
    if (doc.id === this.activeId) this.emit("view");
    this.persist();
  }

  nextTab(dir: 1 | -1): void {
    if (this.docs.length < 2) return;
    const i = this.docs.findIndex((d) => d.id === this.activeId);
    void this.activate(this.docs[(i + dir + this.docs.length) % this.docs.length].id);
  }

  moveTab(from: number, to: number): void {
    const [d] = this.docs.splice(from, 1);
    this.docs.splice(to, 0, d);
    this.emit("tabs");
    this.persist();
  }

  updateWindowTitle(): void {
    const d = this.active;
    const title = d ? `${this.isDirty(d) ? "● " : ""}${d.title} — Nimble Newt` : "Nimble Newt";
    document.title = title;
    void getCurrentWindow().setTitle(title).catch(() => {});
  }

  goTo(line: number, column: number): void {
    const st = this.view.state;
    const l = st.doc.line(Math.max(1, Math.min(st.doc.lines, line)));
    const pos = l.from + Math.max(0, Math.min(l.length, column));
    this.view.dispatch({ selection: EditorSelection.cursor(pos), effects: EditorView.scrollIntoView(pos, { y: "center" }) });
    this.view.focus();
  }

  selectRange(line: number, column: number, length: number): void {
    const st = this.view.state;
    const l = st.doc.line(Math.max(1, Math.min(st.doc.lines, line)));
    const from = l.from + Math.min(l.length, column);
    this.view.dispatch({ selection: EditorSelection.range(from, Math.min(st.doc.length, from + length)), effects: EditorView.scrollIntoView(from, { y: "center" }) });
    this.view.focus();
  }

  // ---- saving ------------------------------------------------------------------

  /**
   * Saves a tab. Unless `skipCheck` is set, the backend refuses to overwrite a file that changed on disk
   * since it was opened; the user then chooses between overwriting and reloading. Text the encoding
   * cannot hold is refused too, unless `allowLossy`; the user then picks UTF-8, saving anyway or cancel.
   */
  async save(doc: Doc, skipCheck = false, allowLossy = false): Promise<boolean> {
    if (doc.large) {
      toast(t("large.readOnly"), "info");
      return true;
    }
    if (!doc.path) return this.saveAs(doc);
    if (!this.stateOf(doc)) return true;
    await this.applyEditorConfigRules(doc);
    const st = this.stateOf(doc);
    if (!st) return true;
    const snapshot = st.doc;
    try {
      const r = await api.saveFile(doc.path, snapshot.toString(), doc.encoding, doc.eol, expectedMtime(doc, skipCheck), allowLossy);
      doc.savedDoc = snapshot;
      doc.savedMtime = r.mtimeMs;
      doc.diskEncoding = doc.encoding;
      doc.forceDirty = false;
      doc.missing = false;
      doc.ecRestore = null;
      if (r.lossy) toast(t("toast.lossySave", { encoding: doc.encoding }), "warning");
      this.emit("tabs");
      this.updateWindowTitle();
      this.persist();
      return true;
    } catch (e) {
      if (isConflict(e)) return this.resolveSaveConflict(doc);
      if (isLossy(e)) return this.resolveLossySave(doc, skipCheck);
      toast(t("toast.saveFailed", { name: doc.title, error: errorMessage(e) }), "error");
      return false;
    }
  }

  private async resolveSaveConflict(doc: Doc): Promise<boolean> {
    const choice = await openSheet<"overwrite" | "reload" | "cancel">({
      title: t("conflict.title", { name: doc.title }),
      alert: true,
      body: h("p", {}, t("conflict.message")),
      dismissValue: "cancel",
      choices: [
        { value: "cancel", label: t("common.cancel") },
        { value: "reload", label: t("conflict.reload") },
        { value: "overwrite", label: t("conflict.overwrite"), kind: "danger" },
      ],
    });
    if (choice === "overwrite") return this.save(doc, true);
    if (choice === "reload") {
      try {
        this.replaceContents(doc, await this.readFile(doc.path!));
      } catch (e) {
        toast(errorMessage(e), "error");
      }
    }
    return false;
  }

  private async resolveLossySave(doc: Doc, skipCheck: boolean): Promise<boolean> {
    const choice = await openSheet<LossyChoice>({
      title: t("lossy.title", { encoding: doc.encoding }),
      alert: true,
      body: h("p", {}, t("lossy.message", { name: doc.title, encoding: doc.encoding })),
      dismissValue: "cancel",
      choices: [
        { value: "cancel", label: t("common.cancel") },
        { value: "anyway", label: t("lossy.anyway"), kind: "danger" },
        { value: "utf8", label: t("lossy.utf8"), kind: "primary" },
      ],
    });
    const plan = lossyPlan(choice);
    if (!plan) return false;
    if (plan.encoding) this.setEncoding(doc, plan.encoding);
    return this.save(doc, skipCheck, plan.allowLossy);
  }

  async saveAs(doc: Doc): Promise<boolean> {
    const path = await saveDialog({ title: t("dialog.saveAs"), defaultPath: doc.path ?? doc.title });
    if (!path) return false;
    const prev = { path: doc.path, title: doc.title, eol: doc.eol, encoding: doc.encoding, indent: doc.indent, editorconfig: doc.editorconfig };
    doc.path = path;
    doc.title = basename(path);
    // An untitled tab has no file that a conversion could surprise: the config of the folder it is saved into applies in full.
    if (prev.path === null) await this.adoptForNewFile(doc);
    if (!doc.langManual) {
      const def = detectLanguage(path);
      if (def.id !== doc.langId) await this.setLanguage(doc, def.id, false);
    }
    // A new path has nothing on disk to conflict with (the dialog already confirmed any overwrite).
    if (!(await this.save(doc, true))) {
      doc.path = prev.path;
      doc.title = prev.title;
      doc.eol = prev.eol;
      doc.encoding = prev.encoding;
      doc.editorconfig = prev.editorconfig;
      if (doc.indent !== prev.indent) {
        doc.indent = prev.indent;
        this.applyOptions(doc);
      }
      return false;
    }
    this.addRecent(path);
    if (prev.path && prev.path !== path) void api.mdForget(prev.path).catch(() => {});
    this.emit("tabs");
    this.emit("active");
    this.updateWindowTitle();
    return true;
  }

  async saveAll(): Promise<boolean> {
    for (const d of [...this.docs]) if (this.isDirty(d) && !(await this.save(d))) return false;
    return true;
  }

  // ---- closing -------------------------------------------------------------------

  async close(id: string): Promise<boolean> {
    const doc = this.docs.find((d) => d.id === id);
    if (!doc) return true;
    if (this.isDirty(doc)) {
      const choice = await openSheet<"save" | "discard" | "cancel">({
        title: t("close.title", { name: doc.title }),
        alert: true,
        body: h("p", {}, t("close.message")),
        dismissValue: "cancel",
        choices: [
          { value: "discard", label: t("close.discard"), kind: "danger" },
          { value: "cancel", label: t("common.cancel") },
          { value: "save", label: t("common.save"), kind: "primary" },
        ],
      });
      if (choice === "cancel") return false;
      if (choice === "save" && !(await this.save(doc))) return false;
    }
    this.removeDoc(doc);
    return true;
  }

  private removeDoc(doc: Doc): void {
    const i = this.docs.indexOf(doc);
    if (doc.path) {
      this.closed.push({ path: doc.path });
      if (this.closed.length > 20) this.closed.shift();
      // The Markdown view's rights for this document (local images, consent for remote ones) end with the tab.
      void api.mdForget(doc.path).catch(() => {});
    }
    this.disposeLarge(doc);
    this.docs.splice(i, 1);
    void api.bufferDelete(doc.id).catch(() => {});
    if (doc.id === this.activeId) {
      this.activeId = null;
      if (this.docs.length === 0) this.newDoc();
      else void this.activate(this.docs[Math.min(i, this.docs.length - 1)].id);
    }
    this.emit("tabs");
    this.persist();
  }

  async closeMany(ids: string[]): Promise<boolean> {
    for (const id of ids) if (!(await this.close(id))) return false;
    return true;
  }

  closeOthers(id: string): Promise<boolean> {
    return this.closeMany(this.docs.filter((d) => d.id !== id).map((d) => d.id));
  }

  closeRightOf(id: string): Promise<boolean> {
    const i = this.docs.findIndex((d) => d.id === id);
    return this.closeMany(this.docs.slice(i + 1).map((d) => d.id));
  }

  async reopenClosed(): Promise<void> {
    const c = this.closed.pop();
    if (c) await this.openPaths([c.path]);
  }

  // ---- encoding, line endings, language ---------------------------------------------

  setEol(doc: Doc, eol: Eol): void {
    if (doc.eol === eol) return;
    if (doc.large) return void toast(t("large.readOnly"), "info");
    doc.eol = eol;
    doc.forceDirty = true;
    this.emit("doc");
    this.emit("tabs");
    this.persist();
  }

  /** "Convert to": the text stays, the next save writes it in `enc`. */
  setEncoding(doc: Doc, enc: Encoding): void {
    if (doc.encoding === enc) return;
    if (doc.large) return void toast(t("large.readOnly"), "info");
    doc.encoding = enc;
    doc.forceDirty = true;
    this.emit("doc");
    this.emit("tabs");
    this.persist();
  }

  /** "Reopen with": discards the text and decodes the file again. A large file reopens in the viewer, never whole. */
  async reopenWithEncoding(doc: Doc, enc: Encoding): Promise<void> {
    if (!doc.path) return;
    if (doc.large) {
      if (!(await this.openLarge(doc, enc))) return;
      if (doc.id === this.activeId) await this.showLarge(doc);
      this.emit("tabs");
      this.emit("doc");
      this.persist();
      return;
    }
    if (this.isDirty(doc) && !(await confirmSheet(t("reopen.title"), t("reopen.message"), t("reopen.confirm"), true))) return;
    try {
      this.replaceContents(doc, await api.openFileAs(doc.path, enc, settings.value.defaultEol));
    } catch (e) {
      toast(errorMessage(e), "error");
    }
  }

  /** Reads the file of an open tab again when the tab has no unsaved changes (a program of ours wrote the file). A tab with changes is left alone: the usual conflict message follows when it is saved. */
  async reloadClean(path: string): Promise<void> {
    const doc = this.docs.find((d) => d.path === path && this.stateOf(d) && !d.large);
    if (!doc || this.isDirty(doc)) return;
    try {
      this.replaceContents(doc, await this.readFile(path));
    } catch {
      // The file is gone or unreadable: the external-change check says so.
    }
  }

  private replaceContents(doc: Doc, f: OpenedFile): void {
    const st = this.stateOf(doc);
    if (!st) return;
    this.updateState(doc, { changes: { from: 0, to: st.doc.length, insert: f.text }, selection: { anchor: Math.min(st.selection.main.head, f.text.length) } });
    doc.encoding = f.encoding;
    doc.diskEncoding = f.encoding;
    doc.eol = f.eol;
    if (f.editorconfig) {
      doc.editorconfig = f.editorconfig;
      doc.ecRestore = null;
      this.adoptEditorConfig(doc, f.text, f.size, false);
    }
    doc.savedDoc = this.stateOf(doc)!.doc;
    doc.savedMtime = f.mtimeMs;
    doc.forceDirty = false;
    doc.missing = false;
    this.emit("tabs");
    this.emit("doc");
    this.updateWindowTitle();
    this.persist();
  }

  async setLanguage(doc: Doc, langId: string, manual = true): Promise<void> {
    doc.langId = langId;
    if (manual) doc.langManual = true;
    await this.ensureDocLanguage(doc);
    this.emit("doc");
    this.persist();
  }

  setIndent(doc: Doc, indent: Indent): void {
    doc.indent = indent;
    this.applyOptions(doc);
    this.emit("doc");
    this.persist();
  }

  // ---- external changes -----------------------------------------------------------------

  async checkExternal(): Promise<void> {
    if (this.checking) return;
    this.checking = true;
    try {
      const cand = this.docs.filter((d) => d.path && d.state);
      if (!cand.length) return;
      const mtimes = await api.fileMtimes(cand.map((d) => d.path!));
      for (let i = 0; i < cand.length; i++) {
        const doc = cand[i];
        const m = mtimes[i];
        if (!this.docs.includes(doc)) continue;
        if (doc.follow && m !== null && !this.isDirty(doc)) continue; // the follow timer reloads it
        if (m === null) {
          if (!doc.missing) {
            doc.missing = true;
            doc.forceDirty = true;
            toast(t("toast.deleted", { name: doc.title }), "warning");
            this.emit("tabs");
          }
          continue;
        }
        if (m === doc.savedMtime && !doc.missing) continue;
        const dirty = this.isDirty(doc);
        const choice = await openSheet<"reload" | "keep">({
          title: t("external.title", { name: doc.title }),
          alert: true,
          body: h("p", {}, dirty ? t("external.messageDirty") : t("external.message")),
          dismissValue: "keep",
          choices: [
            { value: "keep", label: t("external.keep") },
            { value: "reload", label: t("external.reload"), kind: dirty ? "danger" : "primary" },
          ],
        });
        if (choice === "reload") {
          try {
            this.replaceContents(doc, await this.readFile(doc.path!));
          } catch (e) {
            toast(errorMessage(e), "error");
          }
        } else {
          doc.savedMtime = m;
          doc.missing = false;
          doc.forceDirty = true;
          this.emit("tabs");
        }
      }
    } finally {
      this.checking = false;
    }
  }

  // ---- session -----------------------------------------------------------------------------

  /** Writes unsaved buffers and tab metadata. Only changed buffers are rewritten. */
  async persistNow(): Promise<void> {
    if (!settings.value.restoreSession) {
      await api.sessionSave({ tabs: [], active: null }).catch(() => {});
      return;
    }
    this.captureLive();
    try {
      for (const d of this.docs) {
        const st = this.stateOf(d);
        if (!st) continue;
        if (!d.path || this.isDirty(d)) {
          if (d.written !== st.doc) {
            await api.bufferWrite(d.id, st.doc.toString());
            d.written = st.doc;
          }
        } else if (d.written) {
          await api.bufferDelete(d.id);
          d.written = null;
        }
      }
      await api.sessionSave({
        active: this.activeId,
        tabs: this.docs.map((d) => ({
          id: d.id,
          path: d.path,
          title: d.title,
          encoding: d.encoding,
          diskEncoding: d.diskEncoding,
          eol: d.eol,
          language: d.langManual ? d.langId : null,
          dirty: this.isDirty(d),
          selectionAnchor: d.anchor,
          selectionHead: d.head,
          scrollTop: d.scrollTop,
          scrollLeft: d.scrollLeft,
          savedMtimeMs: d.savedMtime,
          bookmarks: this.stateOf(d) ? bookmarkedLines(this.stateOf(d)!) : d.bookmarks,
          mdView: d.mdView === "edit" ? null : d.mdView,
          spellLang: d.spellLang,
        })),
      });
    } catch (e) {
      console.error("session save failed", e);
    }
  }

  async flush(): Promise<void> {
    this.persist.cancel();
    await this.persistNow();
  }

  /** Rebuilds tabs from the session store. Clean file tabs are read lazily when first shown. */
  async restore(tabs: RestoredTab[], active: string | null): Promise<void> {
    const built = await Promise.all(
      tabs.map(async (m): Promise<Doc | null> => {
        const common = {
          id: m.id, path: m.path, title: m.title,
          encoding: m.encoding ?? settings.value.defaultEncoding,
          diskEncoding: m.diskEncoding ?? m.encoding ?? settings.value.defaultEncoding,
          eol: m.eol ?? settings.value.defaultEol,
          langId: m.language ?? undefined, langManual: !!m.language,
          anchor: m.selectionAnchor, head: m.selectionHead,
          scrollTop: m.scrollTop, scrollLeft: m.scrollLeft, savedMtime: m.savedMtimeMs,
          bookmarks: m.bookmarks ?? [],
          mdView: parseMdView(m.mdView),
          spellLang: parseTabLang(m.spellLang, null),
        };
        if (m.buffer !== null) {
          let savedDoc: Text | null = null;
          let editorconfig: EditorConfigInfo | null = null;
          if (m.path) {
            try {
              const opened = await api.openFile(m.path, "LF", settings.value.editorconfig);
              savedDoc = toText(opened.text);
              editorconfig = opened.editorconfig ?? null;
            } catch {
              savedDoc = null;
            }
          }
          const doc = this.buildDoc({ ...common, text: m.buffer, savedDoc, editorconfig });
          doc.forceDirty = m.dirty && (!!m.path && (!savedDoc || doc.state!.doc.eq(savedDoc)));
          doc.missing = !!m.path && !savedDoc;
          doc.written = doc.state!.doc;
          return doc;
        }
        if (!m.path) return null;
        const doc = this.buildDoc({ ...common, text: "" });
        doc.state = null;
        doc.savedDoc = null;
        if (!m.language) doc.langId = detectLanguage(m.path).id;
        return doc;
      }),
    );
    this.docs = built.filter((d): d is Doc => d !== null);
    const target = this.docs.find((d) => d.id === active) ?? this.docs[0];
    this.emit("tabs");
    if (target) await this.activate(target.id);
  }
}

export const workspace = new Workspace();
