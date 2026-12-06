// Spell checking in the editor: underlines misspelled words. The words are judged by the backend (`crates/core/src/spell.rs`,
// a Hunspell-compatible checker with dictionaries inside the program); this file decides which text is sent and puts the answer
// on the screen. Only the part of the text that is on screen, with a margin, is sent, a short while after typing or scrolling
// stops, so a big document costs no more than a small one.
import { ensureSyntaxTree, language, syntaxTree, syntaxTreeAvailable } from "@codemirror/language";
import { StateEffect, StateField, type EditorState, type Extension } from "@codemirror/state";
import { getStyleTags, tags as t, type Tag } from "@lezer/highlight";
import { Decoration, EditorView, ViewPlugin, type DecorationSet, type ViewUpdate } from "@codemirror/view";
import type { SpellPlan } from "../lib/spell";

/** How long typing must pause before the text is checked. */
export const SPELL_DEBOUNCE_MS = 400;
/** How long after scrolling (or any other change of what is on screen). */
export const SPELL_SCROLL_MS = 150;
/** Text above and below the screen that is checked too (characters), so that a short scroll shows words that are already checked. */
export const SPELL_MARGIN = 2000;
/** The most text sent in one pass (characters). */
export const SPELL_MAX_CHARS = 60_000;
/**
 * Markdown and code are only told apart from prose once the syntax tree reaches the text that is checked (far down in a
 * big file, or just after the tab opened and the language is still loading). Until then checking waits: this long, at
 * most this many times, and then goes ahead with what there is.
 */
export const SPELL_TREE_WAIT_MS = 300;
export const SPELL_TREE_RETRIES = 10;

/** What the editor needs from the backend. */
export interface SpellBackend {
  check(lang: string, text: string): Promise<{ misses: { start: number; end: number }[] }>;
}

export interface Misspelling {
  from: number;
  to: number;
  word: string;
}

export interface SpellHooks {
  backend: SpellBackend;
  /** The user right-clicked a misspelled word. */
  onMenu?: (view: EditorView, hit: Misspelling, x: number, y: number) => void;
}

/** The misspellings of a range of the text, in document positions; they replace those that were there. */
export const setMisses = StateEffect.define<{ from: number; to: number; misses: [number, number][] }>();
/** Forgets every misspelling (the dictionary changed, or checking was switched off). */
export const clearMisses = StateEffect.define<null>();
/** Checks again now, for example after a word was added to the dictionary. */
export const recheck = StateEffect.define<null>();

const mark = Decoration.mark({ class: "cm-misspelled" });

export const spellField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(value, tr) {
    value = value.map(tr.changes);
    for (const e of tr.effects) {
      if (e.is(clearMisses)) value = Decoration.none;
      else if (e.is(setMisses)) {
        const { from, to, misses } = e.value;
        const len = tr.state.doc.length;
        value = value.update({
          filter: (f, t) => t < from || f > to,
          add: misses.filter(([a, b]) => Number.isInteger(a) && Number.isInteger(b) && a >= 0 && a < b && b <= len).map(([a, b]) => mark.range(a, b)),
          sort: true,
        });
      }
    }
    return value;
  },
  provide: (f) => EditorView.decorations.from(f),
});

/** The misspelled word that contains (or ends at) the position, if there is one. */
export function misspellingAt(state: EditorState, pos: number): Misspelling | null {
  const set = state.field(spellField, false);
  if (!set) return null;
  let hit: Misspelling | null = null;
  set.between(pos, pos, (from, to) => {
    if (from <= pos && pos <= to) {
      hit = { from, to, word: state.doc.sliceString(from, to) };
      return false;
    }
  });
  return hit;
}

/** Every misspelled word there is now, in order (for tests and "next misspelling"). */
export function misspellings(state: EditorState): Misspelling[] {
  const out: Misspelling[] = [];
  const set = state.field(spellField, false);
  if (!set) return out;
  const cur = set.iter();
  while (cur.value) {
    out.push({ from: cur.from, to: cur.to, word: state.doc.sliceString(cur.from, cur.to) });
    cur.next();
  }
  return out;
}

// ---- which text is checked --------------------------------------------------------------------------------------------

/** The nodes of the Markdown syntax tree that are not prose. */
const MARKDOWN_SKIP = new Set(["InlineCode", "FencedCode", "CodeBlock", "HTMLBlock", "HTMLTag", "CommentBlock", "Comment", "ProcessingInstruction", "ProcessingInstructionBlock", "URL", "EmphasisMark"]);

/** Whether a highlight tag is for text meant for people: a comment or a string (not a regular expression). */
const isHumanText = (tag: Tag): boolean => (tag.set.includes(t.comment) || tag.set.includes(t.string)) && !tag.set.includes(t.regexp);
/**
 * Parts of a string that are code again: what is inside `${ }` in a template string, or in the braces of an f-string. Named
 * by their nodes because the grammars give them no highlight tag.
 */
