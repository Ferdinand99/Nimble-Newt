// @vitest-environment jsdom
// "Compare with Saved Version": the file on disk against the buffer of the active tab.
import { beforeEach, describe, expect, it, vi } from "vitest";

const toasts: string[] = [];
const sessionSave = vi.fn(async (_meta: unknown) => {});
let disk: Record<string, { text: string; mtimeMs: number; lossy?: boolean; eol?: string } | null> = {};
/** Paths that cannot be looked at (access denied), and paths that can be looked at but not read. */
let statusErrors: Record<string, string> = {};
let readErrors: Record<string, string> = {};
const openFileAs = vi.fn(async (path: string, enc: string, _eol: string) => {
  const f = disk[path];
  if (readErrors[path]) throw readErrors[path];
  if (!f) throw new Error("not found");
  return { path, text: f.text, encoding: enc, eol: f.eol ?? "LF", lossy: !!f.lossy, mtimeMs: f.mtimeMs, size: f.text.length };
});
const compareText = vi.fn(async (a: string, b: string) => {
  const la = a.split("\n");
  const lb = b.split("\n");
  const same = a === b;
  return { hunks: same ? [] : [{ kind: "changed" as const, aStart: 0, aLen: 1, bStart: 0, bLen: 1 }], aLines: la.length, bLines: lb.length, addedLines: same ? 0 : 1, removedLines: same ? 0 : 1, identical: same, timedOut: false };
});

vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setTitle: async () => {} }) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: vi.fn() }));
vi.mock("../ui/toast", () => ({ toast: (m: string) => void toasts.push(m) }));
vi.mock("../lib/api", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/api")>();
  return {
    ...real,
    api: {
      sessionSave: (meta: unknown) => sessionSave(meta),
      bufferWrite: vi.fn(async () => {}),
      bufferDelete: vi.fn(async () => {}),
      docWrite: vi.fn(async () => {}),
      fileMeta: vi.fn(async () => ({ size: 10, large: false })),
      fileMtimes: vi.fn(async (paths: string[]) => paths.map((p) => disk[p]?.mtimeMs ?? null)),
      fileStatus: vi.fn(async (path: string) => (statusErrors[path] ? { kind: "error", message: statusErrors[path] } : disk[path] ? { kind: "exists", mtimeMs: disk[path]!.mtimeMs } : { kind: "missing" })),
      openFile: (path: string, eol: string) => openFileAs(path, "UTF-8", eol),
      openFileAs: (path: string, enc: string, eol: string) => openFileAs(path, enc, eol),
      compareText: (a: string, b: string) => compareText(a, b),
      mdForget: vi.fn(async () => {}),
    },
  };
});

Range.prototype.getClientRects = () => Object.assign([], { item: () => null }) as unknown as DOMRectList;
Range.prototype.getBoundingClientRect = () => new DOMRect();

const { workspace } = await import("./workspace");
const { compareWithSaved, closeCompare, isComparing } = await import("./compare");

const PATH = "/p/a.txt";
const left = () => document.querySelector(".cm-mergeViewEditors > div:first-child .cm-content") as HTMLElement;
const right = () => document.querySelector(".cm-mergeViewEditors > div:last-child .cm-content") as HTMLElement;
const text = (el: HTMLElement) => [...el.querySelectorAll(".cm-line")].map((l) => l.textContent).join("\n");

async function openTab(content: string, mtimeMs = 1): Promise<void> {
  disk[PATH] = { text: content, mtimeMs };
  await workspace.openPaths([PATH]);
}

