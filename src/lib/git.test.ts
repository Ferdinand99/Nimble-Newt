import { describe, expect, it, vi } from "vitest";
import type { GitStatus } from "./api";
import { branchLabel, cleanName, hasMarkers, isTooLarge, needsMessage, showsBranch, withTimeout } from "./git";

const status = (p: Partial<GitStatus>): GitStatus => ({ state: "tracked", branch: "main", detached: false, unborn: false, ...p });

describe("git helpers", () => {
  it("shows markers only for a file that is in the last commit", () => {
    expect(hasMarkers("tracked")).toBe(true);
    for (const s of ["noRepo", "untrusted", "broken", "untracked", "unsupported", "tooLarge", "repoTooLarge"] as const) expect(hasMarkers(s)).toBe(false);
  });
  it("shows the branch whenever a repository was read", () => {
    for (const state of ["tracked", "untracked", "unsupported", "tooLarge", "repoTooLarge"] as const) expect(showsBranch(status({ state }))).toBe(true);
    for (const state of ["noRepo", "untrusted", "broken"] as const) expect(showsBranch(status({ state }))).toBe(false);
    expect(showsBranch(status({ branch: null }))).toBe(false);
    expect(showsBranch(null)).toBe(false);
  });
  it("names the branch, the commit of a detached HEAD, or a branch without commits", () => {
    const ok = (s: GitStatus) => (showsBranch(s) ? branchLabel(s) : null);
    expect(ok(status({}))).toEqual(["git.branch", { branch: "main" }]);
    expect(ok(status({ detached: true, branch: "a1b2c3d" }))).toEqual(["git.detached", { id: "a1b2c3d" }]);
    expect(ok(status({ unborn: true, branch: "trunk" }))).toEqual(["git.unborn", { branch: "trunk" }]);
  });
  it("knows the two reasons that are too big", () => {
    expect(isTooLarge("tooLarge") && isTooLarge("repoTooLarge")).toBe(true);
    expect(isTooLarge("tracked")).toBe(false);
  });
  it("leaves out characters that change how a branch name is drawn", () => {
    expect(cleanName("feature/x")).toBe("feature/x");
    const bad = (...codes: number[]) => String.fromCharCode(...codes);
    expect(cleanName("a" + bad(0x202e) + "b" + bad(0x2066) + "c" + bad(0x200b) + "d" + bad(7) + "e" + bad(0xfeff))).toBe("abcde");
    expect(cleanName("blåbær-日本")).toBe("blåbær-日本");
    expect(cleanName("x".repeat(500))).toHaveLength(200);
    expect(branchLabel({ ...status({}), branch: "m" + bad(0x202e) + "ain" } as GitStatus & { branch: string })[1]).toEqual({ branch: "main" });
  });
  it("asks for a message when the repository was not used because of its owner or where it points", () => {
    expect(needsMessage("untrusted") && needsMessage("refused") && needsMessage("linkedTree") && needsMessage("unsupportedConfig")).toBe(true);
    expect(needsMessage("broken") || needsMessage("noRepo") || needsMessage("tracked")).toBe(false);
    expect(hasMarkers("refused")).toBe(false);
    expect(showsBranch(status({ state: "refused", branch: null }))).toBe(false);
  });
  it("stops waiting for an answer that does not come, and for one that fails", async () => {
    vi.useFakeTimers();
    try {
      const never = withTimeout(new Promise<number>(() => {}), 100);
      await vi.advanceTimersByTimeAsync(101);
      expect(await never).toBeNull();
      expect(await withTimeout(Promise.resolve(7), 100)).toBe(7);
      expect(await withTimeout(Promise.reject(new Error("x")), 100)).toBeUndefined();
    } finally {
      vi.useRealTimers();
    }
  });
});
