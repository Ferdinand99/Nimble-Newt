// @vitest-environment jsdom
import { cpp } from "@codemirror/lang-cpp";
import { javascript } from "@codemirror/lang-javascript";
import { markdown } from "@codemirror/lang-markdown";
import { php } from "@codemirror/lang-php";
import { python } from "@codemirror/lang-python";
import { StreamLanguage } from "@codemirror/language";
import { shell } from "@codemirror/legacy-modes/mode/shell";
import { EditorState, StateEffect, type Extension } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SpellPlan } from "../lib/spell";
import { checkRange, clearMisses, frontMatterEnd, misspellingAt, misspellings, setMisses, SPELL_DEBOUNCE_MS, SPELL_MARGIN, SPELL_MAX_CHARS, SPELL_SCROLL_MS, SPELL_TREE_RETRIES, SPELL_TREE_WAIT_MS, spellExtension, spellField, spellText, type SpellBackend } from "./spellcheck";

Range.prototype.getClientRects = () => Object.assign([], { item: () => null }) as unknown as DOMRectList;
Range.prototype.getBoundingClientRect = () => new DOMRect();

const prose = (markdown: boolean): SpellPlan => ({ lang: "en-US", mode: "prose", markdown });
const code: SpellPlan = { lang: "en-US", mode: "code", markdown: false };
const md = (doc: string, ext: Extension[] = []) => EditorState.create({ doc, extensions: [markdown(), ...ext] });

