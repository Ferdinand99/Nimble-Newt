import { describe, expect, it } from "vitest";
import { editBlockedKey, isLargeFailure, lineAction, lineProblemKey, savePercent, splitAt, type LineKey } from "./largeEdit";

const key = (k: Partial<LineKey>): LineKey => ({
  key: "a", shift: false, mod: false, alt: false, selStart: 2, selEnd: 2, length: 5, line: 3, total: 10, changed: false, mac: false, ...k,
});

describe("keys in the line being edited", () => {
  it("splits the line on Enter and cancels on Escape", () => {
    expect(lineAction(key({ key: "Enter" }))).toBe("split");
    expect(lineAction(key({ key: "Enter", shift: true }))).toBeNull();
    expect(lineAction(key({ key: "Escape", changed: true }))).toBe("cancel");
  });
  it("moves to the line above or below, not past the ends", () => {
    expect(lineAction(key({ key: "ArrowUp" }))).toBe("up");
    expect(lineAction(key({ key: "ArrowUp", line: 0 }))).toBeNull();
    expect(lineAction(key({ key: "ArrowDown" }))).toBe("down");
    expect(lineAction(key({ key: "ArrowDown", line: 9 }))).toBeNull();
    expect(lineAction(key({ key: "ArrowDown", shift: true }))).toBeNull();
  });
  it("joins lines with Backspace at the start and Delete at the end only", () => {
    expect(lineAction(key({ key: "Backspace", selStart: 0, selEnd: 0 }))).toBe("joinPrev");
    expect(lineAction(key({ key: "Backspace", selStart: 0, selEnd: 0, line: 0 }))).toBeNull();
    expect(lineAction(key({ key: "Backspace", selStart: 0, selEnd: 3 }))).toBeNull();
    expect(lineAction(key({ key: "Backspace" }))).toBeNull();
    expect(lineAction(key({ key: "Delete", selStart: 5, selEnd: 5 }))).toBe("joinNext");
    expect(lineAction(key({ key: "Delete", selStart: 5, selEnd: 5, line: 9 }))).toBeNull();
    expect(lineAction(key({ key: "Delete" }))).toBeNull();
  });
  it("deletes the line with Ctrl+Shift+K", () => {
    expect(lineAction(key({ key: "K", mod: true, shift: true }))).toBe("deleteLine");
    expect(lineAction(key({ key: "k", mod: true }))).toBeNull();
  });
  it("leaves undo to the field while its text is changed", () => {
    expect(lineAction(key({ key: "z", mod: true }))).toBe("undo");
    expect(lineAction(key({ key: "Z", mod: true, shift: true }))).toBe("redo");
    expect(lineAction(key({ key: "y", mod: true }))).toBe("redo");
    expect(lineAction(key({ key: "y", mod: true, mac: true }))).toBeNull();
    expect(lineAction(key({ key: "z", mod: true, changed: true }))).toBeNull();
  });
  it("ignores AltGr and Alt combinations", () => {
    expect(lineAction(key({ key: "Enter", alt: true }))).toBeNull();
  });
});

describe("helpers", () => {
  it("splits at the caret and drops a selection", () => {
    expect(splitAt("hello world", 5, 5)).toEqual(["hello", " world"]);
    expect(splitAt("hello world", 2, 8)).toEqual(["he", "rld"]);
    expect(splitAt("", 0, 0)).toEqual(["", ""]);
  });
  it("tells backend failures by kind", () => {
    expect(isLargeFailure({ kind: "conflict", message: "x" }, "conflict")).toBe(true);
    expect(isLargeFailure({ kind: "space", message: "x" }, "conflict")).toBe(false);
    expect(isLargeFailure({ kind: "space", message: "x" })).toBe(true);
    expect(isLargeFailure("conflict")).toBe(false);
    expect(isLargeFailure(null)).toBe(false);
  });
  it("names why a line or the file cannot be edited", () => {
    expect(lineProblemKey("long")).toBe("large.lineLong");
    expect(lineProblemKey("cr")).toBe("large.lineCr");
    expect(lineProblemKey("invalid")).toBe("large.lineInvalid");
    expect(editBlockedKey({ editable: true, reason: null })).toBeNull();
    expect(editBlockedKey({ editable: false, reason: "indexing" })).toBe("large.bannerIndexing");
    expect(editBlockedKey({ editable: false, reason: "oddLength" })).toBe("large.oddLength");
    expect(editBlockedKey({ editable: false, reason: "saving" })).toBe("large.savingWait");
    expect(editBlockedKey({ editable: false, reason: "detached" })).toBe("large.detached");
  });
  it("reports save progress in whole percent", () => {
    expect(savePercent(0, 0)).toBe(0);
    expect(savePercent(1, 3)).toBe(33);
    expect(savePercent(5, 3)).toBe(100);
  });
});
