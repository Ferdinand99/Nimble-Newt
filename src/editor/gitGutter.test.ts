// @vitest-environment jsdom
import { EditorState } from "@codemirror/state";
import { describe, expect, it } from "vitest";
import { gitFieldExtension, gitMarkLines, setGitMarks } from "./gitGutter";

const state = (doc: string) => EditorState.create({ doc, extensions: [gitFieldExtension] });

describe("git gutter markers", () => {
  it("puts a marker on every line of a run, and one on the line below removed lines", () => {
    let s = state("a\nb\nc\nd\ne\nf\n");
    s = s.update({ effects: setGitMarks.of([{ kind: "added", line: 1, len: 2 }, { kind: "changed", line: 4, len: 1 }, { kind: "removed", line: 6, len: 1 }]) }).state;
    expect([...gitMarkLines(s)]).toEqual([[1, "added"], [2, "added"], [4, "changed"], [6, "removed"]]);
  });
  it("keeps the marker at the end of the text for lines removed after the last line", () => {
    let s = state("a\nb");
    s = s.update({ effects: setGitMarks.of([{ kind: "removedEnd", line: 2, len: 1 }]) }).state;
    expect([...gitMarkLines(s)]).toEqual([[2, "removedEnd"]]);
  });
  it("ignores lines that are not in the text (the text changed while the backend worked)", () => {
    let s = state("a\nb");
    s = s.update({ effects: setGitMarks.of([{ kind: "added", line: 2, len: 5 }, { kind: "changed", line: 9, len: 1 }, { kind: "added", line: 0, len: 1 }]) }).state;
    expect([...gitMarkLines(s)]).toEqual([[2, "added"]]);
  });
  it("shows a change over a removal on the same line", () => {
    let s = state("a\nb\nc");
    s = s.update({ effects: setGitMarks.of([{ kind: "removed", line: 2, len: 1 }, { kind: "changed", line: 2, len: 1 }]) }).state;
    expect(gitMarkLines(s).get(2)).toBe("changed");
  });
  it("moves the markers with the text until new ones arrive, and clears them", () => {
    let s = state("a\nb\nc");
    s = s.update({ effects: setGitMarks.of([{ kind: "changed", line: 3, len: 1 }]) }).state;
    s = s.update({ changes: { from: 0, insert: "new\n" } }).state;
    expect([...gitMarkLines(s)]).toEqual([[4, "changed"]]);
    s = s.update({ effects: setGitMarks.of([]) }).state;
    expect(gitMarkLines(s).size).toBe(0);
  });
});
