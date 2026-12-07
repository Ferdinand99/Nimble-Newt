// @vitest-environment jsdom
// Git markers and the branch in the workspace: when the backend is asked, and what happens with the answers.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { gitMarkLines } from "../editor/gitGutter";
import type { GitMarks, GitStatus } from "../lib/api";
import { undo, undoDepth } from "@codemirror/commands";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { GIT_DEBOUNCE_MS, GIT_MAX_CHARS, GIT_RECHECK_MS, GIT_RETRY_MS, GIT_TIMEOUT_MS } from "../lib/git";

const tracked: GitStatus = { state: "tracked", branch: "main", detached: false, unborn: false };
let files: Record<string, string> = {};
let statuses: Record<string, GitStatus> = {};
let markReply: (path: string, text: string) => Promise<GitMarks> = async () => ({ state: "tracked", marks: [], timedOut: false });
let largeFiles = new Set<string>();
const toasts: string[] = [];
const gitRefresh = vi.fn(async (path: string, _encoding: string): Promise<GitStatus> => statuses[path] ?? { state: "noRepo", branch: null, detached: false, unborn: false });
const gitMarks = vi.fn((path: string, text: string) => markReply(path, text));
const gitForget = vi.fn(async (_path: string) => {});

vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setTitle: async () => {} }) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: vi.fn(async () => null) }));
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
      fileMeta: vi.fn(async (path: string) => ({ size: 10, large: largeFiles.has(path) })),
      openFile: vi.fn(async (path: string) => {
        const text = files[path];
        if (text === undefined) throw new Error("not found");
        return { path, text, encoding: "Windows-1252", eol: "LF", lossy: false, mtimeMs: 1, size: text.length };
      }),
      editorconfigFor: vi.fn(async () => ({})),
      gitRefresh: (path: string, encoding: string) => gitRefresh(path, encoding),
      gitMarks: (path: string, text: string) => gitMarks(path, text),
      gitForget: (path: string) => gitForget(path),
      mdForget: vi.fn(async () => {}),
    },
  };
});

Range.prototype.getClientRects = () => Object.assign([], { item: () => null }) as unknown as DOMRectList;
Range.prototype.getBoundingClientRect = () => new DOMRect();

const { Workspace } = await import("./workspace");
const { initGit, gitInfo } = await import("./git");
const { settings } = await import("../lib/settings");

const flush = async (ms = 0) => {
  await vi.advanceTimersByTimeAsync(ms);
};

