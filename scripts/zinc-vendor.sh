#!/bin/bash
# Build and run `zinc-vendor` (gpui-rs/crates/zn-bench/src/bin/zinc_vendor.rs): the Rust replacement of
# core/scripts/fetch-zotero-vendor.ts and core/scripts/update-translators.ts. The workflows call this script, so they need no Bun for it.
#   bash scripts/zinc-vendor.sh fetch [--out <dir>] [--force]
#   bash scripts/zinc-vendor.sh update-translators [--data <dir>] [--from <folder | tarball URL>]
# It runs from the repository root, so a relative folder in an argument is relative to that root. The workflows' cache key is a hash of
# zinc_vendor.rs (its PINS table holds the pinned commits), so a new commit there also means a fresh fetch.
set -euo pipefail
cd "$(dirname "$0")/.."

# zn-bench links the whole GPUI tree, which needs these development libraries on Linux. A CI runner has none of them yet.
if [ "$(uname -s)" = Linux ] && [ -n "${CI:-}" ] && ! pkg-config --exists gtk+-3.0 webkit2gtk-4.1 2>/dev/null; then
  sudo apt-get update
  sudo apt-get install -y --no-install-recommends \
    pkg-config \
    libgtk-3-dev \
    libwebkit2gtk-4.1-dev \
    libxkbcommon-dev \
    libxkbcommon-x11-dev \
    libxcb-xkb-dev \
    libvulkan-dev \
    libasound2-dev \
    libfontconfig1-dev \
    libssl-dev
fi

exec cargo run --locked --manifest-path gpui-rs/Cargo.toml --target-dir "${CARGO_TARGET_DIR:-gpui-rs/target}" \
  -p zn-bench --bin zinc-vendor -- "$@"