const CODE_IN_STRING = /^(Interpolation|FormatReplacement|Substitution|TemplateSubstitution)$/;

/** Front matter at the very top of a Markdown file: `---` ... `---`, or TOML between `+++` lines. Returns where it ends. */
export function frontMatterEnd(state: EditorState): number {
  const doc = state.doc;
  if (doc.lines < 2) return 0;
  const first = doc.line(1).text.trimEnd();
  const closers = first === "---" ? ["---", "..."] : first === "+++" ? ["+++"] : null;
  if (!closers) return 0;
  for (let i = 2; i <= Math.min(doc.lines, 200); i++) {
    const l = doc.line(i);
    if (closers.includes(l.text.trimEnd())) return l.to;
  }
  return 0;
}

/** Replaces `[a, b)` of the characters with spaces. Positions are relative to the text. */
function blank(text: string, spans: [number, number][]): string {
  if (!spans.length) return text;
  spans.sort((x, y) => x[0] - y[0]);
  let out = "";
  let at = 0;
  for (const [a0, b0] of spans) {
    const a = Math.max(a0, at);
    const b = Math.min(b0, text.length);
    if (b <= a) continue;
    out += text.slice(at, a) + " ".repeat(b - a);
    at = b;
  }
  return out + text.slice(at);
}

/**
 * The text of `[from, to)` as it is sent to the checker: the same length, with what must not be checked replaced by spaces,
 * so that a position in the answer is a position in the document. In prose that is Markdown's code, HTML, link addresses and
 * front matter; in code it is everything but the comments and strings.
 */
export function spellText(state: EditorState, from: number, to: number, plan: SpellPlan): string {
  const text = state.doc.sliceString(from, to);
  if (plan.mode === "prose") {
    if (!plan.markdown) return text;
    const spans: [number, number][] = [];
    const fm = frontMatterEnd(state);
    if (fm > from) spans.push([0, fm - from]);
    const tree = ensureSyntaxTree(state, to, 50) ?? syntaxTree(state);
    tree.iterate({
      from,
      to,
      enter(n) {
        if (!MARKDOWN_SKIP.has(n.name)) return;
        spans.push([n.from - from, n.to - from]);
        return false;
      },
    });
    return blank(text, spans);
  }
  // What the language's own highlighting calls a comment or a string. The names of the nodes are not used for that: PHP's
  // top node is `Template`, and C++ has `TemplateDeclaration`, which are code.
  const keep: [number, number][] = [];
  const holes: [number, number][] = [];
  const tree = ensureSyntaxTree(state, to, 50) ?? syntaxTree(state);
  let inText = 0;
  tree.iterate({
    from,
    to,
    enter(n) {
      if (inText && CODE_IN_STRING.test(n.name)) holes.push([Math.max(n.from, from) - from, Math.min(n.to, to) - from]);
      if (!getStyleTags(n)?.tags.some(isHumanText)) return;
      keep.push([Math.max(n.from, from) - from, Math.min(n.to, to) - from]);
      inText++;
    },
    leave(n) {
      if (getStyleTags(n)?.tags.some(isHumanText)) inText--;
    },
  });
  // Everything between the parts to keep is blanked, and so is the code inside a string.
  keep.sort((x, y) => x[0] - y[0]);
  const spans: [number, number][] = [...holes];
  let at = 0;
  for (const [a, b] of keep) {
    if (a > at) spans.push([at, a]);
    at = Math.max(at, b);
  }
  if (at < text.length) spans.push([at, text.length]);
  return blank(text, spans);
}

/** The part of the document to check now: what is on screen, a margin on both sides, whole lines, at most `SPELL_MAX_CHARS`. */
export function checkRange(view: Pick<EditorView, "state" | "visibleRanges">): { from: number; to: number } | null {
  const vr = view.visibleRanges;
  const doc = view.state.doc;
  if (!vr.length || doc.length === 0) return null;
  let from = doc.lineAt(Math.max(0, vr[0].from - SPELL_MARGIN)).from;
  let to = doc.lineAt(Math.min(doc.length, vr[vr.length - 1].to + SPELL_MARGIN)).to;
  if (to - from > SPELL_MAX_CHARS) {
    // A very long stretch (a minified file, one huge line): the part around the top of the screen, cut at a space.
    from = Math.max(from, vr[0].from - SPELL_MARGIN);
    // Not in the middle of a word: when the start is inside one, it moves to the word after it.
    if (from > doc.lineAt(from).from && /\S/.test(doc.sliceString(from - 1, from))) {
      const gap = doc.sliceString(from, Math.min(doc.length, from + 200)).search(/\s/);
      if (gap >= 0) from += gap + 1;
    }
    to = Math.min(to, from + SPELL_MAX_CHARS);
    const cut = doc.sliceString(from, to).search(/\s\S*$/);
    if (cut > 0) to = from + cut;
  }
  return to > from ? { from, to } : null;
}

