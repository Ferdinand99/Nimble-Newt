# Auto-update

Nimble Newt updates itself from GitHub Releases using the Tauri updater plugin.

## How it works

- On start and then every 6 hours, the app fetches
  `https://github.com/Ferdinand99/Nimble-Newt/releases/latest/download/latest.json`.
- If `latest.json` lists a newer version for the current platform, the app offers to download and install it. The release notes shown come from `notes` in `latest.json`.
- Automatic checks can be turned off in Settings. **Check for Updates…** in the menu always checks on demand.
- The update signature is **always** verified against the public key embedded in the app (`plugins.updater.pubkey`). An update with a missing or wrong signature is rejected.
- **The version is checked against the signature, not only against `latest.json` (NN-06).** `latest.json` itself is not signed, only the downloaded installer is. Without a further check, anyone who could serve a forged `latest.json` could pair a high `version` with the URL and signature of an *older* release: the old installer carries a valid signature, so it would install as a downgrade. The Tauri CLI therefore writes the release version into the *trusted comment* of every signature it makes (`timestamp:...<TAB>file:...<TAB>version:0.4.1`), and minisign's second signature covers that comment. The app sets `plugins.updater.requireSignedVersion` to `true`: before an installer is run, the updater plugin checks the signature and then requires the signed version to equal the version in `latest.json`; an update whose signature names another version, or none, is refused (shown as an invalid signature). On top of that the app only offers a version that is strictly newer than the running one by SemVer precedence (build metadata such as `+x` is ignored), and checks that again when the install starts (defence in depth: the pending update cannot change in between today).
- **What this covers and what it does not.** It stops a forged `latest.json` from installing another release than the one it announces, which includes every downgrade that works by pairing a newer version number with an older release's URL and signature. It does not stop someone who controls the response from *freezing* clients: serving an old, genuine `latest.json` (or none) withholds updates, and nothing here detects that. It does not help if the signing key is stolen (an attacker with the key can sign anything, including a wrong version), and it does not protect the first install. Releases since 0.4.0 carry the signed version; builds older than 0.4.1 do not enforce it, so they stay open to the version-pairing downgrade until they update. The plugin's own comparison (newer only) is unchanged, and `allowDowngrades` stays off.
- Unsaved tabs survive the restart after an update because the session is stored and restored on the next launch, with one exception: the unsaved edits of a file open in the large-file viewer are not part of the session (they refer to one exact version of the file). Before an update is downloaded, and again right before the restart, the app asks about those edits, with the same question as when the window is closed: **Save All**, **Don't Save** or **Cancel**. Cancel leaves the update on offer and installs nothing.

Only published (non-draft) releases are visible at `releases/latest`. Before it publishes, the release workflow runs `scripts/check-update-signed-version.mjs` on `latest.json`; a release whose signatures do not name the release version stays a draft, because every app with `requireSignedVersion` would refuse it. The release workflow keeps a release as a draft until `latest.json` and the signatures are attached, then publishes it.

### `latest.json`

Generated and uploaded by `tauri-action` (`uploadUpdaterJson: true`):

```json
{
  "version": "0.2.0",
  "notes": "Release body (changelog from release-please)",
  "pub_date": "2026-01-01T00:00:00Z",
  "platforms": {
    "windows-x86_64": { "signature": "<contents of .sig>", "url": "https://github.com/.../Nimble.Newt_0.2.0_x64-setup.exe" },
    "darwin-aarch64": { "signature": "...", "url": "https://github.com/.../Nimble.Newt_universal.app.tar.gz" },
    "darwin-x86_64":  { "signature": "...", "url": "https://github.com/.../Nimble.Newt_universal.app.tar.gz" }
  }
}
```

### Release notes and the lockfile

- `tauri-action` leaves `notes` empty when it uploads to an existing release, so the `publish` job downloads `latest.json`, fills `notes` from the release body (the release-please changelog) with `scripts/update-notes.mjs`, and re-uploads it before the draft is published. That is what the in-app update dialog shows.
- release-please cannot edit `Cargo.lock`. The `lockfile` job runs `cargo update --workspace` on the release PR branch and pushes a `chore: refresh Cargo.lock for the release` commit when the versions changed. Commits pushed with the default `GITHUB_TOKEN` do not trigger CI, so if you require status checks on the release PR, close and reopen it (or push an empty change) to run them.

