// @vitest-environment jsdom
// EditorConfig in the workspace: what a tab takes from the .editorconfig files when it opens, and what a save does with them.
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { EditorConfigInfo } from "../lib/editorconfig";

const none: EditorConfigInfo = { indentStyle: null, indentSize: null, eol: null, charset: null, trimTrailingWhitespace: null, insertFinalNewline: null, files: [], warnings: [] };
const ec = (p: Partial<EditorConfigInfo>): EditorConfigInfo => ({ ...none, ...p });

let files: Record<string, string> = {};
let config: Record<string, EditorConfigInfo> = {};
const saved: { path: string; text: string; eol: string; encoding: string }[] = [];
const toasts: string[] = [];
const openFile = vi.fn(async (path: string, _eol: string, editorconfig = false) => {
  const text = files[path];
  if (text === undefined) throw new Error("not found");
  const c = editorconfig ? config[path] ?? none : undefined;
  return { path, text, encoding: c?.charset ?? "UTF-8", eol: c?.eol ?? "LF", lossy: false, mtimeMs: 1, size: text.length, ...(c ? { editorconfig: c } : {}) };
});
const editorconfigFor = vi.fn(async (path: string) => config[path] ?? none);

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
      openFile: (path: string, eol: string, editorconfig?: boolean) => openFile(path, eol, editorconfig),
      editorconfigFor: (path: string) => editorconfigFor(path),
      saveFile: vi.fn(async (path: string, text: string, encoding: string, eol: string) => {
        saved.push({ path, text, eol, encoding });
        return { mtimeMs: 2, lossy: false };
      }),
      mdForget: vi.fn(async () => {}),
    },
  };
});

Range.prototype.getClientRects = () => Object.assign([], { item: () => null }) as unknown as DOMRectList;
Range.prototype.getBoundingClientRect = () => new DOMRect();

const { Workspace } = await import("./workspace");
const { settings } = await import("../lib/settings");

