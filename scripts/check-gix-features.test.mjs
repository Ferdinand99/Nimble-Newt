import { spawnSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { ALLOWED, check } from "./check-gix-features.mjs";

/** What `cargo tree -e features --prefix none --format "{p}"` prints for the reviewed set. */
const reviewed = () =>
  Object.entries(ALLOWED)
    .flatMap(([name, features]) => [`${name} v1.0.0`, ...features.map((f) => `${name} feature "${f}"`)])
    .concat(['serde feature "derive"', "serde v1.0.0"])
    .join("\n");

describe("check-gix-features", () => {
  it("accepts the reviewed crates and features, and ignores other crates", () => {
    expect(check(reviewed())).toEqual([]);
  });
  it("fails for a gix feature that starts programs or reaches the network", () => {
    for (const bad of [
      'gix feature "command"',
      'gix feature "attributes"',
      'gix feature "credentials"',
      'gix feature "blocking-network-client"',
      'gix-object feature "signature"',
      'gix-diff feature "blob"',
      'gix-transport feature "http-client-curl"',
    ]) {
      const problems = check(`${reviewed()}\n${bad}`);
      expect(problems, bad).toHaveLength(1);
      expect(problems[0]).toContain("not reviewed");
    }
  });
  it("fails for a gix crate that was not there", () => {
    for (const crate of ["gix-filter", "gix-attributes", "gix-credentials", "gix-prompt", "gix-index", "gix-status"]) {
      expect(check(`${reviewed()}\n${crate} v0.1.0`)).toEqual([`${crate} is in the tree and was not reviewed`]);
    }
  });
  it("fails when it was given something else", () => {
    expect(check("")).toHaveLength(1);
    expect(check("serde v1.0.0")).toHaveLength(1);
  });
  it("works as a command: exit code 0 for the reviewed set, 1 otherwise", () => {
    const script = join(dirname(fileURLToPath(import.meta.url)), "check-gix-features.mjs");
    const run = (input) => spawnSync(process.execPath, [script], { input, encoding: "utf8" });
    expect(run(reviewed()).status).toBe(0);
    const bad = run(`${reviewed()}\ngix feature "command"`);
    expect(bad.status).toBe(1);
    expect(bad.stderr).toContain("gix has the feature");
  });
});
