import { beforeEach, describe, expect, it, vi } from "vitest";

type Doc = { path: string | null; large: unknown } | null;
let active: Doc = null;
let listener: ((kind: string) => void) | null = null;
const calls: [string, boolean][] = [];
let failNext = false;

vi.mock("./workspace", () => ({
  workspace: {
    get active() {
      return active;
    },
    on: (fn: (kind: string) => void) => {
      listener = fn;
    },
  },
}));
vi.mock("../lib/api", () => ({
  api: {
    setMenuItemEnabled: vi.fn(async (id: string, enabled: boolean) => {
      calls.push([id, enabled]);
      if (failNext) {
        failNext = false;
        throw new Error("no menu");
      }
    }),
  },
}));

const { initMenuState } = await import("./menuState");

describe("native menu state", () => {
  beforeEach(() => {
    calls.length = 0;
    active = { path: null, large: null };
    listener = null;
  });

  it("greys out Compare with Saved Version for a tab without a file, and enables it again after a save", () => {
    initMenuState();
    expect(calls).toEqual([["compare.saved", false]]);
    active = { path: "/a/b.txt", large: null };
    listener!("tabs");
    expect(calls.at(-1)).toEqual(["compare.saved", true]);
    active = { path: "/a/b.txt", large: { viewer: null } };
    listener!("active");
    expect(calls.at(-1)).toEqual(["compare.saved", false]);
  });

  it("only talks to the backend when the answer changes", () => {
    initMenuState();
    listener!("tabs");
    listener!("active");
    listener!("doc");
    expect(calls).toHaveLength(1);
  });

  it("tries again after a failure", async () => {
    failNext = true;
    initMenuState();
    await Promise.resolve();
    await Promise.resolve();
    listener!("tabs");
    expect(calls).toHaveLength(2);
  });
});
