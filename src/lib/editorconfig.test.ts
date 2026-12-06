import { Text } from "@codemirror/state";
import { describe, expect, it } from "vitest";
import { adoptable, applyChanges, isActive, mergeIndent, pendingConversion, saveChanges, shapeOf, type EditorConfigInfo, type SaveRules } from "./editorconfig";

const none: EditorConfigInfo = { indentStyle: null, indentSize: null, eol: null, charset: null, trimTrailingWhitespace: null, insertFinalNewline: null, files: [], warnings: [] };
const ec = (p: Partial<EditorConfigInfo>): EditorConfigInfo => ({ ...none, ...p });

const save = (text: string, rules: Partial<SaveRules>) => {
  const doc = Text.of(text.split("\n"));
  const changes = saveChanges(doc, { trimTrailingWhitespace: null, insertFinalNewline: null, ...rules });
  // The edits refer to the original text and must not overlap.
  for (let i = 1; i < changes.length; i++) expect(changes[i].from).toBeGreaterThanOrEqual(changes[i - 1].to);
  return applyChanges(text, changes);
};

describe("isActive", () => {
  it("is true when one property is set, false for nothing or a missing config", () => {
    expect(isActive(null)).toBe(false);
    expect(isActive(undefined)).toBe(false);
    expect(isActive(none)).toBe(false);
    expect(isActive(ec({ warnings: ["x"], files: ["/a/.editorconfig"] }))).toBe(false);
    for (const p of [{ indentStyle: "tab" }, { indentSize: 2 }, { eol: "LF" }, { charset: "UTF-8" }, { trimTrailingWhitespace: false }, { insertFinalNewline: false }] as Partial<EditorConfigInfo>[]) {
      expect(isActive(ec(p))).toBe(true);
    }
  });
});

describe("mergeIndent", () => {
  const base = { useTabs: false, size: 4 };
  it("keeps the base for nothing and for a missing config", () => {
    expect(mergeIndent(base, null)).toEqual(base);
    expect(mergeIndent(base, none)).toEqual(base);
  });
  it("lets what the config sets win and keeps what it leaves out", () => {
    expect(mergeIndent(base, ec({ indentStyle: "tab" }))).toEqual({ useTabs: true, size: 4 });
    expect(mergeIndent(base, ec({ indentSize: 2 }))).toEqual({ useTabs: false, size: 2 });
    expect(mergeIndent({ useTabs: true, size: 8 }, ec({ indentStyle: "space", indentSize: 3 }))).toEqual({ useTabs: false, size: 3 });
  });
});

describe("saveChanges: trim_trailing_whitespace", () => {
  it("removes spaces and tabs at the end of every line, nothing else", () => {
    expect(save("a  \n\tb\t \n  c\n \t\nd", { trimTrailingWhitespace: true })).toBe("a\n\tb\n  c\n\nd");
  });
  it("leaves the text alone when false or not set", () => {
    const text = "a  \nb\t\n";
    expect(save(text, { trimTrailingWhitespace: false })).toBe(text);
    expect(save(text, {})).toBe(text);
  });
  it("is idempotent and makes no edits for text that is already clean", () => {
    const clean = save("a \nb  ", { trimTrailingWhitespace: true });
    expect(saveChanges(Text.of(clean.split("\n")), { trimTrailingWhitespace: true, insertFinalNewline: null })).toEqual([]);
  });
});

describe("saveChanges: insert_final_newline", () => {
  it("true adds one line break when the last line has text", () => {
    expect(save("a\nb", { insertFinalNewline: true })).toBe("a\nb\n");
    expect(save("a\nb\n", { insertFinalNewline: true })).toBe("a\nb\n");
    expect(save("a\n\n", { insertFinalNewline: true })).toBe("a\n\n");
  });
  it("true leaves an empty text empty", () => {
    expect(save("", { insertFinalNewline: true })).toBe("");
    expect(save("  ", { insertFinalNewline: true, trimTrailingWhitespace: true })).toBe("");
  });
  it("false removes the line breaks at the end", () => {
    expect(save("a\nb\n", { insertFinalNewline: false })).toBe("a\nb");
    expect(save("a\nb\n\n\n", { insertFinalNewline: false })).toBe("a\nb");
    expect(save("a\nb", { insertFinalNewline: false })).toBe("a\nb");
    expect(save("\n\n", { insertFinalNewline: false })).toBe("");
    // Whitespace is text unless it is trimmed too.
    expect(save("a\n  \n", { insertFinalNewline: false })).toBe("a\n  ");
    expect(save("a\n  \n", { insertFinalNewline: false, trimTrailingWhitespace: true })).toBe("a");
  });
  it("not set leaves the end alone", () => {
    expect(save("a", {})).toBe("a");
    expect(save("a\n\n", {})).toBe("a\n\n");
  });
});

describe("saveChanges: long runs of whitespace", () => {
  it("takes linear time for a long run of spaces or tabs in the middle of a line", () => {
    // A pattern such as /[ \t]+$/ needs seconds here; a scan from the end of the line does not.
    const lines = ["x" + " ".repeat(200_000) + "y  ", "\t".repeat(200_000) + "z\t", " ".repeat(200_000), "a" + " \t".repeat(100_000) + "b"];
    const text = lines.join("\n");
    const started = performance.now();
    const out = save(text, { trimTrailingWhitespace: true, insertFinalNewline: true });
    const ms = performance.now() - started;
    expect(ms).toBeLessThan(200);
    expect(out.split("\n")).toEqual(["x" + " ".repeat(200_000) + "y", "\t".repeat(200_000) + "z", "", "a" + " \t".repeat(100_000) + "b", ""]);
  });
  it("also for many long lines", () => {
    const text = Array.from({ length: 300 }, () => "k" + " ".repeat(5_000) + "v ").join("\n");
    const started = performance.now();
    save(text, { trimTrailingWhitespace: true });
    expect(performance.now() - started).toBeLessThan(200);
  });
});

