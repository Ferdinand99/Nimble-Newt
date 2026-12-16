import { spawnSync } from "node:child_process";
import { createHash, createPublicKey, verify } from "node:crypto";
import { lstatSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { TextDecoder } from "node:util";

const LIMIT = 128 * 1024 * 1024;
const NAME = "hedgerow-repair-windows-x64-v1.hrp";
const APP = "nimble-newt";
const FILES = ["nimble-newt.exe","LICENSE","THIRD-PARTY-NOTICES"];
const NOTICE_DIRECTORY = null;

function expectedNames(names) {
  if (names.length !== FILES.length || FILES.some((name, index) => names[index] !== name)) {
    throw new Error("unexpected or incomplete repair inventory");
  }
  return FILES;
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
  const result = spawnSync("7z", args, {
    maxBuffer, windowsHide: true, encoding: "buffer", stdio: ["ignore", "pipe", "pipe"],
  });
  if (result.error || result.status !== 0) throw new Error("could not read built NSIS payload");
  return result.stdout;
}

export function installerEntries(listing, names = FILES) {
  const lines = listing.split(/\r?\n/);
  const separator = lines.indexOf("----------");
  if (separator < 0) throw new Error("invalid installer listing");
  const paths = lines.slice(separator + 1).filter(line => line.startsWith("Path = "))
    .map(line => line.slice("Path = ".length));
  const entries = paths.map(path => ({
    path, relative: path.replaceAll("\\", "/").replace(/^\$INSTDIR\//, ""),
  }));
  return expectedNames(names).map(name => {
    const matches = entries.filter(({ relative }) => relative.toLowerCase() === name.toLowerCase());
    if (matches.length !== 1) throw new Error("missing or ambiguous installer file: " + name);
    if (matches[0].relative !== name) throw new Error("incorrect installer filename casing: " + name);
    return { name, path: matches[0].path };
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

export function verifyNsisEntry(name, extracted, reference) {
  let expected = reference;
  if (name === "nimble-newt.exe") {
    // Tauri CLI 2.13.0 patches the first bundle marker before embedding the main
    // executable in NSIS, then restores the unpatched Cargo output on disk.
    const marker = Buffer.from("__TAURI_BUNDLE_TYPE_VAR_UNK");
    const offset = reference.indexOf(marker);
    if (offset < 0) throw new Error("same-build executable is missing the Tauri bundle marker");
    expected = Buffer.from(reference);
    expected.write("__TAURI_BUNDLE_TYPE_VAR_NSS", offset, marker.length, "ascii");
  }
  if (!extracted.equals(expected)) {
    const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
    throw new Error(
      `NSIS file differs from the build output: ${name} ` +
      `(expected ${expected.length} bytes, SHA-256 ${digest(expected)}; ` +
      `extracted ${extracted.length} bytes, SHA-256 ${digest(extracted)})`
    );
  }
}

export function assembleInstaller(installer, release, version) {
  if (!basename(installer).endsWith("_" + version + "_x64-setup.exe") || !lstatSync(installer).isFile()) {
    throw new Error("installer is not from this release");
  }
  const entries = installerEntries(sevenZip(["l", "-slt", "-sccUTF-8", installer], 2 * 1024 * 1024).toString("utf8"));
  let remaining = LIMIT;
  const files = entries.map(({ name, path }) => {
    const bytes = sevenZip(["e", "-so", "-bsp0", "-bse2", "-spd", "--", installer, path], Math.max(remaining, 1));
    remaining -= bytes.length;
    if (remaining < 0) throw new Error("repair payload is too large");
    verifyNsisEntry(name, bytes, fileBytes(referencePath(name, release)));
    return { name, bytes };
  });
  return packageRepair(version, files);
}

function decodeBase64(text, limit) {
  if (text.length === 0 || text.length > limit) throw new Error("invalid minisign encoding length");
  const bytes = Buffer.from(text, "base64");
  if (bytes.toString("base64") !== text) throw new Error("invalid minisign base64 encoding");
  return bytes;
}

function decodedLines(encoded, limit) {
  const text = new TextDecoder("utf-8", { fatal: true }).decode(decodeBase64(encoded.trim(), limit));
  return text.replace(/\r?\n$/, "").split(/\r?\n/);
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
  const keyLine = decodedLines(publicKey, 1024);
  const lines = decodedLines(signature, 4096);
  if (keyLine.length !== 2 || lines.length !== 4) throw new Error("invalid minisign record");
  const raw = decodeBase64(keyLine[1], 56);
  const signed = decodeBase64(lines[1], 100);
  const global = decodeBase64(lines[3], 88);
  if (raw.length !== 42 || signed.length !== 74 || global.length !== 64
      || raw.toString("ascii", 0, 2) !== "Ed" || signed.toString("ascii", 0, 2) !== "ED"
      || !raw.subarray(2, 10).equals(signed.subarray(2, 10))) {
    throw new Error("unexpected repair signature key or algorithm");
  }
  const prefix = "trusted comment: ";
  if (!lines[2].startsWith(prefix)) throw new Error("missing repair metadata");
  const comment = lines[2].slice(prefix.length);
  const tokens = comment.split("\t");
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
    verifyDraft(fileBytes(payload, LIMIT + 8192), fileBytes(signature, 4096).toString("utf8"), config.plugins.updater.pubkey,
      version, readFileSync(assets, "utf8").split(/\r?\n/));
    return;
  }
  if (process.platform !== "win32" || process.arch !== "x64") throw new Error("requires Windows x64");
  const release = resolve(args[1] ?? "target/release");
  if (mode === "--check-installer") {
    if (args.length < 1 || args.length > 3) throw new Error("expected installer, build directory and optional output");
    const payload = assembleInstaller(resolve(args[0]), release, version);
    if (args[2]) writeFileSync(resolve(args[2]), payload, { flag: "wx" });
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
