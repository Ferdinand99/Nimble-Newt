// A catalogue on this computer for the self-test of the real app (see the "Extension self-test" step of ci.yml).
//
//   node scripts/catalog-selftest-server.mjs <dir>
//
// Makes a throw-away Ed25519 key, two small packages, a signed index in the format of docs/extensions.md ("The catalogue") and
// serves them over plain HTTP on 127.0.0.1. One entry is good. The other lists a package whose bytes differ from the signed SHA-256,
// (with the same size, so that only the hash tells them apart), which the app must refuse. It writes <dir>/trust.json ({ baseUrl, publicKey }, what the test build is told through
// NIMBLE_CATALOG_SELFTEST) once it listens, logs every request (the request line and the header names) to <dir>/requests.log, and
// runs until it is killed. The key lives in this process only.

import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { mkdirSync, writeFileSync, appendFileSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";

const dir = process.argv[2];
if (!dir) throw new Error("usage: catalog-selftest-server.mjs <dir>");
mkdirSync(dir, { recursive: true });

const CRC = (() => {
  const t = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c >>> 0;
  }
  return t;
})();
const crc32 = (b) => {
  let c = 0xffffffff;
  for (const x of b) c = CRC[(c ^ x) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
};

/** A zip with stored (uncompressed) files. */
function zip(files) {
  const locals = [];
  const centrals = [];
  let offset = 0;
  for (const [name, text] of Object.entries(files)) {
    const nameB = Buffer.from(name);
    const data = Buffer.from(text);
    const crc = crc32(data);
    const l = Buffer.alloc(30);
    l.writeUInt32LE(0x04034b50, 0);
    l.writeUInt16LE(20, 4);
    l.writeUInt32LE(crc, 14);
    l.writeUInt32LE(data.length, 18);
    l.writeUInt32LE(data.length, 22);
    l.writeUInt16LE(nameB.length, 26);
    const c = Buffer.alloc(46);
    c.writeUInt32LE(0x02014b50, 0);
    c.writeUInt16LE((3 << 8) | 20, 4);
    c.writeUInt16LE(20, 6);
    c.writeUInt32LE(crc, 16);
    c.writeUInt32LE(data.length, 20);
    c.writeUInt32LE(data.length, 24);
    c.writeUInt16LE(nameB.length, 28);
    c.writeUInt32LE((0o100644 << 16) >>> 0, 38);
    c.writeUInt32LE(offset, 42);
    locals.push(l, nameB, data);
    centrals.push(c, nameB);
    offset += l.length + nameB.length + data.length;
  }
  const cd = Buffer.concat(centrals);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(centrals.length / 2, 8);
  end.writeUInt16LE(centrals.length / 2, 10);
  end.writeUInt32LE(cd.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...locals, cd, end]);
}

const pkg = (id, script) =>
  zip({
    "manifest.json": JSON.stringify({
      id, name: id.split(".").pop(), version: "1.0.0", description: "Self-test extension.", author: "CI", main: "main.js",
      permissions: ["ui"], contributes: { commands: [{ id: "hi", title: "Hi" }] },
    }),
    "main.js": script,
  });

const sha = (b) => createHash("sha256").update(b).digest("hex");
const good = pkg("com.example.catalog-selftest", "// catalogSelfTest\nnimble.commands.register('hi', async () => {});\n");
// The served package has exactly the size of the signed one and differs in one character, so the app can only refuse it by its SHA-256.
const signedTampered = pkg("com.example.catalog-tampered", "// listed in the index: version A\nnimble.commands.register('hi', async () => {});\n");
const servedTampered = pkg("com.example.catalog-tampered", "// listed in the index: version B\nnimble.commands.register('hi', async () => {});\n");
if (signedTampered.length !== servedTampered.length) throw new Error("the tampered package must have the signed size");

const { privateKey, publicKey } = generateKeyPairSync("ed25519");
const raw = publicKey.export({ format: "der", type: "spki" }).subarray(-32);
const keyId = Buffer.from([1, 2, 3, 4, 5, 6, 7, 8]);
const publicLine = Buffer.concat([Buffer.from("Ed"), keyId, raw]).toString("base64");

const server = createServer((req, res) => {
  const headerNames = Object.keys(req.headers).sort().join(",");
  appendFileSync(join(dir, "requests.log"), `${req.method} ${req.url} [${headerNames}]\n`);
  const send = (body, status = 200) => {
    res.writeHead(status, { "Content-Length": body.length });
    res.end(body);
  };
  if (req.method === "GET" && routes.has(req.url)) send(routes.get(req.url));
  else send(Buffer.alloc(0), 404);
});

const routes = new Map();
server.listen(0, "127.0.0.1", () => {
  const port = server.address().port;
  const base = `http://127.0.0.1:${port}/cat/`;
  const entry = (id, bytes) => ({
    id, name: id.split(".").pop(), description: "Self-test extension.", author: "CI", license: "MIT", version: "1.0.0", permissions: ["ui"],
    url: `${base}extensions/${id}/1.0.0/${id}-1.0.0.nnext`, sha256: sha(bytes), size: bytes.length,
  });
  const indexVersion = Math.floor(Date.now() / 1000);
  const generated = new Date(indexVersion * 1000).toISOString().replace(/\.\d{3}Z$/, "Z");
  const index = Buffer.from(JSON.stringify({
    schema: 1, indexVersion, generated,
    extensions: [entry("com.example.catalog-selftest", good), entry("com.example.catalog-tampered", signedTampered)],
  }));
  // minisign, prehashed: Ed25519 over BLAKE2b-512 of the file, then over the signature and the trusted comment.
  const comment = `nn-catalog\tindex:${indexVersion}\tgenerated:${generated}`;
  const sig = sign(null, createHash("blake2b512").update(index).digest(), privateKey);
  const global = sign(null, Buffer.concat([sig, Buffer.from(comment)]), privateKey);
  const minisig = [
    "untrusted comment: signature from a throw-away key",
    Buffer.concat([Buffer.from("ED"), keyId, sig]).toString("base64"),
    `trusted comment: ${comment}`,
    global.toString("base64"),
    "",
  ].join("\n");
  routes.set("/cat/index.json", index);
  routes.set("/cat/index.json.minisig", Buffer.from(minisig));
  routes.set("/cat/extensions/com.example.catalog-selftest/1.0.0/com.example.catalog-selftest-1.0.0.nnext", good);
  routes.set("/cat/extensions/com.example.catalog-tampered/1.0.0/com.example.catalog-tampered-1.0.0.nnext", servedTampered);
  writeFileSync(join(dir, "trust.json"), JSON.stringify({ baseUrl: base, publicKey: publicLine }));
});
