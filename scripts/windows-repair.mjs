import { spawnSync } from "node:child_process";
import { createHash, createPublicKey, verify } from "node:crypto";
import { lstatSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const LIMIT = 128 * 1024 * 1024;
const NAME = "hedgerow-repair-windows-x64-v1.hrp";
const APP = "nimble-newt";
const FILES = ["nimble-newt.exe","LICENSE","THIRD-PARTY-NOTICES"];
const NOTICE_DIRECTORY = null;

function expectedNames(names) {
  if (names.length > 64 || FILES.some((name, index) => names[index] !== name)) throw new Error("repair inventory is incomplete");
  const notices = names.slice(FILES.length);
  if (NOTICE_DIRECTORY) {
    if (notices.length < 5 || !notices.includes("pdfium-licenses/pdfium.txt")
        || notices.some((name, index) => !/^pdfium-licenses\/[a-z0-9][a-z0-9._-]{0,50}\.txt$/.test(name)
          || /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])\./.test(basename(name))
          || (index > 0 && notices[index - 1] >= name))) {
      throw new Error("invalid PDFium notice inventory");
    }
  } else if (notices.length !== 0) {
    throw new Error("unexpected repair file");
  }
  return names;
}

export function packageRepair(version, files) {
  if (!/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(version)) {
    throw new Error("repair requires a stable release version");
  }
  expectedNames(files.map(({ name }) => name));
  let total = 0;
  const manifest = files.map(({ name, bytes }) => {
    if (!Buffer.isBuffer(bytes) || bytes.length === 0) throw new Error("empty repair file");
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
  if (header.length > 8000) throw new Error("repair header is too large");
  const length = Buffer.alloc(4);
  length.writeUInt32LE(header.length);
  return Buffer.concat([Buffer.from("HRPW1\n"), length, header, ...files.map(file => file.bytes)]);
}

function sevenZip(args, maxBuffer) {
  const result = spawnSync("7z", args, { maxBuffer, windowsHide: true });
  if (result.error || result.status !== 0) throw new Error("could not read built NSIS payload");
  return result.stdout;
}

export function installerEntries(listing, names = FILES) {
  const lines = listing.split(/\r?\n/);
  const separator = lines.indexOf("----------");
  if (separator < 0) throw new Error("invalid installer listing");
  const paths = lines.slice(separator + 1).filter(line => line.startsWith("Path = "))
    .map(line => line.slice("Path = ".length));
  return expectedNames(names).map(name => {
    const matches = paths.filter(path => {
      const relative = path.replaceAll("\\", "/").replace(/^\$INSTDIR\//, "");
      return relative === name;
    });
    if (matches.length !== 1) throw new Error("missing or ambiguous installer file: " + name);
    return { name, path: matches[0] };
  });
}

function fileBytes(path, limit = LIMIT) {
  const metadata = lstatSync(path);
  if (!metadata.isFile() || metadata.size < 1 || metadata.size > limit) {
    throw new Error("invalid same-build input: " + path);
  }
  return readFileSync(path);
}

function referencePath(name, release) {
  if (name === "LICENSE" || name === "THIRD-PARTY-NOTICES") return resolve(name);
  if (name === "pdfium.dll") return join(NOTICE_DIRECTORY, "..", name);
  if (name === "pdfium-LICENSE") return join(NOTICE_DIRECTORY, "..", "LICENSE");
  if (name.startsWith("pdfium-licenses/")) return join(NOTICE_DIRECTORY, basename(name));
  return join(release, name);
}

export function assembleInstaller(installer, release, version) {
  if (!basename(installer).endsWith("_" + version + "_x64-setup.exe") || !lstatSync(installer).isFile()) {
    throw new Error("installer is not from this release");
  }
  const names = NOTICE_DIRECTORY ? FILES.concat(readdirSync(NOTICE_DIRECTORY).sort()
    .map(name => "pdfium-licenses/" + name)) : FILES;
  const entries = installerEntries(sevenZip(["l", "-slt", "-sccUTF-8", installer], 2 * 1024 * 1024).toString("utf8"), names);
  let remaining = LIMIT;
  const files = entries.map(({ name, path }) => {
    const bytes = sevenZip(["e", "-so", "-spd", installer, path], Math.max(remaining, 1));
    remaining -= bytes.length;
    if (remaining < 0 || !bytes.equals(fileBytes(referencePath(name, release)))) {
      throw new Error("NSIS file differs from the build output: " + name);
    }
    return { name, bytes };
  });
  return packageRepair(version, files);
}

function decodedLines(encoded) {
  return Buffer.from(encoded.trim(), "base64").toString("utf8").trimEnd().split(/\r?\n/);
}

function verifyContainer(payload, version) {
  if (payload.length < 10 || payload.subarray(0, 6).toString() !== "HRPW1\n") throw new Error("invalid repair container");
  const headerLength = payload.readUInt32LE(6);
  if (!headerLength || headerLength > 8000 || 10 + headerLength > payload.length) throw new Error("invalid repair header");
  let offset = 10 + headerLength;
  const header = JSON.parse(payload.subarray(10, offset).toString("utf8"));
  if (header.app !== APP || header.version !== version) throw new Error("repair container names another app or version");
  const files = header.files.map(({ name, length }) => {
    if (!Number.isSafeInteger(length) || length < 1 || offset + length > payload.length) throw new Error("invalid repair length");
    const bytes = payload.subarray(offset, offset + length);
    offset += length;
    return { name, bytes };
  });
  if (offset !== payload.length || !packageRepair(version, files).equals(payload)) throw new Error("invalid repair inventory");
}

export function verifyDraft(payload, signature, publicKey, version, assets) {
  for (const suffix of ["-setup.exe",".msi",".app.tar.gz"]) {
    if (!assets.some(name => name.endsWith(suffix + ".sig") && assets.includes(name.slice(0, -4)))) {
      throw new Error("missing ordinary updater artifact or its signature: " + suffix);
    }
  }
  verifyContainer(payload, version);
  const keyLine = decodedLines(publicKey);
  const lines = decodedLines(signature);
  if (keyLine.length !== 2 || lines.length !== 4) throw new Error("invalid minisign record");
  const raw = Buffer.from(keyLine[1], "base64");
  const signed = Buffer.from(lines[1], "base64");
  const global = Buffer.from(lines[3], "base64");
  if (raw.length !== 42 || signed.length !== 74 || global.length !== 64
      || raw.toString("ascii", 0, 2) !== "Ed" || signed.toString("ascii", 0, 2) !== "ED"
      || !raw.subarray(2, 10).equals(signed.subarray(2, 10))) {
    throw new Error("unexpected repair signature key or algorithm");
  }
  const prefix = "trusted comment: ";
  if (!lines[2].startsWith(prefix)) throw new Error("missing repair metadata");
  const comment = lines[2].slice(prefix.length);
  const tokens = comment.split(/\s+/);
  const exact = (key, value) => {
    const matches = tokens.filter(token => token.startsWith(key + ":"));
    return matches.length === 1 && matches[0] === key + ":" + value;
  };
  if (!exact("file", NAME) || !exact("version", version)) throw new Error("wrong repair filename or version");
  const publicDer = Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), raw.subarray(10)]);
  const key = createPublicKey({ key: publicDer, format: "der", type: "spki" });
  if (!verify(null, createHash("blake2b512").update(payload).digest(), key, signed.subarray(10))
      || !verify(null, Buffer.concat([signed.subarray(10), Buffer.from(comment)]), key, global)) {
    throw new Error("draft repair signature could not be verified");
  }
}

