// @vitest-environment jsdom
// "Compare with Saved Version": the file on disk against the buffer of the active tab.
import { beforeEach, describe, expect, it, vi } from "vitest";

const toasts: string[] = [];
let disk: Record<string, { text: string; mtimeMs: number; lossy?: boolean } | null> = {};
const openFile = vi.fn(async (path: string, _eol: string) => {
  const f = disk[path];
  if (!f) throw new Error("not found");
  return { path, text: f.text, encoding: "UTF-8", eol: "LF", lossy: !!f.lossy, mtimeMs: f.mtimeMs, size: f.text.length };
});
const openFileAs = vi.fn(async (path: string, enc: string, eol: string) => ({ ...(await openFile(path, eol)), encoding: enc }));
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
      sessionSave: vi.fn(async () => {}),
      bufferWrite: vi.fn(async () => {}),
      bufferDelete: vi.fn(async () => {}),
      docWrite: vi.fn(async () => {}),
      fileMeta: vi.fn(async () => ({ size: 10, large: false })),
      fileMtimes: vi.fn(async (paths: string[]) => paths.map((p) => disk[p]?.mtimeMs ?? null)),
      openFile: (path: string, eol: string) => openFile(path, eol),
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
    openFile.mockClear();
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
    expect(openFile).not.toHaveBeenCalled();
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

  it("reads the file with the encoding of the tab, and detects it again when that gives wrong text or was changed", async () => {
    await openTab("x\n");
    await compareWithSaved();
    expect(openFileAs).toHaveBeenCalledWith(PATH, "UTF-8", expect.anything());
    closeCompare();
    openFile.mockClear();
    disk[PATH] = { text: "x\n", mtimeMs: 1, lossy: true };
    await compareWithSaved();
    expect(openFile).toHaveBeenCalledTimes(2);
    closeCompare();
    openFileAs.mockClear();
    workspace.setEncoding(workspace.active!, "Windows-1252");
    disk[PATH] = { text: "x\n", mtimeMs: 1 };
    await compareWithSaved();
    expect(openFileAs).not.toHaveBeenCalled();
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

  it("a text with Windows line endings on disk is compared as lines", async () => {
    await openTab("a\r\nb\r\n");
    await compareWithSaved();
    await vi.waitFor(() => expect(document.querySelector(".compare-stats")?.textContent).toBe("The files are identical."));
  });
});
