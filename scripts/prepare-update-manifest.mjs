// Prepare the updater manifest on the exact draft, or verify the final uploaded
// manifest again before publishing. Run only in the release workflow.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream, readFileSync } from "node:fs";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { problemsOf } from "./check-update-signed-version.mjs";
import { withNotes } from "./update-notes.mjs";

const { GITHUB_REPOSITORY: repo, RELEASE_ID: id, TAG: tag } = process.env;
const [mode, repairDirectory] = process.argv.slice(2);
const finalName = "latest.json";
const stagingName = "latest.json.new";
const api = `repos/${repo}/releases`;
const gh = (...args) => execFileSync("gh", ["api", ...args], { maxBuffer: 4 * 1024 * 1024 });
const digestOf = (bytes) => `sha256:${createHash("sha256").update(bytes).digest("hex")}`;

function readDraft() {
  return draftSnapshot(JSON.parse(gh(`${api}/${id}`)));
}

function draftSnapshot(release) {
  if (String(release.id) !== id || release.tag_name !== tag || release.draft !== true) {
    throw new Error("The selected release is no longer the expected draft");
  }
  return {
    body: release.body ?? "",
    assets: release.assets.map(({ id, name, state, size, digest }) => ({ id, name, state, size, digest }))
      .sort((a, b) => a.id - b.id),
  };
}

function assetOf({ assets }, name) {
  const matches = assets.filter((asset) => asset.name === name);
  if (matches.length > 1) throw new Error(`Ambiguous draft asset: ${name}`);
  return matches[0];
}

function readManifest(asset) {
  if (!asset || asset.state !== "uploaded" || !(asset.size > 0) ||
      !Number.isSafeInteger(asset.id) || asset.id < 1) {
    throw new Error("The update manifest asset is missing, empty or unfinished");
  }
  const bytes = gh(`${api}/assets/${asset.id}`, "-H", "Accept: application/octet-stream");
  if (bytes.length !== asset.size || digestOf(bytes) !== asset.digest) {
    throw new Error("Downloaded manifest does not match its release asset metadata");
  }
  return JSON.parse(bytes);
}

function validate(draft, manifest) {
  const uploaded = draft.assets.filter((asset) => asset.state === "uploaded" && asset.size > 0);
  const problems = problemsOf(manifest, uploaded, tag.slice(1), repo);
  if (typeof manifest?.notes !== "string" || !manifest.notes.trim()) {
    problems.push("The update manifest has no release notes");
  }
  if (problems.length) throw new Error(problems.join("\n"));
}

function checkUnchanged(expected) {
  if (!isDeepStrictEqual(readDraft(), expected)) {
    throw new Error("The draft changed while checking the update manifest");
  }
}

// The workflow passes the same private directory to the minisign verifier
// and this final gate. Bind those exact bytes to assets still on the draft.
async function verifyRepairAssets(draft, directory) {
  const verified = draftSnapshot(JSON.parse(readFileSync(join(directory, "release.json"), "utf8")));
  const repair = "hedgerow-repair-windows-x64-v1.hrp";
  for (const name of [repair, `${repair}.sig`]) {
    const asset = assetOf(verified, name);
    if (!asset || !Number.isSafeInteger(asset.id) || asset.id < 1 ||
        verified.assets.filter(({ id }) => id === asset.id).length !== 1 ||
        asset.state !== "uploaded" || !Number.isSafeInteger(asset.size) || asset.size < 1 ||
        !isDeepStrictEqual(asset, assetOf(draft, name))) {
      throw new Error(`Verified repair asset is missing or changed: ${name}`);
    }
    const hash = createHash("sha256");
    let size = 0;
    for await (const chunk of createReadStream(join(directory, name))) {
      hash.update(chunk);
      size += chunk.length;
    }
    if (size !== asset.size || `sha256:${hash.digest("hex")}` !== asset.digest) {
      throw new Error(`Verified repair bytes do not match the draft asset: ${name}`);
    }
  }
  if (!isDeepStrictEqual(draft, verified)) {
    throw new Error("The draft manifest, release notes or assets changed after repair verification");
  }
}

async function uploadManifest(manifest) {
  const token = process.env.GH_TOKEN;
  if (!token) throw new Error("Missing authentication for the staged manifest upload");
  let response;
  try {
    response = await fetch(`https://uploads.github.com/${api}/${id}/assets?name=${stagingName}`, {
      method: "POST",
      headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
      body: JSON.stringify(manifest) + "\n",
      redirect: "error",
      signal: globalThis.AbortSignal.timeout(30_000),
    });
  } catch {
    throw new Error("Could not upload the staged manifest");
  }
  // The draft read-back is authoritative. Never include the POST response body in errors.
  await response.body?.cancel().catch(() => {});
  if (!response.ok) throw new Error(`Staged manifest upload failed (HTTP ${response.status})`);
}

async function prepare() {
  let draft = readDraft();
  const old = assetOf(draft, finalName);
  let staged = assetOf(draft, stagingName);
  const existing = readManifest(old ?? staged);
  const expected = withNotes(existing, draft.body);
  validate(draft, expected);

  if (!staged && isDeepStrictEqual(existing, expected)) return;
  if (!staged) {
    checkUnchanged(draft);
    await uploadManifest(expected);
    draft = readDraft();
    if (!isDeepStrictEqual(assetOf(draft, finalName), old)) {
      throw new Error("The current update manifest changed during staging");
    }
    staged = assetOf(draft, stagingName);
  }

  const candidate = readManifest(staged);
  validate(draft, candidate);
  if (!isDeepStrictEqual(candidate, expected) || !isDeepStrictEqual(candidate, withNotes(candidate, draft.body))) {
    throw new Error("The staged manifest differs from the expected update manifest");
  }

  // GitHub has no conditional asset mutation tied to draft status. Check the
  // exact draft and its assets before each write. Do not publish it concurrently.
  checkUnchanged(draft);
  if (old) {
    gh("-X", "DELETE", `${api}/assets/${old.id}`);
    checkUnchanged({ ...draft, assets: draft.assets.filter((asset) => asset.id !== old.id) });
  }
  gh("-X", "PATCH", `${api}/assets/${staged.id}`, "-f", `name=${finalName}`);
}

try {
  if (!/^[^/]+\/[^/]+$/.test(repo ?? "") || !/^[1-9]\d*$/.test(id ?? "") ||
      !/^v\d+\.\d+\.\d+(?:[-+][\w.+-]+)?$/.test(tag ?? "") || !["--prepare", "--verify"].includes(mode) ||
      (mode === "--verify" && !repairDirectory)) {
    throw new Error("Expected the release repository, numeric ID, version tag and a manifest operation");
  }
  if (mode === "--prepare") await prepare();
  const draft = readDraft();
  const final = readManifest(assetOf(draft, finalName));
  validate(draft, final);
  if (!isDeepStrictEqual(final, withNotes(final, draft.body))) {
    throw new Error("The uploaded update manifest does not carry the current release notes");
  }
  if (mode === "--verify") await verifyRepairAssets(draft, repairDirectory);
  checkUnchanged(draft);
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
