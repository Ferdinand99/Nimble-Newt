// @vitest-environment jsdom
// The question asked before the app ends with unsaved edits of a large file (window close and update install).
import { beforeEach, describe, expect, it, vi } from "vitest";

type Choice = "save" | "discard" | "cancel";
type Opts = { title: string; body: Node | Node[]; choices: { value: Choice; label: string; kind?: string }[]; dismissValue: Choice };
let answer: Choice = "cancel";
const sheets: Opts[] = [];
const saved: string[] = [];
let saveOk: Record<string, boolean> = {};
type FakeDoc = { id: string; large: { edit: { generation: number; changes: number; revision: number; usedBytes: number; canUndo: boolean; canRedo: boolean } } | null; dirty: boolean };
let docs: FakeDoc[] = [];
const LARGE = (revision = 1, changes = 1): FakeDoc["large"] => ({ edit: { generation: 1, changes, revision, usedBytes: 10, canUndo: true, canRedo: false } });

vi.mock("../ui/dialog", () => ({
  openSheet: async (o: Opts) => {
    sheets.push(o);
    return answer;
  },
}));
vi.mock("./workspace", () => ({
  workspace: {
    get docs() {
      return docs;
    },
    isDirty: (d: { dirty: boolean }) => d.dirty,
    save: async (d: { id: string }) => {
      saved.push(d.id);
      return saveOk[d.id] ?? true;
    },
  },
}));

const { confirmLargeEdits } = await import("./largeEdits");
type Dropped = NonNullable<Parameters<typeof confirmLargeEdits>[0]>;

describe("confirmLargeEdits", () => {
  beforeEach(() => {
    sheets.length = 0;
    saved.length = 0;
    saveOk = {};
    answer = "cancel";
    docs = [];
  });

  it("asks nothing when no large file has unsaved edits", async () => {
    docs = [
      { id: "a", large: null, dirty: true },
      { id: "b", large: LARGE(), dirty: false },
    ];
    expect(await confirmLargeEdits()).toBe(true);
    expect(sheets).toHaveLength(0);
    expect(saved).toEqual([]);
  });

  it("asks once for all dirty large files, and stops on cancel without saving", async () => {
    docs = [
      { id: "a", large: LARGE(), dirty: true },
      { id: "b", large: LARGE(), dirty: true },
      { id: "c", large: null, dirty: true },
    ];
    answer = "cancel";
    expect(await confirmLargeEdits()).toBe(false);
    expect(sheets).toHaveLength(1);
    expect(sheets[0].title).toBe("Quit and lose the edits in large files?");
    expect(sheets[0].dismissValue).toBe("cancel");
    expect(sheets[0].choices.map((c) => c.value)).toEqual(["discard", "cancel", "save"]);
    expect(saved).toEqual([]);
  });

  it("saves every dirty large file, and nothing else, on Save All", async () => {
    docs = [
      { id: "a", large: LARGE(), dirty: true },
      { id: "b", large: LARGE(), dirty: true },
      { id: "c", large: null, dirty: true },
    ];
    answer = "save";
    expect(await confirmLargeEdits()).toBe(true);
    expect(saved).toEqual(["a", "b"]);
  });

  it("stops when a save does not happen", async () => {
    docs = [
      { id: "a", large: LARGE(), dirty: true },
      { id: "b", large: LARGE(), dirty: true },
    ];
    answer = "save";
    saveOk = { a: false };
    expect(await confirmLargeEdits()).toBe(false);
    expect(saved).toEqual(["a"]);
  });

  it("does not ask again about edits the user dropped, unless they changed since", async () => {
    const a: FakeDoc = { id: "a", large: LARGE(1), dirty: true };
    docs = [a];
    const dropped: Dropped = new Map();
    answer = "discard";
    expect(await confirmLargeEdits(dropped)).toBe(true);
    expect(sheets).toHaveLength(1);
    // Nothing changed: no second question.
    answer = "cancel";
    expect(await confirmLargeEdits(dropped)).toBe(true);
    expect(sheets).toHaveLength(1);
    // Edited while the other sheet was open: asked again, and the answer counts.
    a.large = LARGE(2, 2);
    expect(await confirmLargeEdits(dropped)).toBe(false);
    expect(sheets).toHaveLength(2);
    // Without the map every call asks.
    expect(await confirmLargeEdits()).toBe(false);
    expect(sheets).toHaveLength(3);
  });

  it("asks again after undo and a different edit of the same size (the counts are the same, the revision is not)", async () => {
    const a: FakeDoc = { id: "a", large: LARGE(10, 1), dirty: true };
    docs = [a];
    const dropped: Dropped = new Map();
    answer = "discard";
    expect(await confirmLargeEdits(dropped)).toBe(true);
    expect(sheets).toHaveLength(1);
    // Undo (nothing left), then another edit: one step and the same number of bytes as before, but not the same edits.
    a.large = LARGE(11, 0);
    a.dirty = false;
    a.large = LARGE(12, 1);
    a.dirty = true;
    expect(a.large?.edit.changes).toBe(1);
    answer = "cancel";
    expect(await confirmLargeEdits(dropped)).toBe(false);
    expect(sheets).toHaveLength(2);
  });

  it("goes on without saving on Don't Save", async () => {
    docs = [{ id: "a", large: LARGE(), dirty: true }];
    answer = "discard";
    expect(await confirmLargeEdits()).toBe(true);
    expect(saved).toEqual([]);
  });
});