describe("the text that is sent to the checker", () => {
  it("is the text itself in plain prose", () => {
    const s = EditorState.create({ doc: "Hello wrold, see https://x.test/a\nand teh end" });
    expect(spellText(s, 0, s.doc.length, prose(false))).toBe(s.doc.toString());
  });
  it("keeps every position: what is left out becomes spaces of the same length", () => {
    const doc = "Run `npm instal` now.\n\n```sh\nnpm instal --foo\n```\n\n<span class=\"bar\">text</span> and [link](https://a.test/path) end";
    const s = md(doc);
    const text = spellText(s, 0, s.doc.length, prose(true));
    expect(text).toHaveLength(doc.length);
    expect(text).not.toMatch(/instal|foo|class|bar|span|path/);
    expect(text).toMatch(/Run\s+now\./);
    expect(text).toContain("text");
    expect(text).toContain("link");
    expect(text).toContain("end");
    // Everything that is kept is where it was.
    for (const m of text.matchAll(/\S+/g)) expect(doc.slice(m.index, m.index! + m[0].length)).toBe(m[0]);
  });
  it("leaves out indented code blocks, HTML comments and front matter in Markdown", () => {
    const doc = "---\ntitle: Misspeled titel\ntags: [a]\n---\n\nPara one.\n\n    indented code blok\n\n<!-- a coment -->\n\nlast paragraf";
    const s = md(doc);
    const text = spellText(s, 0, s.doc.length, prose(true));
    expect(text).not.toMatch(/Misspeled|titel|blok|coment/);
    expect(text).toMatch(/Para one/);
    expect(text).toMatch(/paragraf/);
  });
  it("finds the end of front matter, and only at the very top", () => {
    expect(frontMatterEnd(md("---\na: 1\n---\nbody"))).toBe(12);
    expect(frontMatterEnd(md("+++\na = 1\n+++\nbody"))).toBe(13);
    expect(frontMatterEnd(md("text\n---\na: 1\n---\nbody"))).toBe(0);
    expect(frontMatterEnd(md("---\nnever closed\nbody"))).toBe(0);
  });
  it("takes only the part asked for", () => {
    const s = md("one `code` two\nthree `more` four");
    const text = spellText(s, 15, s.doc.length, prose(true));
    expect(text).toHaveLength(s.doc.length - 15);
    expect(text).toMatch(/^three\s+four$/);
  });
  it("is only the comments and strings in code", () => {
    const doc = 'const label = "helo wrld"; // a coment here\nfunction tehFunc() { return `templte ${value} str`; }\n/* block comnt */';
    const s = EditorState.create({ doc, extensions: [javascript()] });
    const text = spellText(s, 0, s.doc.length, code);
    expect(text).toHaveLength(doc.length);
    expect(text).toMatch(/helo wrld/);
    expect(text).toMatch(/a coment here/);
    expect(text).toMatch(/templte/);
    expect(text).toMatch(/block comnt/);
    expect(text).not.toMatch(/const|label|function|tehFunc|return/);
    for (const m of text.matchAll(/\S+/g)) expect(doc.slice(m.index, m.index! + m[0].length)).toBe(m[0]);
  });
  it("does the same for the language modes that name their parts in lower case", () => {
    const doc = 'x = "helo"  # a coment\nprint(x)';
    const s = EditorState.create({ doc, extensions: [python()] });
    const text = spellText(s, 0, s.doc.length, code);
    expect(text).toMatch(/helo/);
    expect(text).toMatch(/a coment/);
    expect(text).not.toMatch(/print/);
  });
  it("keeps only comments and strings in PHP, whose top node is called Template, and in C++ with templates", () => {
    const phpDoc = '<?php\n// a coment\nfunction fetchTmp($ptr) { return strlen($ptr) . "helo wrld"; }\n?>';
    const p = EditorState.create({ doc: phpDoc, extensions: [php()] });
    const phpText = spellText(p, 0, p.doc.length, code);
    expect(phpText).toMatch(/a coment/);
    expect(phpText).toMatch(/helo wrld/);
    expect(phpText).not.toMatch(/fetchTmp|strlen|ptr|function|return/);
    const cppDoc = 'template <typename T> T maxval(T a, T b) { int tmp = a; return tmp; } // a coment\nconst char* s = "helo wrld";';
    const c = EditorState.create({ doc: cppDoc, extensions: [cpp()] });
    const cppText = spellText(c, 0, c.doc.length, code);
    expect(cppText).toMatch(/a coment/);
    expect(cppText).toMatch(/helo wrld/);
    expect(cppText).not.toMatch(/typename|maxval|tmp|template|return/);
  });
  it("leaves out the code inside a template string, and a tag in front of one, and regular expressions", () => {
    const doc = 'const a = html`helo ${tehValue} wrld`; const r = /abc+def/g; // fine';
    const s = EditorState.create({ doc, extensions: [javascript()] });
    const text = spellText(s, 0, s.doc.length, code);
    expect(text).toMatch(/helo/);
    expect(text).toMatch(/wrld/);
    expect(text).toMatch(/fine/);
    expect(text).not.toMatch(/tehValue|html|abc|def|const/);
  });
  it("finds the comments and strings of the language modes that were written as stream parsers", () => {
    const doc = 'echo "helo wrld" # a coment\nls -la';
    const s = EditorState.create({ doc, extensions: [StreamLanguage.define(shell)] });
    const text = spellText(s, 0, s.doc.length, code);
    expect(text).toMatch(/helo wrld/);
    expect(text).toMatch(/a coment/);
    expect(text).not.toMatch(/echo|ls|la/);
  });
  it("checks words in emphasis written with underscores", () => {
    const s = md("some _teh_ and __recieve__ and *star* words");
    const text = spellText(s, 0, s.doc.length, prose(true));
    // The marks are spaces now, so the words are words (a word with an underscore in it is skipped as a name).
    expect(text).not.toContain("_");
    expect(text).not.toContain("*");
    expect(text).toMatch(/ teh .*recieve /);
    expect(text).toHaveLength(s.doc.length);
  });
  it("is empty of words for code without comments and strings", () => {
    const s = EditorState.create({ doc: "let a = 1;\nlet b = a + 2;", extensions: [javascript()] });
    expect(spellText(s, 0, s.doc.length, code).trim()).toBe("");
  });
});

