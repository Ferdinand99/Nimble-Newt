// @vitest-environment jsdom
// Two tabs side by side, both editable: which tab is on which side, what follows the focus, one text for a tab shown twice,
// and that no unsaved text is lost when tabs are saved, closed, reloaded or restored from the session.
import { SearchQuery } from "@codemirror/search";
import { searchOpenTabs, replaceInOpenTabs } from "./openTabSearch";
import { undo } from "@codemirror/commands";
import { StateEffect, Text } from "@codemirror/state";
import { EditorView, ViewPlugin } from "@codemirror/view";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import type { RestoredTab, SessionMeta } from "../lib/api";

const toasts: string[] = [];
const sessionSave = vi.fn(async (_meta: SessionMeta) => {});
const buffers = new Map<string, string>();
const saved: { path: string; text: string }[] = [];
let disk: Record<string, { text: string; mtimeMs: number }> = {};
let largePaths = new Set<string>();
let sheetChoice = "discard";
/** While set, reading a file waits for it: a tab that is still being read. */
let gate: Promise<void> | null = null;
/** When set, every read waits for its own release, which the test triggers in any order. */
let queued = false;
const waiting: (() => void)[] = [];
/** While set, opening a file in the large-file viewer fails. */
let lfFails = false;

vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setTitle: async () => {} }) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: vi.fn() }));
vi.mock("../ui/toast", () => ({ toast: (m: string) => void toasts.push(m) }));
vi.mock("../ui/dialog", () => ({ openSheet: vi.fn(async () => sheetChoice), confirmSheet: vi.fn(async () => true) }));
vi.mock("../ui/largeView", () => ({ LargeViewer: class { setVisible() {} destroy() {} setFollow() {} } }));
vi.mock("../lib/api", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/api")>();
  return {
    ...real,
    api: {
      sessionSave: (meta: SessionMeta) => sessionSave(meta),
      bufferWrite: vi.fn(async (id: string, text: string) => void buffers.set(id, text)),
      bufferDelete: vi.fn(async (id: string) => void buffers.delete(id)),
      docWrite: vi.fn(async () => {}),
      mdForget: vi.fn(async () => {}),
      fileMeta: vi.fn(async (path: string) => ({ size: 10, large: largePaths.has(path) })),
      fileMtimes: vi.fn(async (paths: string[]) => paths.map((p) => disk[p]?.mtimeMs ?? null)),
      openFile: vi.fn(async (path: string) => {
        if (gate) await gate;
        if (queued) await new Promise<void>((r) => waiting.push(r));
        const f = disk[path];
        if (!f) throw new Error("not found");
        return { path, text: f.text, encoding: "UTF-8", eol: "LF", lossy: false, mtimeMs: f.mtimeMs, size: f.text.length };
      }),
      lfOpen: vi.fn(async () => {
        if (lfFails) throw new Error("cannot open");
        return {
          id: "lf1",
          info: { encoding: "UTF-8", eol: "LF" },
          status: { done: true, size: 1, indexedBytes: 1, indexedLines: 1, totalLines: 1 },
          edit: { editable: true, reason: null, dirty: false, lines: 1, canUndo: false, canRedo: false, changes: 0, revision: 0, usedBytes: 0, limitBytes: 1, saving: false, generation: 1, resetGeneration: 0 },
        };
      }),
      lfClose: vi.fn(async () => {}),
      saveFile: vi.fn(async (path: string, text: string) => {
        saved.push({ path, text });
        disk[path] = { text, mtimeMs: (disk[path]?.mtimeMs ?? 0) + 1 };
        return { mtimeMs: disk[path].mtimeMs, lossy: false };
      }),
      editorconfigFor: vi.fn(async () => ({ files: [], warnings: [] })),
    },
  };
});

Range.prototype.getClientRects = () => Object.assign([], { item: () => null }) as unknown as DOMRectList;
Range.prototype.getBoundingClientRect = () => new DOMRect();

const { workspace } = await import("./workspace");
const split = await import("./split");
const { toggleBookmarkAt, bookmarkedLines } = await import("../editor/bookmarks");

const text = (id: string) => workspace.textOf(workspace.docs.find((d) => d.id === id)!);
const idOf = (title: string) => workspace.docs.find((d) => d.title === title)!.id;
const type = (view: typeof workspace.primary, at: number, insert: string) => view.dispatch({ changes: { from: at, insert }, userEvent: "input.type" });
const tab = (id: string, buffer: string, extra: Partial<RestoredTab> = {}): RestoredTab => ({
  id, path: null, title: id, encoding: "UTF-8", eol: "LF", language: null, dirty: true,
  selectionAnchor: 0, selectionHead: 0, scrollTop: 0, scrollLeft: 0, savedMtimeMs: null, bookmarks: [], buffer, ...extra,
});

/** A new tab (not shown unless it is the first). */
function addTab(title: string, content: string): string {
  const d = workspace.newDoc(content, false);
  d.title = title;
  return d.id;
}

async function openTwo(): Promise<{ a: string; b: string }> {
  const a = addTab("a.txt", "alpha");
  const b = addTab("b.txt", "bravo");
  await workspace.activate(a);
  await split.openSplit("right", { second: b });
  return { a, b };
}

