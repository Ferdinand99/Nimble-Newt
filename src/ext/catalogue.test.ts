import { describe, expect, it } from "vitest";
import { asFailure, compareVersions, listedEntries, listRows, failureKey, needsRetryHint, rowAction, unsupportedText } from "./catalogue";
import en from "../locales/en.json";

describe("catalogue helpers", () => {
  it("has a sentence for every kind of failure the backend reports", () => {
    const kinds = ["offline", "timeout", "server", "redirect", "network", "badSignature", "unsigned", "rollback", "tooLarge", "malformed", "notConfigured", "package", "state", "notOpen", "unsupported", "other"];
    for (const k of kinds) expect(en).toHaveProperty([failureKey(k)]);
    expect(failureKey("badSignature")).toBe(failureKey("unsigned"));
    expect(failureKey("offline")).not.toBe(failureKey("other"));
    expect(failureKey("something new")).toBe("cat.error.other");
  });

  it("adds the hint about a recent publish only where it can be the cause", () => {
    for (const k of ["badSignature", "unsigned", "rollback"]) expect(needsRetryHint(k)).toBe(true);
    for (const k of ["offline", "timeout", "server", "package", "tooLarge", "notConfigured", "malformed"]) expect(needsRetryHint(k)).toBe(false);
    expect(en).toHaveProperty(["cat.retryHint"]);
  });

  it("reads the failure of the backend, whatever shape it arrives in", () => {
    expect(asFailure({ kind: "rollback", message: "older" })).toEqual({ kind: "rollback", message: "older" });
    expect(asFailure("boom")).toEqual({ kind: "other", message: "boom" });
    expect(asFailure(new Error("x")).kind).toBe("other");
    expect(asFailure(null).kind).toBe("other");
  });

  it("decides the button of an entry", () => {
    const e = (version: string, unsupported: null | { kind: "newerApp"; detail: string } = null) => ({ version, unsupported });
    expect(rowAction(e("1.0.0"), null)).toBe("install");
    expect(rowAction(e("1.1.0"), "1.0.0")).toBe("update");
    expect(rowAction(e("1.0.0"), "1.0.0")).toBe("installed");
    expect(rowAction(e("1.0.0"), "1.2.0")).toBe("installed");
    expect(rowAction(e("1.0.0", { kind: "newerApp", detail: "9.0.0" }), null)).toBe("unsupported");
  });

  it("compares versions by semantic-version precedence", () => {
    expect(compareVersions("1.2.0", "1.10.0")).toBe(-1);
    expect(compareVersions("2.0.0", "1.99.99")).toBe(1);
    expect(compareVersions("1.0.0", "1.0.0+build5")).toBe(0);
    expect(compareVersions("1.0.0-beta.1", "1.0.0")).toBe(-1);
    expect(compareVersions("1.0.0", "1.0.0-beta.1")).toBe(1);
  });

  it("names the reason an entry is unavailable", () => {
    expect(unsupportedText({ kind: "newerApp", detail: "0.9.0" })).toEqual({ key: "cat.unsupportedApp", args: { version: "0.9.0" } });
    expect(unsupportedText({ kind: "permission", detail: "network" })).toEqual({ key: "cat.unsupportedPermission", args: { permission: "network" } });
    for (const k of ["cat.unsupportedApp", "cat.unsupportedPermission"]) expect(en).toHaveProperty([k]);
  });

  it("lists one row per extension, by name, with the newest version the app can install", () => {
    const mk = (id: string, name: string, version: string, unsupported: null | { kind: "newerApp"; detail: string } = null) =>
      ({ id, name, version, unsupported }) as never;
    const out = listedEntries([
      mk("b", "B", "1.0.0"),
      mk("a", "A", "1.0.0"),
      mk("a", "A", "1.2.0"),
      mk("c", "C", "2.0.0", { kind: "newerApp", detail: "9.0.0" }),
      mk("c", "C", "1.5.0"),
      mk("d", "D", "3.0.0", { kind: "newerApp", detail: "9.0.0" }),
      mk("d", "D", "3.1.0", { kind: "newerApp", detail: "9.1.0" }),
    ]) as unknown as { id: string; version: string }[];
    expect(out.map((x) => `${x.id} ${x.version}`)).toEqual(["a 1.2.0", "b 1.0.0", "c 1.5.0", "d 3.1.0"]);
  });
  it("shows an extension whose newest version failed the checks as not available, never as its older version", () => {
    const mk = (id: string, version: string, unsupported = null) => ({ id, name: id.toUpperCase(), version, unsupported }) as never;
    const rows = listRows(
      [mk("a", "1.0.0"), mk("b", "1.0.0"), mk("c", "2.0.0"), mk("d", "1.0.0")],
      [
        { id: "a", version: "1.0.1" }, // newer than the listed one: blocked
        { id: "b", version: "0.9.0" }, // older: the listed one stays
        { id: "c", version: "2.0.0" }, // the same version (a duplicate): the listed one stays
        { id: "d", version: "not a version" }, // cannot be compared: blocked, to be safe
        { id: "e", version: "1.0.0" }, // nothing listed at all
        { id: "", version: "9.9.9" }, // no id: only counted
      ],
    );
    const text = rows.map((r) => (r.kind === "entry" ? `${r.entry.id} ${r.entry.version}` : `${r.id} FAILED ${r.version} ${r.name}`));
    expect(text).toEqual(["a FAILED 1.0.1 A", "b 1.0.0", "c 2.0.0", "d FAILED not a version D", "e FAILED 1.0.0 e"]);
    expect(en).toHaveProperty(["cat.failedChecks"]);
  });

  it("takes the highest of several skipped versions of one extension", () => {
    const rows = listRows([{ id: "a", name: "A", version: "1.0.0", unsupported: null } as never], [{ id: "a", version: "1.2.0" }, { id: "a", version: "1.10.0" }, { id: "a", version: "1.3.0" }]);
    expect(rows).toEqual([{ kind: "failed", id: "a", name: "A", version: "1.10.0" }]);
  });
});
