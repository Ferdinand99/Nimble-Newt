#!/usr/bin/env bash
# Proves that the gix feature check (scripts/check-gix-features.mjs, run on `cargo tree -p nimble-newt -p nimble-core
# --target all -e features`) sees a feature that is switched on from the app crate, which `-p nimble-core` alone does
# not: with Cargo's resolver, the features of a package are worked out for the whole build of the app.
#
# It works on a copy of the workspace in a temporary folder: src-tauri gets a dependency on `gix` with the feature
# `attributes` (which brings code that runs filter programs), and the check must fail for the app and still pass for the
# core crate alone. Needs cargo, node and network access (the new crates are looked up). Run from anywhere.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/w"
cp "$root/Cargo.toml" "$root/Cargo.lock" "$tmp/w/"
cp -r "$root/crates" "$tmp/w/crates"
mkdir -p "$tmp/w/src-tauri"
cp "$root/src-tauri/Cargo.toml" "$root/src-tauri/build.rs" "$tmp/w/src-tauri/"
mkdir -p "$tmp/w/src-tauri/src" && cp -r "$root/src-tauri/src/." "$tmp/w/src-tauri/src/"
cp "$root/src-tauri/tauri.conf.json" "$tmp/w/src-tauri/" 2>/dev/null || true
rm -rf "$tmp/w/crates/core/target"

# A dependency of the app crate that turns on a gix feature the Git reader was not reviewed with.
printf '\n[dependencies.gix-probe]\npackage = "gix"\nversion = "0.91"\ndefault-features = false\nfeatures = ["attributes"]\n' >> "$tmp/w/src-tauri/Cargo.toml"

check() { (cd "$tmp/w" && cargo tree "$@" -e features --prefix none --format '{p}' | node "$root/scripts/check-gix-features.mjs"); }

if out="$(check -p nimble-newt -p nimble-core --target all 2>&1)"; then
  echo "FAIL: a gix feature switched on from src-tauri was not noticed" >&2
  exit 1
fi
# It must fail for the right reason: the feature that was switched on, not a tree that could not be worked out.
if ! grep -q 'gix has the feature "attributes" switched on' <<<"$out"; then
  echo "FAIL: the check failed, but not because of the feature that was switched on:" >&2
  echo "$out" >&2
  exit 1
fi
if ! check -p nimble-core >/dev/null 2>&1; then
  echo "FAIL: the core crate alone should not show the feature (the probe is in src-tauri)" >&2
  exit 1
fi
echo "ok: the check sees a gix feature that is switched on from src-tauri"
