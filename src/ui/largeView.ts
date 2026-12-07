import { api, errorMessage, type LargeEditState, type LargeHit, type LargeOpened, type LargeQuery, type LargeSaved, type IndexStatus, type LineText } from "../lib/api";
import { debounce, h, icon, isMac } from "../lib/dom";
import { t } from "../lib/i18n";
import { clamp } from "../lib/logic";
import { LargeOps } from "../lib/largeOps";
import { editBlockedKey, isLargeFailure, lineAction, lineProblemKey, savePercent, splitAt, type LineAction } from "../lib/largeEdit";
import { toast } from "./toast";
import "../styles/largeview.css";

const PAGE = 200;
const MAX_PAGES = 120;
const MAX_CHARS = 5000;

/** The field a line is edited in. */
interface Editing {
  line: number;
  /** The text the line had when the field opened. */
  original: string;
  input: HTMLInputElement;
  /** The generation of the version the field showed: edits from the field are sent with it. */
  gen: number;
}

export interface ViewerHooks {
  /** Called when the visible line, total or indexing progress changed. */
  onChange(): void;
  /** Called when the edits changed (made, undone, saved): the tab's modified marker follows them. */
  onEdit(state: LargeEditState): void;
  /** Called when editing stopped follow mode (editing and following the file do not go together). */
  onFollowStopped(): void;
  /** Called when the user asks to export the edits as a patch. */
  onExport(): void;
}

/** The message for a failed edit or save. */
export function largeFailureMessage(e: unknown): string {
  if (isLargeFailure(e, "limit")) return t("large.limit");
  if (isLargeFailure(e, "lossy")) return t("large.lossy");
  if (isLargeFailure(e, "space")) return t("large.noSpace");
  if (isLargeFailure(e, "stale")) return t("large.stale");
  if (isLargeFailure(e, "detached")) return t("large.detachedSave");
  return errorMessage(e);
}

/**
 * Virtual-scrolling view of a file too big for the editor. All data comes from Rust in pages. Once the file is indexed,
 * a line can be edited in place (double-click, or Enter on the current line); the edits stay in Rust until they are saved.
 */
export class LargeViewer {
  readonly el: HTMLElement;
  private viewport: HTMLElement;
  private lines: HTMLElement;
  private scroll: HTMLElement;
  private thumb: HTMLElement;
  private banner: HTMLElement;
  private findBar: HTMLElement;
  private findInput: HTMLInputElement;
  private replaceRow: HTMLElement;
  private replaceInput: HTMLInputElement;
  private count: HTMLElement;
  private top = 0;
  private rowH = 20;
  private rows = 30;
  private token = 0;
  private pages = new Map<number, Promise<{ lines: LineText[]; available: boolean }>>();
  private status: IndexStatus;
  private hit: LargeHit | null = null;
  private flags = { regex: false, caseSensitive: false, wholeWord: false };
  private pollTimer: number | undefined;
  private followTimer: number | undefined;
  private following = false;
  private destroyed = false;
  private ro: ResizeObserver;
  /** What can be done with the edits (from the backend after every change). */
  edit: LargeEditState;
  /** The line the keyboard acts on (0-based): the one last clicked, gone to or found. */
  private current: number | null = null;
  /** The line being edited in a field. */
  /** The line being edited in a field, and the generation of the version the field showed. */
  private editing: Editing | null = null;
  /** An edit is on its way to the backend: keys in the field wait for it. */
  private busy = false;
  private rendering = false;
  /** Percent of the save that runs now. */
  private savePct: number | null = null;

  constructor(parent: HTMLElement, readonly opened: LargeOpened, private hooks: ViewerHooks) {
    this.status = opened.status;
    this.edit = opened.edit;
    this.lines = h("div", { class: "lv-lines" });
    this.viewport = h("div", { class: "lv-viewport", tabIndex: 0, role: "document", "aria-label": t("large.viewport") }, this.lines);
    this.thumb = h("div", { class: "lv-thumb" });
    this.scroll = h("div", { class: "lv-scroll", "aria-hidden": "true" }, this.thumb);
    this.banner = h("div", { class: "lv-banner" });
    this.findInput = h("input", { class: "input", type: "text", placeholder: t("find.find"), "aria-label": t("find.find"), spellcheck: false });
    this.replaceInput = h("input", { class: "input", type: "text", placeholder: t("find.replaceWith"), "aria-label": t("find.replaceWith"), spellcheck: false });
    this.count = h("span", { class: "find-count", "aria-live": "polite" });
    this.replaceRow = h("div", { class: "find-row" });
    this.findBar = this.buildFindBar();
    this.findBar.hidden = true;
    this.el = h("div", { class: "lv" }, this.findBar, h("div", { class: "lv-main" }, this.viewport, this.scroll), this.banner);
    parent.append(this.el);

    this.viewport.addEventListener("wheel", (e) => this.onWheel(e), { passive: false });
    this.viewport.addEventListener("keydown", (e) => this.onKey(e));
    this.lines.addEventListener("click", (e) => {
      const n = this.rowAt(e.target);
      if (n !== null && n !== this.editing?.line) this.setCurrent(n);
    });
    this.lines.addEventListener("dblclick", (e) => {
      const n = this.rowAt(e.target);
      if (n !== null && n !== this.editing?.line) void this.beginEdit(n);
    });
    this.wireScrollbar();
    this.ro = new ResizeObserver(() => this.layout());
    this.ro.observe(this.viewport);
    this.layout();
    this.poll();
  }