## One-time owner setup

Do this **before merging the first release PR**.

1. Generate a key pair (choose a password when asked):

   ```sh
   npm run tauri signer generate -- -w ~/.tauri/nimble-newt.key
   ```

   This writes `~/.tauri/nimble-newt.key` (private) and `~/.tauri/nimble-newt.key.pub` (public).

2. Put the **public** key into `src-tauri/tauri.conf.json`, replacing the placeholder
   `REPLACE_WITH_PUBLIC_KEY_SEE_docs/updates.md` in `plugins.updater.pubkey`. Use the full content of `nimble-newt.key.pub` (a single base64 line). Commit this.

3. Add two GitHub repository secrets (Settings → Secrets and variables → Actions):
   - `TAURI_SIGNING_PRIVATE_KEY`: the full content of `~/.tauri/nimble-newt.key`
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`: the password from step 1 (empty if none)

4. Back up the private key and password somewhere safe (password manager).

**Never commit the private key.**

### Losing or rotating the key

Installed apps only accept updates signed with the key matching the public key they were built with. If the private key is lost or replaced, existing installs can **never** update automatically: users must download and install a new version manually, which carries the new public key. Rotate only if the key is compromised, and announce the manual re-install.

## CI without secrets

The normal CI workflow (`ci.yml`) builds installers on all platforms with
`--config '{"bundle":{"createUpdaterArtifacts":false}}'`, so it stays green without a signing key. Those builds are for testing only and cannot be used for updates.

## Release workflow without secrets

`release-please.yml` creates a draft release, then a `preflight` job fails with a clear message if `TAURI_SIGNING_PRIVATE_KEY` is empty or `plugins.updater.pubkey` still starts with `REPLACE_WITH`. Nothing is built or published, and the release stays a draft. A final `publish` job only publishes the draft when it has `latest.json` and at least one `.sig` asset.

### Recovering from a failed release

The tag and draft release already exist, and the merged release PR is labelled `autorelease: tagged`. After fixing the problem on `main`:

1. Delete the draft release and the tag: `gh release delete vX.Y.Z --cleanup-tag` (find the draft in the Releases page if `gh` cannot see it).
2. On the merged release PR, replace the label `autorelease: tagged` with `autorelease: pending`.
3. Re-run the latest `Release` workflow run on `main` (or push any commit to `main`). release-please recreates the draft and the build runs again.

If only a build job failed (for example a flaky runner) and the preflight passed, use "Re-run failed jobs" on the workflow run instead.

If **Attach Windows repair pair** fails, use **Re-run failed jobs** within seven days to reuse the signed pair from that run. The job only fills missing assets in the expected draft. An incomplete upload entry, a missing digest, or a different digest stops the job. Before any manual recovery, verify the release is still a draft and compare both repair assets with the retained pair. If the draft contains a mismatched or incomplete repair entry, review that exact entry for separately approved removal before retrying. If the artifact has expired, follow the draft recovery procedure above to start a fresh build. Keep the release in draft until all checks pass.

## Testing an update locally

1. Generate a throwaway key pair as above and put its public key in `tauri.conf.json` (do not commit).
2. Set `TAURI_SIGNING_PRIVATE_KEY` (key content) and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, then build the old version (e.g. `0.1.0`) with `npm run tauri build` and install it.
3. Bump `version` in `tauri.conf.json` to `0.1.1`, build again. Note the updater bundle (`.exe`/`.msi` on Windows, `.app.tar.gz` on macOS) and its `.sig` file in `target/release/bundle/`.
4. Create a `latest.json` next to the new bundle, with `version`, `notes`, and for your platform the `url` (e.g. `http://localhost:8080/<file>`) and `signature` (the content of the `.sig` file).
5. Serve it: `npx http-server -p 8080 <dir>` (or `python3 -m http.server 8080`).
6. Temporarily change `plugins.updater.endpoints` in the **old** build's config to `http://localhost:8080/latest.json` (plain HTTP is only allowed with `"dangerousInsecureTransportProtocol": true` under `plugins.updater`), rebuild the old version, install it and use **Check for Updates…**.

## Troubleshooting

Automatic checks only show an error for an invalid signature; other problems are logged and the app tries again later. **Check for Updates…** always reports the outcome.