describe("saveChanges: both rules together", () => {
  it("trims the last line and still adds the line break once", () => {
    expect(save("a  \nb \t", { trimTrailingWhitespace: true, insertFinalNewline: true })).toBe("a\nb\n");
    expect(save("a\n   ", { trimTrailingWhitespace: true, insertFinalNewline: true })).toBe("a\n");
    expect(save("a\n   ", { trimTrailingWhitespace: false, insertFinalNewline: true })).toBe("a\n   \n");
  });
  it("works on a long document", () => {
    const text = Array.from({ length: 50_000 }, (_, i) => `line ${i}   `).join("\n");
    const out = save(text, { trimTrailingWhitespace: true, insertFinalNewline: true });
    expect(out.endsWith("line 49999\n")).toBe(true);
    expect(out.split("\n").every((l) => l === l.trimEnd())).toBe(true);
  });
});

describe("adoptable: what a config may take from an existing file without changing it", () => {
  const cur = { eol: "LF" as const, encoding: "UTF-8" };
  it("an empty file takes any encoding, a file without a line break any line ending", () => {
    expect(adoptable(ec({ eol: "CRLF", charset: "UTF-16 LE" }), cur, shapeOf("", 0))).toEqual({ eol: "CRLF", encoding: "UTF-16 LE" });
    expect(adoptable(ec({ eol: "CRLF", charset: "UTF-16 LE" }), cur, shapeOf("one line", 8))).toEqual({ eol: "CRLF", encoding: null });
  });
  it("a file that is only a byte order mark is not empty: its bytes must stay", () => {
    expect(adoptable(ec({ charset: "UTF-8" }), { eol: "LF", encoding: "UTF-8 BOM" }, shapeOf("", 3))).toEqual({ eol: null, encoding: null });
    expect(adoptable(ec({ charset: "UTF-8" }), { eol: "LF", encoding: "UTF-16 LE" }, shapeOf("", 2))).toEqual({ eol: null, encoding: null });
    // Without a known size, no text is not taken for no bytes.
    expect(adoptable(ec({ charset: "UTF-16 LE" }), cur, shapeOf("", null))).toEqual({ eol: null, encoding: null });
  });
  it("a file with several lines keeps its line ending and encoding", () => {
    expect(adoptable(ec({ eol: "CRLF", charset: "UTF-8 BOM" }), cur, shapeOf("a\nb\n", 4))).toEqual({ eol: null, encoding: null });
    expect(adoptable(ec({ eol: "LF", charset: "UTF-8" }), cur, shapeOf("a\nb\n", 4))).toEqual({ eol: null, encoding: null });
  });
  it("plain ASCII is the same bytes in UTF-8 and ISO-8859-1, but a BOM or UTF-16 is a change", () => {
    expect(adoptable(ec({ charset: "ISO-8859-1" }), cur, shapeOf("plain\ntext\n", 11))).toEqual({ eol: null, encoding: "ISO-8859-1" });
    expect(adoptable(ec({ charset: "ISO-8859-1" }), cur, shapeOf("caf\u00e9\n", 6))).toEqual({ eol: null, encoding: null });
    expect(adoptable(ec({ charset: "UTF-8 BOM" }), cur, shapeOf("plain\n", 6))).toEqual({ eol: null, encoding: null });
    expect(adoptable(ec({ charset: "UTF-8" }), { eol: "LF", encoding: "UTF-8 BOM" }, shapeOf("plain\n", 9))).toEqual({ eol: null, encoding: null });
  });
  it("nothing without a config", () => {
    expect(adoptable(null, cur, shapeOf("", 0))).toEqual({ eol: null, encoding: null });
    expect(adoptable(none, cur, shapeOf("", 0))).toEqual({ eol: null, encoding: null });
  });
  it("shapeOf", () => {
    expect(shapeOf("", 0).empty).toBe(true);
    expect(shapeOf("", 3).empty).toBe(false);
    expect(shapeOf("", null).empty).toBe(false);
    expect(shapeOf("a\r", 2).singleLine).toBe(false);
    expect(shapeOf("abc", 3).singleLine).toBe(true);
    expect(shapeOf("abc", 3).ascii()).toBe(true);
    expect(shapeOf("\u00e5", 2).ascii()).toBe(false);
  });
});

describe("pendingConversion", () => {
  const cur = { eol: "LF" as const, encoding: "UTF-8" };
  it("names what the config asks for and the file does not have", () => {
    expect(pendingConversion(ec({ eol: "CRLF", charset: "UTF-8 BOM" }), cur)).toEqual({ eol: { want: "CRLF", have: "LF" }, charset: { want: "UTF-8 BOM", have: "UTF-8" } });
    expect(pendingConversion(ec({ eol: "CRLF" }), cur)).toEqual({ eol: { want: "CRLF", have: "LF" }, charset: null });
    expect(pendingConversion(ec({ charset: "UTF-8 BOM" }), cur)).toEqual({ eol: null, charset: { want: "UTF-8 BOM", have: "UTF-8" } });
  });
  it("is null when the tab has what is asked for, or nothing is asked", () => {
    expect(pendingConversion(ec({ eol: "LF", charset: "UTF-8" }), cur)).toBeNull();
    expect(pendingConversion(none, cur)).toBeNull();
    expect(pendingConversion(null, cur)).toBeNull();
  });
});