  // ---- state -----------------------------------------------------------------

  get totalLines(): number {
    const s = this.status;
    if (s.done && s.totalLines !== null) return s.totalLines;
    if (s.indexedBytes > 0 && s.indexedLines > 0) return Math.max(s.indexedLines, Math.round((s.indexedLines / s.indexedBytes) * s.size));
    return Math.max(this.rows, 1);
  }
  /** 1-based line shown at the top. */
  get topLine(): number {
    return Math.floor(this.top) + 1;
  }
  get done(): boolean {
    return this.status.done;
  }
  get progress(): number {
    return this.status.size ? Math.min(1, this.status.indexedBytes / this.status.size) : 1;
  }
  get dirty(): boolean {
    return this.edit.dirty;
  }

  private polling = false;
  private poll = (): void => {
    if (this.destroyed || this.status.done || this.polling) return;
    this.polling = true;
    this.pollTimer = window.setTimeout(async () => {
      this.polling = false;
      try {
        this.status = await api.lfStatus(this.opened.id);
        // Editing can start once the whole file is indexed.
        if (this.status.done) this.setEdit(await api.lfEditState(this.opened.id));
      } catch {
        return;
      }
      this.updateChrome();
      this.hooks.onChange();
      // Lines that were "not indexed yet" may be readable now.
      if (this.placeholderShown) void this.render();
      this.poll();
    }, 250);
  };
  private placeholderShown = false;

  private setEdit(st: LargeEditState): void {
    this.edit = st;
    if (st.lines !== null && this.status.done) this.status = { ...this.status, totalLines: st.lines, indexedLines: st.lines };
    this.updateChrome();
    this.hooks.onEdit(st);
  }

  /** Every page is read again (the text changed). */
  private invalidate(): void {
    this.pages.clear();
    this.top = clamp(this.top, 0, this.maxTop());
  }

  // ---- layout and rendering ---------------------------------------------------

  private layout(): void {
    const probe = this.lines.firstElementChild as HTMLElement | null;
    if (probe && probe.offsetHeight > 4) this.rowH = probe.offsetHeight;
    this.rows = Math.max(1, Math.ceil(this.viewport.clientHeight / this.rowH) + 1);
    this.top = clamp(this.top, 0, this.maxTop());
    void this.render();
    this.updateChrome();
  }

  private maxTop(): number {
    return Math.max(0, this.totalLines - (this.rows - 1));
  }

  private page(n: number): Promise<{ lines: LineText[]; available: boolean }> {
    let p = this.pages.get(n);
    if (!p) {
      p = api.lfRead(this.opened.id, n * PAGE, PAGE, MAX_CHARS).then((c) => ({ lines: c.lines, available: c.available || c.lines.length > 0 }));
      p.then((r) => {
        // Pages that came back empty because indexing was behind must be asked again later.
        if (!r.available) this.pages.delete(n);
      }).catch(() => this.pages.delete(n));
      this.pages.set(n, p);
      if (this.pages.size > MAX_PAGES) this.pages.delete(this.pages.keys().next().value as number);
    }
    return p;
  }

  private async render(): Promise<void> {
    if (this.destroyed) return;
    const mine = ++this.token;
    const first = Math.floor(this.top);
    const last = first + this.rows;
    const p0 = Math.floor(first / PAGE);
    const p1 = Math.floor(last / PAGE);
    let got: { lines: LineText[]; available: boolean }[];
    try {
      got = await Promise.all(Array.from({ length: p1 - p0 + 1 }, (_, i) => this.page(p0 + i)));
    } catch (e) {
      if (mine === this.token) this.lines.replaceChildren(h("div", { class: "lv-placeholder" }, errorMessage(e)));
      return;
    }
    if (mine !== this.token || this.destroyed) return;
    const at = (n: number): LineText | undefined => {
      const pg = got[Math.floor(n / PAGE) - p0];
      return pg?.lines[n - Math.floor(n / PAGE) * PAGE];
    };
    const rows: Node[] = [];
    const digits = String(Math.max(this.totalLines, last)).length;
    this.placeholderShown = false;
    const knownEnd = this.status.done && this.status.totalLines !== null ? this.status.totalLines : Infinity;
    for (let n = first; n < last && n < knownEnd; n++) {
      const line = at(n);
      if (!line) {
        if (n === first && !got[0].available) {
          this.placeholderShown = true;
          rows.push(h("div", { class: "lv-placeholder" }, t("large.notIndexed", { pct: Math.round(this.progress * 100) })));
        }
        break;
      }
      rows.push(this.row(n, line, digits));
    }
    // The field of the line being edited is moved, not made again: keep its focus and caret. A field that goes away
    // (the edit was sent) hands the focus to the view, so keys pressed meanwhile (Escape) still reach the viewer.
    const input = this.editing?.input;
    const hadFocus = this.lines.contains(document.activeElement);
    const caret = input ? [input.selectionStart ?? 0, input.selectionEnd ?? 0] : [0, 0];
    this.rendering = true;
    try {
      this.lines.replaceChildren(...rows);
    } finally {
      this.rendering = false;
    }
    if (hadFocus && input?.isConnected) {
      input.focus();
      input.setSelectionRange(caret[0], caret[1]);
    } else if (hadFocus) this.viewport.focus();
    this.lines.style.transform = `translateY(${-(this.top - first) * this.rowH}px)`;
    const probe = this.lines.firstElementChild as HTMLElement | null;
    if (probe && probe.classList.contains("lv-row") && probe.offsetHeight > 4) this.rowH = probe.offsetHeight;
  }