describe("the part of the text that is checked", () => {
  const view = (doc: string, from: number, to: number) => ({ state: EditorState.create({ doc }), visibleRanges: [{ from, to }] });
  it("is what is on screen with a margin, in whole lines", () => {
    const doc = Array.from({ length: 2000 }, (_, i) => `line ${i} with some words in it`).join("\n");
    const r = checkRange(view(doc, 30_000, 31_000))!;
    expect(r.from).toBeGreaterThanOrEqual(30_000 - SPELL_MARGIN - 40);
    expect(r.from).toBeLessThanOrEqual(30_000 - SPELL_MARGIN);
    expect(r.to).toBeGreaterThanOrEqual(31_000 + SPELL_MARGIN);
    expect(r.to - r.from).toBeLessThan(SPELL_MAX_CHARS);
    expect(doc[r.from - 1] ?? "\n").toBe("\n");
    expect(doc[r.to] ?? "\n").toBe("\n");
  });
  it("is the whole text for a short document", () => {
    expect(checkRange(view("short text", 0, 10))).toEqual({ from: 0, to: 10 });
  });
  it("is never more than the cap, and stops at a space, for one huge line", () => {
    const doc = "word ".repeat(100_000);
    const r = checkRange(view(doc, 0, 5000))!;
    expect(r.to - r.from).toBeLessThanOrEqual(SPELL_MAX_CHARS);
    expect(doc[r.to]).toBe(" ");
  });
  it("does not start in the middle of a word in one huge line", () => {
    const doc = "wordy ".repeat(100_000);
    const r = checkRange(view(doc, 30_001, 30_100))!;
    expect(doc[r.from - 1] ?? " ").toBe(" ");
    expect(doc.slice(r.from, r.from + 5)).toBe("wordy");
  });
  it("is nothing for an empty document", () => {
    expect(checkRange(view("", 0, 0))).toBeNull();
  });
});

describe("the underlines", () => {
  const state = (doc: string) => EditorState.create({ doc, extensions: [spellField] });
  const set = (s: EditorState, from: number, to: number, misses: [number, number][]) => s.update({ effects: setMisses.of({ from, to, misses }) }).state;

  it("mark the words they are given, and replace the ones in the range they are given for", () => {
    let s = state("one two three four");
    s = set(s, 0, 18, [[4, 7], [8, 13]]);
    expect(misspellings(s).map((m) => m.word)).toEqual(["two", "three"]);
    s = set(s, 0, 7, [[0, 3]]);
    expect(misspellings(s).map((m) => m.word)).toEqual(["one", "three"]);
  });
  it("keep what is outside the range of a new answer", () => {
    let s = state("aaa bbb ccc ddd");
    s = set(s, 0, 15, [[0, 3], [12, 15]]);
    s = set(s, 8, 15, []);
    expect(misspellings(s).map((m) => m.word)).toEqual(["aaa"]);
  });
  it("move with the text until a new answer arrives", () => {
    let s = state("one two");
    s = set(s, 0, 7, [[4, 7]]);
    s = s.update({ changes: { from: 0, insert: "zero " } }).state;
    expect(misspellings(s).map((m) => [m.from, m.word])).toEqual([[9, "two"]]);
  });
  it("lose the word that is typed over", () => {
    let s = state("one two");
    s = set(s, 0, 7, [[4, 7]]);
    s = s.update({ changes: { from: 4, to: 7, insert: "" } }).state;
    expect(misspellings(s)).toEqual([]);
  });
  it("ignore places that are not in the text (it changed while the backend worked) or make no sense", () => {
    let s = state("one two");
    s = set(s, 0, 7, [[4, 70], [5, 5], [-1, 2], [1.5, 3], [6, 3]]);
    expect(misspellings(s)).toEqual([]);
  });
  it("go away with a clear, and are found by position", () => {
    let s = state("one two");
    s = set(s, 0, 7, [[4, 7]]);
    expect(misspellingAt(s, 5)).toEqual({ from: 4, to: 7, word: "two" });
    expect(misspellingAt(s, 4)?.word).toBe("two");
    expect(misspellingAt(s, 7)?.word).toBe("two");
    expect(misspellingAt(s, 2)).toBeNull();
    s = s.update({ effects: clearMisses.of(null) }).state;
    expect(misspellings(s)).toEqual([]);
  });
  it("are not there in a state that has no spell checking", () => {
    const s = EditorState.create({ doc: "one" });
    expect(misspellingAt(s, 1)).toBeNull();
    expect(misspellings(s)).toEqual([]);
  });
});