describe("two different tabs side by side", () => {
  beforeEach(async () => {
    toasts.length = 0;
    buffers.clear();
    saved.length = 0;
    disk = {};
    largePaths = new Set();
    sheetChoice = "discard";
    gate = null;
    queued = false;
    waiting.length = 0;
    lfFails = false;
    workspace.busyTimeoutMs = 5000;
    sessionSave.mockClear();
    if (workspace.primary) split.closeSplit();
    const col = document.createElement("div");
    const host = document.createElement("div");
    host.id = "editor";
    col.append(host);
    document.body.replaceChildren(col);
    if (!workspace.primary) workspace.mount(host);
    else host.replaceWith(workspace.primary.dom.parentElement ?? host);
    workspace.docs = [];
    workspace.sideDoc = [null, null];
    workspace.focusSide = 0;
    workspace.mirror = false;
  });

  it("finds edited and untitled text, replaces selected matches once, and leaves files on disk alone", async () => {
    disk["/p/a.txt"] = { text: "disk original", mtimeMs: 1 };
    await workspace.openPaths(["/p/a.txt"]);
    const file = workspace.active!;
    type(workspace.view, 0, "fox FOX foxes ");
    const untitled = workspace.newDoc("fox on another line\nfox", false);
    const search = new SearchQuery({ search: "(fox)", regexp: true, wholeWord: true, replace: "[$1]" });
    const found = await searchOpenTabs(workspace, search, true);
    expect(found.tabs.map((tab) => [tab.doc.id, tab.matches.length])).toEqual([[file.id, 2], [untitled.id, 2]]);
    expect(found.tabs[0].matches[1].insert).toBe("[FOX]");
    expect(replaceInOpenTabs(workspace, [found.tabs[0]])).toBe(true);
    expect(text(file.id)).toBe("[fox] [FOX] foxes disk original");
    expect(text(untitled.id)).toBe("fox on another line\nfox");
    expect(workspace.runHistory(undo)).toBe(true);
    expect(text(file.id)).toBe("fox FOX foxes disk original");
    expect(disk["/p/a.txt"].text).toBe("disk original");
    expect(saved).toHaveLength(0);
  });

  it("substitutes an unmatched optional group with empty text and undoes both edits together", async () => {
    disk["/p/groups.txt"] = { text: "b ab", mtimeMs: 1 };
    await workspace.openPaths(["/p/groups.txt"]);
    const doc = workspace.active!;
    const preview = (replace: string) =>
      searchOpenTabs(workspace, new SearchQuery({ search: "(a)?b", regexp: true, replace }), true);
    const invalid = await preview("[$2]");
    expect(invalid.tabs[0].matches.map(({ insert }) => insert)).toEqual(["[$2]", "[$2]"]);
    const result = await preview("[$1]");
    expect(result.tabs[0].matches.map(({ insert }) => insert)).toEqual(["[]", "[a]"]);
    expect(replaceInOpenTabs(workspace, result.tabs)).toBe(true);
    expect(text(doc.id)).toBe("[] [a]");
    expect(workspace.runHistory(undo)).toBe(true);
    expect(text(doc.id)).toBe("b ab");
    expect(disk["/p/groups.txt"].text).toBe("b ab");
    expect(saved).toHaveLength(0);
  });

  it("refuses the whole selected batch after editing, closing or renaming a matching tab", async () => {
    const a = workspace.newDoc("target", false);
    const b = workspace.newDoc("target", false);
    await workspace.activate(b.id);
    const q = new SearchQuery({ search: "target", caseSensitive: true, replace: "change" });
    const preview = () => searchOpenTabs(workspace, q, true);
    const edited = await preview();
    type(workspace.view, 6, "!");
    expect(replaceInOpenTabs(workspace, edited.tabs)).toBe(false);
    expect(text(a.id)).toBe("target");

    const renamed = await preview();
    vi.mocked(saveDialog).mockResolvedValueOnce("/p/renamed.txt");
    expect(await workspace.saveAs(b)).toBe(true);
    expect(replaceInOpenTabs(workspace, renamed.tabs)).toBe(false);
    expect(text(a.id)).toBe("target");

    const closed = await preview();
    expect(await workspace.close(b.id)).toBe(true);
    expect(replaceInOpenTabs(workspace, closed.tabs)).toBe(false);
    expect(text(a.id)).toBe("target");
  });

  it("replaces in a mirrored tab only once and restores both panes on one undo", async () => {
    const doc = workspace.newDoc("one one", false);
    await workspace.activate(doc.id);
    await split.openSplit("right");
    expect(workspace.mirror).toBe(true);
    const r = await searchOpenTabs(workspace, new SearchQuery({ search: "one", replace: "two" }), true);
    expect(r.tabs).toHaveLength(1);
    expect(replaceInOpenTabs(workspace, r.tabs)).toBe(true);
    expect(workspace.primary.state.doc.toString()).toBe("two two");
    expect(workspace.secondary!.state.doc.toString()).toBe("two two");
    expect(workspace.runHistory(undo)).toBe(true);
    expect(workspace.secondary!.state.doc.toString()).toBe("one one");
  });

  it("searches restored tabs on demand and reports separate large and read-only searches", async () => {
    disk["/p/lazy.txt"] = { text: "copy", mtimeMs: 1 };
    largePaths.add("/p/big.txt");
    await workspace.restore([
      tab("current", "COPY"),
      tab("lazy", "", { path: "/p/lazy.txt", dirty: false, buffer: null }),
      tab("large", "", { path: "/p/big.txt", dirty: false, buffer: null }),
      tab("read", "copy", { mdView: "read" }),
    ], "current");
    const r = await searchOpenTabs(workspace, new SearchQuery({ search: "copy", caseSensitive: true }), false);
    expect(r.tabs.map(({ doc }) => doc.id)).toEqual(["lazy"]);
    expect(r.skipped).toBe(2);
    expect(workspace.activeId).toBe("current");
    expect(saved).toHaveLength(0);
  });

  it("jumps by keyboard to the occurrence in the correct tab from the open-tabs scope", async () => {
    const first = workspace.newDoc("needle in the first tab", false);
    const second = workspace.newDoc("line one\nneedle in the second tab", false);
    await workspace.activate(first.id);
    const panel = document.createElement("section");
    panel.id = "fif";
    document.body.append(panel);
    const { openFindInFiles, closeFindInFiles } = await import("../ui/fif");
    openFindInFiles();
    const scope = panel.querySelector("select")!;
    expect(scope.value).toBe("tabs");
    expect(openDialog).not.toHaveBeenCalled();
    const query = panel.querySelector<HTMLInputElement>('input[type="text"]')!;
    query.value = "needle";
    query.focus();
    const press = (key: string) => document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));
    press("Enter");
    await vi.waitFor(() => expect(panel.querySelectorAll("button.fif-match")).toHaveLength(2));
    press("ArrowDown");
    press("ArrowDown");
    press("Enter");
    await vi.waitFor(() => expect(workspace.activeId).toBe(second.id));
    const { from, to } = workspace.view.state.selection.main;
    expect(workspace.view.state.sliceDoc(from, to)).toBe("needle");
    expect(workspace.view.state.doc.lineAt(from).number).toBe(2);
    closeFindInFiles();
  });

  it("shows two tabs, each in its own editor, and each can be edited on its own", async () => {
    const { a, b } = await openTwo();
    expect(workspace.sideDoc).toEqual([a, b]);
    expect(workspace.mirror).toBe(false);
    expect(workspace.primary.state.doc.toString()).toBe("alpha");
    expect(workspace.secondary!.state.doc.toString()).toBe("bravo");
    type(workspace.secondary!, 5, "!");
    type(workspace.primary, 0, ">");
    expect(text(a)).toBe(">alpha");
    expect(text(b)).toBe("bravo!");
    expect(workspace.primary.state.doc.toString()).toBe(">alpha");
    expect(workspace.docs.map((d) => workspace.isDirty(d))).toEqual([true, true]);
  });

  it("lets the side that has the focus decide what the active tab is", async () => {
    const { a, b } = await openTwo();
    expect(workspace.activeId).toBe(a);
    const seen: string[] = [];
    const off = workspace.on((k) => void seen.push(k));
    workspace.secondary!.contentDOM.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
    expect(workspace.focusSide).toBe(1);
    expect(workspace.activeId).toBe(b);
    expect(workspace.active?.title).toBe("b.txt");
    expect(workspace.view).toBe(workspace.secondary);
    expect(workspace.focusedView()).toBe(workspace.secondary);
    expect(seen).toContain("active");
    off();
    workspace.primary.contentDOM.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
    expect(workspace.activeId).toBe(a);
    expect(workspace.view).toBe(workspace.primary);
  });

  it("gives every side its own cursor", async () => {
    await openTwo();
    workspace.primary.dispatch({ selection: { anchor: 2 } });
    workspace.secondary!.dispatch({ selection: { anchor: 4 } });
    expect(workspace.primary.state.selection.main.head).toBe(2);
    expect(workspace.secondary!.state.selection.main.head).toBe(4);
  });

  it("does not show a tab twice when it is picked on the other side: the focus goes there", async () => {
    const { a, b } = await openTwo();
    await workspace.activate(b);
    expect(workspace.focusSide).toBe(1);
    expect(workspace.sideDoc).toEqual([a, b]);
    expect(workspace.mirror).toBe(false);
  });

  it("puts a tab picked from the strip on the side that has the focus, and the old one stays open", async () => {
    const { a, b } = await openTwo();
    const c = addTab("c.txt", "charlie");
    await workspace.activate(c);
    expect(workspace.sideDoc).toEqual([c, b]);
    expect(workspace.docs.map((d) => d.id)).toContain(a);
    // What was typed in the tab that left the side is still there when it comes back.
    workspace.primary.dispatch({ changes: { from: 0, insert: "C" } });
    await workspace.activate(a);
    expect(workspace.sideDoc).toEqual([a, b]);
    expect(workspace.primary.state.doc.toString()).toBe("alpha");
    expect(text(c)).toBe("Ccharlie");
  });

  it("moves a tab to the other side: the two tabs trade places and nothing is lost", async () => {
    const { a, b } = await openTwo();
    type(workspace.primary, 5, "1");
    type(workspace.secondary!, 5, "2");
    await split.moveToOtherSide();
    expect(workspace.sideDoc).toEqual([b, a]);
    expect(workspace.focusSide).toBe(1);
    expect(workspace.activeId).toBe(a);
    expect(workspace.primary.state.doc.toString()).toBe("bravo2");
    expect(workspace.secondary!.state.doc.toString()).toBe("alpha1");
  });

  it("opens a split from one tab by moving it to the other side: the next tab takes the first side", async () => {
    const a = addTab("a.txt", "alpha");
    const b = addTab("b.txt", "bravo");
    await workspace.activate(a);
    await split.moveToOtherSide();
    expect(workspace.sideDoc).toEqual([b, a]);
    expect(workspace.split).toBe(true);
  });

  it("makes an empty tab for the other side when a lone tab is moved", async () => {
    const a = addTab("a.txt", "alpha");
    await workspace.activate(a);
    await split.moveToOtherSide();
    expect(workspace.docs).toHaveLength(2);
    expect(workspace.sideDoc[1]).toBe(a);
    expect(text(workspace.sideDoc[0]!)).toBe("");
  });

  it("drops a background tab on a side in place of what the side shows", async () => {
    const { a, b } = await openTwo();
    const c = addTab("c.txt", "charlie");
    await split.placeTab(c, 1);
    expect(workspace.sideDoc).toEqual([a, c]);
    expect(workspace.focusSide).toBe(1);
    expect(workspace.docs.some((d) => d.id === b)).toBe(true);
    expect(text(b)).toBe("bravo");
  });

  it("applies the settings that change the editor to both sides at once", async () => {
    await openTwo();
    const { settings } = await import("../lib/settings");
    settings.set({ wordWrap: !settings.value.wordWrap });
    const wrapped = (v: typeof workspace.primary) => v.contentDOM.classList.contains("cm-lineWrapping");
    expect(wrapped(workspace.primary)).toBe(settings.value.wordWrap);
    expect(wrapped(workspace.secondary!)).toBe(settings.value.wordWrap);
  });

  it("skips the tab of the other side in Next Tab", async () => {
    const { a, b } = await openTwo();
    const c = addTab("c.txt", "charlie");
    workspace.nextTab(1);
    await vi.waitFor(() => expect(workspace.sideDoc).toEqual([c, b]));
    workspace.nextTab(1);
    await vi.waitFor(() => expect(workspace.sideDoc).toEqual([a, b]));
  });

  describe("closing", () => {
    it("closing the tab of a side shows the next tab there, and the focus stays", async () => {
      const { a, b } = await openTwo();
      const c = addTab("c.txt", "charlie");
      expect(await workspace.close(b)).toBe(true);
      await vi.waitFor(() => expect(workspace.sideDoc).toEqual([a, c]));
      expect(workspace.focusSide).toBe(0);
      expect(workspace.secondary!.state.doc.toString()).toBe("charlie");
    });

    it("the split goes when only the other side's tab is left, and that tab stays with its text", async () => {
      const { a, b } = await openTwo();
      type(workspace.primary, 5, "?");
      expect(await workspace.close(b)).toBe(true);
      expect(workspace.split).toBe(false);
      expect(workspace.sideDoc).toEqual([a, null]);
      expect(workspace.primary.state.doc.toString()).toBe("alpha?");
      expect(document.querySelector(".split-pane")).toBeNull();
    });

    it("closing the tab of the first side leaves the other side's tab in the one editor, with its unsaved text", async () => {
      const { a, b } = await openTwo();
      type(workspace.secondary!, 5, "#");
      expect(await workspace.close(a)).toBe(true);
      expect(workspace.split).toBe(false);
      expect(workspace.sideDoc).toEqual([b, null]);
      expect(workspace.primary.state.doc.toString()).toBe("bravo#");
      expect(workspace.isDirty(workspace.active!)).toBe(true);
    });

    it("asks before closing a tab with changes on the side that does not have the focus, and cancel keeps it", async () => {
      const { b } = await openTwo();
      type(workspace.secondary!, 5, "x");
      sheetChoice = "cancel";
      expect(await workspace.close(b)).toBe(false);
      expect(workspace.sideDoc[1]).toBe(b);
      expect(workspace.secondary!.state.doc.toString()).toBe("bravox");
    });

    it("saves the changes of a tab on the second side before closing it when asked to", async () => {
      const { b } = await openTwo();
      const d = workspace.docs.find((x) => x.id === b)!;
      d.path = "/p/b.txt";
      d.savedDoc = d.state!.doc;
      disk["/p/b.txt"] = { text: "bravo", mtimeMs: 1 };
      d.savedMtime = 1;
      type(workspace.secondary!, 5, "x");
      sheetChoice = "save";
      expect(await workspace.close(b)).toBe(true);
      expect(saved).toEqual([{ path: "/p/b.txt", text: "bravox" }]);
    });

    it("closing the tab that both sides show leaves one editor with the next tab", async () => {
      const a = addTab("a.txt", "alpha");
      const b = addTab("b.txt", "bravo");
      await workspace.activate(a);
      await split.openSplit("right");
      expect(workspace.mirror).toBe(true);
      expect(await workspace.close(a)).toBe(true);
      await vi.waitFor(() => expect(workspace.activeId).toBe(b));
      expect(workspace.split).toBe(false);
      expect(workspace.primary.state.doc.toString()).toBe("bravo");
    });
  });

  describe("saving", () => {
    async function fileTabs(): Promise<{ a: string; b: string }> {
      disk["/p/a.txt"] = { text: "alpha", mtimeMs: 1 };
      disk["/p/b.txt"] = { text: "bravo", mtimeMs: 1 };
      await workspace.openPaths(["/p/a.txt", "/p/b.txt"]);
      const a = idOf("a.txt");
      const b = idOf("b.txt");
      await workspace.activate(a);
      await split.openSplit("right", { second: b });
      return { a, b };
    }

    it("Save writes the text of the tab on the side that has the focus, whichever side that is", async () => {
      const { a, b } = await fileTabs();
      type(workspace.primary, 5, "1");
      type(workspace.secondary!, 5, "2");
      workspace.setFocusSide(1);
      expect(await workspace.save(workspace.active!)).toBe(true);
      expect(saved).toEqual([{ path: "/p/b.txt", text: "bravo2" }]);
      expect(workspace.isDirty(workspace.docs.find((d) => d.id === b)!)).toBe(false);
      expect(workspace.isDirty(workspace.docs.find((d) => d.id === a)!)).toBe(true);
    });

    it("Save All writes both sides, each with its own text, and clears both dirty marks", async () => {
      await fileTabs();
      type(workspace.primary, 5, "1");
      type(workspace.secondary!, 5, "2");
      expect(await workspace.saveAll()).toBe(true);
      expect(saved.sort((x, y) => x.path.localeCompare(y.path))).toEqual([
        { path: "/p/a.txt", text: "alpha1" },
        { path: "/p/b.txt", text: "bravo2" },
      ]);
      expect(workspace.docs.map((d) => workspace.isDirty(d))).toEqual([false, false]);
    });

    it("an outside change to the file of the second side reloads it into that editor", async () => {
      const { b } = await fileTabs();
      disk["/p/b.txt"] = { text: "bravo, changed elsewhere", mtimeMs: 5 };
      await workspace.reloadClean("/p/b.txt");
      expect(workspace.secondary!.state.doc.toString()).toBe("bravo, changed elsewhere");
      expect(workspace.isDirty(workspace.docs.find((d) => d.id === b)!)).toBe(false);
    });

    it("an outside change is not loaded over unsaved text on the second side", async () => {
      await fileTabs();
      type(workspace.secondary!, 5, "!");
      disk["/p/b.txt"] = { text: "other", mtimeMs: 5 };
      await workspace.reloadClean("/p/b.txt");
      expect(workspace.secondary!.state.doc.toString()).toBe("bravo!");
    });
  });

  describe("one tab on both sides", () => {
    async function mirrored(): Promise<string> {
      const a = addTab("a.txt", "alpha");
      addTab("b.txt", "bravo");
      await workspace.activate(a);
      await split.openSplit("right");
      return a;
    }

    it("shows the same text; what is typed on either side appears on both", async () => {
      const a = await mirrored();
      expect(workspace.mirror).toBe(true);
      expect(workspace.sideDoc).toEqual([a, a]);
      type(workspace.secondary!, 5, "S");
      expect(workspace.primary.state.doc.toString()).toBe("alphaS");
      expect(workspace.secondary!.state.doc.toString()).toBe("alphaS");
      type(workspace.primary, 0, "P");
      expect(workspace.primary.state.doc.toString()).toBe("PalphaS");
      expect(workspace.secondary!.state.doc.toString()).toBe("PalphaS");
      expect(text(a)).toBe("PalphaS");
    });

    it("has one undo history: Undo undoes the last edit wherever it was typed", async () => {
      await mirrored();
      type(workspace.primary, 0, "P");
      workspace.secondary!.dispatch({ changes: { from: 6, insert: "S" }, userEvent: "input.type" });
      workspace.focusSide = 1;
      expect(workspace.view).toBe(workspace.primary);
      undo(workspace.view);
      expect(workspace.primary.state.doc.toString()).toBe("Palpha");
      expect(workspace.secondary!.state.doc.toString()).toBe("Palpha");
      undo(workspace.view);
      expect(workspace.secondary!.state.doc.toString()).toBe("alpha");
    });

    it("keeps a cursor on each side", async () => {
      await mirrored();
      workspace.primary.dispatch({ selection: { anchor: 1 } });
      workspace.secondary!.dispatch({ selection: { anchor: 4 } });
      type(workspace.primary, 0, "ab");
      expect(workspace.primary.state.selection.main.head).toBe(3);
      expect(workspace.secondary!.state.selection.main.head).toBe(6);
    });

    it("is dirty once, and Save writes the one text", async () => {
      disk["/p/a.txt"] = { text: "alpha", mtimeMs: 1 };
      await workspace.openPaths(["/p/a.txt"]);
      await split.openSplit("right");
      type(workspace.secondary!, 5, "!");
      expect(workspace.docs.filter((d) => workspace.isDirty(d))).toHaveLength(1);
      await workspace.save(workspace.active!);
      expect(saved).toEqual([{ path: "/p/a.txt", text: "alpha!" }]);
      expect(workspace.isDirty(workspace.active!)).toBe(false);
    });

    it("hands the real text and its history to the second editor when the first side shows another tab", async () => {
      const a = await mirrored();
      type(workspace.primary, 5, "1");
      type(workspace.secondary!, 0, "2");
      const b = idOf("b.txt");
      workspace.focusSide = 0;
      await workspace.activate(b);
      expect(workspace.sideDoc).toEqual([b, a]);
      expect(workspace.mirror).toBe(false);
      expect(workspace.secondary!.state.doc.toString()).toBe("2alpha1");
      expect(text(a)).toBe("2alpha1");
      workspace.setFocusSide(1);
      undo(workspace.view);
      expect(workspace.secondary!.state.doc.toString()).toBe("alpha1");
      undo(workspace.view);
      expect(workspace.secondary!.state.doc.toString()).toBe("alpha");
    });

    it("stops being a copy when the second side shows another tab", async () => {
      const a = await mirrored();
      const b = idOf("b.txt");
      type(workspace.primary, 5, "!");
      workspace.setFocusSide(1);
      await workspace.activate(b);
      expect(workspace.sideDoc).toEqual([a, b]);
      expect(workspace.mirror).toBe(false);
      expect(workspace.primary.state.doc.toString()).toBe("alpha!");
      expect(workspace.secondary!.state.doc.toString()).toBe("bravo");
    });
  });

  describe("closing the split", () => {
    it("keeps the tab of the side that has the focus in the one editor, and every text is kept", async () => {
      const { a, b } = await openTwo();
      type(workspace.primary, 5, "1");
      type(workspace.secondary!, 5, "2");
      workspace.setFocusSide(1);
      split.closeSplit();
      expect(workspace.split).toBe(false);
      expect(workspace.sideDoc).toEqual([b, null]);
      expect(workspace.primary.state.doc.toString()).toBe("bravo2");
      expect(text(a)).toBe("alpha1");
      expect(workspace.isDirty(workspace.docs.find((d) => d.id === a)!)).toBe(true);
      expect(workspace.docs).toHaveLength(2);
      await workspace.activate(a);
      expect(workspace.primary.state.doc.toString()).toBe("alpha1");
    });

    it("changing the layout of an open split keeps both tabs", async () => {
      const { a, b } = await openTwo();
      await split.openSplit("below");
      expect(workspace.sideDoc).toEqual([a, b]);
      expect(document.getElementById("editor")!.parentElement!.classList.contains("split-below")).toBe(true);
    });
  });

  describe("large files and the Markdown view", () => {
    it("a large file cannot be put on a side", async () => {
      await openTwo();
      largePaths.add("/p/big.log");
      disk["/p/big.log"] = { text: "x", mtimeMs: 1 };
      await workspace.openPaths(["/p/big.log"]);
      // Showing it closed the split (it has the whole area): the tab of the side that had the focus stays.
      expect(workspace.split).toBe(false);
      expect(workspace.active?.large).toBeTruthy();
      toasts.length = 0;
      const a = workspace.docs.find((d) => d.title === "a.txt")!;
      await workspace.activate(a.id);
      await split.placeTab(idOf("big.log"), 1);
      expect(toasts.join()).toContain("large file");
      expect(workspace.split).toBe(false);
    });

    it("Split View on a large file says why nothing happens", async () => {
      largePaths.add("/p/big.log");
      disk["/p/big.log"] = { text: "x", mtimeMs: 1 };
      await workspace.openPaths(["/p/big.log"]);
      expect(await split.openSplit("right")).toBe(false);
      expect(workspace.split).toBe(false);
      expect(toasts.join()).toContain("large file");
    });

    it("a tab that cannot be shown says so, and does not talk about large files", async () => {
      await openTwo();
      largePaths.add("/p/c.txt");
      lfFails = true;
      await workspace.restore([tab("a", "alpha"), tab("b", "bravo"), tab("c", "", { path: "/p/c.txt", title: "c.txt", buffer: null, dirty: false, savedMtimeMs: 1 })], "a");
      toasts.length = 0;
      await split.placeTab("c", 1);
      expect(toasts.some((m) => m.includes("could not be shown on that side"))).toBe(true);
      expect(toasts.some((m) => m.includes("large file has a view"))).toBe(false);
    });

    it("moving a tab while a side still reads its tab is refused with a clear message after a while, not queued for ever", async () => {
      disk["/p/c.txt"] = { text: "charlie", mtimeMs: 1 };
      await workspace.restore([tab("a", "alpha"), tab("b", "bravo"), tab("c", "", { path: "/p/c.txt", title: "c.txt", buffer: null, dirty: false, savedMtimeMs: 1 })], "a");
      await split.openSplit("right", { second: "b" });
      gate = new Promise<void>(() => {}); // a read that never returns
      await workspace.close("b");
      workspace.busyTimeoutMs = 20;
      toasts.length = 0;
      await split.moveToOtherSide();
      expect(toasts).toEqual(["A tab on the other side is still being read. Try again in a moment."]);
      expect(workspace.sideDoc).toEqual(["a", null]);
    });

    it("the divider says what it controls and where it is", async () => {
      await openTwo();
      const handle = document.querySelector(".split-handle")!;
      expect(handle.getAttribute("aria-controls")).toBe("editor");
      expect(handle.getAttribute("aria-valuetext")).toBe("Left side 50 %");
      await split.openSplit("below");
      expect(handle.getAttribute("aria-valuetext")).toBe("Top side 50 %");
    });

    it("a Markdown tab that was in the reading view is shown as the editor on a side", async () => {
      const a = addTab("a.txt", "alpha");
      const md = addTab("m.md", "# hi");
      workspace.docs.find((d) => d.id === md)!.mdView = "read";
      await workspace.activate(a);
      await split.openSplit("right", { second: md });
      expect(workspace.docs.find((d) => d.id === md)!.mdView).toBe("edit");
      expect(workspace.sideDoc[1]).toBe(md);
    });
  });

  describe("one tab on both sides: the copy never runs the real editor's filters again", () => {
    const misIndented = "function f() {\n    if (x) {\n  }\n}\n";
    async function jsCopy(): Promise<void> {
      const d = workspace.newDoc(misIndented, false);
      await workspace.activate(d.id);
      await workspace.setLanguage(d, "javascript");
      await split.openSplit("right");
      expect(workspace.mirror).toBe(true);
      // The first side's cursor sits after a closing brace that is not indented the way the language expects (line 3).
      workspace.primary.dispatch({ selection: { anchor: 31 } });
    }
    const equal = () => expect(workspace.secondary!.state.doc.toString()).toBe(workspace.primary.state.doc.toString());

    it.each(["input.type", "input.complete"])("typing in the copy (%s) keeps both texts equal, and every key is kept", async (userEvent) => {
      await jsCopy();
      for (const [i, ch] of ["x", "y", "z"].entries()) {
        workspace.secondary!.dispatch({ changes: { from: i, insert: ch }, userEvent });
        equal();
      }
      expect(workspace.primary.state.doc.toString().startsWith("xyz")).toBe(true);
    });

    it("typing in the real editor and in the copy, one after the other, keeps both texts equal", async () => {
      await jsCopy();
      for (let i = 0; i < 4; i++) {
        type(workspace.primary, 0, "a");
        equal();
        type(workspace.secondary!, 0, "b");
        equal();
      }
      expect(workspace.primary.state.doc.toString().startsWith("babababa")).toBe(true);
    });

    it("if the two texts ever differ, the copy is made equal to the real editor again instead of the change being passed on", async () => {
      const a = workspace.newDoc("alpha", false);
      await workspace.activate(a.id);
      await split.openSplit("right");
      const copy = workspace.secondary!;
      copy.setState(copy.state.update({ changes: { from: 0, insert: "zzz" } }).state);
      expect(() => type(copy, 0, "k")).not.toThrow();
      // The key is kept: it is put on the real editor's text where the user saw it, and the copy is made equal at once.
      expect(workspace.primary.state.doc.toString()).toBe("kalpha");
      expect(copy.state.doc.toString()).toBe("kalpha");
      // And it works again.
      type(copy, 6, "!");
      expect(workspace.primary.state.doc.toString()).toBe("kalpha!");
      expect(copy.state.doc.toString()).toBe("kalpha!");
    });

    it("the copy has no undo history of its own: a native undo in it goes to the one history", async () => {
      const d = workspace.newDoc("alpha", false);
      await workspace.activate(d.id);
      await split.openSplit("right");
      type(workspace.primary, 0, "P");
      type(workspace.secondary!, 6, "S");
      workspace.secondary!.contentDOM.dispatchEvent(new InputEvent("beforeinput", { inputType: "historyUndo", bubbles: true, cancelable: true }));
      const afterNative = workspace.primary.state.doc.toString();
      undo(workspace.view);
      expect([afterNative, workspace.primary.state.doc.toString()]).toEqual(["Palpha", "alpha"]);
      expect(workspace.secondary!.state.doc.toString()).toBe("alpha");
    });

    it("Undo with the focus on the copy brings the change into view there", async () => {
      const d = workspace.newDoc("alpha\nbravo\ncharlie", false);
      await workspace.activate(d.id);
      await split.openSplit("right");
      workspace.primary.dispatch({ selection: { anchor: 0 } });
      type(workspace.primary, 12, "X");
      workspace.setFocusSide(1);
      workspace.secondary!.dispatch({ selection: { anchor: 0 } });
      workspace.runHistory(undo);
      expect(workspace.primary.state.doc.toString()).toBe("alpha\nbravo\ncharlie");
      expect(workspace.secondary!.state.selection.main.head).toBe(workspace.primary.state.selection.main.head);
    });
  });

  describe("putting tabs on the sides while the same tab is on both", () => {
    const names = (ids: (string | null)[]) => ids.map((id) => workspace.docs.find((d) => d.id === id)?.title ?? null);

    it("a tab dropped on the right half is shown there (the shared tab stays on the left)", async () => {
      const a = addTab("a.txt", "alpha");
      addTab("b.txt", "bravo");
      const c = addTab("c.txt", "charlie");
      await workspace.activate(a);
      await split.openSplit("right");
      await split.placeTab(c, 1);
      expect({ sideDoc: [...workspace.sideDoc], mirror: workspace.mirror, toasts: [...toasts] }).toEqual({ sideDoc: [a, c], mirror: false, toasts: [] });
      expect(workspace.focusSide).toBe(1);
    });

    it("the same when another tab comes first in the strip", async () => {
      addTab("b.txt", "bravo");
      const a = addTab("a.txt", "alpha");
      const c = addTab("c.txt", "charlie");
      await workspace.activate(a);
      await split.openSplit("right");
      await split.placeTab(c, 1);
      expect(names(workspace.sideDoc)).toEqual(names([a, c]));
    });

    it("a tab dropped on the left half takes the first side, and the shared tab stays on the right with its text and history", async () => {
      const a = addTab("a.txt", "alpha");
      const c = addTab("c.txt", "charlie");
      await workspace.activate(a);
      await split.openSplit("right");
      type(workspace.secondary!, 5, "1");
      await split.placeTab(c, 0);
      expect(workspace.sideDoc).toEqual([c, a]);
      expect(workspace.secondary!.state.doc.toString()).toBe("alpha1");
      workspace.setFocusSide(1);
      undo(workspace.view);
      expect(workspace.secondary!.state.doc.toString()).toBe("alpha");
    });

    it("moving the shared tab when it is the only tab makes a new empty tab for the other side, and says nothing about large files", async () => {
      const d = addTab("only.txt", "only");
      await workspace.activate(d);
      await split.openSplit("right");
      await split.moveToOtherSide();
      expect(toasts).toEqual([]);
      expect(workspace.docs).toHaveLength(2);
      expect(workspace.mirror).toBe(false);
      expect(workspace.sideDoc.includes(d)).toBe(true);
    });
  });

  describe("an editor never has text typed into it that belongs to no tab", () => {
    async function restored(): Promise<void> {
      disk["/p/c.txt"] = { text: "charlie", mtimeMs: 1 };
      await workspace.restore([tab("a", "alpha"), tab("b", "bravo"), tab("c", "", { path: "/p/c.txt", title: "c.txt", buffer: null, dirty: false, savedMtimeMs: 1 })], "a");
    }
    const tick = async (n = 20) => {
      for (let i = 0; i < n; i++) await Promise.resolve();
    };
    const allText = () => workspace.docs.map((d) => workspace.textOf(d)).join("|");

    it("a side whose tab was closed is an empty read-only editor until the next tab is read", async () => {
      await restored();
      await split.openSplit("right", { second: "b" });
      let release!: () => void;
      gate = new Promise<void>((r) => (release = r));
      await workspace.close("b");
      await tick();
      expect(workspace.sideDoc).toEqual(["a", null]);
      const typing = workspace.secondary!.state.doc.length;
      workspace.secondary!.dispatch({ changes: { from: 0, insert: "TYPED " } });
      expect(workspace.secondary!.state.readOnly).toBe(true);
      expect(workspace.secondary!.state.doc.length).toBe(typing);
      expect(workspace.secondary!.state.doc.toString()).toBe("");
      release();
      gate = null;
      await vi.waitFor(() => expect(workspace.sideDoc).toEqual(["a", "c"]));
      expect(workspace.secondary!.state.doc.toString()).toBe("charlie");
      expect(allText()).not.toContain("TYPED");
    });

    it("Move to the Other Side while that tab is being read waits for it, then trades the two tabs; no editor is left without a tab", async () => {
      await restored();
      await split.openSplit("right", { second: "b" });
      let release!: () => void;
      gate = new Promise<void>((r) => (release = r));
      await workspace.close("b");
      await tick();
      const moving = split.moveToOtherSide();
      release();
      gate = null;
      await moving;
      expect(workspace.sideDoc).toEqual(["c", "a"]);
      expect(workspace.primary.state.doc.toString()).toBe("charlie");
      expect(workspace.secondary!.state.doc.toString()).toBe("alpha");
      type(workspace.primary, 0, "TYPED ");
      expect(allText()).toContain("TYPED charlie");
    });

    it("another tab chosen for that side while the first is being read wins", async () => {
      await restored();
      await split.openSplit("right", { second: "b" });
      let release!: () => void;
      gate = new Promise<void>((r) => (release = r));
      await workspace.close("b");
      await tick();
      workspace.setFocusSide(1);
      const d = addTab("d.txt", "delta");
      await workspace.activate(d);
      expect(workspace.sideDoc).toEqual(["a", d]);
      release();
      gate = null;
      await tick(50);
      await new Promise((r) => setTimeout(r, 10));
      expect(workspace.sideDoc).toEqual(["a", d]);
      expect(workspace.secondary!.state.doc.toString()).toBe("delta");
    });

    it("a second editor that is still waiting for its tab cannot be typed in, and the tab arrives intact", async () => {
      await restored();
      let release!: () => void;
      gate = new Promise<void>((r) => (release = r));
      const opening = split.openSplit("right", { second: "c" });
      await tick();
      workspace.secondary!.dispatch({ changes: { from: 0, insert: "TYPED " } });
      expect(workspace.secondary!.state.doc.toString()).toBe("");
      release();
      gate = null;
      await opening;
      expect(workspace.secondary!.state.doc.toString()).toBe("charlie");
      expect(allText()).not.toContain("TYPED");
    });
  });

  describe("the copy never loses a key, whatever happens to it", () => {
    async function shared(textIn: string): Promise<typeof workspace.primary> {
      const d = workspace.newDoc(textIn, false);
      await workspace.activate(d.id);
      await split.openSplit("right");
      expect(workspace.mirror).toBe(true);
      workspace.setFocusSide(1);
      return workspace.secondary!;
    }
    const P = () => workspace.primary.state.doc.toString();
    const C = () => workspace.secondary!.state.doc.toString();
    const tick = async (n = 30) => {
      for (let i = 0; i < n; i++) await Promise.resolve();
    };

    it("a listener that touches the copy while a change is passed on does not make the next key go missing", async () => {
      const copy = await shared("alpha");
      const off = workspace.on((k) => {
        if (k === "doc" && workspace.secondary) workspace.secondary.dispatch({ effects: EditorView.scrollIntoView(0) });
      });
      const errors: string[] = [];
      for (const [i, ch] of ["1", "2", "3"].entries()) {
        try {
          type(copy, i, ch);
        } catch (e) {
          errors.push(String(e));
        }
        await tick();
      }
      off();
      expect({ primary: P(), copy: C(), errors }).toEqual({ primary: "123alpha", copy: "123alpha", errors: [] });
    });

    it("the same when several transactions are dispatched together (an IME)", async () => {
      const copy = await shared("ab");
      const off = workspace.on((k) => {
        if (k === "doc" && workspace.secondary) workspace.secondary.dispatch({ effects: EditorView.scrollIntoView(0) });
      });
      const t1 = copy.state.update({ changes: { from: 1, insert: "ka" }, userEvent: "input.type.compose" });
      const t2 = t1.state.update({ changes: { from: 1, to: 3, insert: "か" }, userEvent: "input.type.compose" });
      copy.dispatch([t1, t2]);
      off();
      await tick();
      expect({ primary: P(), copy: C() }).toEqual({ primary: "aかb", copy: "aかb" });
    });

    it("a difference of equal length between the two texts is found by the full check a moment later and put right; the key is kept", async () => {
      const copy = await shared("alpha");
      copy.setState(copy.state.update({ changes: { from: 0, to: 1, insert: "Z" } }).state);
      const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
      type(copy, 5, "!");
      expect(P()).toBe("alpha!");
      await vi.waitFor(() => expect(C()).toBe("alpha!"), { timeout: 2000 });
      expect(P()).toBe("alpha!");
      warn.mockRestore();
    });

    it("per key only the sizes of the two texts are compared; the full comparison runs once, after the last key", async () => {
      const copy = await shared("alpha\nbeta\n");
      const eq = vi.spyOn(Text.prototype, "eq");
      for (let i = 0; i < 30; i++) type(i % 2 ? copy : workspace.primary, 1, "x");
      expect(eq).not.toHaveBeenCalled();
      await vi.waitFor(() => expect(eq).toHaveBeenCalled(), { timeout: 2000 });
      const calls = eq.mock.calls.length;
      expect(calls).toBeLessThan(5);
      eq.mockRestore();
      expect(C()).toBe(P());
    });

    it("the real editor's newer text is never overwritten: a bookmark toggled in a copy that is behind is mapped, and nothing is lost", async () => {
      const copy = await shared("old line one\nold line two\n");
      const older = copy.state;
      workspace.updateState(workspace.active!, { changes: { from: 0, to: workspace.primary.state.doc.length, insert: "NEW" } });
      copy.setState(older);
      const err = vi.spyOn(console, "error").mockImplementation(() => {});
      expect(() => toggleBookmarkAt(copy, 20)).not.toThrow();
      await tick();
      expect(err).not.toHaveBeenCalled();
      err.mockRestore();
      expect({ primary: P(), copy: C() }).toEqual({ primary: "NEW", copy: "NEW" });
      expect(toasts.filter((m) => m.includes("Recovered") || m.includes("out of step"))).toEqual([]);
    });

    it("a bookmark toggled in a copy that is behind lands on the line the user saw", async () => {
      const copy = await shared("a\nb\nc\n");
      const older = copy.state;
      workspace.updateState(workspace.active!, { changes: { from: 0, insert: "NEW\n" } });
      copy.setState(older);
      toggleBookmarkAt(copy, 2);
      await tick();
      const st = workspace.primary.state;
      expect({ primary: P(), marked: bookmarkedLines(st).map((n) => st.doc.line(n).text) }).toEqual({ primary: "NEW\na\nb\nc\n", marked: ["b"] });
    });

    it("after a rebase the copy's cursor is after the key typed, so the next key follows it; Undo takes back only the keys", async () => {
      const copy = await shared("alpha");
      copy.setState(copy.state.update({ changes: { from: 0, insert: "zzz" } }).state);
      copy.dispatch({ changes: { from: 0, insert: "k" }, selection: { anchor: 1 }, userEvent: "input.type" });
      const head = copy.state.selection.main.head;
      copy.dispatch({ changes: { from: head, insert: "m" }, selection: { anchor: head + 1 }, userEvent: "input.type" });
      await tick();
      expect({ head, p: P(), c: C() }).toEqual({ head: 1, p: "kmalpha", c: "kmalpha" });
      undo(workspace.primary);
      expect(P()).toBe("alpha");
      expect(C()).toBe("alpha");
    });

    it("when a change of the copy cannot be put on the real editor, the real editor stays as it is and the typed text is kept in a new tab", async () => {
      const copy = await shared("alpha beta\n");
      workspace.updateState(workspace.active!, { changes: { from: 0, insert: "NEWER " } });
      const real = workspace.primary;
      const spy = vi.spyOn(real, "dispatch").mockImplementationOnce(() => {
        throw new RangeError("cannot");
      });
      const err = vi.spyOn(console, "error").mockImplementation(() => {});
      type(copy, 0, "k");
      spy.mockRestore();
      err.mockRestore();
      await tick();
      expect(P()).toBe("NEWER alpha beta\n");
      expect(C()).toBe("NEWER alpha beta\n");
      const recovered = workspace.docs.find((d) => d.title.startsWith("Recovered text from"));
      expect(recovered).toBeDefined();
      expect(workspace.textOf(recovered!)).toContain("k");
      expect(toasts.some((m) => m.includes("kept in the tab"))).toBe(true);
    });

    it("a change reaching the real editor while the copy is in its own update does not make the resync recurse", async () => {
      const copy = await shared("alpha");
      let armed = false;
      copy.dispatch({
        effects: StateEffect.appendConfig.of(
          ViewPlugin.define(() => ({
            update(u: { docChanged: boolean }) {
              if (armed && u.docChanged) {
                armed = false;
                workspace.primary.dispatch({ changes: { from: 0, insert: "P" } });
              }
            },
          })),
        ),
      });
      const proto = Object.getPrototypeOf(workspace) as Record<string, (...a: unknown[]) => unknown>;
      const orig = proto.resyncCopy;
      let calls = 0;
      proto.resyncCopy = function (this: unknown, ...a: unknown[]) {
        calls++;
        return orig.apply(this, a);
      };
      armed = true;
      try {
        type(copy, 5, "k");
        const syncCalls = calls;
        await tick(50);
        expect(syncCalls).toBeLessThan(6);
      } finally {
        proto.resyncCopy = orig;
      }
      expect({ primary: P(), copy: C() }).toEqual({ primary: "Palphak", copy: "Palphak" });
    });

    it("a difference of other length: the key is rebased onto the real editor's text, not dropped", async () => {
      const copy = await shared("alpha");
      copy.setState(copy.state.update({ changes: { from: 0, insert: "zzz" } }).state);
      type(copy, 0, "k");
      await tick();
      expect({ primary: P(), copy: C() }).toEqual({ primary: "kalpha", copy: "kalpha" });
    });

    it("while the copy has missed a change of the real editor (a pass-on that failed), a key typed in the copy lands where the user saw it", async () => {
      const copy = await shared("alpha beta");
      // The copy cannot take the next change from the real editor.
      const real = workspace.primary;
      const spy = vi.spyOn(copy, "dispatch").mockImplementationOnce(() => {
        throw new RangeError("busy");
      });
      real.dispatch({ changes: { from: 0, insert: "X" }, userEvent: "input.type" });
      spy.mockRestore();
      // The copy still shows "alpha beta" until it is made equal; a key typed in it before that is rebased.
      type(copy, 11 - 1, "!");
      await tick();
      expect({ primary: P(), copy: C() }).toEqual({ primary: "Xalpha bet!a", copy: "Xalpha bet!a" });
    });

    it("a bookmark set in the copy goes to the tab, and survives closing the split and the session", async () => {
      const copy = await shared("one\ntwo\nthree\n");
      toggleBookmarkAt(copy, 4);
      expect(bookmarkedLines(copy.state)).toEqual([2]);
      expect(bookmarkedLines(workspace.primary.state)).toEqual([2]);
      await workspace.flush();
      expect(sessionSave.mock.calls.at(-1)![0].tabs[0].bookmarks).toEqual([2]);
      split.closeSplit();
      expect(bookmarkedLines(workspace.primary.state)).toEqual([2]);
    });

    it("a bookmark set in the real editor shows in the copy too", async () => {
      const copy = await shared("one\ntwo\nthree\n");
      toggleBookmarkAt(workspace.primary, 8);
      expect(bookmarkedLines(copy.state)).toEqual([3]);
    });
  });

  describe("closing both side tabs while a tab is still being read", () => {
    async function threeFile(): Promise<void> {
      disk["/p/c.txt"] = { text: "charlie", mtimeMs: 1 };
      disk["/p/d.txt"] = { text: "delta", mtimeMs: 1 };
      await workspace.restore(
        [tab("a", "alpha"), tab("b", "bravo"), tab("c", "", { path: "/p/c.txt", title: "c.txt", buffer: null, dirty: false, savedMtimeMs: 1 }), tab("d", "", { path: "/p/d.txt", title: "d.txt", buffer: null, dirty: false, savedMtimeMs: 1 })],
        "a",
      );
      await split.openSplit("right", { second: "b" });
      expect(workspace.sideDoc).toEqual(["a", "b"]);
    }
    const tick = async (n = 60) => {
      for (let i = 0; i < n; i++) await Promise.resolve();
    };
    const allText = () => workspace.docs.map((d) => workspace.textOf(d)).join("|");

    it("the later read lands first: one editor with a tab, nothing typed is lost", async () => {
      await threeFile();
      queued = true;
      await workspace.close("b");
      await tick();
      await workspace.close("a");
      await tick();
      waiting[waiting.length - 1]?.();
      await tick();
      waiting[0]?.();
      queued = false;
      await tick();
      await new Promise((r) => setTimeout(r, 10));
      expect(workspace.split).toBe(false);
      expect(workspace.sideDoc[0]).not.toBeNull();
      expect(workspace.activeId).not.toBeNull();
      type(workspace.primary, 0, "TYPED ");
      expect(allText()).toContain("TYPED ");
      expect(workspace.primary.state.facet(EditorView.editable)).toBe(true);
    });

    it("the reads land in order: one editor with a tab, and it is the nearest one", async () => {
      await threeFile();
      queued = true;
      await workspace.close("b");
      await tick();
      await workspace.close("a");
      await tick();
      waiting[0]?.();
      await tick();
      waiting[1]?.();
      queued = false;
      await tick();
      await new Promise((r) => setTimeout(r, 10));
      expect(workspace.split).toBe(false);
      expect(workspace.activeId).not.toBeNull();
      expect(workspace.primary.state.facet(EditorView.editable)).toBe(true);
      expect(workspace.primary.state.doc.toString()).toBe(workspace.textOf(workspace.active!));
    });

    it("both sides never get the same replacement tab", async () => {
      await threeFile();
      queued = true;
      await workspace.close("b");
      await tick();
      expect(workspace.sideDoc).toEqual(["a", null]);
      expect(workspace.split).toBe(true);
      waiting.forEach((r) => r());
      queued = false;
      await tick();
      await new Promise((r) => setTimeout(r, 10));
      expect(workspace.sideDoc[0]).not.toBe(workspace.sideDoc[1]);
    });

    it("closing the last tab on both sides with nothing read yet leaves an empty tab, not a dead editor", async () => {
      const a = addTab("a.txt", "alpha");
      const b = addTab("b.txt", "bravo");
      await workspace.activate(a);
      await split.openSplit("right", { second: b });
      await workspace.close(b);
      await workspace.close(a);
      expect(workspace.split).toBe(false);
      expect(workspace.docs).toHaveLength(1);
      expect(workspace.activeId).toBe(workspace.docs[0].id);
      expect(workspace.primary.state.facet(EditorView.editable)).toBe(true);
    });
  });

  describe("the session", () => {
    const lastSession = () => sessionSave.mock.calls.at(-1)![0];

    it("writes the sides, the focus and every unsaved text, also for the side that is not shown first", async () => {
      const { a, b } = await openTwo();
      type(workspace.primary, 5, "1");
      type(workspace.secondary!, 5, "2");
      workspace.setFocusSide(1);
      await workspace.flush();
      const s = lastSession();
      expect(s.active).toBe(b);
      expect(s.split).toEqual({ orientation: "right", first: a, second: b, focus: 1, ratio: 50 });
      expect(buffers.get(a)).toBe("alpha1");
      expect(buffers.get(b)).toBe("bravo2");
    });

    it("writes no split for one editor", async () => {
      addTab("a.txt", "x");
      await workspace.activate(workspace.docs[0].id);
      await workspace.flush();
      expect(lastSession().split).toBeNull();
    });

    async function restart(): Promise<void> {
      const meta = lastSession();
      const restored = meta.tabs.map((t) => tab(t.id, buffers.get(t.id) ?? "", { ...t, buffer: buffers.has(t.id) ? buffers.get(t.id)! : null }));
      split.closeSplit();
      workspace.docs = [];
      workspace.sideDoc = [null, null];
      workspace.focusSide = 0;
      workspace.mirror = false;
      await workspace.restore(restored, meta.active, meta.split);
    }

    it("brings back both sides after a restart, with the text that was not saved, on the right sides and with the focus", async () => {
      const { a, b } = await openTwo();
      type(workspace.primary, 5, "1");
      type(workspace.secondary!, 5, "2");
      workspace.setFocusSide(1);
      workspace.secondary!.dispatch({ selection: { anchor: 3 } });
      await workspace.flush();
      await restart();
      expect(workspace.split).toBe(true);
      expect(workspace.sideDoc).toEqual([a, b]);
      expect(workspace.focusSide).toBe(1);
      expect(workspace.primary.state.doc.toString()).toBe("alpha1");
      expect(workspace.secondary!.state.doc.toString()).toBe("bravo2");
      expect(workspace.secondary!.state.selection.main.head).toBe(3);
      expect(workspace.docs.map((d) => workspace.isDirty(d))).toEqual([true, true]);
      expect(document.querySelectorAll(".split-pane")).toHaveLength(1);
    });

    it("restores a tab shown on both sides as one text on both", async () => {
      const a = addTab("a.txt", "alpha");
      await workspace.activate(a);
      await split.openSplit("below");
      type(workspace.secondary!, 5, "!");
      await workspace.flush();
      await restart();
      expect(workspace.mirror).toBe(true);
      expect(workspace.primary.state.doc.toString()).toBe("alpha!");
      expect(workspace.secondary!.state.doc.toString()).toBe("alpha!");
      expect(document.getElementById("editor")!.parentElement!.classList.contains("split-below")).toBe(true);
    });

    it("restores clean file tabs on both sides too (they are read again)", async () => {
      disk["/p/a.txt"] = { text: "alpha", mtimeMs: 1 };
      disk["/p/b.txt"] = { text: "bravo", mtimeMs: 1 };
      await workspace.openPaths(["/p/a.txt", "/p/b.txt"]);
      await workspace.activate(idOf("a.txt"));
      await split.openSplit("right", { second: idOf("b.txt") });
      await workspace.flush();
      await restart();
      expect(workspace.sideDoc).toEqual([idOf("a.txt"), idOf("b.txt")]);
      expect(workspace.secondary!.state.doc.toString()).toBe("bravo");
    });

    it("opens as one editor when the split in the session does not fit the tabs", async () => {
      const a = addTab("a.txt", "alpha");
      await workspace.activate(a);
      await workspace.flush();
      const meta = lastSession();
      workspace.docs = [];
      workspace.sideDoc = [null, null];
      await workspace.restore(meta.tabs.map((t) => tab(t.id, "alpha", { ...t })), meta.active, { orientation: "right", first: a, second: "gone", focus: 1 });
      expect(workspace.split).toBe(false);
      expect(workspace.activeId).toBe(a);
    });

    it("when the second tab (the one that had the focus) cannot be shown, the tab that had the focus is the one shown", async () => {
      disk["/p/a.txt"] = { text: "alpha", mtimeMs: 1 };
      disk["/p/big.log"] = { text: "x", mtimeMs: 1 };
      largePaths.add("/p/big.log");
      const rest = [tab("a", "", { path: "/p/a.txt", buffer: null, dirty: false, title: "a.txt" }), tab("big", "", { path: "/p/big.log", buffer: null, dirty: false, title: "big.log" })];
      await workspace.restore(rest, "big", { orientation: "right", first: "a", second: "big", focus: 1, ratio: 50 });
      expect(workspace.split).toBe(false);
      expect(workspace.activeId).toBe("big");
    });

    it("opens as one editor when the second tab turns out to be a large file", async () => {
      disk["/p/a.txt"] = { text: "alpha", mtimeMs: 1 };
      disk["/p/big.log"] = { text: "x", mtimeMs: 1 };
      largePaths.add("/p/big.log");
      const rest = [tab("a", "", { path: "/p/a.txt", buffer: null, dirty: false, title: "a.txt" }), tab("big", "", { path: "/p/big.log", buffer: null, dirty: false, title: "big.log" })];
      await workspace.restore(rest, "a", { orientation: "right", first: "a", second: "big", focus: 0, ratio: 50 });
      expect(workspace.split).toBe(false);
      expect(workspace.activeId).toBe("a");
      expect(workspace.docs).toHaveLength(2);
    });
  });
});
