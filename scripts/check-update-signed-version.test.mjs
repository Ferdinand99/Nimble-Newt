import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { REQUIRED, check, problemsOf, signedVersion } from "./check-update-signed-version.mjs";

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

describe("command line", () => {
  const script = fileURLToPath(new URL("./check-update-signed-version.mjs", import.meta.url));
  const run = (latest) => {
    const dir = mkdtempSync(join(tmpdir(), "nn-sig-"));
    try {
      const file = join(dir, "latest.json");
      writeFileSync(file, JSON.stringify(latest));
      return spawnSync(process.execPath, [script, file], { encoding: "utf8" });
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  };
  const ok = (v) => ({
    version: v,
    platforms: Object.fromEntries(Object.keys(REQUIRED).map((platform) => [platform, { signature: withVersion(v) }])),
  });

  it("still runs when the checkout is reached through a link", () => {
    // process.argv[1] is the link, import.meta.url the real file: a plain comparison of the two finds no match, the
    // script then does nothing and exits 0, and a bad release would pass the publish gate.
    const dir = mkdtempSync(join(tmpdir(), "nn-sig-link-"));
    try {
      const link = join(dir, "scripts");
      symlinkSync(dirname(script), link, process.platform === "win32" ? "junction" : "dir");
      const file = join(dir, "latest.json");
      writeFileSync(file, JSON.stringify({ version: "9.0.0", platforms: { p: { signature: withVersion("0.3.0") } } }));
      const r = spawnSync(process.execPath, [join(link, "check-update-signed-version.mjs"), file], { encoding: "utf8" });
      expect(r.status).toBe(1);
      expect(r.stderr).toContain("names version 0.3.0");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("exits 0 for a good manifest and 1 for a bad one, so the publish step really gates", () => {
    expect(run(ok("0.4.1")).status).toBe(0);
    const incomplete = ok("0.4.1");
    delete incomplete.platforms["darwin-aarch64-app"];
    expect(run(incomplete).stderr).toContain("darwin-aarch64-app is missing from latest.json");
    const bad = run({ version: "9.0.0", platforms: { p: { signature: withVersion("0.3.0") } } });
    expect(bad.status).toBe(1);
    expect(bad.stderr).toContain("names version 0.3.0");
  });
});

describe("release manifest", () => {
  const repo = "example/newt";
  const version = "0.6.0";
  const names = ["Newt_0.6.0_x64-setup.exe", "Newt_0.6.0_x64_en-US.msi", "Newt_0.6.0_universal.app.tar.gz"];
  const assets = names.flatMap((name, i) => [{ id: i + 1, name }, { id: i + 4, name: `${name}.sig` }]);
  const entry = (id) => ({ signature: withVersion(version), url: `https://api.github.com/repos/${repo}/releases/assets/${id}` });
  const platforms = {
    "windows-x86_64": entry(1),
    "windows-x86_64-nsis": entry(1),
    "windows-x86_64-msi": entry(2),
    "darwin-aarch64": entry(3),
    "darwin-x86_64": entry(3),
    "darwin-universal": entry(3),
    "darwin-aarch64-app": entry(3),
    "darwin-x86_64-app": entry(3),
    "darwin-universal-app": entry(3),
  };

  it("accepts the Windows and universal macOS build matrix", () => {
    expect(problemsOf({ version, platforms }, assets, version, repo)).toEqual([]);
  });

  it("requires the installer-specific platform, its file and its signature asset", () => {
    const missing = { ...platforms };
    delete missing["windows-x86_64-msi"];
    expect(problemsOf({ version, platforms: missing }, assets, version, repo)).toContain("windows-x86_64-msi is missing from latest.json");
    expect(problemsOf({ version, platforms }, assets.filter(({ id }) => id !== 2), version, repo)).toContain(
      "windows-x86_64-msi does not point to a matching asset of the release",
    );
    expect(problemsOf({ version, platforms }, assets.filter(({ id }) => id !== 5), version, repo)).toContain(
      "Newt_0.6.0_x64_en-US.msi has no .sig asset next to it",
    );
  });
});