describe("Compare with Saved Version", () => {
  beforeEach(async () => {
    toasts.length = 0;
    disk = {};
    statusErrors = {};
    readErrors = {};
    openFileAs.mockClear();
    compareText.mockClear();
    closeCompare();
    const col = document.createElement("div");
    const host = document.createElement("div");
    host.id = "editor";
    col.append(host);
    document.body.replaceChildren(col);
    if (!workspace.view) workspace.mount(host);
    else host.replaceWith(workspace.view.dom.parentElement ?? host);
    workspace.docs = [];
    workspace.activeId = null;
  });

  it("does nothing but explain in a tab without a file", async () => {
    await workspace.activate(workspace.newDoc("scratch").id);
    await compareWithSaved();
    expect(isComparing()).toBe(false);
    expect(toasts).toEqual([expect.stringContaining("no saved version")]);
    expect(openFileAs).not.toHaveBeenCalled();
  });

  it("shows the file on disk on the left, read only, and the buffer on the right", async () => {
    await openTab("one\ntwo\nthree\n");
    workspace.view.dispatch({ changes: { from: 4, to: 7, insert: "TWO" } });
    await compareWithSaved();
    expect(isComparing()).toBe(true);
    expect(text(left())).toBe("one\ntwo\nthree\n");
    expect(text(right())).toBe("one\nTWO\nthree\n");
    expect(left().getAttribute("contenteditable")).toBe("false");
    expect(right().getAttribute("contenteditable")).toBe("true");
    // A file that is as it was opened: no notice.
    expect(document.querySelector(".compare-notice")).toBeNull();
    expect(document.querySelectorAll(".cm-mergeView .cm-changedLine").length).toBeGreaterThan(0);
    // Only one direction: from the file into the buffer.
    expect([...document.querySelectorAll(".compare-bar button")].map((b) => b.textContent)).not.toContain("Move changes: left → right");
  });

  it("the apply button puts the disk version into the buffer, and nothing is written", async () => {
    await openTab("one\ntwo\nthree\n");
    workspace.view.dispatch({ changes: { from: 4, to: 7, insert: "TWO" } });
    const doc = workspace.active!;
    await compareWithSaved();
    await vi.waitFor(() => expect(document.querySelector(".cm-merge-revert button")).not.toBeNull());
    document.querySelector<HTMLButtonElement>(".cm-merge-revert button")!.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(text(right())).toBe("one\ntwo\nthree\n");
    closeCompare();
    expect(workspace.textOf(doc)).toBe("one\ntwo\nthree\n");
    expect(workspace.isDirty(doc)).toBe(false);
  });

  it("says when the buffer matches the file", async () => {
    await openTab("same\n");
    await compareWithSaved();
    await vi.waitFor(() => expect(document.querySelector(".compare-stats")?.textContent).toBe("The files are identical."));
  });

  it("says clearly when the file was changed on disk after it was opened, and shows what is on disk now", async () => {
    await openTab("old\n", 1);
    disk[PATH] = { text: "changed by another program\n", mtimeMs: 2 };
    await compareWithSaved();
    expect(document.querySelector(".compare-notice")?.textContent).toContain("changed on disk");
    expect(text(left())).toBe("changed by another program\n");
    expect(text(right())).toBe("old\n");
  });

  it("says clearly when the file is gone, and shows the last version it knows", async () => {
    await openTab("kept\n", 1);
    workspace.view.dispatch({ changes: { from: 0, insert: "edited " } });
    disk[PATH] = null;
    await compareWithSaved();
    expect(document.querySelector(".compare-notice")?.textContent).toContain("no longer exists on disk");
    expect(text(left())).toBe("kept\n");
    expect(text(right())).toBe("edited kept\n");
  });

  it("reads the file with the encoding it had when the tab read it, whatever the tab was converted to since", async () => {
    await openTab("x\n");
    workspace.setEncoding(workspace.active!, "Windows-1252");
    expect(workspace.active!.diskEncoding).toBe("UTF-8");
    await compareWithSaved();
    expect(openFileAs).toHaveBeenCalledWith(PATH, "UTF-8", expect.anything());
    // The tab would write another encoding than the file has: said above the comparison.
    expect(document.querySelector(".compare-notice")?.textContent).toContain("The file on disk is UTF-8, the tab is set to Windows-1252");
  });

  it("a tab that was converted and not saved still reads the file with the encoding it has, after a restart", async () => {
    disk[PATH] = { text: "x\n", mtimeMs: 1 };
    const tab = { id: "t", path: PATH, title: "a.txt", encoding: "Windows-1252", diskEncoding: "UTF-8", eol: "LF" as const, language: null, dirty: true, selectionAnchor: 0, selectionHead: 0, scrollTop: 0, scrollLeft: 0, savedMtimeMs: 1, bookmarks: [], buffer: "x changed\n" };
    await workspace.restore([tab], "t");
    expect(workspace.active!.encoding).toBe("Windows-1252");
    expect(workspace.active!.diskEncoding).toBe("UTF-8");
    openFileAs.mockClear();
    await compareWithSaved();
    expect(openFileAs).toHaveBeenCalledWith(PATH, "UTF-8", expect.anything());
    // And the session keeps both.
    await workspace.flush();
    const saved = (sessionSave.mock.calls.at(-1)![0] as { tabs: { encoding: string; diskEncoding: string }[] }).tabs[0];
    expect([saved.encoding, saved.diskEncoding]).toEqual(["Windows-1252", "UTF-8"]);
  });

  it("an older session without the disk encoding falls back to the tab's encoding", async () => {
    disk[PATH] = { text: "x\n", mtimeMs: 1 };
    const tab = { id: "t", path: PATH, title: "a.txt", encoding: "UTF-8", eol: "LF" as const, language: null, dirty: true, selectionAnchor: 0, selectionHead: 0, scrollTop: 0, scrollLeft: 0, savedMtimeMs: 1, bookmarks: [], buffer: "y\n" };
    await workspace.restore([tab], "t");
    expect(workspace.active!.diskEncoding).toBe("UTF-8");
  });

  it("no note about the encoding when the bytes would be the same: plain ASCII as UTF-8 or ISO-8859-1", async () => {
    await openTab("plain ascii\n");
    workspace.setEncoding(workspace.active!, "ISO-8859-1");
    await compareWithSaved();
    expect(document.querySelector(".compare-notice")).toBeNull();
    closeCompare();
    // With a character above 127 the bytes differ, and the note is there.
    disk[PATH] = { text: "caf\u00e9\n", mtimeMs: 1 };
    await compareWithSaved();
    expect(document.querySelector(".compare-notice")?.textContent).toContain("The file on disk is UTF-8, the tab is set to ISO-8859-1");
  });

  it("a line ending that the tab would write differently is said above the comparison", async () => {
    disk[PATH] = { text: "a\r\nb\r\n", mtimeMs: 1, eol: "CRLF" };
    await workspace.openPaths([PATH]);
    workspace.setEol(workspace.active!, "LF");
    await compareWithSaved();
    expect(document.querySelector(".compare-notice")?.textContent).toContain("CRLF line endings, the tab has LF");
    expect(document.querySelector(".compare-notice")?.textContent).toContain("changes every line");
  });

  it("damaged text on disk is said, and the apply buttons are switched off", async () => {
    disk[PATH] = { text: "caf\ufffd\nline\n", mtimeMs: 1, lossy: true };
    await workspace.openPaths([PATH]);
    workspace.view.dispatch({ changes: { from: 0, insert: "new " } });
    await compareWithSaved();
    expect(document.querySelector(".compare-notice")?.textContent).toContain("not valid UTF-8");
    expect(document.querySelector(".compare-notice")?.textContent).toContain("apply buttons are switched off");
    expect(text(left())).toContain("\ufffd");
    await new Promise((r) => setTimeout(r, 50));
    expect(document.querySelector(".cm-merge-revert")).toBeNull();
    // The tab itself is as it was.
    expect(text(right())).toBe("new caf\ufffd\nline\n");
  });

  it("a file that cannot be read says why and opens no comparison", async () => {
    await openTab("x\n");
    readErrors[PATH] = "invalid data";
    await compareWithSaved();
    expect(isComparing()).toBe(false);
    expect(toasts.at(-1)).toContain("Could not read a.txt from disk: invalid data");
  });

  it("a file that cannot be looked at (access denied) is not called deleted", async () => {
    await openTab("x\n");
    statusErrors[PATH] = "Access is denied. (os error 5)";
    openFileAs.mockClear();
    await compareWithSaved();
    expect(isComparing()).toBe(false);
    expect(toasts.at(-1)).toContain("Access is denied");
    expect(document.querySelector(".compare-notice")).toBeNull();
    expect(openFileAs).not.toHaveBeenCalled();
  });

  it("running the command twice leaves one comparison, and it closes", async () => {
    await openTab("one\ntwo\n");
    workspace.view.dispatch({ changes: { from: 0, insert: "x" } });
    await Promise.all([compareWithSaved(), compareWithSaved(), compareWithSaved()]);
    await compareWithSaved();
    expect(document.querySelectorAll(".compare")).toHaveLength(1);
    expect(document.querySelectorAll(".cm-mergeView")).toHaveLength(1);
    closeCompare();
    expect(document.querySelectorAll(".compare")).toHaveLength(0);
    expect(isComparing()).toBe(false);
  });

  it("uses the Rust diff and a list of changed blocks for large files", async () => {
    const big = "line of text to make the file large\n".repeat(60_000);
    await openTab(big);
    workspace.view.dispatch({ changes: { from: 0, insert: "new first line\n" } });
    await compareWithSaved();
    await vi.waitFor(() => expect(document.querySelector(".hunk-list")).not.toBeNull());
    expect(compareText).toHaveBeenCalledTimes(1);
    expect(compareText.mock.calls[0][0]).toBe(big);
    expect(document.querySelector(".cm-mergeView")).toBeNull();
    expect(document.querySelector(".hunk-side-title")?.textContent).toContain("On disk");
  });

  it("double-clicking a removed block in the large-file list jumps to its place in the editor, not to a line number of the file", async () => {
    const big = "line of text to make the file large\n".repeat(60_000);
    await openTab(big);
    // Lines 10 to 12 are removed from the tab: on disk they are lines 10 to 12, in the tab the block sits at line 10.
    const lines = big.split("\n");
    const doc = workspace.active!;
    const from = lines.slice(0, 9).join("\n").length + 1;
    const to = lines.slice(0, 12).join("\n").length + 1;
    workspace.view.dispatch({ changes: { from, to } });
    compareText.mockResolvedValueOnce({ hunks: [{ kind: "removed", aStart: 40_000, aLen: 3, bStart: 9, bLen: 0 }], aLines: 60_001, bLines: 59_998, addedLines: 0, removedLines: 3, identical: false, timedOut: false } as never);
    await compareWithSaved();
    await vi.waitFor(() => expect(document.querySelector(".hunk-item")).not.toBeNull());
    document.querySelector(".hunk-item")!.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    await vi.waitFor(() => expect(isComparing()).toBe(false));
    expect(workspace.view.state.doc.lineAt(workspace.view.state.selection.main.head).number).toBe(10);
    expect(workspace.active).toBe(doc);
  });

  it("a text with Windows line endings on disk is compared as lines", async () => {
    await openTab("a\r\nb\r\n");
    await compareWithSaved();
    await vi.waitFor(() => expect(document.querySelector(".compare-stats")?.textContent).toBe("The files are identical."));
  });
});
