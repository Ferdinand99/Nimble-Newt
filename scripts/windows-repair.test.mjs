import { test } from "vitest";
import assert from "node:assert/strict";
import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { installerEntries, packageRepair, verifyDraft } from "./windows-repair.mjs";

const files = ["nimble-newt.exe","LICENSE","THIRD-PARTY-NOTICES"];
const listing = "Header\n----------\n" + files.map(name => "Path = " + name).join("\n");
test("uses only uniquely named install files", () => {
  assert.equal(installerEntries(listing, files).length, files.length);
  assert.throws(() => installerEntries(listing + "\nPath = " + files[0], files), /ambiguous/);
  assert.throws(() => installerEntries(listing.replace(files[0], "$PLUGINSDIR/" + files[0]), files), /missing/);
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
  const signature = name => {
    const trusted = "file:" + name + "\tversion:1.2.3";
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
  const verifiedName = "hedgerow-repair-windows-x64-v1.hrp";
  const sig = signature(verifiedName);
  assert.doesNotThrow(() => verifyDraft(bytes, sig, textKey, "1.2.3", assetList));
  assert.throws(() => verifyDraft(bytes, signature("different.hrp"), textKey, "1.2.3", assetList), /filename/);
  assert.throws(() => verifyDraft(bytes, sig, textKey, "1.2.3", [verifiedName, verifiedName + ".sig"]), /ordinary/);
  entries[0].bytes[90] = 42;
  const anotherBuild = packageRepair("1.2.3", entries);
  assert.throws(() => verifyDraft(anotherBuild, sig, textKey, "1.2.3", assetList), /signature/);
});
