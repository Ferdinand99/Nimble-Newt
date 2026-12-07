import { describe, expect, it } from "vitest";
import { clampRatio, cycleTab, diffRange, dropSide, otherSide, parseSplit, replacementFor } from "./sides";

describe("parseSplit", () => {
  const ids = new Set(["a", "b", "c"]);
  it("takes a valid split and clamps the ratio", () => {
    expect(parseSplit({ orientation: "right", first: "a", second: "b", focus: 1, ratio: 40 }, ids)).toEqual({ orientation: "right", first: "a", second: "b", focus: 1, ratio: 40 });
    expect(parseSplit({ orientation: "below", first: "a", second: "a", focus: 0, ratio: 3 }, ids)).toEqual({ orientation: "below", first: "a", second: "a", focus: 0, ratio: 15 });
    expect(parseSplit({ orientation: "right", first: "a", second: "b" }, ids)?.ratio).toBeNull();
  });
  it("refuses what does not fit", () => {
    for (const bad of [null, 5, "x", {}, { orientation: "left", first: "a", second: "b" }, { orientation: "right", first: "a", second: "gone" }, { orientation: "right", first: 1, second: "b" }]) {
      expect(parseSplit(bad, ids)).toBeNull();
    }
    expect(parseSplit({ orientation: "right", first: "a", second: "b", ratio: Number.NaN }, ids)?.ratio).toBeNull();
  });
  it("treats an unknown focus as the first side", () => {
    expect(parseSplit({ orientation: "right", first: "a", second: "b", focus: 7 }, ids)?.focus).toBe(0);
  });
});

describe("replacementFor", () => {
  it("takes the neighbour that was to the right, then the left one", () => {
    expect(replacementFor(["a", "c", "d"], 1, new Set())).toBe("c");
    expect(replacementFor(["a", "b"], 2, new Set())).toBe("b");
    expect(replacementFor(["a", "b", "c"], 1, new Set(["b"]))).toBe("c");
    expect(replacementFor(["a", "b", "c"], 1, new Set(["b", "c"]))).toBe("a");
  });
  it("answers null when only tabs of the other side are left", () => {
    expect(replacementFor(["b"], 0, new Set(["b"]))).toBeNull();
    expect(replacementFor([], 0, new Set())).toBeNull();
  });
});

describe("cycleTab", () => {
  const order = ["a", "b", "c", "d"];
  it("goes round and skips the tab on the other side", () => {
    expect(cycleTab(order, "a", 1, new Set(["b"]))).toBe("c");
    expect(cycleTab(order, "a", -1, new Set(["d"]))).toBe("c");
    expect(cycleTab(order, "d", 1, new Set())).toBe("a");
  });
  it("stays where it is when there is nothing else", () => {
    expect(cycleTab(["a", "b"], "a", 1, new Set(["b"]))).toBeNull();
    expect(cycleTab(["a"], "a", 1, new Set())).toBeNull();
  });
});

describe("dropSide", () => {
  const rect = { left: 100, top: 50, width: 400, height: 200 };
  it("tells the halves apart, by width or by height", () => {
    expect(dropSide(150, 100, rect, "right")).toBe(0);
    expect(dropSide(450, 100, rect, "right")).toBe(1);
    expect(dropSide(450, 100, rect, "below")).toBe(0);
    expect(dropSide(150, 200, rect, "below")).toBe(1);
  });
  it("is null outside the editor area", () => {
    expect(dropSide(50, 100, rect, "right")).toBeNull();
    expect(dropSide(150, 10, rect, "right")).toBeNull();
  });
});

describe("small helpers", () => {
  it("flips the side and keeps the ratio in range", () => {
    expect(otherSide(0)).toBe(1);
    expect(otherSide(1)).toBe(0);
    expect(clampRatio(99)).toBe(85);
  });
});

describe("diffRange", () => {
  it("is the one replacement between two texts", () => {
    expect(diffRange("alpha", "alpha")).toBeNull();
    expect(diffRange("alpha", "Zlpha")).toEqual({ from: 0, to: 1, insert: "Z" });
    expect(diffRange("alpha", "zzzalpha")).toEqual({ from: 0, to: 0, insert: "zzz" });
    expect(diffRange("abcabc", "abc")).toEqual({ from: 3, to: 6, insert: "" });
    expect(diffRange("a", "b")).toEqual({ from: 0, to: 1, insert: "b" });
  });
});