  private highlightRe(): RegExp | null {
    const q = this.query();
    if (!q.pattern) return null;
    try {
      const src = q.regex ? q.pattern : q.pattern.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      return new RegExp(q.wholeWord ? `\\b(?:${src})\\b` : src, q.caseSensitive ? "gu" : "giu");
    } catch {
      return null;
    }
  }

  private row(n: number, line: LineText, digits: number): HTMLElement {
    const no = h("span", { class: "lv-no", style: `min-width:${digits}ch` }, String(n + 1));
    const cls = ["lv-row", line.edited ? "lv-edited" : "", n === this.current ? "lv-at" : ""];
    if (this.editing?.line === n) return h("div", { class: [...cls, "lv-editing"].filter(Boolean).join(" "), "data-line": String(n) }, no, this.editing.input);
    const re = this.highlightRe();
    const text = line.text;
    const kids: (Node | string)[] = [];
    if (re && text.length < 4000) {
      let last = 0;
      for (const m of text.matchAll(re)) {
        if (!m[0]) continue;
        const idx = m.index ?? 0;
        kids.push(text.slice(last, idx));
        const isCurrent = this.hit && this.hit.line === n && this.hit.column === idx;
        kids.push(h("mark", { class: isCurrent ? "lv-current" : "" }, m[0]));
        last = idx + m[0].length;
      }
      kids.push(text.slice(last));
    } else kids.push(text);
    if (line.truncated) kids.push(h("span", { class: "lv-cut" }, t("large.cut")));
    const level = /\b(FATAL|CRITICAL|SEVERE|ERROR)\b/.test(text) ? "lv-error" : /\b(WARN|WARNING)\b/.test(text) ? "lv-warn" : /\b(DEBUG|TRACE)\b/.test(text) ? "lv-debug" : "";
    return h("div", { class: [...cls, level].filter(Boolean).join(" "), "data-line": String(n) }, no, h("span", { class: "lv-text" }, ...kids));
  }

  private rowAt(target: EventTarget | null): number | null {
    const row = target instanceof Element ? (target.closest(".lv-row") as HTMLElement | null) : null;
    const n = row?.dataset.line;
    return n === undefined ? null : Number(n);
  }

  private updateChrome(): void {
    const track = this.scroll.clientHeight || 1;
    const total = this.totalLines;
    const size = clamp((this.rows / Math.max(total, 1)) * track, 24, track);
    const range = Math.max(1, this.maxTop());
    this.thumb.style.height = `${size}px`;
    this.thumb.style.top = `${clamp(this.top / range, 0, 1) * (track - size)}px`;
    const s = this.status;
    const blocked = editBlockedKey(this.edit);
    const what =
      this.savePct !== null ? t("large.saving", { pct: this.savePct })
      : this.edit.reason === "detached" ? t("large.detached")
      : this.edit.dirty ? t("large.dirty")
      : blocked && this.edit.reason !== "indexing" ? t(blocked)
      : !s.done ? t("large.bannerIndexing")
      : t("large.banner");
    this.banner.classList.toggle("lv-banner-dirty", this.edit.dirty || this.savePct !== null);
    this.banner.classList.toggle("lv-banner-detached", this.edit.reason === "detached");
    const exportBtn = this.edit.dirty
      ? h("button", { class: "btn btn-sm btn-plain lv-export", type: "button", onclick: () => this.hooks.onExport() }, t("large.exportPatch"))
      : null;
    this.banner.replaceChildren(
      h("span", {}, what),
      ...(exportBtn ? [exportBtn] : []),
      h("span", { class: "grow" }),
      h("span", {}, s.done ? t("large.lines", { n: total.toLocaleString() }) : t("large.indexing", { pct: Math.round(this.progress * 100), n: total.toLocaleString() })),
    );
  }

  // ---- scrolling ---------------------------------------------------------------