// ---- the extension ----------------------------------------------------------------------------------------------------

const theme = EditorView.baseTheme({
  ".cm-misspelled": {
    textDecoration: "underline wavy",
    textDecorationColor: "var(--bad)",
    textDecorationThickness: "1px",
    textUnderlineOffset: "3px",
  },
});

/** Checking for one tab: the field with the underlines, the plugin that asks the backend, and the right-click menu. */
export function spellExtension(plan: SpellPlan, hooks: SpellHooks): Extension {
  const plugin = ViewPlugin.fromClass(
    class {
      private timer: ReturnType<typeof setTimeout> | undefined;
      private run = 0;
      private waits = 0;
      private destroyed = false;
      /** The word the caret was in when it was last checked: it is not underlined until the caret leaves it. */
      private skipped: { from: number; to: number } | null = null;
      private readonly onScroll = (): void => this.schedule(SPELL_SCROLL_MS);

      constructor(private readonly view: EditorView) {
        view.scrollDOM.addEventListener("scroll", this.onScroll, { passive: true });
        this.schedule(0);
      }

      update(u: ViewUpdate): void {
        let delay = -1;
        if (u.docChanged) delay = SPELL_DEBOUNCE_MS;
        else if (u.viewportChanged || u.startState.facet(language) !== u.state.facet(language)) delay = SPELL_SCROLL_MS;
        else if (u.transactions.some((tr) => tr.effects.some((e) => e.is(recheck)))) delay = 0;
        else if (u.selectionSet && this.skipped) {
          const head = u.state.selection.main.head;
          if (head < this.skipped.from || head > this.skipped.to) delay = SPELL_SCROLL_MS;
        }
        if (delay >= 0) this.schedule(delay);
      }

      private schedule(delay: number): void {
        if (this.destroyed) return;
        clearTimeout(this.timer);
        this.timer = setTimeout(() => this.check(), delay);
      }

      private check(): void {
        if (this.destroyed) return;
        const view = this.view;
        const range = checkRange(view);
        if (!range) return;
        if ((plan.markdown || plan.mode === "code") && !syntaxTreeAvailable(view.state, range.to) && this.waits < SPELL_TREE_RETRIES) {
          this.waits++;
          this.schedule(SPELL_TREE_WAIT_MS);
          return;
        }
        this.waits = 0;
        const sent = view.state.doc;
        const text = spellText(view.state, range.from, range.to, plan);
        const run = ++this.run;
        // Nothing that looks like a word: no need to ask.
        const answer = /\p{L}{2}/u.test(text) ? hooks.backend.check(plan.lang, text) : Promise.resolve({ misses: [] });
        answer.then(
          (r) => {
            // Newer text or a newer question: this answer is for text that is gone. Ask again for what is there now.
            if (this.destroyed || run !== this.run) return;
            if (view.state.doc !== sent) {
              this.schedule(SPELL_DEBOUNCE_MS);
              return;
            }
            let misses = (r && Array.isArray(r.misses) ? r.misses : []).map((m): [number, number] => [range.from + m.start, range.from + m.end]);
            this.skipped = null;
            const sel = view.state.selection.main;
            if (sel.empty && view.hasFocus) {
              const here = misses.find(([a, b]) => a <= sel.head && sel.head <= b);
              if (here) {
                this.skipped = { from: here[0], to: here[1] };
                misses = misses.filter((m) => m !== here);
              }
            }
            view.dispatch({ effects: setMisses.of({ from: range.from, to: range.to, misses }) });
          },
          // The backend did not answer: no underlines now, the editor works as it did.
          () => {},
        );
      }

      destroy(): void {
        this.destroyed = true;
        clearTimeout(this.timer);
        this.view.scrollDOM.removeEventListener("scroll", this.onScroll);
      }
    },
  );
  const menu = EditorView.domEventHandlers({
    contextmenu(event, view) {
      if (!hooks.onMenu) return false;
      const pos = view.posAtCoords({ x: event.clientX, y: event.clientY });
      const hit = pos === null ? null : misspellingAt(view.state, pos);
      if (!hit) return false;
      event.preventDefault();
      view.dispatch({ selection: { anchor: hit.from, head: hit.to } });
      hooks.onMenu(view, hit, event.clientX, event.clientY);
      return true;
    },
  });
  return [spellField, plugin, menu, theme];
}
