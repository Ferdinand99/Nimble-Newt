// @vitest-environment jsdom
// Spell checking in the workspace: which tabs are checked, and what the menu and the commands do with the answers.
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { misspellings, SPELL_DEBOUNCE_MS, SPELL_SCROLL_MS } from "../editor/spellcheck";
import type { SpellLanguage, SpellReport } from "../lib/api";

let files: Record<string, string> = {};
const toasts: string[] = [];
const languages: SpellLanguage[] = [{ id: "en-US", name: "English (US)" }, { id: "en-GB", name: "English (UK)" }, { id: "nb", name: "Norsk bokmål" }];
const bad: Record<string, string[]> = { "en-US": ["teh", "wrold"], "en-GB": ["teh", "color"], nb: ["ikkke"] };
const spellCheck = vi.fn(async (lang: string, text: string): Promise<SpellReport> => ({
  misses: [...text.matchAll(/[\p{L}]+/gu)].filter((m) => (bad[lang] ?? []).includes(m[0])).map((m) => ({ start: m.index!, end: m.index! + m[0].length })),
  truncated: false,
}));
const spellSuggest = vi.fn(async (_lang: string, word: string) => (word === "teh" ? ["the", "tech", "ten"] : []));
const spellAdd = vi.fn(async (lang: string, word: string) => {
  bad[lang] = (bad[lang] ?? []).filter((w) => w !== word);
  // The user's file in the stand-in "disk".
  files[`/data/spelling/${lang}.txt`] = `${files[`/data/spelling/${lang}.txt`] ?? ""}${word}\n`;
  return true;
});
const spellIgnore = vi.fn(async () => {});
const spellUserDictionary = vi.fn(async (lang: string) => `/data/spelling/${lang}.txt`);
const sessionSave = vi.fn(async (_meta: unknown) => {});
const menus: { label: string; run?: () => void; disabled?: boolean; separator?: boolean; checked?: boolean }[][] = [];

vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setTitle: async () => {} }) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: vi.fn(async () => null) }));
vi.mock("../ui/toast", () => ({ toast: (m: string) => void toasts.push(m) }));
vi.mock("../ui/menu", () => ({ showMenu: (entries: (typeof menus)[number]) => void menus.push(entries), closeMenu: () => {} }));
vi.mock("../ui/palette", () => ({ quickPick: vi.fn(async (items: { value: unknown }[]) => items[0]?.value ?? null) }));
vi.mock("../lib/api", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/api")>();
  return {
    ...real,
    api: {
      sessionSave: (m: unknown) => sessionSave(m),
      bufferWrite: vi.fn(async () => {}),
      bufferDelete: vi.fn(async () => {}),
      docWrite: vi.fn(async () => {}),
      fileMeta: vi.fn(async () => ({ size: 10, large: false })),
      openFile: vi.fn(async (path: string) => {
        const text = files[path];
        if (text === undefined) throw new Error("not found");
        return { path, text, encoding: "UTF-8", eol: "LF", lossy: false, mtimeMs: 1, size: text.length };
      }),
      editorconfigFor: vi.fn(async () => ({})),
      gitRefresh: vi.fn(async () => ({ state: "noRepo", branch: null, detached: false, unborn: false })),
      mdForget: vi.fn(async () => {}),
      spellLanguages: vi.fn(async () => languages),
      spellCheck: (l: string, t: string) => spellCheck(l, t),
      spellSuggest: (l: string, w: string) => spellSuggest(l, w),
      spellAdd: (l: string, w: string) => spellAdd(l, w),
      spellIgnore: () => spellIgnore(),
      spellUserDictionary: (l: string) => spellUserDictionary(l),
    },
  };
});

Range.prototype.getClientRects = () => Object.assign([], { item: () => null }) as unknown as DOMRectList;
Range.prototype.getBoundingClientRect = () => new DOMRect();