describe("Git markers in the workspace", () => {
  let ws: InstanceType<typeof Workspace>;
  let stop: () => void;
  beforeEach(() => {
    vi.useFakeTimers();
    files = { "/r/a.txt": "one\ntwo\nthree\n", "/r/new.txt": "x\n", "/r/b.txt": "b\n" };
    statuses = { "/r/a.txt": tracked, "/r/b.txt": tracked, "/r/new.txt": { ...tracked, state: "untracked" } };
    largeFiles = new Set();
    markReply = async () => ({ state: "tracked", marks: [{ kind: "changed", line: 2, len: 1 }], timedOut: false });
    toasts.length = 0;
    gitRefresh.mockClear();
    gitMarks.mockClear();
    gitForget.mockClear();
    settings.value = { ...settings.value, gitMarkers: true, editorconfig: false };
    const host = document.createElement("div");
    host.id = "editor";
    document.body.replaceChildren(host);
    ws = new Workspace();
    ws.mount(host);
    stop = initGit(ws);
  });
  afterEach(() => {
    stop();
    vi.useRealTimers();
  });

  it("asks about a file when its tab opens, with the encoding the file has on disk, and marks the lines it gets back", async () => {
    await ws.openPaths(["/r/a.txt"]);
    await flush();
    expect(gitRefresh).toHaveBeenCalledWith("/r/a.txt", "Windows-1252");
    expect(gitMarks).toHaveBeenCalledWith("/r/a.txt", "one\ntwo\nthree\n");
    expect([...gitMarkLines(ws.view.state)]).toEqual([[2, "changed"]]);
    expect(ws.view.dom.querySelector(".cm-git-gutter")).not.toBeNull();
    expect(gitInfo(ws.active)).toEqual({ status: tracked, state: "tracked" });
    expect(ws.isDirty(ws.active!)).toBe(false);
  });

  it("showing the tab that is already shown changes nothing: unsaved text and undo history stay, and so do the strip and markers", async () => {
    await ws.openPaths(["/r/a.txt"]);
    await flush();
    ws.view.dispatch({ changes: { from: 0, insert: "typed " }, userEvent: "input.type" });
    const doc = ws.active!;
    await ws.activate(doc.id);
    await flush();
    expect(ws.textOf(doc).startsWith("typed one")).toBe(true);
    expect(ws.view.dom.querySelector(".cm-git-gutter")).not.toBeNull();
    expect(undoDepth(ws.view.state)).toBe(1);
    expect(undo(ws.view)).toBe(true);
    expect(ws.textOf(doc).startsWith("one")).toBe(true);
    // Another tab and back still restores what was typed there.
    await ws.openPaths(["/r/b.txt"]);
    ws.view.dispatch({ changes: { from: 0, insert: "in b " } });
    await ws.activate(doc.id);
    await ws.activate(ws.docs.find((d) => d.title === "b.txt")!.id);
    expect(ws.view.state.doc.toString().startsWith("in b ")).toBe(true);
  });

  /** A `gitRefresh` call that does not come back until `release` is called. */
  const stickyRefresh = () => {
    let release!: (s: GitStatus) => void;
    gitRefresh.mockImplementationOnce(() => new Promise<GitStatus>((r) => (release = r)));
    return (s: GitStatus = tracked) => release(s);
  };

  it("gives up on a repository that does not answer, says so once, and tries again later when the call is over", async () => {
    const release = stickyRefresh();
    await ws.openPaths(["/r/a.txt"]);
    await flush(GIT_TIMEOUT_MS + 1);
    expect(gitInfo(ws.active)?.state).toBe("broken");
    expect(gitRefresh).toHaveBeenCalledTimes(1);
    expect(toasts.filter((m) => m.includes("a.txt") && m.includes("did not answer"))).toHaveLength(1);
    ws.view.dispatch({ changes: { from: 0, insert: "ok" } });
    // Within the first wait nothing is asked, however often the tab is shown or the window gets the focus.
    await flush(GIT_RECHECK_MS + 1);
    window.dispatchEvent(new Event("focus"));
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitRefresh).toHaveBeenCalledTimes(1);
    expect(gitMarks).not.toHaveBeenCalled();
    // When the wait is over but the first call has still not come back, no second call is started.
    await flush(GIT_RETRY_MS[0]);
    window.dispatchEvent(new Event("focus"));
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitRefresh).toHaveBeenCalledTimes(1);
    // Once it is over, the next look asks again, and a good answer brings the markers.
    release();
    await flush(GIT_RETRY_MS[0]);
    window.dispatchEvent(new Event("focus"));
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitRefresh).toHaveBeenCalledTimes(2);
    expect(gitInfo(ws.active)?.state).toBe("tracked");
    expect(toasts.filter((m) => m.includes("did not answer"))).toHaveLength(1);
  });

  it("waits longer after every time the repository does not answer", async () => {
    const releases = [stickyRefresh()];
    await ws.openPaths(["/r/a.txt"]);
    await flush(GIT_TIMEOUT_MS + 1);
    releases[0]();
    await flush(GIT_RETRY_MS[0]);
    releases.push(stickyRefresh());
    window.dispatchEvent(new Event("focus"));
    await flush(GIT_TIMEOUT_MS + 1);
    expect(gitRefresh).toHaveBeenCalledTimes(2);
    releases[1]();
    // The second wait is longer than the first.
    await flush(GIT_RETRY_MS[0]);
    window.dispatchEvent(new Event("focus"));
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitRefresh).toHaveBeenCalledTimes(2);
    await flush(GIT_RETRY_MS[1]);
    window.dispatchEvent(new Event("focus"));
    await flush(GIT_TIMEOUT_MS + 1);
    expect(gitRefresh).toHaveBeenCalledTimes(3);
  });

  it("tells the user once when a repository is not used because of whose it is, where it is or how it is laid out", async () => {
    const none = { branch: null, detached: false, unborn: false };
    statuses["/r/a.txt"] = { state: "untrusted", ...none };
    statuses["/r/b.txt"] = { state: "refused", ...none };
    statuses["/r/c.txt"] = { state: "linkedTree", ...none };
    statuses["/r/d.txt"] = { state: "unsupportedConfig", ...none };
    for (const f of ["c", "d"]) files[`/r/${f}.txt`] = "x\n";
    await ws.openPaths(["/r/a.txt", "/r/b.txt", "/r/c.txt", "/r/d.txt"]);
    await flush();
    for (let round = 0; round < 2; round++) {
      for (const d of ws.docs) {
        await ws.activate(d.id);
        await flush(GIT_RECHECK_MS + 1);
      }
    }
    expect(toasts.filter((m) => m.includes("a.txt") && m.includes("another user"))).toHaveLength(1);
    expect(toasts.filter((m) => m.includes("b.txt") && m.includes("another computer"))).toHaveLength(1);
    expect(toasts.filter((m) => m.includes("c.txt") && m.includes("linked work trees and submodules"))).toHaveLength(1);
    expect(toasts.filter((m) => m.includes("d.txt") && m.includes("configuration"))).toHaveLength(1);
    expect(gitMarks).not.toHaveBeenCalled();
  });

  it("works the markers out again after typing stops, once, for the text as it is then", async () => {
    await ws.openPaths(["/r/a.txt"]);
    await flush();
    gitMarks.mockClear();
    ws.view.dispatch({ changes: { from: 0, insert: "a" } });
    await flush(GIT_DEBOUNCE_MS - 50);
    ws.view.dispatch({ changes: { from: 0, insert: "b" } });
    await flush(GIT_DEBOUNCE_MS - 50);
    expect(gitMarks).not.toHaveBeenCalled();
    await flush(100);
    expect(gitMarks).toHaveBeenCalledTimes(1);
    expect(gitMarks).toHaveBeenCalledWith("/r/a.txt", "baone\ntwo\nthree\n");
  });

  it("drops an answer for text that has changed since, and asks again", async () => {
    await ws.openPaths(["/r/a.txt"]);
    await flush();
    gitMarks.mockClear();
    let release!: (m: GitMarks) => void;
    markReply = () => new Promise<GitMarks>((r) => (release = r));
    ws.view.dispatch({ changes: { from: 0, insert: "x" } });
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitMarks).toHaveBeenCalledTimes(1);
    ws.view.dispatch({ changes: { from: 0, insert: "y" } });
    markReply = async () => ({ state: "tracked", marks: [{ kind: "added", line: 1, len: 1 }], timedOut: false });
    release({ state: "tracked", marks: [{ kind: "removed", line: 3, len: 1 }], timedOut: false });
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitMarks).toHaveBeenCalledTimes(2);
    expect(gitMarks).toHaveBeenLastCalledWith("/r/a.txt", "yxone\ntwo\nthree\n");
    expect([...gitMarkLines(ws.view.state)]).toEqual([[1, "added"]]);
  });

  it("marks nothing for a file that is not in the last commit, but still shows the branch", async () => {
    await ws.openPaths(["/r/new.txt"]);
    await flush();
    expect(gitMarks).not.toHaveBeenCalled();
    expect(gitMarkLines(ws.view.state).size).toBe(0);
    expect(ws.view.dom.querySelector(".cm-git-gutter")).toBeNull();
    expect(gitInfo(ws.active)?.status.branch).toBe("main");
    ws.view.dispatch({ changes: { from: 0, insert: "y" } });
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitMarks).not.toHaveBeenCalled();
  });

  it("does nothing for tabs without a file, and for files in the large-file viewer", async () => {
    ws.newDoc("hello");
    await flush();
    largeFiles.add("/r/b.txt");
    await ws.openPaths(["/r/b.txt"]);
    await flush();
    expect(gitRefresh).not.toHaveBeenCalled();
    expect(gitMarks).not.toHaveBeenCalled();
    expect(gitInfo(ws.active)).toBeNull();
  });

  it("keeps the markers of a tab while another is shown, and looks again when it comes back after a while", async () => {
    await ws.openPaths(["/r/a.txt", "/r/b.txt"]);
    await flush();
    const a = ws.docs.find((d) => d.title === "a.txt")!;
    expect(gitRefresh.mock.calls.map((c) => c[0])).toContain("/r/b.txt");
    await ws.activate(a.id);
    await flush();
    expect([...gitMarkLines(ws.view.state)]).toEqual([[2, "changed"]]);
    gitRefresh.mockClear();
    await flush(3000);
    await ws.activate(ws.docs.find((d) => d.title === "b.txt")!.id);
    await flush();
    expect(gitRefresh).toHaveBeenCalledWith("/r/b.txt", "Windows-1252");
  });

  it("with two tabs side by side, both get their markers, and typing in one asks about that one only", async () => {
    await ws.openPaths(["/r/a.txt", "/r/b.txt"]);
    await flush();
    const a = ws.docs.find((d) => d.title === "a.txt")!;
    const b = ws.docs.find((d) => d.title === "b.txt")!;
    await ws.activate(a.id);
    const second = new EditorView({ state: EditorState.create({ doc: "" }), parent: document.body, dispatchTransactions: (trs, v) => ws.dispatchSecondary(trs, v) });
    ws.attachSecondary(second);
    expect(await ws.fillSecondary(b.id)).toBe(true);
    await flush();
    expect(gitRefresh.mock.calls.map((c) => c[0])).toContain("/r/b.txt");
    expect([...gitMarkLines(ws.primary.state)]).toEqual([[2, "changed"]]);
    expect([...gitMarkLines(second.state)]).toEqual([[2, "changed"]]);
    expect(second.dom.querySelector(".cm-git-gutter")).not.toBeNull();
    expect(ws.activeId).toBe(a.id);
    gitMarks.mockClear();
    ws.primary.dispatch({ changes: { from: 0, insert: "x" }, userEvent: "input.type" });
    await flush(GIT_DEBOUNCE_MS + 10);
    expect(gitMarks.mock.calls.map((c) => c[0])).toEqual(["/r/a.txt"]);
    // The focus moves: the status bar and the next typing are about the other tab.
    ws.setFocusSide(1);
    expect(ws.active).toBe(b);
    gitMarks.mockClear();
    second.dispatch({ changes: { from: 0, insert: "y" }, userEvent: "input.type" });
    await flush(GIT_DEBOUNCE_MS + 10);
    expect(gitMarks.mock.calls.map((c) => c[0])).toContain("/r/b.txt");
    second.destroy();
  });

  it("is off with the setting: no markers, no calls, and the repository is forgotten; on again, it comes back", async () => {
    await ws.openPaths(["/r/a.txt"]);
    await flush();
    settings.set({ gitMarkers: false });
    await flush();
    expect(gitMarkLines(ws.view.state).size).toBe(0);
    expect(ws.view.dom.querySelector(".cm-git-gutter")).toBeNull();
    expect(gitInfo(ws.active)).toBeNull();
    expect(gitForget).toHaveBeenCalledWith("/r/a.txt");
    gitRefresh.mockClear();
    gitMarks.mockClear();
    ws.view.dispatch({ changes: { from: 0, insert: "z" } });
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitRefresh).not.toHaveBeenCalled();
    expect(gitMarks).not.toHaveBeenCalled();
    settings.set({ gitMarkers: true });
    await flush();
    expect(gitRefresh).toHaveBeenCalled();
    expect([...gitMarkLines(ws.view.state)]).toEqual([[2, "changed"]]);
  });

  it("does not ask when the setting is off from the start", async () => {
    stop();
    settings.value = { ...settings.value, gitMarkers: false };
    stop = initGit(ws);
    await ws.openPaths(["/r/a.txt"]);
    await flush();
    expect(gitRefresh).not.toHaveBeenCalled();
  });

  it("switches markers off for a text that is too big, says so once, and picks up again when it is smaller", async () => {
    await ws.openPaths(["/r/a.txt"]);
    await flush();
    gitMarks.mockClear();
    ws.view.dispatch({ changes: { from: 0, insert: "x".repeat(GIT_MAX_CHARS + 1) } });
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitMarks).not.toHaveBeenCalled();
    expect(gitInfo(ws.active)?.state).toBe("tooLarge");
    expect(gitMarkLines(ws.view.state).size).toBe(0);
    expect(toasts.filter((m) => m.includes("a.txt"))).toHaveLength(1);
    ws.view.dispatch({ changes: { from: 0, to: GIT_MAX_CHARS + 1, insert: "" } });
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitMarks).toHaveBeenCalledTimes(1);
    expect(gitInfo(ws.active)?.state).toBe("tracked");
    expect(toasts).toHaveLength(1);
  });

  it("takes the backend's word that a text is too big (many bytes in few characters)", async () => {
    await ws.openPaths(["/r/a.txt"]);
    await flush();
    markReply = async () => ({ state: "tooLarge", marks: [], timedOut: false });
    ws.view.dispatch({ changes: { from: 0, insert: "ø" } });
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitInfo(ws.active)?.state).toBe("tooLarge");
    expect(gitMarkLines(ws.view.state).size).toBe(0);
  });

  it("tells the user once when the file or the repository is too big", async () => {
    statuses["/r/a.txt"] = { ...tracked, state: "tooLarge" };
    statuses["/r/b.txt"] = { ...tracked, state: "repoTooLarge" };
    await ws.openPaths(["/r/a.txt", "/r/b.txt"]);
    await flush();
    await ws.activate(ws.docs[0].id);
    await flush(3000);
    await ws.activate(ws.docs[1].id);
    await flush();
    expect(toasts.filter((m) => m.includes("a.txt") && m.includes("too large"))).toHaveLength(1);
    expect(toasts.filter((m) => m.includes("b.txt") && m.includes("repository"))).toHaveLength(1);
    expect(gitMarks).not.toHaveBeenCalled();
    expect(gitInfo(ws.active)?.status.branch).toBe("main");
  });

  it("forgets the file in the backend when its tab is closed", async () => {
    await ws.openPaths(["/r/a.txt", "/r/b.txt"]);
    await flush();
    const a = ws.docs.find((d) => d.title === "a.txt")!;
    await ws.activate(a.id);
    await flush();
    await ws.close(a.id);
    await flush();
    expect(gitForget).toHaveBeenCalledWith("/r/a.txt");
    expect(gitForget).not.toHaveBeenCalledWith("/r/b.txt");
  });

  it("survives a backend that answers nothing at all", async () => {
    gitRefresh.mockResolvedValueOnce(null as unknown as GitStatus);
    await ws.openPaths(["/r/a.txt"]);
    await flush();
    expect(gitInfo(ws.active)?.state).toBe("broken");
    markReply = async () => null as unknown as GitMarks;
    await ws.openPaths(["/r/b.txt"]);
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitMarkLines(ws.view.state).size).toBe(0);
  });

  it("survives a backend that fails: no markers, no message, the editor keeps working", async () => {
    gitRefresh.mockRejectedValueOnce(new Error("boom"));
    await ws.openPaths(["/r/a.txt"]);
    await flush();
    expect(gitRefresh).toHaveBeenCalledTimes(1);
    expect(gitInfo(ws.active)?.state).toBe("broken");
    expect(toasts).toEqual([]);
    ws.view.dispatch({ changes: { from: 0, insert: "ok" } });
    expect(ws.textOf(ws.active!).startsWith("ok")).toBe(true);
    markReply = async () => {
      throw new Error("boom");
    };
    statuses["/r/b.txt"] = tracked;
    await ws.openPaths(["/r/b.txt"]);
    await flush(GIT_DEBOUNCE_MS + 1);
    expect(gitMarkLines(ws.view.state).size).toBe(0);
  });
});
