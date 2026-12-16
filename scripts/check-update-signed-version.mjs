// Checks that every updater signature in latest.json names the version of the release (NN-06).
//
// The version in latest.json is not signed; the trusted comment of each minisign signature is (the Tauri CLI writes
// `timestamp:...<TAB>file:...<TAB>version:X.Y.Z` there). The app is configured with `requireSignedVersion` and
// refuses an update whose signature names another version, or none. So a release whose signatures do not carry the
// version would be offered to everybody and refused by everybody: the release workflow runs this before it publishes.
//
//   node scripts/check-update-signed-version.mjs latest.json
//
// This reads the trusted comment only. It does not verify the signature: the app does that with its public key.

import { readFileSync } from "node:fs";
import { isMain } from "./is-main.mjs";

/** The `version:` field of the trusted comment of a signature as it is stored in latest.json (base64 of the .sig file), or null. */
export function signedVersion(signatureBase64) {
  let text;
  try {
    text = Buffer.from(String(signatureBase64), "base64").toString("utf8");
  } catch {
    return null;
  }
  for (const line of text.split(/\r?\n/)) {
    const m = /^trusted comment: (.*)$/.exec(line);
    if (!m) continue;
    for (const field of m[1].split("\t")) if (field.startsWith("version:")) return field.slice("version:".length);
    return null;
  }
  return null;
}

const bare = (v) => String(v).trim().replace(/^v/, "");

/** Returns a list of problems; an empty list means every platform signature names the manifest's version. */
export function check(latest) {
  if (!latest || typeof latest !== "object" || typeof latest.version !== "string" || !latest.version) return ["latest.json has no version"];
  const platforms = latest.platforms && typeof latest.platforms === "object" ? Object.entries(latest.platforms) : [];
  if (platforms.length === 0) return ["latest.json lists no platform"];
  const problems = [];
  for (const [name, entry] of platforms) {
    const signed = entry && typeof entry === "object" ? signedVersion(entry.signature) : null;
    if (signed === null) problems.push(`${name}: the signature does not name a version`);
    else if (bare(signed) !== bare(latest.version)) problems.push(`${name}: the signature names version ${signed}, latest.json says ${latest.version}`);
  }
  return problems;
}

// The Windows build produces NSIS and MSI; universal macOS provides both native
// architectures and their installer-specific aliases. Linux is not in this matrix.
export const REQUIRED = {
  "windows-x86_64": /(?:-setup\.exe|\.msi)$/,
  "windows-x86_64-nsis": /-setup\.exe$/,
  "windows-x86_64-msi": /\.msi$/,
  ...Object.fromEntries(["aarch64", "x86_64", "universal"].flatMap((arch) =>
    ["", "-app"].map((suffix) => [`darwin-${arch}${suffix}`, /_universal\.app\.tar\.gz$/]))),
};

function missingPlatforms(latest) {
  return Object.keys(REQUIRED).filter((platform) => !latest?.platforms?.[platform])
    .map((platform) => `${platform} is missing from latest.json`);
}

export function problemsOf(latest, assets, version, repository) {
  const problems = [...check(latest), ...missingPlatforms(latest)];
  if (latest?.version !== version && latest?.version !== `v${version}`) {
    problems.push(`latest.json says version ${latest?.version}, the release is ${version}`);
  }
  for (const [platform, pattern] of Object.entries(REQUIRED)) {
    const entry = latest?.platforms?.[platform];
    if (!entry) continue;
    const asset = assets.find(({ id, name }) =>
      entry.url === `https://api.github.com/repos/${repository}/releases/assets/${id}` ||
      entry.url === `https://github.com/${repository}/releases/download/v${version}/${encodeURIComponent(name)}`);
    if (!asset || !pattern.test(asset.name)) {
      problems.push(`${platform} does not point to a matching asset of the release`);
    } else if (!assets.some(({ name }) => name === `${asset.name}.sig`)) {
      problems.push(`${asset.name} has no .sig asset next to it`);
    }
  }
  return [...new Set(problems)];
}

// isMain resolves links first, so a checkout reached through a symlink still runs the check instead of exiting 0.
if (isMain(import.meta.url)) {
  const path = process.argv[2];
  if (!path) {
    console.error("usage: check-update-signed-version.mjs latest.json");
    process.exit(2);
  }
  const latest = JSON.parse(readFileSync(path, "utf8"));
  const problems = [...check(latest), ...missingPlatforms(latest)];
  if (problems.length) {
    for (const p of problems) console.error(`::error::${p}`);
    console.error("Apps with requireSignedVersion would refuse this update. Not publishing.");
    process.exit(1);
  }
  console.log("Every required platform is listed and its updater signature names the release version.");
}