// Loaded before the first test, so that opening a Markdown tab does not wait for the module under fake timers.
await import("@codemirror/lang-markdown");
const { Workspace } = await import("./workspace");
const spell = await import("./spell");
const { settings } = await import("../lib/settings");

const flush = async (ms = 0) => {
  await vi.advanceTimersByTimeAsync(ms);
};

describe("spell checking in the workspace", () => {
  let ws: InstanceType<typeof Workspace>;
  let stop: () => void;
  const words = () => misspellings(ws.view.state).map((m) => m.word);
  beforeEach(async () => {
    vi.useFakeTimers();
    files = { "/n/a.md": "teh `teh` wrold\n", "/n/b.txt": "plain teh text\n", "/n/c.js": "// teh comment\nconst teh = 'wrold';\n", "/n/d.rs": "fn main() {}\n" };
    bad["en-US"] = ["teh", "wrold"];
    toasts.length = 0;
    menus.length = 0;
    for (const m of [spellCheck, spellSuggest, spellAdd, spellIgnore, spellUserDictionary, sessionSave]) m.mockClear();
    settings.value = { ...settings.value, spellcheck: true, spellcheckCode: false, spellLanguage: "auto", locale: "en", editorconfig: false, gitMarkers: false };
    const host = document.createElement("div");
    host.id = "editor";
    document.body.replaceChildren(host);
    ws = new Workspace();
    ws.mount(host);
    // jsdom has no layout: what is on screen is the whole text.
    Object.defineProperty(ws.view, "visibleRanges", { get: () => [{ from: 0, to: ws.view.state.doc.length }] });
    stop = spell.initSpell(ws);
    await flush();
  });
  afterEach(() => {
    stop();
    vi.useRealTimers();
  });

  it("underlines the misspelled words of a Markdown tab, but not the ones in its code", async () => {
    await ws.openPaths(["/n/a.md"]);
    // The Markdown language loads right after the tab opens, and checking waits for the text to settle once more.
    await flush(SPELL_SCROLL_MS + 50);
    expect(spellCheck).toHaveBeenCalledWith("en-US", expect.any(String));
    expect(words()).toEqual(["teh", "wrold"]);
    expect(misspellings(ws.view.state)[0].from).toBe(0);
    expect(spell.spellPlan(ws.active)).toEqual({ lang: "en-US", mode: "prose", markdown: true });
  });

  it("checks plain text, and leaves code alone unless the setting for code is on", async () => {
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    expect(words()).toEqual(["teh"]);
    spellCheck.mockClear();
    await ws.openPaths(["/n/c.js"]);
    await flush(50);
    expect(spellCheck).not.toHaveBeenCalled();
    expect(words()).toEqual([]);
    expect(spell.spellPlan(ws.active)).toBeNull();
    settings.set({ spellcheckCode: true });
    await flush(50);
    expect(words()).toEqual(["teh", "wrold"]);
    expect(spell.spellPlan(ws.active)).toEqual({ lang: "en-US", mode: "code", markdown: false });
    settings.set({ spellcheckCode: false });
    await flush(50);
    expect(words()).toEqual([]);
  });

  it("checks the tab of each side of a split, whichever side has the focus", async () => {
    await ws.openPaths(["/n/b.txt", "/n/a.md"]);
    await flush(SPELL_SCROLL_MS + 50);
    const b = ws.docs.find((d) => d.title === "b.txt")!;
    const md = ws.docs.find((d) => d.title === "a.md")!;
    await ws.activate(b.id);
    const second = new EditorView({ state: EditorState.create({ doc: "" }), parent: document.body, dispatchTransactions: (trs, v) => ws.dispatchSecondary(trs, v) });
    Object.defineProperty(second, "visibleRanges", { get: () => [{ from: 0, to: second.state.doc.length }] });
    ws.attachSecondary(second);
    expect(await ws.fillSecondary(md.id)).toBe(true);
    await flush(SPELL_SCROLL_MS + 50);
    expect(misspellings(ws.primary.state).map((m) => m.word)).toEqual(["teh"]);
    expect(misspellings(second.state).map((m) => m.word)).toEqual(["teh", "wrold"]);
    // Each side has the plan of its own tab (Markdown skips the code in it), and the status bar follows the side that has the focus.
    expect(spell.spellPlan(ws.docOfView(ws.primary))).toEqual({ lang: "en-US", mode: "prose", markdown: false });
    expect(spell.spellPlan(ws.docOfView(second))).toEqual({ lang: "en-US", mode: "prose", markdown: true });
    expect(spell.spellPlan(ws.active)).toEqual(spell.spellPlan(b));
    ws.setFocusSide(1);
    expect(spell.spellPlan(ws.active)).toEqual(spell.spellPlan(md));
    second.destroy();
  });

  it("is switched off and on by the setting, and by the command", async () => {
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    expect(words()).toEqual(["teh"]);
    settings.set({ spellcheck: false });
    await flush(50);
    expect(words()).toEqual([]);
    expect(ws.view.dom.querySelector(".cm-misspelled")).toBeNull();
    spell.toggleSpellcheck();
    await flush(50);
    expect(settings.value.spellcheck).toBe(true);
    expect(words()).toEqual(["teh"]);
    expect(toasts.at(-1)).toMatch(/on/);
  });

  it("follows the interface language, and the setting for the language when it is not automatic", async () => {
    settings.set({ locale: "nb" });
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    expect(spell.spellPlan(ws.active)?.lang).toBe("nb");
    settings.set({ spellLanguage: "en-GB" });
    await flush(50);
    expect(spell.spellPlan(ws.active)?.lang).toBe("en-GB");
    expect(words()).toEqual(["teh"]);
  });

  it("lets a tab pick its own dictionary or switch checking off, and remembers that in the session", async () => {
    await ws.openPaths(["/n/b.txt", "/n/a.md"]);
    await flush(50);
    const md = ws.active!;
    spell.setTabLanguage(md, "en-GB");
    await flush(50);
    expect(spell.spellPlan(md)?.lang).toBe("en-GB");
    expect(words()).toEqual(["teh"]);
    await ws.flush();
    const saved = sessionSave.mock.calls.at(-1)![0] as { tabs: { path: string; spellLang: string | null }[] };
    expect(saved.tabs.map((t) => [t.path, t.spellLang])).toEqual([["/n/b.txt", null], ["/n/a.md", "en-GB"]]);
    spell.setTabLanguage(md, "off");
    await flush(50);
    expect(words()).toEqual([]);
    expect(spell.spellPlan(md)).toBeNull();
    // The other tab is still checked.
    await ws.activate(ws.docs[0].id);
    await flush(50);
    expect(words()).toEqual(["teh"]);
    spell.setTabLanguage(md, null);
    await ws.activate(md.id);
    await flush(50);
    expect(words()).toEqual(["teh", "wrold"]);
  });

  it("starts a tab restored from the session with the dictionary it had", async () => {
    await ws.restore([{ id: "r1", path: "/n/b.txt", title: "b.txt", encoding: "UTF-8", eol: "LF", language: null, dirty: false, selectionAnchor: 0, selectionHead: 0, scrollTop: 0, scrollLeft: 0, savedMtimeMs: 1, buffer: null, spellLang: "nb" }], "r1");
    await flush(50);
    expect(ws.active?.spellLang).toBe("nb");
    expect(spell.spellPlan(ws.active)?.lang).toBe("nb");
    // A dictionary that does not ship is ignored: the tab follows the setting.
    await ws.restore([{ id: "r2", path: "/n/b.txt", title: "b.txt", encoding: "UTF-8", eol: "LF", language: null, dirty: false, selectionAnchor: 0, selectionHead: 0, scrollTop: 0, scrollLeft: 0, savedMtimeMs: 1, buffer: null, spellLang: "xx" }], "r2");
    await flush(50);
    expect(spell.spellPlan(ws.active)?.lang).toBe("en-US");
  });

  it("follows a change of the editor language of the tab", async () => {
    await ws.openPaths(["/n/c.js"]);
    await flush(50);
    expect(spell.spellPlan(ws.active)).toBeNull();
    await ws.setLanguage(ws.active!, "plaintext");
    await flush(50);
    expect(spell.spellPlan(ws.active)?.mode).toBe("prose");
    expect(words()).toContain("comment".length ? "teh" : "");
  });

  it("shows corrections in a menu on the word, and choosing one replaces the word", async () => {
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    const hit = misspellings(ws.view.state)[0];
    await spell.openWordMenu(ws.view, hit, 10, 20);
    expect(spellSuggest).toHaveBeenCalledWith("en-US", "teh");
    const menu = menus.at(-1)!;
    expect(menu.filter((e) => !e.separator).map((e) => e.label)).toEqual(["the", "tech", "ten", "Add to dictionary (English (US))", "Ignore until the program is closed"]);
    menu[1].run?.();
    expect(ws.view.state.doc.toString()).toBe("plain tech text\n");
  });

  it("does not replace a word that changed while the menu was open", async () => {
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    const hit = misspellings(ws.view.state)[0];
    await spell.openWordMenu(ws.view, hit, 0, 0);
    ws.view.dispatch({ changes: { from: hit.from, to: hit.to, insert: "xyz" } });
    menus.at(-1)![0].run?.();
    expect(ws.view.state.doc.toString()).toBe("plain xyz text\n");
  });

  it("says so in the menu when there is nothing to suggest, and the word can still be added or ignored", async () => {
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    ws.view.dispatch({ changes: { from: 6, to: 9, insert: "wrold" } });
    await flush(SPELL_DEBOUNCE_MS + 50);
    const hit = misspellings(ws.view.state)[0];
    expect(hit.word).toBe("wrold");
    await spell.openWordMenu(ws.view, hit, 0, 0);
    const menu = menus.at(-1)!;
    expect(menu[0]).toMatchObject({ label: "No suggestions", disabled: true });
    menu.find((e) => e.label === "Ignore until the program is closed")!.run?.();
    await flush(SPELL_DEBOUNCE_MS);
    expect(spellIgnore).toHaveBeenCalled();
    menu.find((e) => e.label.startsWith("Add to dictionary"))!.run?.();
    await flush(SPELL_DEBOUNCE_MS);
    expect(spellAdd).toHaveBeenCalledWith("en-US", "wrold");
  });

  it("opens the menu without suggestions when the backend is slow to answer", async () => {
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    spellSuggest.mockImplementationOnce(() => new Promise<string[]>(() => {}));
    const opened = spell.openWordMenu(ws.view, misspellings(ws.view.state)[0], 0, 0);
    await flush(spell.SUGGEST_TIMEOUT_MS + 1);
    await opened;
    expect(menus.at(-1)![0]).toMatchObject({ label: "No suggestions", disabled: true });
  });

  it("adds a word to the dictionary, and then stops underlining it", async () => {
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    ws.view.dispatch({ selection: { anchor: 8 } });
    await spell.addWordAtCursor();
    await flush(SPELL_DEBOUNCE_MS + 50);
    expect(spellAdd).toHaveBeenCalledWith("en-US", "teh");
    expect(toasts.at(-1)).toMatch(/teh/);
    expect(words()).toEqual([]);
  });

  it("says so when there is no misspelled word at the cursor", async () => {
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    ws.view.dispatch({ selection: { anchor: 0 } });
    await spell.addWordAtCursor();
    await spell.suggestAtCursor();
    expect(spellAdd).not.toHaveBeenCalled();
    expect(toasts.filter((m) => /no misspelled word/i.test(m))).toHaveLength(2);
  });

  it("puts the first correction in for the word at the cursor", async () => {
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    ws.view.dispatch({ selection: { anchor: 7 } });
    await spell.suggestAtCursor();
    expect(spellSuggest).toHaveBeenCalledWith("en-US", "teh");
    expect(ws.view.state.doc.toString()).toBe("plain the text\n");
  });

  it("checks nothing, by default, when there is no dictionary for the interface language, and says so in the status", async () => {
    settings.set({ locale: "de" });
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    expect(spell.spellPlan(ws.active)).toBeNull();
    expect(spell.spellStatus(ws.active)).toBe("noDictionary");
    expect(words()).toEqual([]);
    expect(spellCheck).not.toHaveBeenCalled();
    // Picking a dictionary for the tab starts checking, and the status names it.
    spell.setTabLanguage(ws.active!, "en-US");
    await flush(50);
    expect(spell.spellStatus(ws.active)).toBe("on");
    expect(words()).toEqual(["teh"]);
    // A dictionary in the settings does it for every tab.
    spell.setTabLanguage(ws.active!, null);
    await flush(50);
    expect(words()).toEqual([]);
    settings.set({ spellLanguage: "en-GB" });
    await flush(50);
    expect(spell.spellPlan(ws.active)?.lang).toBe("en-GB");
    expect(words()).toEqual(["teh"]);
  });

  it("asks the backend once for the corrections of a word that is asked for again before the answer is in", async () => {
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    const hit = misspellings(ws.view.state)[0];
    let answer!: (s: string[]) => void;
    spellSuggest.mockImplementationOnce(() => new Promise<string[]>((r) => (answer = r)));
    const first = spell.openWordMenu(ws.view, hit, 0, 0);
    const second = spell.openWordMenu(ws.view, hit, 0, 0);
    answer(["the"]);
    await Promise.all([first, second]);
    expect(spellSuggest).toHaveBeenCalledTimes(1);
    expect(menus).toHaveLength(2);
  });

  it("brings the open tab with the user's dictionary up to date when a word is added, unless it has changes", async () => {
    files["/data/spelling/en-US.txt"] = "first\n";
    await ws.openPaths(["/data/spelling/en-US.txt", "/n/b.txt"]);
    await flush(50);
    ws.view.dispatch({ selection: { anchor: 8 } });
    await spell.addWordAtCursor();
    await flush(50);
    const dict = ws.docs.find((d) => d.path === "/data/spelling/en-US.txt")!;
    expect(ws.textOf(dict)).toBe("first\nteh\n");
    expect(ws.isDirty(dict)).toBe(false);
    // With unsaved changes in it, the tab is left alone.
    await ws.activate(dict.id);
    ws.view.dispatch({ changes: { from: 0, insert: "mine " } });
    await ws.activate(ws.docs.find((d) => d.title === "b.txt")!.id);
    await flush(50);
    ws.view.dispatch({ changes: { from: 0, insert: "teh " } });
    await flush(SPELL_DEBOUNCE_MS + 50);
    ws.view.dispatch({ selection: { anchor: 1 } });
    await spell.addWordAtCursor();
    await flush(50);
    expect(ws.textOf(dict).startsWith("mine first")).toBe(true);
  });

  it("opens the user's dictionary file of the language in a tab", async () => {
    files["/data/spelling/en-US.txt"] = "";
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    await spell.openUserDictionary();
    expect(spellUserDictionary).toHaveBeenCalledWith("en-US");
    expect(ws.docs.some((d) => d.path === "/data/spelling/en-US.txt")).toBe(true);
  });

  it("offers each dictionary, off for the tab and the setting in the menu of the status bar", async () => {
    await ws.openPaths(["/n/b.txt"]);
    await flush(50);
    const entries = spell.languageEntries(ws.active!);
    expect(entries.filter((e) => !e.separator).map((e) => [e.label, e.checked])).toEqual([
      ["English (US)", true],
      ["English (UK)", false],
      ["Norsk bokmål", false],
      ["Off for this tab", false],
      ["Use the language from the settings", true],
      ["Open my dictionary", undefined],
    ]);
    entries[2].run?.();
    await flush(50);
    expect(ws.active?.spellLang).toBe("nb");
  });
});
