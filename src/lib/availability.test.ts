import { describe, expect, it } from "vitest";
import { commandAvailable, TAB_DEPENDENT } from "./availability";

describe("commandAvailable", () => {
  it("compare.saved needs a tab with a file that the editor opened whole", () => {
    expect(commandAvailable("compare.saved", { path: "/a/b.txt", large: null })).toBe(true);
    expect(commandAvailable("compare.saved", { path: null, large: null })).toBe(false);
    expect(commandAvailable("compare.saved", { path: "/a/b.txt", large: { viewer: null } })).toBe(false);
    expect(commandAvailable("compare.saved", null)).toBe(false);
  });
  it("everything else is always available", () => {
    expect(commandAvailable("file.save", null)).toBe(true);
    expect(commandAvailable("compare.withTab", { path: null, large: null })).toBe(true);
  });
  it("every tab-dependent command names the message shown when it is run anyway", () => {
    expect(Object.keys(TAB_DEPENDENT)).toEqual(["compare.saved"]);
    expect(TAB_DEPENDENT["compare.saved"]).toBe("compare.needsFile");
  });
});