  scrollTo(top: number): void {
    const next = clamp(top, 0, this.maxTop());
    if (next === this.top) return;
    this.top = next;
    this.updateChrome();
    this.scheduleRender();
    this.hooks.onChange();
  }
  private scheduleRender = (() => {
    let raf = 0;
    return () => {
      if (raf) return;
      raf = requestAnimationFrame(() => {
        raf = 0;
        void this.render();
      });
    };
  })();

  /** Scrolls just enough to show line `n` (0-based). */
  private ensureVisible(n: number): void {
    if (n < this.top) this.scrollTo(n);
    else if (n > this.top + this.rows - 3) this.scrollTo(n - (this.rows - 3));
  }

  private onWheel(e: WheelEvent): void {
    if (e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY)) return; // horizontal: native
    e.preventDefault();
    const lines = e.deltaMode === 1 ? e.deltaY : e.deltaMode === 2 ? e.deltaY * (this.rows - 1) : e.deltaY / this.rowH;
    this.scrollTo(this.top + lines);
  }

  private onKey(e: KeyboardEvent): void {
    if (e.target !== this.viewport) return; // keys in the field of the line being edited
    if (e.defaultPrevented) return; // an app shortcut (Undo, Save, ...) already handled it
    const page = this.rows - 2;
    const mod = isMac ? e.metaKey : e.ctrlKey;
    const k = e.key.length === 1 ? e.key.toLowerCase() : e.key;
    if (mod && !e.altKey && (k === "z" || (k === "y" && !isMac))) {
      e.preventDefault();
      void this.undo(k === "y" || e.shiftKey);
      return;
    }
    if (mod && e.shiftKey && !e.altKey && k === "k") {
      e.preventDefault();
      void this.deleteLine();
      return;
    }
    const map: Record<string, () => void> = {
      ArrowDown: () => this.scrollTo(this.top + 1),
      ArrowUp: () => this.scrollTo(this.top - 1),
      PageDown: () => this.scrollTo(this.top + page),
      PageUp: () => this.scrollTo(this.top - page),
      Home: () => e.ctrlKey || e.metaKey ? this.scrollTo(0) : (this.viewport.scrollLeft = 0),
      End: () => (e.ctrlKey || e.metaKey ? this.scrollTo(this.maxTop()) : undefined),
      " ": () => this.scrollTo(this.top + (e.shiftKey ? -page : page)),
      Enter: () => void this.beginEdit(this.current ?? Math.floor(this.top)),
      // Escape pressed while a line is about to be edited (after Enter or an arrow in a field) closes that field.
      Escape: () => void this.enqueue(async () => this.cancelEdit()),
      F2: () => void this.beginEdit(this.current ?? Math.floor(this.top)),
    };
    const fn = map[e.key];
    if (fn && !e.altKey && !(mod && e.key === "Enter")) {
      e.preventDefault();
      fn();
    }
  }

  private wireScrollbar(): void {
    const toTop = (clientY: number, grab: number) => {
      const r = this.scroll.getBoundingClientRect();
      const size = this.thumb.offsetHeight;
      const frac = clamp((clientY - r.top - grab) / Math.max(1, r.height - size), 0, 1);
      this.scrollTo(frac * this.maxTop());
    };
    this.scroll.addEventListener("pointerdown", (e) => {
      e.preventDefault();
      this.scroll.setPointerCapture(e.pointerId);
      this.scroll.classList.add("dragging");
      const tr = this.thumb.getBoundingClientRect();
      const grab = e.target === this.thumb ? e.clientY - tr.top : tr.height / 2;
      toTop(e.clientY, grab);
      const move = (ev: PointerEvent) => toTop(ev.clientY, grab);
      const up = () => {
        this.scroll.classList.remove("dragging");
        this.scroll.removeEventListener("pointermove", move);
        this.scroll.removeEventListener("pointerup", up);
      };
      this.scroll.addEventListener("pointermove", move);
      this.scroll.addEventListener("pointerup", up);
    });
  }

  /** Marks the current line. The rows are not drawn again: a double-click needs its two clicks on the same element. */
  private setCurrent(n: number | null): void {
    this.current = n;
    for (const r of this.lines.querySelectorAll<HTMLElement>(".lv-row")) r.classList.toggle("lv-at", r.dataset.line === String(n));
  }

  /** Scrolls so that 1-based `line` is near the top (a third of the way down); it becomes the current line. */
  goToLine(line: number): void {
    this.current = Math.max(0, line - 1);
    this.scrollTo(Math.max(0, line - 1 - Math.floor(this.rows / 3)));
    void this.render();
    this.viewport.focus();
  }

  focus(): void {
    if (this.editing) this.editing.input.focus();
    else this.viewport.focus();
  }

  // ---- editing --------------------------------------------------------------------

  /** Editing and following the file do not go together: an edit stops follow mode first. */
  private async stopFollow(): Promise<void> {
    if (!this.following) return;
    this.setFollow(false);
    this.hooks.onFollowStopped();
    // The file may have been read again by the last follow step: edits go with the generation of the version shown now.
    try {
      this.setEdit(await api.lfEditState(this.opened.id));
    } catch {
      /* the next edit says what is wrong */
    }
  }

  /** Says why an edit failed. An edit of lines of a version that was read again since (stale) reads the file anew. */
  private failed(e: unknown): void {
    toast(largeFailureMessage(e), "error");
    if (isLargeFailure(e, "stale") || isLargeFailure(e, "detached")) void this.reload();
  }

  /** Reads the state, the line count and the shown lines again. */
  async reload(): Promise<void> {
    try {
      this.status = await api.lfStatus(this.opened.id);
      this.setEdit(await api.lfEditState(this.opened.id));
    } catch {
      return;
    }
    this.editing = null;
    this.invalidate();
    if (!this.status.done) this.poll();
    void this.render();
  }

  /**
   * Edits run one after the other: a key pressed while an edit is on its way to the backend waits for it instead of being
   * dropped, so fast typing (Enter, then Escape, then Ctrl+S) does what it says in that order.
   */
  private queue: Promise<unknown> = Promise.resolve();
  private enqueue<T>(fn: () => Promise<T>): Promise<T> {
    const p = this.queue.then(fn);
    this.queue = p.catch(() => {});
    return p;
  }

  /** Edits line `n` (0-based) in a field, with the caret at `caret` (the end when not given). */
  beginEdit(n: number, caret?: number): Promise<void> {
    return this.enqueue(() => this.beginEditNow(n, caret));
  }

  private async beginEditNow(n: number, caret?: number): Promise<void> {
    if (this.destroyed) return;
    await this.stopFollow();
    const blocked = editBlockedKey(this.edit);
    if (blocked) return void toast(t(blocked), "info");
    if (!(await this.commitEdit())) return;
    if (n < 0 || n >= this.totalLines) return;
    this.busy = true;
    let line;
    try {
      line = await api.lfLine(this.opened.id, n);
    } catch (e) {
      toast(largeFailureMessage(e), "error");
      return;
    } finally {
      this.busy = false;
    }
    if (!line.editable) return void toast(t(lineProblemKey(line.reason), { encoding: this.opened.info.encoding }), "info");
    const input = h("input", { class: "lv-input", type: "text", spellcheck: false, autocomplete: "off", "aria-label": t("large.editLine", { n: n + 1 }) });
    input.value = line.text;
    input.addEventListener("keydown", (e) => this.onEditKey(e, input));
    input.addEventListener("blur", () => {
      // Leaving the field keeps what was typed (not while the rows are drawn again, which moves the field).
      if (this.rendering || this.editing?.input !== input) return;
      void this.enqueue(async () => {
        if (this.editing?.input === input && document.activeElement !== input) await this.commitEdit();
      });
    });
    this.editing = { line: n, original: line.text, input, gen: this.edit.generation };
    this.current = n;
    this.ensureVisible(n);
    await this.render();
    input.focus();
    const at = clamp(caret ?? line.text.length, 0, line.text.length);
    input.setSelectionRange(at, at);
  }

  /** Sends what was typed in the field (if anything) to the backend. `false` when that failed; the field stays then. */
  async commitEdit(): Promise<boolean> {
    const e = this.editing;
    if (!e) return true;
    if (e.input.value === e.original) {
      this.editing = null;
      void this.render();
      return true;
    }
    const ok = await this.apply(e.line, 1, [e.input.value], [e.original], e.gen);
    if (ok && this.editing === e) this.editing = null;
    void this.render();
    return ok;
  }

  /** Stops editing without keeping what was typed. */
  cancelEdit(): void {
    if (!this.editing) return;
    this.editing = null;
    void this.render();
    this.viewport.focus();
  }

  /**
   * Replaces lines `[first, first + count)` with `lines`. `expect` is the text the replaced lines had when they were shown:
   * when the file was read again meanwhile (follow mode) and those lines are still the same, the edit is made on the
   * version that is there now instead of being lost.
   */
  private async apply(first: number, count: number, lines: string[], expect?: string[], gen = this.edit.generation): Promise<boolean> {
    this.busy = true;
    try {
      try {
        this.setEdit(await api.lfEdit(this.opened.id, gen, first, count, lines));
      } catch (err) {
        if (!isLargeFailure(err, "stale") || !expect || expect.length !== count) throw err;
        this.setEdit(await api.lfEditState(this.opened.id));
        // Only after the file grew: lines of a version that was started over are other lines, whatever their text.
        if (this.edit.resetGeneration > gen) throw err;
        for (let i = 0; i < count; i++) {
          const now = await api.lfLine(this.opened.id, first + i);
          if (now.text !== expect[i]) throw err;
        }
        this.setEdit(await api.lfEdit(this.opened.id, this.edit.generation, first, count, lines));
      }
      this.invalidate();
      return true;
    } catch (err) {
      this.failed(err);
      return false;
    } finally {
      this.busy = false;
    }
  }

  private onEditKey(e: KeyboardEvent, field: HTMLInputElement): void {
    if (e.defaultPrevented) return;
    const ed = this.editing;
    if (!ed || ed.input !== field) {
      // A field that is on its way out (its edit is being sent, the next one is being opened): Escape still closes
      // whatever field is open once that is done.
      if (e.key === "Escape") {
        e.preventDefault();
        void this.enqueue(async () => this.cancelEdit());
      }
      return;
    }
    const input = ed.input;
    const action = lineAction({
      key: e.key, shift: e.shiftKey, mod: isMac ? e.metaKey : e.ctrlKey, alt: e.altKey,
      selStart: input.selectionStart ?? 0, selEnd: input.selectionEnd ?? 0, length: input.value.length,
      line: ed.line, total: this.totalLines, changed: input.value !== ed.original, mac: isMac,
    });
    if (!action) return;
    e.preventDefault();
    e.stopPropagation();
    void this.enqueue(() => this.runAction(action, ed));
  }

  /** What a key in the field does, once the edits before it are done. Keys meant for a field that is gone by then are dropped. */
  private async runAction(action: LineAction, ed: Editing): Promise<void> {
    if (action === "cancel") return this.cancelEdit();
    if (this.editing !== ed) return;
    const input = ed.input;
    const n = ed.line;
    const value = input.value;
    switch (action) {
      case "split": {
        const [a, b] = splitAt(value, input.selectionStart ?? 0, input.selectionEnd ?? 0);
        this.editing = null;
        if (await this.apply(n, 1, [a, b], [ed.original], ed.gen)) return this.beginEditNow(n + 1, 0);
        this.editing = ed;
        return void this.render();
      }
      case "up":
      case "down": {
        const caret = input.selectionStart ?? 0;
        if (await this.commitEdit()) return this.beginEditNow(action === "up" ? n - 1 : n + 1, caret);
        return;
      }
      case "joinPrev":
      case "joinNext": {
        const other = action === "joinPrev" ? n - 1 : n + 1;
        let o;
        try {
          o = await api.lfLine(this.opened.id, other);
        } catch (err) {
          return void toast(largeFailureMessage(err), "error");
        }
        if (!o.editable) return void toast(t(lineProblemKey(o.reason), { encoding: this.opened.info.encoding }), "info");
        this.editing = null;
        const ok = action === "joinPrev" ? await this.apply(other, 2, [o.text + value], [o.text, ed.original], ed.gen) : await this.apply(n, 2, [value + o.text], [ed.original, o.text], ed.gen);
        if (ok) return this.beginEditNow(Math.min(n, other), action === "joinPrev" ? o.text.length : value.length);
        this.editing = ed;
        return void this.render();
      }
      case "deleteLine":
        return this.deleteLineNow();
      case "undo":
      case "redo":
        this.editing = null;
        return this.undoNow(action === "redo");
    }
  }

  /** Takes back the last edit (or redoes it) and shows where it was. */
  undo(redo = false): Promise<void> {
    // Undo while a line is being changed in its field takes back the typing first.
    const ed = this.editing;
    if (ed && !redo && ed.input.value !== ed.original) {
      ed.input.value = ed.original;
      return Promise.resolve();
    }
    return this.enqueue(() => this.undoNow(redo));
  }

  private async undoNow(redo: boolean): Promise<void> {
    await this.stopFollow();
    if (!(await this.commitEdit())) return;
    this.busy = true;
    try {
      const r = await api.lfUndo(this.opened.id, this.edit.generation, redo);
      if (!r) return;
      this.setEdit(r.state);
      this.invalidate();
      this.current = r.line;
      this.ensureVisible(r.line);
      void this.render();
    } catch (e) {
      this.failed(e);
    } finally {
      this.busy = false;
      if (!this.editing) this.viewport.focus();
    }
  }

  /** Deletes the current line (or the one being edited). */
  deleteLine(): Promise<void> {
    return this.enqueue(() => this.deleteLineNow());
  }

  private async deleteLineNow(): Promise<void> {
    await this.stopFollow();
    const n = this.editing?.line ?? this.current;
    if (n === null) return;
    const blocked = editBlockedKey(this.edit);
    if (blocked) return void toast(t(blocked), "info");
    this.editing = null;
    await this.apply(n, 1, []);
    this.current = Math.min(n, Math.max(0, this.totalLines - 1));
    void this.render();
    this.viewport.focus();
  }

  /** Saves the edits (to `path` for Save As), after the edits that are on their way. The caller handles failures (see `isLargeFailure`). */
  async save(path: string | null, force: boolean): Promise<LargeSaved> {
    await this.queue;
    if (!(await this.commitEdit())) throw { kind: "other", message: t("large.notSaved") };
    const { op } = this.ops.start("save");
    this.savePct = 0;
    this.updateChrome();
    const timer = window.setInterval(async () => {
      try {
        const [w, total] = await api.lfSaveProgress(this.opened.id);
        if (this.savePct !== null) this.savePct = savePercent(w, total);
        this.updateChrome();
      } catch {
        /* the next tick asks again */
      }
    }, 300);
    try {
      const s = await api.lfSave(this.opened.id, this.edit.generation, path, force, op);
      this.opened.info = s.info;
      this.status = s.status;
      this.invalidate();
      this.setEdit(s.edit);
      if (!s.status.done) this.poll();
      void this.render();
      return s;
    } finally {
      window.clearInterval(timer);
      this.ops.finish("save", op);
      this.savePct = null;
      this.updateChrome();
    }
  }

  // ---- find and replace -------------------------------------------------------------

  private query(): LargeQuery {
    return { pattern: this.findInput.value, ...this.flags };
  }

  private buildFindBar(): HTMLElement {
    const tog = (label: string, ic: string, key: keyof typeof this.flags) => {
      const b = h("button", { class: "btn btn-icon btn-plain btn-sm", type: "button", title: label, "aria-label": label, "aria-pressed": "false" }, icon(ic));
      b.addEventListener("click", () => {
        this.flags[key] = !this.flags[key];
        b.setAttribute("aria-pressed", String(this.flags[key]));
        this.queryChanged();
      });
      return b;
    };
    const prev = h("button", { class: "btn btn-icon btn-plain btn-sm", type: "button", title: `${t("find.previous")} (Shift+F3)`, "aria-label": t("find.previous"), onclick: () => void this.find("backward") }, icon("arrow-up"));
    const next = h("button", { class: "btn btn-icon btn-plain btn-sm", type: "button", title: `${t("find.next")} (F3)`, "aria-label": t("find.next"), onclick: () => void this.find("forward") }, icon("arrow-down"));
    const close = h("button", { class: "btn btn-icon btn-plain btn-sm", type: "button", "aria-label": t("common.close"), onclick: () => this.hideFind() }, icon("x"));
    const one = h("button", { class: "btn btn-sm lv-replace-one", type: "button", onclick: () => void this.replaceOne() }, t("find.replace"));
    const all = h("button", { class: "btn btn-sm lv-replace-all", type: "button", onclick: () => void this.replaceAll() }, t("find.replaceAll"));
    this.replaceRow.append(this.replaceInput, one, all);
    this.replaceRow.hidden = true;
    const bar = h("div", { class: "find", role: "search" }, h("div", { class: "find-row" }, this.findInput, tog(t("find.matchCase"), "case", "caseSensitive"), tog(t("find.wholeWord"), "word", "wholeWord"), tog(t("find.regex"), "regex", "regex"), this.count, prev, next, close), this.replaceRow);
    this.findInput.addEventListener("input", () => this.queryChanged());
    bar.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        this.hideFind();
      } else if (e.key === "Enter") {
        e.preventDefault();
        if (e.target === this.replaceInput) void (e.ctrlKey || e.metaKey ? this.replaceAll() : this.replaceOne());
        else void this.find(e.shiftKey ? "backward" : "forward");
      }
    });
    return bar;
  }

  /** Shows the find bar; with `replace`, the replace row too. */
  showFind(replace = false): void {
    this.findBar.hidden = false;
    if (replace) this.replaceRow.hidden = false;
    this.findInput.focus();
    this.findInput.select();
  }
  hideFind(): void {
    this.findBar.hidden = true;
    this.replaceRow.hidden = true;
    this.hit = null;
    api.lfCancel(this.opened.id).catch(() => {});
    this.ops.start("count"); // a count still running must not write into the hidden bar
    this.ops.start("search");
    void this.render();
    this.viewport.focus();
  }

  private readonly ops = new LargeOps();
  private readonly countSoon = debounce(async () => {
    const q = this.query();
    const { op: mine, stale } = this.ops.start("count");
    if (stale !== null) api.lfCancel(this.opened.id, stale).catch(() => {});
    if (!q.pattern) {
      this.ops.finish("count", mine);
      this.count.textContent = "";
      return;
    }
    this.count.textContent = t("large.counting");
    try {
      const n = await api.lfCount(this.opened.id, q, mine);
      if (this.ops.finish("count", mine)) this.count.textContent = n === 0 ? t("find.noResults") : t("find.results", { n: n.toLocaleString() });
    } catch (e) {
      if (this.ops.finish("count", mine)) this.count.textContent = errorMessage(e) === "cancelled" ? "" : t("find.invalid");
    }
  }, 350);

  private queryChanged(): void {
    this.hit = null;
    this.findInput.setAttribute("aria-invalid", "false");
    void this.render();
    this.countSoon();
  }

  /** Finds the next or previous match from the last hit (or `from`, or the top of the view) and scrolls to it. */
  async find(dir: "forward" | "backward", from?: { line: number; column: number }): Promise<void> {
    const q = this.query();
    if (!q.pattern) return this.showFind();
    if (!(await this.commitEdit())) return;
    from ??= this.hit
      ? { line: this.hit.line, column: dir === "forward" ? this.hit.column + Math.max(1, this.hit.length) : this.hit.column }
      : { line: Math.floor(this.top), column: 0 };
    const { op, stale } = this.ops.start("search");
    if (stale !== null) api.lfCancel(this.opened.id, stale).catch(() => {});
    this.count.textContent = t("large.searching");
    try {
      const hit = await api.lfSearch(this.opened.id, q, from, dir, op);
      if (!this.ops.finish("search", op)) return; // superseded by a newer search
      this.count.textContent = "";
      if (!hit) {
        this.hit = null;
        toast(t("find.noResults"), "info");
        void this.render();
        return;
      }
      if (hit.wrapped) toast(t("large.wrapped"), "info");
      this.hit = hit;
      this.current = hit.line;
      const visible = hit.line >= this.top && hit.line < this.top + this.rows - 2;
      if (!visible) this.scrollTo(Math.max(0, hit.line - Math.floor(this.rows / 3)));
      void this.render();
      this.countSoon();
    } catch (e) {
      if (!this.ops.finish("search", op)) return;
      this.count.textContent = "";
      this.findInput.setAttribute("aria-invalid", "true");
      if (errorMessage(e) !== "cancelled") toast(errorMessage(e), "error");
    }
  }

  /** Replaces the match that was found last, then finds the next one. Without a match, finds one first. */
  replaceOne(): Promise<void> {
    return this.enqueue(() => this.replaceOneNow());
  }

  private async replaceOneNow(): Promise<void> {
    await this.stopFollow();
    const q = this.query();
    if (!q.pattern || this.busy) return;
    const blocked = editBlockedKey(this.edit);
    if (blocked) return void toast(t(blocked), "info");
    if (!this.hit) return this.find("forward");
    this.busy = true;
    let r;
    try {
      r = await api.lfReplace(this.opened.id, this.edit.generation, q, this.hit.line, this.hit.column, this.replaceInput.value);
    } catch (e) {
      this.failed(e);
      return;
    } finally {
      this.busy = false;
    }
    this.setEdit(r.state);
    this.invalidate();
    this.hit = null;
    await this.find("forward", { line: r.line, column: r.column });
  }

  /** Replaces every match in the file in one step (one undo takes it all back). */
  replaceAll(): Promise<void> {
    return this.enqueue(() => this.replaceAllNow());
  }

  private async replaceAllNow(): Promise<void> {
    await this.stopFollow();
    const q = this.query();
    if (!q.pattern || this.busy) return;
    const blocked = editBlockedKey(this.edit);
    if (blocked) return void toast(t(blocked), "info");
    if (!(await this.commitEdit())) return;
    const { op, stale } = this.ops.start("replace");
    if (stale !== null) api.lfCancel(this.opened.id, stale).catch(() => {});
    this.busy = true;
    this.count.textContent = t("large.searching");
    try {
      const r = await api.lfReplaceAll(this.opened.id, this.edit.generation, q, this.replaceInput.value, op);
      this.setEdit(r.state);
      this.invalidate();
      this.hit = null;
      toast(r.replacements === 0 ? t("find.noResults") : t("large.replaced", { n: r.replacements.toLocaleString(), lines: r.lines.toLocaleString() }), "info");
      if (r.skipped > 0) toast(t("large.skipped", { n: r.skipped.toLocaleString() }), "warning", 8000);
    } catch (e) {
      if (!isLargeFailure(e, "cancelled")) this.failed(e);
    } finally {
      this.busy = false;
      this.ops.finish("replace", op);
      this.count.textContent = "";
      void this.render();
      this.countSoon();
    }
  }

  // ---- follow (tail -f) ----------------------------------------------------------------

  /** Follows the end of the file. Refused (returns false) while there are edits: following reads the file again. */
  setFollow(on: boolean): boolean {
    if (on && this.edit.dirty) return false;
    if (on) this.cancelEdit();
    this.following = on;
    window.clearInterval(this.followTimer);
    if (!on) return true;
    this.scrollTo(this.maxTop());
    this.followTimer = window.setInterval(async () => {
      try {
        const before = this.status.size;
        this.status = await api.lfRefresh(this.opened.id);
        // A refresh that read something new starts a new generation (see LargeEditState.generation).
        if (this.status.reset || this.status.size !== before) this.setEdit(await api.lfEditState(this.opened.id));
        if (this.status.reset) {
          this.pages.clear();
          this.top = 0;
        } else if (this.status.size !== before) {
          // Pages near the end changed; drop them so they are read again.
          this.pages.clear();
        }
        if (!this.status.done) this.poll();
        if (this.following) this.top = this.maxTop();
        this.updateChrome();
        void this.render();
        this.hooks.onChange();
      } catch {
        /* the file may be briefly unavailable while it rotates */
      }
    }, 1000);
    return true;
  }

  destroy(): void {
    this.destroyed = true;
    window.clearTimeout(this.pollTimer);
    window.clearInterval(this.followTimer);
    this.ro.disconnect();
    api.lfClose(this.opened.id).catch(() => {});
    this.el.remove();
  }

  setVisible(v: boolean): void {
    this.el.hidden = !v;
    if (v) {
      this.layout();
      this.focus();
    }
  }
}