| In-app message | Cause | Fix |
|---|---|---|
| “Couldn't reach the update server. Check your internet connection.” | No internet, proxy/firewall, or GitHub unreachable | Check connection and retry; the app keeps working normally |
| “The update's signature is invalid, so it was not installed.” | The release was signed with a different key than the one embedded in the app, or the file was altered/corrupted, or the signature names another version than `latest.json` announces (or none) | Verify `pubkey` in `tauri.conf.json` matches the signing key; if the key changed, users must reinstall manually. If the version does not match, the release or `latest.json` is wrong: check that the signatures in `latest.json` belong to the release (`scripts/check-update-signed-version.mjs latest.json`) |
| “Updates aren't set up in this build.” | `plugins.updater.pubkey` is still the `REPLACE_WITH…` placeholder in this build | Follow the owner setup above and rebuild |
| “The update information was unreadable.” | `latest.json` missing, not valid JSON, or has no entry for this platform (also happens while no non-draft release exists) | Check that the latest published release has `latest.json` with the right `platforms` keys |
| “You're up to date (version X).” | Nothing newer is published | None |

## The Hedgerow catalog

The Hedgerow desktop launcher lists Nimble Newt from a signed catalog at <https://hedgerow.tools/catalog/v1/catalog.json>. The catalog is built from this app's `latest.json`, so it follows each release without a change here. The app keeps its own updates and does not depend on the launcher.

After a release is published, the last job of the Release workflow (`notify-hub`) starts the Pages workflow of the hub repository (`gh workflow run pages.yml --repo Ferdinand99/Ferdinand99.github.io --ref main`), so the catalog is rebuilt at once. It needs a secret `HUB_DISPATCH_TOKEN`: a fine-grained personal access token for the Ferdinand99 account, with repository access to `Ferdinand99/Ferdinand99.github.io` only, and exactly one repository permission, **Actions: Read and write** (GitHub adds Metadata: read). Nothing else, and in particular not Contents.

A run that signs and publishes can only come from `main`: the signing key is in an environment that only `main` may use. A holder of the token can start the workflow on any existing branch of the hub (it then builds without signing and publishes nothing), cancel or disable runs, or re-run an older run of `main`. Re-running an older run republishes what `main` held at that time (the site and the catalog source), signed again, which is a rollback to something that was once on `main`. They cannot add anything that was never on `main`, change a file, push, create a release, read a secret or change a setting. The worst case is a rollback to an older published state, or publishing stopped until the token is revoked.

Without the secret the job does nothing, and the catalog picks the release up with its daily run. A failure of the job never affects the release. When the token expires, replace the secret.

### Hedgerow Windows repair payload

The x64 Windows release job reads the exact built NSIS installer to produce a separate
`hedgerow-repair-windows-x64-v1.hrp` file and updater-key signature. It reads only the
versioned app files enumerated in `scripts/windows-repair.mjs`. The installer is never executed
to make this payload. The Windows binaries must have x64 PE headers and the release tag, installer
name and app configuration must agree. The assembly step has no signing credentials. Publication
requires both payload and signature in the draft alongside the existing update assets.

The binary container starts with `HRPW1\n`, a little-endian 32-bit JSON header length, a UTF-8
header containing the app ID, exact release version and ordered file names, sizes and SHA-256
digests, then those files' bytes in that order. The signature binds the complete container.
Existing releases without both files do not offer this repair. Normal Tauri updates still use
their original installers and manifest. Do not rebuild this payload from a different build of
the same version.

On a disposable Windows build, validate the actual installer without credentials or a publish step:
`node scripts/windows-repair.mjs --check-installer vX.Y.Z path/to/app_x64-setup.exe target/release`.
The check streams only named files from NSIS and compares their bytes with the exact app build
outputs and applicable notices. Pass a final, previously unused output path (for example
`fixture.hrp`) to preserve the unsigned package for the Hedgerow reader interoperability check.
This mode does not sign anything. The ordinary package CI invokes this check without signing.
Use `npm test -- scripts/windows-repair.test.mjs` for the synthetic verification fixtures.
The release gate verifies the actual draft repair bytes and trusted filename against the app's
configured public key, and separately requires the ordinary updater assets and their signatures.
