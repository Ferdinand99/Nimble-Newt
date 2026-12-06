import { Text } from "@codemirror/state";
import { describe, expect, it } from "vitest";
import { applyChanges, isActive, mergeIndent, saveChanges, type EditorConfigInfo, type SaveRules } from "./editorconfig";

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
