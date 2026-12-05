import { describe, expect, it } from "vitest";
import { check, signedVersion } from "./check-update-signed-version.mjs";

/** A signature file as the Tauri CLI writes it, base64 encoded the way latest.json carries it. */
const sig = (comment) => Buffer.from(`untrusted comment: signature from tauri secret key\nRUQabc==\ntrusted comment: ${comment}\nglobalsig==\n`).toString("base64");

const withVersion = (v) => sig(`timestamp:1795185790\tfile:Nimble Newt_${v}_x64-setup.exe\tversion:${v}`);
const old = sig("timestamp:1795185790\tfile:Nimble Newt_0.3.0_x64-setup.exe");

describe("signedVersion", () => {
  it("reads the version field of the trusted comment", () => {
    expect(signedVersion(withVersion("0.4.1"))).toBe("0.4.1");
    expect(signedVersion(sig("version:1.0.0-beta.1\tfile:x"))).toBe("1.0.0-beta.1");
  });
  it("is null when there is none, or the input is not a signature", () => {
    expect(signedVersion(old)).toBeNull();
    expect(signedVersion("not base64 !!")).toBeNull();
    expect(signedVersion(undefined)).toBeNull();
    expect(signedVersion(Buffer.from("untrusted comment: x\nabc\n").toString("base64"))).toBeNull();
  });
  it("ignores a version in the untrusted comment or in a file name", () => {
    const forged = Buffer.from("untrusted comment: version:9.9.9\nRUQabc==\ntrusted comment: timestamp:1\tfile:version:9.9.9.exe\nglobalsig==\n").toString("base64");
    expect(signedVersion(forged)).toBeNull();
  });
});

describe("check", () => {
  const manifest = (version, ...sigs) => ({ version, platforms: Object.fromEntries(sigs.map((s, i) => [`p${i}`, { signature: s, url: "u" }])) });

  it("accepts a release whose signatures all name its version, also with a leading v", () => {
    expect(check(manifest("0.4.1", withVersion("0.4.1"), withVersion("0.4.1")))).toEqual([]);
    expect(check(manifest("v0.4.1", withVersion("0.4.1")))).toEqual([]);
  });
  it("refuses a signature without a version", () => {
    expect(check(manifest("0.4.1", withVersion("0.4.1"), old))).toEqual(["p1: the signature does not name a version"]);
  });
  it("refuses a signature of another version", () => {
    const [p] = check(manifest("9.0.0", withVersion("0.3.0")));
    expect(p).toContain("names version 0.3.0");
  });
  it("refuses a manifest that lists nothing or has no version", () => {
    expect(check({ version: "0.4.1", platforms: {} })).toHaveLength(1);
    expect(check({ platforms: { a: { signature: withVersion("0.4.1") } } })).toHaveLength(1);
    expect(check(null)).toHaveLength(1);
    expect(check({ version: "0.4.1", platforms: { a: null } })).toHaveLength(1);
  });
});
