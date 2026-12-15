import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { lstatSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const LIMIT = 128 * 1024 * 1024;
const NAME = "hedgerow-repair-windows-x64-v1.hrp";
const APP = "nimble-newt";
const FILES = ["nimble-newt.exe","LICENSE","THIRD-PARTY-NOTICES"];

export function packageRepair(version, files) {
  if (!/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(version)) {
    throw new Error("repair requires a stable release version");
  }
  if (files.length !== FILES.length) throw new Error("repair file list is incomplete");
  let total = 0;
  const manifest = files.map(({ name, bytes }, index) => {
    if (name !== FILES[index] || !Buffer.isBuffer(bytes) || bytes.length === 0) {
      throw new Error("unexpected repair file");
    }
    total += bytes.length;
    if (total > LIMIT) throw new Error("repair payload is too large");
    if (/\.(?:exe|dll)$/.test(name)) {
      const pe = bytes.length >= 64 && bytes.readUInt32LE(60);
      if (!pe || pe + 6 > bytes.length || bytes.readUInt16LE() !== 0x5a4d
          || bytes.readUInt32LE(pe) !== 0x4550 || bytes.readUInt16LE(pe + 4) !== 0x8664) {
        throw new Error("repair binary is not Windows x64");
      }
    }
    return { name, length: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") };
  });
  const header = Buffer.from(JSON.stringify({ app: APP, version, files: manifest }));
  const length = Buffer.alloc(4);
  length.writeUInt32LE(header.length);
  return Buffer.concat([Buffer.from("HRPW1\n"), length, header, ...files.map(file => file.bytes)]);
}

function sevenZip(args, maxBuffer) {
  const result = spawnSync("7z", args, { maxBuffer, windowsHide: true });
  if (result.error || result.status !== 0) throw new Error("could not read built NSIS payload");
  return result.stdout;
}

export function installerEntries(listing) {
  const lines = listing.split(/\r?\n/);
  const separator = lines.indexOf("----------");
  if (separator < 0) throw new Error("invalid installer listing");
  const entries = lines.slice(separator + 1).filter(line => line.startsWith("Path = "))
    .map(line => line.slice("Path = ".length));
  return FILES.map(name => {
    // Each permitted file must occur exactly once as a top-level install file.
    // Embedded installer plugins and other directories cannot supply repair bytes.
    const matches = entries.filter(path => [name, "$INSTDIR/" + name, "$INSTDIR\\" + name].includes(path));
    if (matches.length !== 1) throw new Error("missing or ambiguous installer file: " + name);
    return { name, path: matches[0] };
  });
}

function main() {
  if (process.platform !== "win32" || process.arch !== "x64") throw new Error("requires Windows x64");
  const version = JSON.parse(readFileSync("src-tauri/tauri.conf.json", "utf8")).version;
  if (process.argv[2] !== `v${version}`) throw new Error("tag and packaged version disagree");
  const release = resolve("target/release");
  const directory = join(release, "bundle", "nsis");
  const installers = readdirSync(directory).filter(name => name.endsWith("_x64-setup.exe"));
  if (installers.length !== 1) throw new Error("expected exactly one built x64 NSIS installer");
  const installer = join(directory, installers[0]);
  if (!lstatSync(installer).isFile() || !installers[0].includes(`_${version}_x64-setup.exe`)) {
    throw new Error("installer is not from this release");
  }
  const entries = installerEntries(sevenZip(["l", "-slt", "-sccUTF-8", installer], 2 * 1024 * 1024).toString("utf8"));
  // Stream to stdout from the exact installer built for the release. No installer execution
  // and no archive-provided path is ever written to disk.
  const files = entries.map(({ name, path }) => ({
    name, bytes: sevenZip(["e", "-so", "-spd", installer, path], LIMIT),
  }));
  writeFileSync(join(release, NAME), packageRepair(version, files), { flag: "wx" });
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) main();