describe("EditorConfig in the workspace", () => {
  let ws: InstanceType<typeof Workspace>;
  beforeEach(() => {
    files = {};
    config = {};
    saved.length = 0;
    toasts.length = 0;
    openFile.mockClear();
    editorconfigFor.mockClear();
    settings.value = { ...settings.value, editorconfig: true, insertSpaces: true, tabSize: 4 };
    const host = document.createElement("div");
    host.id = "editor";
    document.body.replaceChildren(host);
    ws = new Workspace();
    ws.mount(host);
  });

  it("opens a file with the indentation, line ending and encoding the config sets", async () => {
    files["/p/a.txt"] = "one\n    two\n";
    config["/p/a.txt"] = ec({ indentStyle: "tab", indentSize: 8, eol: "CRLF", charset: "UTF-8 BOM", files: ["/p/.editorconfig"] });
    await ws.openPaths(["/p/a.txt"]);
    const d = ws.active!;
    expect(openFile).toHaveBeenCalledWith("/p/a.txt", expect.anything(), true);
    expect(d.indent).toEqual({ useTabs: true, size: 8 });
    expect(d.eol).toBe("CRLF");
    expect(d.encoding).toBe("UTF-8 BOM");
    expect(d.editorconfig?.files).toEqual(["/p/.editorconfig"]);
    // Opening does not make the tab look edited.
    expect(ws.isDirty(d)).toBe(false);
  });

  it("keeps the guessed indentation for what the config leaves out", async () => {
    files["/p/a.txt"] = "a\n  b\n  c\n    d\n";
    config["/p/a.txt"] = ec({ trimTrailingWhitespace: true });
    await ws.openPaths(["/p/a.txt"]);
    expect(ws.active!.indent).toEqual({ useTabs: false, size: 2 });
  });

  it("does not ask for the config at all when the setting is off", async () => {
    settings.value = { ...settings.value, editorconfig: false };
    files["/p/a.txt"] = "x\n";
    config["/p/a.txt"] = ec({ indentStyle: "tab", insertFinalNewline: false });
    await ws.openPaths(["/p/a.txt"]);
    expect(openFile).toHaveBeenCalledWith("/p/a.txt", expect.anything(), false);
    expect(ws.active!.editorconfig).toBeNull();
    await ws.save(ws.active!);
    expect(editorconfigFor).not.toHaveBeenCalled();
    expect(saved[0].text).toBe("x\n");
  });

  it("saves with trailing whitespace trimmed and a final newline, and the buffer matches what was written", async () => {
    files["/p/a.txt"] = "keep\n";
    config["/p/a.txt"] = ec({ trimTrailingWhitespace: true, insertFinalNewline: true });
    await ws.openPaths(["/p/a.txt"]);
    const d = ws.active!;
    ws.view.dispatch({ changes: { from: 0, to: d.savedDoc!.length, insert: "one  \ntwo\t\nthree" } });
    expect(await ws.save(d)).toBe(true);
    expect(saved).toHaveLength(1);
    expect(saved[0].text).toBe("one\ntwo\nthree\n");
    expect(ws.textOf(d)).toBe("one\ntwo\nthree\n");
    // The tab is clean after the save: the buffer is what is on disk.
    expect(ws.isDirty(d)).toBe(false);
  });

  it("uses the config as it is at save time, not as it was at open time", async () => {
    files["/p/a.txt"] = "a\n";
    await ws.openPaths(["/p/a.txt"]);
    expect(ws.active!.editorconfig).toEqual(none);
    config["/p/a.txt"] = ec({ trimTrailingWhitespace: true });
    ws.view.dispatch({ changes: { from: 1, insert: "   " } });
    await ws.save(ws.active!);
    expect(saved[0].text).toBe("a\n");
    expect(ws.active!.editorconfig?.trimTrailingWhitespace).toBe(true);
  });

  it("saves the text as it is when nothing is set, and when the config cannot be read", async () => {
    files["/p/a.txt"] = "a\n";
    await ws.openPaths(["/p/a.txt"]);
    ws.view.dispatch({ changes: { from: 1, insert: "  " } });
    await ws.save(ws.active!);
    expect(saved[0].text).toBe("a  \n");
    editorconfigFor.mockRejectedValueOnce(new Error("boom"));
    ws.view.dispatch({ changes: { from: 0, insert: "x " } });
    expect(await ws.save(ws.active!)).toBe(true);
    expect(saved[1].text).toBe("x a  \n");
  });

  it("shows a problem with an .editorconfig file once, and still opens the files", async () => {
    const warning = "/p/.editorconfig:3: ignored, the file has a line that is not valid";
    for (const n of ["a", "b"]) {
      files[`/p/${n}.txt`] = n;
      config[`/p/${n}.txt`] = ec({ warnings: [warning] });
    }
    await ws.openPaths(["/p/a.txt", "/p/b.txt"]);
    expect(ws.docs.map((d) => d.title)).toEqual(["a.txt", "b.txt"]);
    expect(toasts.filter((m) => m.includes(warning))).toHaveLength(1);
  });

  it("switching the setting on and off updates the open tabs", async () => {
    files["/p/a.txt"] = "a\n    b\n";
    await ws.openPaths(["/p/a.txt"]);
    expect(ws.active!.indent).toEqual({ useTabs: false, size: 4 });
    settings.value = { ...settings.value, editorconfig: false };
    config["/p/a.txt"] = ec({ indentStyle: "tab", indentSize: 2 });
    settings.set({ editorconfig: true });
    await vi.waitFor(() => expect(ws.active!.editorconfig?.indentStyle).toBe("tab"));
    expect(ws.active!.indent).toEqual({ useTabs: true, size: 2 });
    settings.set({ editorconfig: false });
    await vi.waitFor(() => expect(ws.active!.editorconfig).toBeNull());
  });
});
