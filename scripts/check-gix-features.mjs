// Checks that the Git reader (crates/core/src/git.rs) still has only the parts of `gix` that were reviewed.
//
// Cargo adds up the features that every crate in the tree asks for. A new dependency, or a new version of one, could
// switch on a `gix` feature (`command`, `attributes`, `credentials`, a network client, signing, blob diff) and with it
// code that starts programs. The reviewed set of `gix` crates and features is written down here; anything else fails.
//
//   cargo tree -p nimble-core -e features --prefix none --format "{p}" | node scripts/check-gix-features.mjs
//
// A change that is meant (a new gix version with a new internal crate, say) updates the lists below after the new code
// was read: see docs/git.md, "Why no program can be started".

import { isMain } from "./is-main.mjs";

/** The `gix` crates in the tree, and the features that are switched on in each. */
export const ALLOWED = {
  gix: ["sha1"],
  "gix-actor": ["default", "unstable"],
  "gix-chunk": ["default"],
  "gix-command": ["default"],
  "gix-commitgraph": ["default"],
  "gix-config": ["default"],
  "gix-config-value": ["default"],
  "gix-date": ["default", "unstable"],
  "gix-diff": [],
  "gix-discover": ["default"],
  "gix-error": ["bstr", "default"],
  "gix-fs": ["default", "unstable", "walkdir"],
  "gix-glob": ["default"],
  "gix-hash": ["default", "sha1", "unstable"],
  "gix-hashtable": ["default"],
  "gix-lock": ["default"],
  "gix-macros": ["default"],
  "gix-object": ["default"],
  "gix-odb": ["default"],
  "gix-pack": ["object-cache-dynamic", "sha1"],
  "gix-packetline": ["default"],
  "gix-parallel": ["default", "once_cell"],
  "gix-path": ["default"],
  "gix-protocol": ["default"],
  "gix-quote": ["default"],
  "gix-ref": ["default"],
  "gix-refspec": ["default"],
  "gix-revision": [],
  "gix-revwalk": ["default"],
  "gix-sec": ["default"],
  "gix-shallow": ["default"],
  "gix-tempfile": [],
  "gix-trace": ["default"],
  "gix-transport": ["default"],
  "gix-traverse": ["default"],
  "gix-url": ["default"],
  "gix-utils": ["bstr", "default", "interrupt", "progress"],
  "gix-validate": ["default"],
  "gix-zlib": ["default"],
};

/** Reads the output of `cargo tree -e features --prefix none --format "{p}"`; returns a list of problems (empty: all as reviewed). */
export function check(text) {
  const crates = new Map(); // name -> Set of features
  for (const raw of String(text).split(/\r?\n/)) {
    const line = raw.trim();
    const feature = /^(\S+) feature "([^"]+)"/.exec(line);
    if (feature) {
      if (!feature[1].startsWith("gix")) continue;
      if (!crates.has(feature[1])) crates.set(feature[1], new Set());
      crates.get(feature[1]).add(feature[2]);
      continue;
    }
    const pkg = /^(gix\S*) v\d/.exec(line);
    if (pkg && !crates.has(pkg[1])) crates.set(pkg[1], new Set());
  }
  const problems = [];
  if (crates.size === 0) return ["no gix crate in the input: is this the output of cargo tree -e features?"];
  for (const [name, features] of [...crates].sort()) {
    const allowed = ALLOWED[name];
    if (!allowed) {
      problems.push(`${name} is in the tree and was not reviewed`);
      continue;
    }
    for (const f of [...features].sort()) if (!allowed.includes(f)) problems.push(`${name} has the feature "${f}" switched on, which was not reviewed`);
  }
  return problems;
}

if (isMain(import.meta.url)) {
  // Read the pipe as a stream: readFileSync(0) can fail on a pipe, and exiting by process.exit while output is pending
  // crashed Node on one runner.
  const chunks = [];
  for await (const chunk of process.stdin) chunks.push(chunk);
  const problems = check(Buffer.concat(chunks).toString("utf8"));
  for (const p of problems) console.error(`ERROR: ${p}`);
  if (problems.length) {
    console.error("The Git reader must not get code that starts programs (docs/git.md). Read what the new crate or feature does, then update scripts/check-gix-features.mjs.");
    process.exitCode = 1;
  } else {
    console.log("gix crates and features are as reviewed.");
  }
}
