import { isolateHistory, redo, undo } from "@codemirror/commands";
import { Annotation, ChangeSet, EditorSelection, EditorState, Prec, StateEffect, Text, Transaction, type Extension, type TransactionSpec } from "@codemirror/state";
import { EditorView, type ViewUpdate } from "@codemirror/view";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { bookmarkEffects, bookmarkedLines, setBookmarkEffect } from "../editor/bookmarks";
import { compartments, languageExtension, makeState, onEditorUpdate, reconfigureEffects, setCompletionExtension, setMinimapExtension, type ViewOptions } from "../editor/setup";
import { api, errorMessage, type Encoding, type Eol, type LargeEditState, type LargeOpened, type OpenedFile, type RestoredTab } from "../lib/api";
import { isLargeFailure } from "../lib/largeEdit";
import { debounce, h } from "../lib/dom";
import { adoptable, mergeIndent, pendingConversion, saveChanges, shapeOf, type EditorConfigInfo } from "../lib/editorconfig";
import { t } from "../lib/i18n";
import { guessLanguage } from "../lib/guess";
import { detectFromShebang, detectLanguage, getLanguage, type LanguageDef } from "../lib/languages";
import { basename, detectIndent, nextUntitledName, pushRecent, type Indent } from "../lib/logic";
import { expectedMtime, isConflict } from "../lib/saveConflict";
import { isLossy, lossyPlan, type LossyChoice } from "../lib/saveLossy";
import { parseMdView, type MdView } from "../lib/mdView";
import { cycleTab, diffRange, otherSide, parseSplit, replacementFor, type Orientation, type Side, type SplitMeta } from "../lib/sides";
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
  /** Set for files opened in the large-file viewer instead of the editor; `edit` says whether it has unsaved edits. */
  large: { opened: LargeOpened; viewer: LargeViewer | null; edit: LargeEditState } | null;
  /** How the tab is shown when it is Markdown: editor only, editor and rendered view, or rendered view only. */
  mdView: MdView;
  /** What the `.editorconfig` files said about the file when it was last read or saved; `null` when not used. */
  editorconfig: EditorConfigInfo | null;
  /** The line ending and encoding the file had before a config set them without changing the file (see `adoptable`); put back when EditorConfig is switched off. */
  ecRestore: { eol?: Eol; encoding?: Encoding } | null;
  /** The spell checking dictionary picked for this tab, or "off"; `null` follows the setting. */
  spellLang: string | null;
}

/** "view": the Markdown view (edit / split / read) of the active tab changed. "git": the Git status of a tab (branch, markers) changed. "spell": what is spell checked in a tab changed. "split": the split view is about to open (other views of the editor area make room). */
export type ChangeKind = "tabs" | "active" | "doc" | "selection" | "settings" | "view" | "git" | "spell" | "split";
type Listener = (kind: ChangeKind) => void;

/** Marks a change that one of two views of a tab passes on to the other: it is not passed back, and no filter runs on it a second time. */
const syncAnnotation = Annotation.define<boolean>();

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

/** What the split view code gives the workspace: the shape of the split (for the session) and a way to take it down. */
export interface SplitHost {
  layout(): { orientation: Orientation; ratio: number | null };
  /** Takes the split down. `keepId` is the tab that stays, in the one editor that is left. */
  close(keepId: string | null): void;
  /** Opens the split as the session had it. */
  restore(meta: SplitMeta): Promise<void>;
}

export class Workspace {
  docs: Doc[] = [];
  /** The editor of the first side: left, or top when the split is stacked. Always there; without a split it is the only one. */
  primary!: EditorView;
  /** The editor of the second side (right or bottom), when there is a split. */
  secondary: EditorView | null = null;
  /** The tab shown on each side. Without a split the second is `null`; with one, no tab is large and none is shown as Markdown only. */
  sideDoc: [string | null, string | null] = [null, null];
  /** The side that has the focus. It decides which tab is "the active tab": the status bar, the commands and the window title follow it. */
  focusSide: Side = 0;
  /** Both sides show one tab. The first editor then holds the tab's text and its undo history; the second is a copy that passes its edits on. */
  mirror = false;
  splitHost: SplitHost | null = null;
  /** Reads of tabs that fill a side after the tab it showed was closed: moving tabs about waits for them. */
  private loading: Promise<unknown> = Promise.resolve();
  /** The tab being read for each side, so that the other side does not take the same one. */
  private pendingFor: [string | null, string | null] = [null, null];
  /** Bumped when pending reads are given up (the split went away): a read that lands later does nothing. */
  private refillGen = 0;
  /** How long moving a tab waits for a side that is still reading its tab. */
  busyTimeoutMs = 5000;
  /** The copy is made equal to the real editor when this is set (a resync is queued): once, however often it is asked for. */
  private resyncQueued = false;
  private resyncing = false;
  /** Compares the two texts in full a moment after the last change, while a tab is on both sides (per key only their sizes are compared). */
  private readonly verifyCopy = debounce(() => this.verifyCopyNow(), 300);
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

  /** The tab of the side that has the focus. */
  get activeId(): string | null {
    return this.sideDoc[this.focusSide];
  }
  set activeId(id: string | null) {
    this.sideDoc[this.focusSide] = id;
  }

  get active(): Doc | null {
    return this.docs.find((d) => d.id === this.activeId) ?? null;
  }

  get split(): boolean {
    return this.secondary !== null;
  }

  /** The editor that holds the text of the active tab. With two views of one tab it is the first one, whichever has the focus. */
  get view(): EditorView {
    return this.focusSide === 1 && this.secondary && !this.mirror ? this.secondary : this.primary;
  }

  /** The editor that has the keyboard focus (the last one that had it while focus is elsewhere, such as the palette). */
  focusedView(): EditorView {
    return this.focusSide === 1 && this.secondary ? this.secondary : this.primary;
  }

