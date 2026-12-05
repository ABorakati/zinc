#!/bin/bash
# Build and run `zinc-vendor` (gpui-rs/crates/zn-vendor/src/main.rs): the Rust replacement of
# core/scripts/fetch-zotero-vendor.ts and core/scripts/update-translators.ts. The workflows call this script, so they need no Bun for it.
#   bash scripts/zinc-vendor.sh fetch [--out <dir>] [--force]
#   bash scripts/zinc-vendor.sh update-translators [--data <dir>] [--from <folder | tarball URL>]
# It runs from the repository root, so a relative folder in an argument is relative to that root. The workflows' cache key is a hash of
# that source file (its PINS table holds the pinned commits), so a new commit there also means a fresh fetch.
# zn-vendor is a small crate of its own (no GPUI), so a cold CI runner builds it in seconds.
set -euo pipefail
cd "$(dirname "$0")/.."

exec cargo run --locked --manifest-path gpui-rs/Cargo.toml --target-dir "${CARGO_TARGET_DIR:-gpui-rs/target}" \
  -p zn-vendor --bin zinc-vendor -- "$@"
