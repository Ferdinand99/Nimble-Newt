import { test } from "vitest";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { installerEntries, packageRepair, verifyDraft, verifyNsisEntry } from "./windows-repair.mjs";

const vectors = JSON.parse(readFileSync(new URL("fixtures/windows-repair-signature-vectors.json", import.meta.url), "utf8"));
const files = ["nimble-newt.exe","LICENSE","THIRD-PARTY-NOTICES"];
const listing = "Header\n----------\n" + files.map(name => "Path = " + name).join("\n");
test("reproduces only the NSIS marker from an independent build binary", () => {
  const main = "nimble-newt.exe";
  const unpatched = Buffer.from("\x00head__TAURI_BUNDLE_TYPE_VAR_UNK\r\n__TAURI_BUNDLE_TYPE_VAR_UNK\x00tail");
  const patched = Buffer.from("\x00head__TAURI_BUNDLE_TYPE_VAR_NSS\r\n__TAURI_BUNDLE_TYPE_VAR_UNK\x00tail");
  verifyNsisEntry(main, patched, unpatched);
  assert.throws(() => verifyNsisEntry(main, unpatched, unpatched), /differs/);
  assert.throws(() => verifyNsisEntry(main, Buffer.concat([patched, Buffer.from("\r\n")]), unpatched), /differs/);
  const changed = Buffer.from(patched);
  changed[1] ^= 1;
  assert.throws(() => verifyNsisEntry(main, changed, unpatched), /differs/);
  assert.throws(() => verifyNsisEntry(main, patched, patched.subarray(0, 6)), /missing/);
  assert.throws(() => verifyNsisEntry("LICENSE", patched, unpatched), /differs/);
  verifyNsisEntry("LICENSE", unpatched, unpatched);
});

test("uses only uniquely named install files", () => {
  assert.equal(installerEntries(listing, files).length, files.length);
  assert.throws(() => installerEntries(listing + "\nPath = " + files[0], files), /ambiguous/);
  assert.throws(() => installerEntries(listing.replace(files[0], "$PLUGINSDIR/" + files[0]), files), /missing/);
  assert.throws(() => installerEntries(listing + "\nPath = " + files[0].toUpperCase(), files), /ambiguous/);
  assert.throws(() => installerEntries(listing.replace(files[0], files[0].toUpperCase()), files), /casing/);
});

test("binds exact bytes, app and release to the documented container", () => {
  const entries = files.map(name => {
    const bytes = Buffer.alloc(96);
    bytes.writeUInt16LE(0x5a4d);
    bytes.writeUInt32LE(64, 60);
    bytes.writeUInt32LE(0x4550, 64);
    bytes.writeUInt16LE(0x8664, 68);
    return { name, bytes };
  });
  const payload = packageRepair("1.2.3", entries);
  assert.equal(payload.subarray(0, 6).toString(), "HRPW1\n");
  const end = 10 + payload.readUInt32LE(6);
  const manifest = JSON.parse(payload.subarray(10, end).toString());
  assert.equal(manifest.app, "nimble-newt");
  assert.equal(manifest.version, "1.2.3");
  assert.deepEqual(manifest.files.map(({ name }) => name), files);
  assert.deepEqual(payload.subarray(end), Buffer.concat(entries.map(({ bytes }) => bytes)));
  assert.throws(() => packageRepair("1.2.3", entries.slice(1)), /incomplete/);
  entries[0].bytes.writeUInt16LE(0xaa64, 68);
  assert.throws(() => packageRepair("1.2.3", entries), /Windows x64/);
});

test("verifies both signatures, exact trusted name and ordinary update assets", () => {
  const entries = files.map(name => {
    const bytes = Buffer.alloc(96);
    bytes.writeUInt16LE(0x5a4d);
    bytes.writeUInt32LE(64, 60);
    bytes.writeUInt32LE(0x4550, 64);
    bytes.writeUInt16LE(0x8664, 68);
    return { name, bytes };
  });
  const bytes = packageRepair("1.2.3", entries);
  const { privateKey, publicKey } = generateKeyPairSync("ed25519");
  const id = Buffer.alloc(8, 42);
  const rawKey = publicKey.export({ type: "spki", format: "der" }).subarray(-32);
  const textKey = Buffer.from("untrusted comment: fixture\n" +
    Buffer.concat([Buffer.from("Ed"), id, rawKey]).toString("base64")).toString("base64");
  const signature = trusted => {
    const body = sign(null, createHash("blake2b512").update(bytes).digest(), privateKey);
    const comment = sign(null, Buffer.concat([body, Buffer.from(trusted)]), privateKey);
    return Buffer.from([
      "untrusted comment: fixture",
      Buffer.concat([Buffer.from("ED"), id, body]).toString("base64"),
      "trusted comment: " + trusted,
      comment.toString("base64"),
      "",
    ].join("\n")).toString("base64");
  };
  const assetList = ["app-setup.exe", "app.msi", "app.app.tar.gz", "app.AppImage"]
    .flatMap(name => [name, name + ".sig"]);
  for (const [label, comment, accepted] of vectors.comments) {
    const check = () => verifyDraft(bytes, signature(comment), textKey, vectors.version, assetList);
    if (accepted) assert.doesNotThrow(check, label);
    else assert.throws(check, /filename or version/, label);
  }
  const sig = signature("file:" + vectors.asset + "\tversion:" + vectors.version);
  assert.throws(() => verifyDraft(bytes, sig, textKey, vectors.version, [vectors.asset, vectors.asset + ".sig"]), /ordinary/);
  assert.throws(() => verifyDraft(bytes, "A".repeat(vectors.maxSignatureBase64 + 4), textKey, vectors.version, assetList), /minisign/);
  assert.throws(() => verifyDraft(bytes, sig, "A".repeat(vectors.maxPublicKeyBase64 + 4), vectors.version, assetList), /minisign/);
  entries[0].bytes[90] = 42;
  const anotherBuild = packageRepair("1.2.3", entries);
  assert.throws(() => verifyDraft(anotherBuild, sig, textKey, "1.2.3", assetList), /signature/);
});