  private viewOf(side: Side): EditorView {
    return side === 1 ? this.secondary! : this.primary;
  }

  /** The editor that holds the text of `doc` right now, `null` when the tab is not on a side. */
  private liveView(doc: Doc): EditorView | null {
    if (this.sideDoc[0] === doc.id) return this.primary;
    if (this.sideDoc[1] === doc.id && this.secondary) return this.secondary;
    return null;
  }

  /** The tab an editor shows. */
  docOfView(view: EditorView): Doc | null {
    const side = view === this.primary ? 0 : view === this.secondary ? 1 : null;
    return side === null ? null : (this.docs.find((d) => d.id === this.sideDoc[side]) ?? null);
  }

  /** The editors of the sides, for work that must reach all of them. */
  sideViews(): EditorView[] {
    return this.secondary ? [this.primary, this.secondary] : [this.primary];
  }

  /** The tabs that are on a side right now. */
  shownDocs(): Doc[] {
    const ids = new Set(this.split ? this.sideDoc : [this.sideDoc[0]]);
    return this.docs.filter((d) => ids.has(d.id));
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
    this.primary = new EditorView({ parent, state: EditorState.create({ doc: "" }) });
    onEditorUpdate((u) => this.onUpdate(u));
    this.primary.scrollDOM.addEventListener("scroll", () => this.persist(), { passive: true });
    this.primary.dom.addEventListener("focusin", () => this.setFocusSide(0));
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
        this.applyOptionsShown();
        this.emit("settings");
      }
    });
  }

  /** Loads the minimap code on first use and switches it on for the open tabs. */
  async ensureMinimap(): Promise<void> {
    const m = await import("../editor/minimap");
    setMinimapExtension(m.minimap());
    this.optionsVersion++;
    this.applyOptionsShown();
    this.emit("settings");
  }

  /** Loads word completion (a sizeable part of CodeMirror) after the first paint instead of at start-up. */
  async ensureCompletion(): Promise<void> {
    const m = await import("../editor/wordCompletion");
    setCompletionExtension(m.wordCompletion());
    this.optionsVersion++;
    this.applyOptionsShown();
  }

  // ---- state helpers ------------------------------------------------------

  /** Current editor state of a doc (the live one for a tab that is on a side). */
  stateOf(doc: Doc): EditorState | null {
    if (doc.large) return null;
    return this.liveView(doc)?.state ?? doc.state;
  }

  textOf(doc: Doc): string {
    return this.stateOf(doc)?.doc.toString() ?? "";
  }

  isDirty(doc: Doc): boolean {
    if (doc.large) return doc.large.edit.dirty;
    if (doc.forceDirty) return true;
    const st = this.stateOf(doc);
    if (!st) return false;
    if (!doc.savedDoc) return st.doc.length > 0;
    return !st.doc.eq(doc.savedDoc);
  }

  private readonly documentVersions = new WeakMap<Doc, number>();

  documentVersion(doc: Doc): number {
    return this.documentVersions.get(doc) ?? 0;
  }

  private markDocumentChanged(doc: Doc): void {
    this.documentVersions.set(doc, this.documentVersion(doc) + 1);
  }

  /** Applies a change to a tab's editor state, whether the tab is shown or not. */
  updateState(doc: Doc, spec: TransactionSpec): void {
    const view = this.liveView(doc);
    if (view) {
      view.dispatch(spec);
      // The copy of a tab that is shown twice gets the text through the first editor; the rest (language, margin markers, ...) goes to it here.
      if (this.mirror && view === this.primary && this.secondary && spec.effects) this.secondary.dispatch({ effects: spec.effects });
    } else if (doc.state) {
      const change = doc.state.update(spec);
      doc.state = change.state;
      if (change.docChanged) this.markDocumentChanged(doc);
    }
  }

  private applyOptions(doc: Doc | null): void {
    if (!doc) return;
    this.updateState(doc, { effects: reconfigureEffects(this.viewOptions(doc.indent)) });
    doc.optionsVersion = this.optionsVersion;
  }

  /** The settings changed: every tab that is on a side gets them at once (the others when they are shown). */
  private applyOptionsShown(): void {
    for (const d of this.shownDocs()) this.applyOptions(d);
  }

  // ---- the two sides ---------------------------------------------------------

  /** What an editor shows while it has no tab (its tab is being read): empty, and nothing can be typed in it, so no text goes into no tab. */
  placeholderState(): EditorState {
    return EditorState.create({ doc: "", extensions: [EditorState.readOnly.of(true), EditorView.editable.of(false), EditorState.changeFilter.of(() => false)] });
  }

  private showPlaceholder(side: Side): void {
    this.sideDoc[side] = null;
    this.viewOf(side).setState(this.placeholderState());
  }

  /** The extra rules of the copy of a tab: it records nothing in its own history, and an undo from the system goes to the real editor. */
  private copyExtras(): Extension {
    return [
      Prec.highest(EditorState.transactionExtender.of(() => ({ annotations: Transaction.addToHistory.of(false) }))),
      Prec.highest(
        EditorView.domEventHandlers({
          beforeinput: (e) => {
            if (e.inputType !== "historyUndo" && e.inputType !== "historyRedo") return false;
            e.preventDefault();
            this.runHistory(e.inputType === "historyUndo" ? undo : redo);
            return true;
          },
        }),
      ),
    ];
  }

  /** The changes that turn the text `from` into the text `to`, as one replacement. */
  private diffChanges(from: Text, to: Text): ChangeSet {
    const d = diffRange(from.toString(), to.toString());
    return d ? ChangeSet.of(d, from.length) : ChangeSet.empty(from.length);
  }

  /** Different size or number of lines: the two texts differ, and this costs nothing to find out. */
  private shapeDiffers(a: Text, b: Text): boolean {
    return a.length !== b.length || a.lines !== b.lines;
  }

  /** The full comparison of the two views of a tab, run a little after the last change: a difference that the cheap check cannot see is put right. */
  private verifyCopyNow(): void {
    const copy = this.secondary;
    if (!this.mirror || !copy || copy.state.doc.eq(this.primary.state.doc)) return;
    console.warn("nimble-newt: the two views of a tab differed, the second was made equal to the first");
    this.resyncCopy();
  }

  private queueResync(): void {
    if (this.resyncQueued) return;
    this.resyncQueued = true;
    queueMicrotask(() => {
      this.resyncQueued = false;
      this.resyncCopy();
    });
  }

  /**
   * Makes the copy equal to the real editor, which is the one source of the text and is never written from the copy: by passing on the
   * difference (the copy's cursor, folds and search stay), or by taking the real editor's state when that fails. A copy that is in the
   * middle of an update, or a resync that is already running, queues it for just after.
   */
  private resyncCopy(): void {
    const copy = this.secondary;
    if (!this.mirror || !copy) return;
    if (this.resyncing) return this.queueResync();
    this.resyncing = true;
    try {
      const target = this.primary.state.doc;
      const diff = this.diffChanges(copy.state.doc, target);
      if (!diff.empty) copy.dispatch({ changes: diff, annotations: syncAnnotation.of(true), filter: false });
      // A copy that was in the middle of an update refuses the dispatch without saying so.
      if (!copy.state.doc.eq(target)) throw new RangeError("the copy did not take the difference");
    } catch {
      try {
        const head = Math.min(copy.state.selection.main.head, this.primary.state.doc.length);
        copy.setState(this.primary.state.update({ selection: EditorSelection.cursor(head) }).state);
        copy.dispatch({ effects: StateEffect.appendConfig.of(this.copyExtras()) });
      } catch {
        this.queueResync();
      }
    } finally {
      this.resyncing = false;
    }
  }

  /**
   * A change of the copy that could not be put on the real editor's text (which never happens as far as is known) is kept in a new
   * tab, and the user is told. The real editor is not touched.
   */
  private recover(text: string): void {
    const from = this.docs.find((d) => d.id === this.sideDoc[0]);
    const name = from?.title ?? "";
    const doc = this.newDoc(text, false);
    doc.title = t("split.recovered", { name });
    toast(t("split.recoveredNotice", { name, recovered: doc.title }), "warning", 10000);
    this.emit("tabs");
  }

  /** Undo or Redo: the text and its history are in the real editor; the view that has the focus follows the change. */
  runHistory(cmd: (v: EditorView) => boolean): boolean {
    const ok = cmd(this.view);
    const copy = this.secondary;
    if (this.mirror && this.focusSide === 1 && copy) {
      const head = Math.min(this.primary.state.selection.main.head, copy.state.doc.length);
      copy.dispatch({ selection: EditorSelection.cursor(head), effects: EditorView.scrollIntoView(head, { y: "nearest" }) });
    }
    return ok;
  }

  /** Called by the split view code when the editor of the second side exists. It is empty until `fillSecondary` gives it a tab. */
  attachSecondary(view: EditorView): void {
    this.secondary = view;
    view.dom.addEventListener("focusin", () => this.setFocusSide(1));
    view.scrollDOM.addEventListener("scroll", () => this.persist(), { passive: true });
  }

  /** Gives a new second editor its tab: a copy of the first side's tab (`id` is `null` or the same tab), or another tab. `false` when that tab cannot be shown there. */
  async fillSecondary(id: string | null): Promise<boolean> {
    const second = this.secondary;
    const first = this.docs.find((d) => d.id === this.sideDoc[0]);
    if (!second || !first || first.large) return false;
    // Both sides are editors now: a Markdown tab in its Split or Read view goes back to the editor, before anything else is announced.
    if (first.mdView !== "edit") this.setMdView(first, "edit");
    if (id === null || id === first.id) {
      second.setState(this.primary.state);
      this.sideDoc[1] = first.id;
      this.mirror = true;
      second.dispatch({ effects: StateEffect.appendConfig.of(this.copyExtras()) });
      return true;
    }
    this.showPlaceholder(1);
    return this.showOnSide(1, id);
  }

  /**
   * The editor of the second side is about to go (or already did): the tab of `keepId` stays in the first editor, and what the other
   * side showed goes back to being an ordinary background tab with all its text. No text is dropped: every tab's state is kept first.
   */
  endSplit(keepId: string | null): void {
    if (!this.secondary) return;
    if (this.mirror) this.captureLiveSide(0);
    else {
      this.releaseSide(0);
      this.releaseSide(1);
    }
    const keep = keepId ? this.docs.find((d) => d.id === keepId) : null;
    const wasFirst = keep && this.sideDoc[0] === keep.id;
    this.secondary = null;
    this.mirror = false;
    this.verifyCopy.cancel();
    this.focusSide = 0;
    this.sideDoc = [keep ? keep.id : null, null];
    this.pendingFor = [null, null];
    this.refillGen++;
    if (keep && !wasFirst && keep.state && !keep.large) {
      // The tab that stays was on the second side: the first editor takes it over.
      this.primary.setState(keep.state);
      this.restoreScroll(0, keep);
    } else if (!keep) {
      // No tab stays (it was closed): the editor must not go on showing text that belongs to no tab. A tab is shown next (see `ensureActive`).
      this.primary.setState(this.placeholderState());
    }
    this.emit("tabs");
    this.emit("active");
    this.updateWindowTitle();
    this.persist();
  }

  /** The side whose editor gets the keyboard focus. The tab of that side becomes the active one. */
  setFocusSide(side: Side): void {
    if (side === this.focusSide || (side === 1 && !this.secondary)) return;
    const sameTab = this.mirror;
    this.focusSide = side;
    if (sameTab) {
      this.emit("selection");
    } else {
      this.emit("tabs");
      this.emit("active");
      this.updateWindowTitle();
    }
    this.persist();
  }

  /** Moves the keyboard focus to the other side (does nothing without a split). */
  focusOtherSide(): void {
    if (!this.secondary) return;
    this.setFocusSide(otherSide(this.focusSide));
    this.focus();
  }

  /** The tab goes into the editor of `side`, in place of what it showed (that stays open as a tab). The tab must not be on the other side. */
  private swapIn(side: Side, next: Doc): void {
    this.releaseSide(side);
    const view = this.viewOf(side);
    if (next.optionsVersion !== this.optionsVersion) {
      next.state = next.state!.update({ effects: reconfigureEffects(this.viewOptions(next.indent)) }).state;
      next.optionsVersion = this.optionsVersion;
    }
    this.sideDoc[side] = next.id;
    // Two editors and the Markdown view share the space: a tab that goes on a side is shown as the editor.
    if (this.split && next.mdView !== "edit") this.setMdView(next, "edit");
    view.setState(next.state!);
    this.restoreScroll(side, next);
    void this.ensureDocLanguage(next);
  }

  private restoreScroll(side: Side, doc: Doc): void {
    const view = this.viewOf(side);
    const restore = () => {
      if (this.sideDoc[side] !== doc.id) return;
      view.scrollDOM.scrollTop = doc.scrollTop;
      view.scrollDOM.scrollLeft = doc.scrollLeft;
    };
    restore();
    requestAnimationFrame(restore);
  }

  /**
   * Saves what the editor of `side` knows about its tab (text, undo history, cursor, scroll) into the tab, so the editor can show another one.
   * When the first side leaves a tab that the second side shows too, the copy becomes the real editor of it: nothing is lost.
   */
  private releaseSide(side: Side): void {
    const doc = this.docs.find((d) => d.id === this.sideDoc[side]);
    if (this.mirror && this.secondary) {
      if (side === 0) {
        this.captureLiveSide(0);
        const st = this.primary.state;
        if (doc) doc.state = st;
        this.secondary.setState(st.update({ selection: this.secondary.state.selection }).state);
      }
      this.mirror = false;
      this.verifyCopy.cancel();
      return;
    }
    if (!doc || doc.large) return;
    doc.state = this.viewOf(side).state;
    this.captureLiveSide(side);
  }

  private captureLiveSide(side: Side): void {
    const d = this.docs.find((x) => x.id === this.sideDoc[side]);
    if (!d || d.large || (side === 1 && !this.secondary)) return;
    const view = this.viewOf(side);
    const m = view.state.selection.main;
    d.anchor = m.anchor;
    d.head = m.head;
    d.scrollTop = view.scrollDOM.scrollTop;
    d.scrollLeft = view.scrollDOM.scrollLeft;
  }

  /** Shows the tab on a side (the second editor must exist for side 1). `false` when it cannot be shown there: a large file, or a tab the other side shows. */
  async showOnSide(side: Side, id: string, opts: { ifEmpty?: boolean } = {}): Promise<boolean> {
    const next = this.docs.find((d) => d.id === id);
    if (!next || (side === 1 && !this.secondary)) return false;
    if (this.sideDoc[otherSide(side)] === id && this.split) return false;
    if (!(await this.ensureLoaded(next)) || next.large || !next.state) return false;
    // Things may have moved while a file was read.
    if (!this.docs.includes(next) || (this.sideDoc[otherSide(side)] === id && this.split) || (side === 1 && !this.secondary)) return false;
    // Something else was put on the side while the file was read: that wins.
    if (opts.ifEmpty && this.sideDoc[side] !== null) return true;
    if (this.sideDoc[side] !== id) this.swapIn(side, next);
    this.emit("tabs");
    if (side === this.focusSide) {
      this.emit("active");
      this.updateWindowTitle();
    }
    this.persist();
    return true;
  }

  /** Puts a tab that is not large on the other side than `side`'s own, without moving the focus. The caller makes sure there is a split. */
  async moveToSide(id: string, side: Side): Promise<boolean | "busy"> {
    // A side whose tab was closed may still be reading its replacement: let that finish first, so no side is without a tab.
    if (!(await this.sidesReady())) return "busy";
    const doc = this.docs.find((d) => d.id === id);
    if (!doc || doc.large || !this.secondary) return false;
    const was = this.sideDoc.indexOf(id);
    if (was === side && !this.mirror) {
      this.setFocusSide(side);
      return true;
    }
    if (this.mirror) {
      if (id !== this.sideDoc[0]) {
        // Another tab goes on a side: it ends the copy (see `releaseSide`).
        const ok = await this.showOnSide(side, id);
        if (ok) this.setFocusSide(side);
        return ok;
      }
      // The tab that is on both sides is moved: the other side shows another tab, or a new empty one if there is none.
      const spare = this.docs.find((d) => d.id !== id && !d.large) ?? this.newDoc("", false);
      const ok = await this.showOnSide(otherSide(side), spare.id);
      if (ok) this.setFocusSide(side);
      return ok;
    }
    if (was === -1) {
      // A background tab: it takes the place of what the side shows.
      const ok = await this.showOnSide(side, id);
      if (ok) this.setFocusSide(side);
      return ok;
    }
    // On the other side: the two tabs trade places. Both editors' states are saved first, then each editor takes the other's tab.
    const from = otherSide(side);
    const traded = this.docs.find((d) => d.id === this.sideDoc[side]);
    if (!traded) return false;
    this.releaseSide(0);
    this.releaseSide(1);
    this.sideDoc = [null, null];
    this.swapIn(from, traded);
    this.swapIn(side, doc);
    this.focusSide = side;
    this.emit("tabs");
    this.emit("active");
    this.updateWindowTitle();
    this.persist();
    return true;
  }

  /** Waits while a side has no tab yet because its tab is being read. `false` if that takes longer than `busyTimeoutMs`: the read may never return (a share that went away). */
  private async sidesReady(): Promise<boolean> {
    if (!this.split || !this.sideDoc.includes(null)) return true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const late = new Promise<boolean>((r) => (timer = setTimeout(() => r(false), this.busyTimeoutMs)));
    try {
      return await Promise.race([this.loading.then(() => true), late]);
    } finally {
      clearTimeout(timer);
    }
  }

  /** The tabs that sit on a side that is not the focused one: the tab strip marks them and Next Tab skips them. */
  otherSideDocId(): string | null {
    return this.split && !this.mirror ? this.sideDoc[otherSide(this.focusSide)] : null;
  }

  /** The tab layout for the session, `null` without a split. */
  splitMeta(): SplitMeta | null {
    const [first, second] = this.sideDoc;
    if (!this.secondary || !this.splitHost || !first || !second) return null;
    return { ...this.splitHost.layout(), first, second, focus: this.focusSide };
  }

  /** For the second editor's `dispatchTransactions`: what is typed in the copy of a tab goes into the real editor first. */
  dispatchSecondary(trs: readonly Transaction[], view: EditorView): void {
    if (this.mirror && this.passCopyChanges(trs)) return;
    try {
      view.update(trs as Transaction[]);
    } catch {
      // Something changed the copy while the real editor was told (a listener): the real editor has the change, so the copy is made equal to it.
      if (this.mirror) this.queueResync();
      else throw new Error("the second editor could not be updated");
    }
  }

  /**
   * What the copy of a tab does passes to the real editor first, as the copy made it (no filter or input rule runs on it again). Returns
   * `true` when the copy was made equal to the real editor instead, because the texts differed: the change was then rebased onto the
   * real editor's text, so what was typed is kept at the place the user saw. The real editor's text is never replaced by the copy's.
   */
  private passCopyChanges(trs: readonly Transaction[]): boolean {
    const own = trs.filter((tr) => !tr.annotation(syncAnnotation) && (tr.docChanged || bookmarkEffects(tr).length));
    if (!own.length) return false;
    const real = this.primary;
    const copyDoc = own[0].startState.doc;
    this.verifyCopy();
    // Equal texts are the rule. A text of another size is found at once; one of the same size by the full check a moment later.
    const behind = this.shapeDiffers(copyDoc, real.state.doc) ? this.diffChanges(copyDoc, real.state.doc) : null;
    const first = own.find((tr) => tr.docChanged);
    const userEvent = first?.annotation(Transaction.userEvent) ?? "input";
    try {
      if (behind) {
        let mine = ChangeSet.empty(copyDoc.length);
        for (const tr of own) if (tr.docChanged) mine = mine.compose(tr.changes);
        // The bookmarks follow the rebase too: their places are in the copy's text.
        const effects = StateEffect.mapEffects(
          own.flatMap((tr) => bookmarkEffects(tr)),
          behind.map(mine),
        );
        real.dispatch({ changes: mine.map(behind), effects, userEvent, annotations: syncAnnotation.of(true), filter: false });
        const head = behind.map(mine).mapPos(own[own.length - 1].state.selection.main.head, 1);
        this.resyncCopy();
        // The cursor goes after what was typed, so the next key follows it.
        this.secondary?.dispatch({ selection: EditorSelection.cursor(Math.min(head, this.secondary.state.doc.length)) });
        return true;
      }
      for (const tr of own) {
        real.dispatch({ changes: tr.docChanged ? tr.changes : undefined, effects: bookmarkEffects(tr), userEvent: tr.docChanged ? (tr.annotation(Transaction.userEvent) ?? "input") : undefined, annotations: syncAnnotation.of(true), filter: false });
      }
    } catch (e) {
      // The change could not be put on the real editor's text: the real editor stays as it is, the copy is made equal to it, and the text
      // the user typed in the copy is kept in a new tab.
      console.error("nimble-newt: a change of the second view could not be applied to the first", e);
      const after = own[own.length - 1].state.doc.toString();
      this.recover(after);
      this.queueResync();
      return true;
    }
    return false;
  }

  /** What the real editor did (and the copy did not do) goes to the copy; a copy that cannot take it is made equal to the real editor. */
  private passRealChanges(u: ViewUpdate): void {
    const copy = this.secondary!;
    this.verifyCopy();
    for (const tr of u.transactions) {
      const effects = bookmarkEffects(tr);
      if (tr.annotation(syncAnnotation) || (!tr.docChanged && !effects.length)) continue;
      // The copy must have the text this change starts from; if not, it is made equal to the real editor instead of the change being applied to a wrong text.
      const inSync = !tr.docChanged || !this.shapeDiffers(copy.state.doc, tr.startState.doc);
      try {
        if (!inSync) throw new RangeError("the copy differs");
        copy.dispatch({ changes: tr.docChanged ? tr.changes : undefined, effects, annotations: syncAnnotation.of(true), filter: false });
      } catch {
        this.resyncCopy();
        break;
      }
    }
  }

  private onUpdate(u: ViewUpdate): void {
    const side = u.view === this.primary ? 0 : u.view === this.secondary ? 1 : null;
    // Editors of comparison panes share the extension set but are not on a side.
    if (side === null) return;
    if (this.mirror && side === 1) {
      // The copy: its text arrives through the first editor; only its cursor is its own.
      if (u.selectionSet && this.focusSide === 1) this.emit("selection");
      return;
    }
    if (this.mirror && this.secondary) this.passRealChanges(u);
    const doc = this.docs.find((d) => d.id === this.sideDoc[side]);
    if (!doc) return;
    if (u.docChanged) {
      this.markDocumentChanged(doc);
      doc.missing = false;
      this.emit("doc");
      this.persist();
      if (!doc.path && !doc.langManual) this.guess();
    } else if (u.selectionSet) {
      if (side === this.focusSide) this.emit("selection");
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

  /** A new empty tab, shown on the side that has the focus unless `show` is false. */
  newDoc(text = "", show = true): Doc {
    const doc = this.buildDoc({ text, savedDoc: null });
    this.docs.push(doc);
    this.emit("tabs");
    if (show) void this.activate(doc.id);
    else this.persist();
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
          // The tab may be on both sides: the split goes with it.
          if (this.split) this.splitHost?.close(null);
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

  /** Writes the cursor and scroll position of every tab that is on a side into the tab (for the session). */
  private captureLive(): void {
    this.captureLiveSide(0);
    if (!this.mirror) this.captureLiveSide(1);
  }

  /** Reads in progress, so that two callers that want the same tab share one read. */
  private readonly loads = new Map<Doc, Promise<boolean>>();

  /** Makes sure a lazily restored tab has its editor state (reads the file when needed). */
  ensureLoaded(doc: Doc): Promise<boolean> {
    if (doc.state || doc.large) return Promise.resolve(true);
    let p = this.loads.get(doc);
    if (!p) {
      p = this.loadNow(doc).finally(() => this.loads.delete(doc));
      this.loads.set(doc, p);
    }
    return p;
  }

  private async loadNow(doc: Doc): Promise<boolean> {
    if (doc.state || doc.large) return true;
    if (!doc.path) return false;
    try {
      if ((await api.fileMeta(doc.path)).large) {
        if (!this.docs.includes(doc)) return false;
        const opened = await this.openLarge(doc);
        if (opened && !this.docs.includes(doc)) {
          this.disposeLarge(doc);
          return false;
        }
        return opened;
      }
      if (!this.docs.includes(doc)) return false;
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

  /** A tab that the other side shows is not shown twice: the focus goes to that side. */
  private revealOnOtherSide(id: string): boolean {
    if (!this.split || this.mirror || id !== this.sideDoc[otherSide(this.focusSide)]) return false;
    this.setFocusSide(otherSide(this.focusSide));
    return true;
  }

  /** Shows a tab on the side that has the focus. */
  async activate(id: string): Promise<void> {
    const next = this.docs.find((d) => d.id === id);
    if (!next) return;
    if (this.revealOnOtherSide(id)) return;
    if (!(await this.ensureLoaded(next))) return;
    if (!this.docs.includes(next) || this.revealOnOtherSide(id)) return;
    // Already the tab that is shown: nothing to do. (Setting the stored state again would put back what the tab looked
    // like when it was last left, and drop what was typed since, with its undo history.)
    if (id === this.activeId && !next.large && next.state) return;
    // A large file has a view of its own that does not fit beside another editor: the split goes, the tab of the focused side stays.
    if (next.large && this.split) this.splitHost?.close(this.activeId);
    const side = this.focusSide;
    if (next.large) {
      this.releaseSide(side);
      this.activeId = id;
      this.showLarge(next);
      this.emit("tabs");
      this.emit("active");
      this.updateWindowTitle();
      this.persist();
      return;
    }
    this.hideLarge();
    this.swapIn(side, next);
    this.emit("tabs");
    this.emit("active");
    this.updateWindowTitle();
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
      // Following reads the file again, which the edits of a large file refer to as it was.
      if (doc.follow && doc.large.edit.dirty) {
        doc.follow = false;
        toast(t("follow.unsaved"), "warning");
        return;
      }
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
    const view = this.liveView(doc);
    if (!view) return;
    const end = view.state.doc.length;
    view.dispatch({ selection: EditorSelection.cursor(end), effects: EditorView.scrollIntoView(end, { y: "end" }) });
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
      if (d.state || this.liveView(d)) await this.ensureDocLanguage(d);
    }
    this.emit("doc");
  }

  private async autoDetect(): Promise<void> {
    for (const d of this.shownDocs()) {
      if (d.path || d.langManual) continue;
      const id = guessLanguage(this.textOf(d));
      if (id && id !== d.langId) await this.setLanguage(d, id, false);
    }
  }

  // ---- large files -----------------------------------------------------------------

  /** Opens `doc` in the large-file viewer (with `enc` instead of the detected encoding when given). A viewer the tab already has is replaced only once the new one opened. */
  private async openLarge(doc: Doc, enc: Encoding | null = null): Promise<boolean> {
    try {
      await import("../ui/largeView"); // load the viewer code before it is needed synchronously
      const opened = await api.lfOpen(doc.path!, enc);
      this.disposeLarge(doc);
      doc.large = { opened, viewer: null, edit: opened.edit };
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
    l.viewer ??= new LargeViewer(host, l.opened, {
      onChange: () => this.emit("selection"),
      onFollowStopped: () => {
        doc.follow = false;
        this.emit("doc");
      },
      onExport: () => void this.exportLargeEdits(doc),
      onEdit: (st) => {
        const was = l.edit.dirty;
        l.edit = st;
        if (was !== st.dirty) {
          this.emit("tabs");
          this.updateWindowTitle();
        }
        this.emit("doc");
      },
    });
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
    else this.focusedView().focus();
  }

  /** Switches a Markdown tab between edit, split and read view (remembered per tab and in the session). */
  setMdView(doc: Doc, view: MdView): void {
    if (doc.mdView === view) return;
    doc.mdView = view;
    if (doc.id === this.activeId) this.emit("view");
    this.persist();
  }

  /** The next or previous tab for the side that has the focus; a tab the other side shows is skipped. */
  nextTab(dir: 1 | -1): void {
    if (this.docs.length < 2) return;
    const other = this.otherSideDocId();
    const id = cycleTab(this.docs.map((d) => d.id), this.activeId, dir, new Set(other ? [other] : []));
    if (id) void this.activate(id);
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
    const view = this.focusedView();
    const st = view.state;
    const l = st.doc.line(Math.max(1, Math.min(st.doc.lines, line)));
    const pos = l.from + Math.max(0, Math.min(l.length, column));
    view.dispatch({ selection: EditorSelection.cursor(pos), effects: EditorView.scrollIntoView(pos, { y: "center" }) });
    view.focus();
  }

  selectRange(line: number, column: number, length: number): void {
    const view = this.focusedView();
    const st = view.state;
    const l = st.doc.line(Math.max(1, Math.min(st.doc.lines, line)));
    const from = l.from + Math.min(l.length, column);
    view.dispatch({ selection: EditorSelection.range(from, Math.min(st.doc.length, from + length)), effects: EditorView.scrollIntoView(from, { y: "center" }) });
    view.focus();
  }

  // ---- saving ------------------------------------------------------------------

  /**
   * Saves a tab. Unless `skipCheck` is set, the backend refuses to overwrite a file that changed on disk
   * since it was opened; the user then chooses between overwriting and reloading. Text the encoding
   * cannot hold is refused too, unless `allowLossy`; the user then picks UTF-8, saving anyway or cancel.
   */
  async save(doc: Doc, skipCheck = false, allowLossy = false): Promise<boolean> {
    if (doc.large) return this.saveLarge(doc, null, skipCheck);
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

  /**
   * Saves the edits of a large file, to its own file or (`to`) another one. The original is never written in place: the
   * backend writes a new file and swaps it in (see nimble_core::largeedit). A file that changed on disk is not overwritten
   * without asking; the user can overwrite it, save under another name, or cancel (the edits stay).
   */
  private async saveLarge(doc: Doc, to: string | null, force = false, retried = false): Promise<boolean> {
    const l = doc.large!;
    if (!to && !l.edit.dirty) return true;
    try {
      // A tab that was never shown has no viewer (and no edits): Save As still writes the file.
      const s = l.viewer ? await l.viewer.save(to, force) : await api.lfSave(l.opened.id, null, to, force, 0);
      l.edit = s.edit;
      if (to) {
        const prev = doc.path;
        doc.path = s.info.path;
        doc.title = basename(s.info.path);
        this.addRecent(s.info.path);
        if (prev && prev !== s.info.path) void api.mdForget(prev).catch(() => {});
        this.emit("active");
      }
      doc.savedMtime = s.mtimeMs;
      doc.missing = false;
      this.emit("tabs");
      this.emit("doc");
      this.updateWindowTitle();
      this.persist();
      return true;
    } catch (e) {
      if (isLargeFailure(e, "conflict")) {
        const choice = await openSheet<"overwrite" | "saveAs" | "cancel">({
          title: t("conflict.title", { name: doc.title }),
          alert: true,
          body: h("p", {}, t("large.conflict")),
          dismissValue: "cancel",
          choices: [
            { value: "cancel", label: t("common.cancel") },
            { value: "saveAs", label: t("dialog.saveAs") },
            { value: "overwrite", label: t("conflict.overwrite"), kind: "danger" },
          ],
        });
        if (choice === "overwrite") return this.saveLarge(doc, to, true);
        if (choice === "saveAs") return this.saveAs(doc);
        return false;
      }
      if (isLargeFailure(e, "stale") && !retried) {
        // The file was read again since the viewer last asked (follow mode, or a file without edits that another program
        // rewrote): with the current state the save is tried once more.
        await l.viewer?.reload();
        return this.saveLarge(doc, to, force, true);
      }
      if (isLargeFailure(e, "detached")) {
        // The file was changed in place: the edits no longer fit it. They can still be written out as a patch.
        const choice = await openSheet<"export" | "cancel">({
          title: t("conflict.title", { name: doc.title }),
          alert: true,
          body: h("p", {}, t("large.detachedSave")),
          dismissValue: "cancel",
          choices: [
            { value: "cancel", label: t("common.cancel") },
            { value: "export", label: t("large.exportPatch"), kind: "primary" },
          ],
        });
        if (choice === "export") await this.exportLargeEdits(doc);
        void l.viewer?.reload();
        return false;
      }
      if (isLargeFailure(e, "reopen")) {
        // Saved, but the file could not be read again: the tab opens it anew.
        toast(t("large.savedReopen"), "warning", 10000);
        if (await this.openLarge(doc)) {
          if (doc.id === this.activeId) await this.showLarge(doc);
          this.emit("tabs");
          this.updateWindowTitle();
        }
        return true;
      }
      if (isLargeFailure(e, "cancelled")) return false;
      const { largeFailureMessage } = await import("../ui/largeView");
      toast(t("toast.saveFailed", { name: doc.title, error: largeFailureMessage(e) }), "error", 10000);
      return false;
    }
  }

  /**
   * Writes the edits of a large file out: as a patch (an `ed` script against the version that was opened, with a
   * `.base.txt` note naming that version) or as text to apply by hand on any system.
   */
  async exportLargeEdits(doc: Doc): Promise<void> {
    const l = doc.large;
    if (!l) return;
    const how = await openSheet<"patch" | "text" | "cancel">({
      title: t("large.exportPatch"),
      body: h("p", {}, t("large.exportHow")),
      dismissValue: "cancel",
      choices: [
        { value: "cancel", label: t("common.cancel") },
        { value: "text", label: t("large.exportAsText") },
        { value: "patch", label: t("large.exportAsPatch"), kind: "primary" },
      ],
    });
    if (how === "cancel") return;
    const base = doc.path ?? doc.title;
    const path = await saveDialog({ title: t("large.exportPatch"), defaultPath: how === "patch" ? `${base}.ed` : `${base}.edits.txt` });
    if (!path) return;
    try {
      if (how === "patch") {
        try {
          await api.lfExportPatch(l.opened.id, path);
        } catch (e) {
          // The note next to the script (PATH.base.txt) is there already: replaced only when the user says so.
          if (!isLargeFailure(e, "conflict")) throw e;
          if (!(await confirmSheet(t("large.exportPatch"), t("large.baseExists", { name: `${basename(path)}.base.txt` }), t("conflict.overwrite"), true))) return;
          await api.lfExportPatch(l.opened.id, path, true);
        }
      } else await api.lfExportText(l.opened.id, path);
      toast(t("large.exported", { name: basename(path) }), "info", 8000);
    } catch (e) {
      toast(errorMessage(e), "error");
    }
  }

  async saveAs(doc: Doc): Promise<boolean> {
    const path = await saveDialog({ title: t("dialog.saveAs"), defaultPath: doc.path ?? doc.title });
    if (!path) return false;
    // The backend asks before it overwrites the file itself (when the dialog picked it); another file was confirmed in the dialog.
    if (doc.large) return this.saveLarge(doc, path, false);
    const prev = { path: doc.path, title: doc.title, eol: doc.eol, encoding: doc.encoding, indent: doc.indent, editorconfig: doc.editorconfig };
    if (doc.path !== path) this.markDocumentChanged(doc);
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
    const shownOn = ([0, 1] as Side[]).filter((s) => this.sideDoc[s] === doc.id && (s === 0 || this.split));
    this.docs.splice(i, 1);
    void api.bufferDelete(doc.id).catch(() => {});
    if (shownOn.length) this.refillAfterClose(i, shownOn);
    this.emit("tabs");
    this.persist();
  }

  /** The tab that was on a side is gone: another tab takes its place, or the split goes when there is nothing left to put beside the other side. */
  private refillAfterClose(index: number, shownOn: Side[]): void {
    const remaining = this.docs.map((d) => d.id);
    if (this.split) {
      const gone = shownOn[0];
      const other = otherSide(gone);
      // The tab on the other side now; `null` when that side is still waiting for its tab (then there is nothing to keep beside a new tab).
      const keep = this.mirror ? null : this.sideDoc[other];
      const waiting = !this.mirror && keep === null;
      // Not the tab of the other side, and not one that the other side is being filled with.
      const taken = new Set([keep, this.pendingFor[other]].filter((id): id is string => !!id));
      const next = this.mirror || waiting ? null : replacementFor(remaining, index, taken);
      if (next) {
        // The editor of the closed tab shows the next one once it is read (until then it is empty and cannot be typed in); the focus stays where it was.
        const gen = this.refillGen;
        this.showPlaceholder(gone);
        this.pendingFor[gone] = next;
        this.loading = this.showOnSide(gone, next, { ifEmpty: true })
          .then((ok) => {
            if (gen !== this.refillGen) return;
            this.pendingFor[gone] = null;
            if (ok) return;
            // The tab could not be shown: one editor remains, with the tab that is on the other side now.
            this.splitHost?.close(this.sideDoc[otherSide(gone)]);
            this.ensureActive(index);
          })
          .catch(() => {});
        return;
      }
      // Both sides showed the closed tab, only the other side's tab is left, or the other side is still waiting for its own: one editor remains.
      this.splitHost?.close(keep);
      if (keep) return;
    }
    this.ensureActive(index);
  }

  /** Makes sure a tab is shown: the one nearest to `index`, or a new empty one when no tab is left. */
  private ensureActive(index: number): void {
    if (this.activeId !== null && this.docs.some((d) => d.id === this.activeId)) return;
    this.activeId = null;
    if (this.docs.length === 0) this.newDoc();
    else void this.activate(this.docs[Math.min(index, this.docs.length - 1)].id);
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
      if (doc.large.edit.dirty && !(await confirmSheet(t("reopen.title"), t("reopen.message"), t("reopen.confirm"), true))) return;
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
      await this.checkLargeOnDisk();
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

  /** Large files whose file was given as changed on disk already, so the warning comes once. */
  private readonly largeWarned = new Set<number>();

  /**
   * A large file with edits that changed on disk gets a warning (once): saving will ask before overwriting it. Without
   * edits nothing is said: a log that grows is normal, and follow mode is there for it.
   */
  private async checkLargeOnDisk(): Promise<void> {
    for (const doc of this.docs.filter((d) => d.large?.edit.dirty)) {
      const id = doc.large!.opened.id;
      try {
        const st = await api.lfCheck(id);
        if ((st.changed || st.missing) && !this.largeWarned.has(id)) {
          this.largeWarned.add(id);
          toast(t("large.changedOnDisk", { name: doc.title }), "warning", 10000);
        } else if (!st.changed && !st.missing) this.largeWarned.delete(id);
      } catch {
        /* the tab was closed meanwhile */
      }
    }
  }

  // ---- session -----------------------------------------------------------------------------

  /** Writes unsaved buffers and tab metadata. Only changed buffers are rewritten. */
  async persistNow(): Promise<void> {
    if (!settings.value.restoreSession) {
      await api.sessionSave({ tabs: [], active: null, split: null }).catch(() => {});
      return;
    }
    this.captureLive();
    const split = this.splitMeta();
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
        split,
        tabs: this.docs.map((d) => ({
          id: d.id,
          path: d.path,
          title: d.title,
          encoding: d.encoding,
          diskEncoding: d.diskEncoding,
          eol: d.eol,
          language: d.langManual ? d.langId : null,
          // The edits of a large file are not kept across a restart (see nimble_core::largeedit): the tab comes back clean.
          dirty: d.large ? false : this.isDirty(d),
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
  async restore(tabs: RestoredTab[], active: string | null, splitMeta: unknown = null): Promise<void> {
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
    const split = this.splitHost ? parseSplit(splitMeta, new Set(this.docs.map((d) => d.id))) : null;
    const target = this.docs.find((d) => d.id === (split ? split.first : active)) ?? this.docs[0];
    this.emit("tabs");
    if (target) await this.activate(target.id);
    // The two sides of the last session. Anything that cannot be shown as it was (a file that is large now, a tab that is gone) leaves one editor.
    if (split && target?.id === split.first) {
      await this.splitHost!.restore(split);
      // One editor is left (the second tab could not be shown): the tab that had the focus is the one to show.
      if (!this.split && split.focus === 1 && this.docs.some((d) => d.id === split.second)) await this.activate(split.second);
    }
  }
}

export const workspace = new Workspace();
