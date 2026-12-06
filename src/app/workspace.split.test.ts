// @vitest-environment jsdom
// Two tabs side by side, both editable: which tab is on which side, what follows the focus, one text for a tab shown twice,
// and that no unsaved text is lost when tabs are saved, closed, reloaded or restored from the session.
import { undo } from "@codemirror/commands";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { RestoredTab, SessionMeta } from "../lib/api";

const toasts: string[] = [];
const sessionSave = vi.fn(async (_meta: SessionMeta) => {});
const buffers = new Map<string, string>();
const saved: { path: string; text: string }[] = [];
let disk: Record<string, { text: string; mtimeMs: number }> = {};
let largePaths = new Set<string>();
let sheetChoice = "discard";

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
        const f = disk[path];
        if (!f) throw new Error("not found");
        return { path, text: f.text, encoding: "UTF-8", eol: "LF", lossy: false, mtimeMs: f.mtimeMs, size: f.text.length };
      }),
      lfOpen: vi.fn(async () => ({ id: "lf1", info: { encoding: "UTF-8", eol: "LF" }, status: { done: true, size: 1, indexedBytes: 1, indexedLines: 1, totalLines: 1 } })),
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
