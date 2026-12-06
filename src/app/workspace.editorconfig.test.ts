// @vitest-environment jsdom
// EditorConfig in the workspace: what a tab takes from the .editorconfig files when it opens, and what a save does with them.
import { beforeEach, describe, expect, it, vi } from "vitest";
import { undo } from "@codemirror/commands";
import { pendingConversion, type EditorConfigInfo } from "../lib/editorconfig";

const none: EditorConfigInfo = { indentStyle: null, indentSize: null, eol: null, charset: null, trimTrailingWhitespace: null, insertFinalNewline: null, files: [], warnings: [] };
const ec = (p: Partial<EditorConfigInfo>): EditorConfigInfo => ({ ...none, ...p });

let files: Record<string, string> = {};
let config: Record<string, EditorConfigInfo> = {};
/** The line ending and encoding a file really has; the backend reports these whatever a config says. */
let detected: Record<string, { eol: string; encoding: string }> = {};
/** Byte sizes where they differ from the text (a file that is only a byte order mark). */
let sizes: Record<string, number> = {};
const saved: { path: string; text: string; eol: string; encoding: string }[] = [];
let failSave = false;
const toasts: string[] = [];
const openFile = vi.fn(async (path: string, _eol: string, editorconfig = false) => {
  const text = files[path];
  if (text === undefined) throw new Error("not found");
  const c = editorconfig ? config[path] ?? none : undefined;
  const d = detected[path] ?? { eol: "LF", encoding: "UTF-8" };
  return { path, text, encoding: d.encoding, eol: d.eol, lossy: false, mtimeMs: 1, size: sizes[path] ?? text.length, ...(c ? { editorconfig: c } : {}) };
});
const editorconfigFor = vi.fn(async (path: string) => config[path] ?? none);

vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setTitle: async () => {} }) }));
const saveDialog = vi.fn(async (): Promise<string | null> => null);
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: () => saveDialog() }));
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
        if (failSave) throw { kind: "other", message: "disk full" };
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
    detected = {};
    sizes = {};
    failSave = false;
    saveDialog.mockReset();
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

  it("opens a file with the indentation the config sets, and keeps the line ending and encoding the file has", async () => {
    files["/p/a.txt"] = "one\n    two\n";
    config["/p/a.txt"] = ec({ indentStyle: "tab", indentSize: 8, eol: "CRLF", charset: "UTF-8 BOM", files: ["/p/.editorconfig"] });
    await ws.openPaths(["/p/a.txt"]);
    const d = ws.active!;
    expect(openFile).toHaveBeenCalledWith("/p/a.txt", expect.anything(), true);
    expect(d.indent).toEqual({ useTabs: true, size: 8 });
    // An existing file is never converted by a config on its own.
    expect(d.eol).toBe("LF");
    expect(d.encoding).toBe("UTF-8");
    expect(d.editorconfig?.files).toEqual(["/p/.editorconfig"]);
    expect(ws.isDirty(d)).toBe(false);
    // The user is told once, with what the file has and what the config asks for.
    expect(toasts.filter((m) => m.includes("CRLF") && m.includes("UTF-8 BOM") && m.includes("a.txt"))).toHaveLength(1);
    // A save writes the file as it is.
    expect(await ws.save(d)).toBe(true);
    expect(saved[0]).toMatchObject({ eol: "LF", encoding: "UTF-8" });
  });

  it("converts only when asked: the tab becomes modified and the next save writes the config's line ending and encoding", async () => {
    files["/p/a.txt"] = "one\ntwo\n";
    config["/p/a.txt"] = ec({ eol: "CRLF", charset: "UTF-8 BOM" });
    await ws.openPaths(["/p/a.txt"]);
    const d = ws.active!;
    expect(pendingConversion(d.editorconfig, d)).not.toBeNull();
    ws.convertToEditorConfig(d);
    expect(d.eol).toBe("CRLF");
    expect(d.encoding).toBe("UTF-8 BOM");
    expect(ws.isDirty(d)).toBe(true);
    expect(pendingConversion(d.editorconfig, d)).toBeNull();
    await ws.save(d);
    expect(saved[0]).toMatchObject({ eol: "CRLF", encoding: "UTF-8 BOM" });
    expect(ws.isDirty(d)).toBe(false);
  });

  it("takes what changes nothing: the line ending of a one-line file, the encoding of an empty file, ASCII as ISO-8859-1", async () => {
    files["/p/one.txt"] = "single line";
    files["/p/empty.txt"] = "";
    sizes["/p/empty.txt"] = 0;
    files["/p/ascii.txt"] = "plain\ntext\n";
    config["/p/one.txt"] = ec({ eol: "CRLF" });
    config["/p/empty.txt"] = ec({ charset: "UTF-16 LE" });
    config["/p/ascii.txt"] = ec({ charset: "ISO-8859-1" });
    await ws.openPaths(["/p/one.txt", "/p/empty.txt", "/p/ascii.txt"]);
    const by = (n: string) => ws.docs.find((d) => d.title === n)!;
    expect(by("one.txt").eol).toBe("CRLF");
    expect(by("empty.txt").encoding).toBe("UTF-16 LE");
    expect(by("ascii.txt").encoding).toBe("ISO-8859-1");
    expect(ws.docs.every((d) => !ws.isDirty(d))).toBe(true);
    expect(toasts).toEqual([]);
  });

  it("a file that is only a byte order mark keeps its bytes: it is not empty", async () => {
    files["/p/bom.txt"] = "";
    sizes["/p/bom.txt"] = 3;
    detected["/p/bom.txt"] = { eol: "LF", encoding: "UTF-8 BOM" };
    config["/p/bom.txt"] = ec({ charset: "UTF-8" });
    await ws.openPaths(["/p/bom.txt"]);
    const d = ws.active!;
    expect(d.encoding).toBe("UTF-8 BOM");
    expect(pendingConversion(d.editorconfig, d)?.charset).toEqual({ want: "UTF-8", have: "UTF-8 BOM" });
    expect(toasts.filter((m) => m.includes("UTF-8"))).toHaveLength(1);
    await ws.save(d);
    expect(saved[0].encoding).toBe("UTF-8 BOM");
  });

  it("a tab that is only restored from the session does not repeat the message", async () => {
    files["/p/a.txt"] = "one\ntwo\n";
    config["/p/a.txt"] = ec({ eol: "CRLF" });
    const tab = { id: "t1", path: "/p/a.txt", title: "a.txt", encoding: "UTF-8", eol: "LF" as const, language: null, dirty: false, selectionAnchor: 0, selectionHead: 0, scrollTop: 0, scrollLeft: 0, savedMtimeMs: 1, bookmarks: [], buffer: null };
    await ws.restore([tab], "t1");
    expect(ws.active!.editorconfig?.eol).toBe("CRLF");
    expect(pendingConversion(ws.active!.editorconfig, ws.active!)).not.toBeNull();
    expect(toasts).toEqual([]);
  });

  it("switching EditorConfig off puts back what a config set without changing the file", async () => {
    files["/p/one.txt"] = "single line";
    config["/p/one.txt"] = ec({ eol: "CRLF" });
    await ws.openPaths(["/p/one.txt"]);
    expect(ws.active!.eol).toBe("CRLF");
    settings.set({ editorconfig: false });
    await vi.waitFor(() => expect(ws.active!.eol).toBe("LF"));
    expect(ws.active!.editorconfig).toBeNull();
  });

  it("a new file saved into a folder with a config takes all of it: line ending, encoding, indentation and the save rules", async () => {
    const d = ws.newDoc("a  \nb");
    await ws.activate(d.id);
    config["/p/new.txt"] = ec({ eol: "CRLF", charset: "UTF-8 BOM", indentStyle: "tab", indentSize: 8, trimTrailingWhitespace: true, insertFinalNewline: true });
    saveDialog.mockResolvedValueOnce("/p/new.txt");
    expect(await ws.saveAs(d)).toBe(true);
    expect(d.eol).toBe("CRLF");
    expect(d.encoding).toBe("UTF-8 BOM");
    expect(d.indent).toEqual({ useTabs: true, size: 8 });
    expect(saved[0]).toEqual({ path: "/p/new.txt", text: "a\nb\n", eol: "CRLF", encoding: "UTF-8 BOM" });
  });

  it("a failed Save As leaves the untitled tab as it was", async () => {
    const d = ws.newDoc("text");
    await ws.activate(d.id);
    config["/p/new.txt"] = ec({ eol: "CRLF", charset: "UTF-16 LE", indentStyle: "tab", indentSize: 8 });
    const before = { eol: d.eol, encoding: d.encoding, indent: d.indent };
    saveDialog.mockResolvedValueOnce("/p/new.txt");
    failSave = true;
    expect(await ws.saveAs(d)).toBe(false);
    expect(d.path).toBeNull();
    expect({ eol: d.eol, encoding: d.encoding, indent: d.indent }).toEqual(before);
  });

  it("Save As of a tab that already has a file does not convert it either", async () => {
    files["/p/a.txt"] = "one\ntwo\n";
    config["/p/new.txt"] = ec({ eol: "CRLF", charset: "UTF-8 BOM" });
    await ws.openPaths(["/p/a.txt"]);
    const d = ws.active!;
    saveDialog.mockResolvedValueOnce("/p/new.txt");
    await ws.saveAs(d);
    expect(saved[0]).toMatchObject({ path: "/p/new.txt", eol: "LF", encoding: "UTF-8" });
  });

  it("the edit a save makes can be undone in one step", async () => {
    files["/p/a.txt"] = "keep\n";
    config["/p/a.txt"] = ec({ trimTrailingWhitespace: true, insertFinalNewline: true });
    await ws.openPaths(["/p/a.txt"]);
    const d = ws.active!;
    ws.view.dispatch({ changes: { from: 0, to: d.savedDoc!.length, insert: "one  \ntwo\t\nthree" } });
    await ws.save(d);
    expect(ws.textOf(d)).toBe("one\ntwo\nthree\n");
    expect(undo(ws.view)).toBe(true);
    expect(ws.textOf(d)).toBe("one  \ntwo\t\nthree");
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