describe("the editor extension", () => {
  /** A fake backend that flags the words in `bad`, and records what it was asked. */
  const fake = (bad: string[]) => {
    const asked: { lang: string; text: string }[] = [];
    const backend: SpellBackend = {
      check: async (lang, text) => {
        asked.push({ lang, text });
        return { misses: [...text.matchAll(/[A-Za-z]+/g)].filter((m) => bad.includes(m[0])).map((m) => ({ start: m.index!, end: m.index! + m[0].length })) };
      },
    };
    return { backend, asked };
  };
  const host = () => {
    const el = document.createElement("div");
    document.body.replaceChildren(el);
    return el;
  };
  const make = (doc: string, plan: SpellPlan, backend: SpellBackend, extra: Extension[] = []) => {
    const view = new EditorView({ parent: host(), doc, extensions: [spellExtension(plan, { backend }), ...extra] });
    // jsdom has no layout: say what is on screen.
    Object.defineProperty(view, "visibleRanges", { get: () => [{ from: 0, to: view.state.doc.length }] });
    return view;
  };
  const settle = async (ms: number) => {
    await vi.advanceTimersByTimeAsync(ms);
  };
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("asks for the text at once when it starts, and underlines the answer", async () => {
    const { backend, asked } = fake(["teh", "wrold"]);
    const view = make("Hello wrold, the end of teh line.", prose(false), backend);
    await settle(1);
    expect(asked).toEqual([{ lang: "en-US", text: "Hello wrold, the end of teh line." }]);
    expect(misspellings(view.state).map((m) => [m.from, m.to, m.word])).toEqual([[6, 11, "wrold"], [24, 27, "teh"]]);
    expect(view.dom.querySelectorAll(".cm-misspelled")).toHaveLength(2);
    view.destroy();
  });
  it("counts positions the way the editor does, with an emoji before the word", async () => {
    const { backend } = fake(["teh"]);
    const view = make("😀 teh", prose(false), backend);
    await settle(1);
    expect(misspellings(view.state).map((m) => [m.from, m.word])).toEqual([[3, "teh"]]);
    view.destroy();
  });
  it("waits for typing to stop, and asks once for the text as it is then", async () => {
    const { backend, asked } = fake(["teh"]);
    const view = make("start", prose(false), backend);
    await settle(1);
    asked.length = 0;
    view.dispatch({ changes: { from: 5, insert: " teh" } });
    await settle(SPELL_DEBOUNCE_MS - 50);
    view.dispatch({ changes: { from: 9, insert: "." } });
    await settle(SPELL_DEBOUNCE_MS - 50);
    expect(asked).toEqual([]);
    await settle(100);
    expect(asked.map((a) => a.text)).toEqual(["start teh."]);
    expect(misspellings(view.state).map((m) => m.word)).toEqual(["teh"]);
    view.destroy();
  });
  it("drops an answer for text that was changed meanwhile, and asks again", async () => {
    let release!: (r: { misses: { start: number; end: number }[] }) => void;
    const asked: string[] = [];
    const backend: SpellBackend = {
      check: (_l, text) => {
        asked.push(text);
        return asked.length === 1 ? new Promise((r) => (release = r)) : Promise.resolve({ misses: [{ start: 0, end: 3 }] });
      },
    };
    const view = make("teh cat", prose(false), backend);
    await settle(1);
    view.dispatch({ changes: { from: 0, insert: "x" } });
    release({ misses: [{ start: 0, end: 3 }] });
    await settle(1);
    // The old answer would have underlined "xte": nothing yet.
    expect(misspellings(view.state)).toEqual([]);
    await settle(SPELL_DEBOUNCE_MS + 1);
    expect(asked).toEqual(["teh cat", "xteh cat"]);
    expect(misspellings(view.state).map((m) => m.word)).toEqual(["xte"]);
    view.destroy();
  });
  it("shows nothing and does not fail when the backend does not answer", async () => {
    const backend: SpellBackend = { check: () => Promise.reject(new Error("no backend")) };
    const view = make("teh cat", prose(false), backend);
    await settle(1);
    expect(misspellings(view.state)).toEqual([]);
    view.dispatch({ changes: { from: 0, insert: "a" } });
    await settle(SPELL_DEBOUNCE_MS + 1);
    expect(view.state.doc.toString()).toBe("ateh cat");
    view.destroy();
  });
  it("does not ask when the text has nothing that looks like a word", async () => {
    const { backend, asked } = fake([]);
    const view = make("1 2 3 ...\n- - -", prose(false), backend);
    await settle(1);
    expect(asked).toEqual([]);
    view.destroy();
  });
  it("does not underline the word the caret is in while it is typed, and does when the caret leaves", async () => {
    const { backend } = fake(["teh"]);
    const view = make("a teh b", prose(false), backend);
    Object.defineProperty(view, "hasFocus", { get: () => true });
    view.dispatch({ selection: { anchor: 4 } });
    view.dispatch({ changes: { from: 7, insert: "!" } });
    await settle(SPELL_DEBOUNCE_MS + 1);
    expect(misspellings(view.state)).toEqual([]);
    view.dispatch({ selection: { anchor: 0 } });
    await settle(SPELL_SCROLL_MS + 1);
    expect(misspellings(view.state).map((m) => m.word)).toEqual(["teh"]);
    view.destroy();
  });
  it("sends Markdown without its code, and code without anything but comments and strings", async () => {
    const a = fake(["teh", "instal"]);
    const v1 = make("teh `instal` text", prose(true), a.backend, [markdown()]);
    await settle(1);
    expect(misspellings(v1.state).map((m) => m.word)).toEqual(["teh"]);
    v1.destroy();
    const b = fake(["tehFunc", "teh"]);
    const v2 = make("function tehFunc() { return 'teh'; } // teh", code, b.backend, [javascript()]);
    await settle(1);
    expect(misspellings(v2.state).map((m) => m.from)).toEqual([29, 40]);
    v2.destroy();
  });
  it("waits for the language of a Markdown tab to load before it sends, so that code is not mistaken for prose", async () => {
    const { backend, asked } = fake(["teh", "instal"]);
    const view = make("teh `instal` text", prose(true), backend);
    await settle(SPELL_TREE_WAIT_MS * 3);
    expect(asked).toEqual([]);
    view.dispatch({ effects: StateEffect.appendConfig.of(markdown()) });
    await settle(SPELL_SCROLL_MS + 1);
    expect(asked.map((a) => a.text.replace(/\s+/g, " "))).toEqual(["teh text"]);
    expect(misspellings(view.state).map((m) => m.word)).toEqual(["teh"]);
    view.destroy();
  });
  it("goes ahead without the syntax tree when it does not come", async () => {
    const { backend, asked } = fake(["teh"]);
    const view = make("teh text", prose(true), backend);
    await settle(SPELL_TREE_WAIT_MS * (SPELL_TREE_RETRIES + 1));
    expect(asked.map((a) => a.text)).toEqual(["teh text"]);
    view.destroy();
  });
  it("does not wait for a syntax tree in plain text", async () => {
    const { backend, asked } = fake([]);
    const view = make("some words", prose(false), backend);
    await settle(1);
    expect(asked).toHaveLength(1);
    view.destroy();
  });
  it("stops asking, and forgets what it knows, when it is taken away", async () => {
    const { backend, asked } = fake(["teh"]);
    const view = make("teh", prose(false), backend);
    await settle(1);
    expect(misspellings(view.state)).toHaveLength(1);
    asked.length = 0;
    view.destroy();
    await settle(2000);
    expect(asked).toEqual([]);
  });
});
