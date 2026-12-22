#!/usr/bin/env bash
# Build a Linux portable .tar.gz quickly, to try the app: `--profile fast-portable` (no LTO) with
# all default features. Releases are built by package-velopack-unix.sh.
#
# Output: gpui-rs/dist/fast-portable/Zinc-linux-x64-Portable.tar.gz (+ .sha256, .version)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GPUI_RS_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_DIR="$GPUI_RS_ROOT/dist/fast-portable"
TAR_OUT="$OUT_DIR/Zinc-linux-x64-Portable.tar.gz"

VERSION="$(awk -F'"' '/^version[[:space:]]*=/{print $2; exit}' "$GPUI_RS_ROOT/Cargo.toml")"
BUILD_STAMP="${VERSION}+$(git -C "$GPUI_RS_ROOT" rev-parse --short=8 HEAD)-$(date -u +%Y%m%d)-fast-portable"
echo "[fast-portable] Building for Linux x64 | $BUILD_STAMP"

bash "$SCRIPT_DIR/bundle-standalone.sh" --fast

printf '%s\n' "$BUILD_STAMP" > "$GPUI_RS_ROOT/dist/zinc/version.txt"
mkdir -p "$OUT_DIR"
rm -f "$TAR_OUT"*
tar -C "$GPUI_RS_ROOT/dist" -czf "$TAR_OUT" zinc
(cd "$OUT_DIR" && sha256sum "$(basename "$TAR_OUT")" > "$TAR_OUT.sha256")
printf '%s\n' "$BUILD_STAMP" > "$TAR_OUT.version"

echo "[fast-portable] Built $TAR_OUT ($(du -h "$TAR_OUT" | awk '{print $1}'))"
