import { describe, expect, it } from "vitest";
import type { GitStatus } from "./api";
import { branchLabel, hasMarkers, isTooLarge, showsBranch } from "./git";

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
});
