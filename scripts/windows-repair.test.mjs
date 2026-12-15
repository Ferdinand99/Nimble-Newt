import { test } from "node:test";
import assert from "node:assert/strict";
import { installerEntries, packageRepair } from "./windows-repair.mjs";

const files = ["nimble-newt.exe","LICENSE","THIRD-PARTY-NOTICES"];
const listing = "Header\n----------\n" + files.map(name => "Path = " + name).join("\n");
test("uses only uniquely named install files", () => {
  assert.equal(installerEntries(listing).length, files.length);
  assert.throws(() => installerEntries(listing + "\nPath = " + files[0]), /ambiguous/);
  assert.throws(() => installerEntries(listing.replace(files[0], "$PLUGINSDIR/" + files[0])), /missing/);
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