function main() {
  const config = JSON.parse(readFileSync("src-tauri/tauri.conf.json", "utf8"));
  const version = config.version;
  const [mode, tag, ...args] = process.argv.slice(2);
  if (tag !== "v" + version) throw new Error("tag and packaged version disagree");
  if (mode === "--verify-draft") {
    const [payload, signature, assets] = args;
    verifyDraft(fileBytes(payload, LIMIT + 8192), readFileSync(signature, "utf8"), config.plugins.updater.pubkey,
      version, readFileSync(assets, "utf8").split(/\r?\n/));
    return;
  }
  if (process.platform !== "win32" || process.arch !== "x64") throw new Error("requires Windows x64");
  const release = resolve(args[1] ?? "target/release");
  if (mode === "--check-installer") {
    assembleInstaller(resolve(args[0]), release, version);
    return;
  }
  if (mode !== "--produce" || args.length !== 0) throw new Error("unsupported repair packaging mode");
  const directory = join(release, "bundle", "nsis");
  const installers = readdirSync(directory).filter(name => name.endsWith("_x64-setup.exe"));
  if (installers.length !== 1) throw new Error("expected exactly one built x64 NSIS installer");
  writeFileSync(join(release, NAME), assembleInstaller(join(directory, installers[0]), release, version),
    { flag: "wx" });
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) main();
