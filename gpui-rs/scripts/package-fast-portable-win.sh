#!/usr/bin/env bash
# Quick Windows x64 test build: the `dev` profile compiled with Forge, which replaces LLVM and shares compiled
# crates (gpui-rs/scripts/ci-forge-store.sh). Runs in Git Bash on Windows. Not optimised: never time or release it.
# Output: the app folder gpui-rs/dist/fast-portable-win, with the icons, fonts, CSL styles and icon.ico it needs.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GPUI_RS_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$GPUI_RS_ROOT/.." && pwd)"
TARGET_DIR="${ZN_TARGET_DIR:-$GPUI_RS_ROOT/target}"

VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$GPUI_RS_ROOT/Cargo.toml" | head -n 1)"
SHORT_SHA="$(git -C "$REPO_ROOT" rev-parse --short=8 HEAD 2>/dev/null || echo "local")"
BUILD_STAMP="${VERSION}+${SHORT_SHA}-$(date -u +%Y%m%d)-fast-portable"

echo "[fast-portable] Building for Windows x64 | $BUILD_STAMP"
cd "$REPO_ROOT"
forge build --manifest-path gpui-rs/Cargo.toml --locked --target-dir "$TARGET_DIR" \
  -p zn-gpui-app --bin zinc-gpui -p zn-cli --bin zinc

APP_DIR="$GPUI_RS_ROOT/dist/fast-portable-win"
VENDOR_DIR="$APP_DIR/vendor"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/bin" "$VENDOR_DIR/icons" "$VENDOR_DIR/fonts"
cp "$TARGET_DIR/debug/zinc-gpui.exe" "$APP_DIR/"
cp "$TARGET_DIR/debug/zinc.exe" "$APP_DIR/bin/"
printf '%s' "$BUILD_STAMP" > "$APP_DIR/version.txt"

# Stage Lucide SVG icons
cp "$GPUI_RS_ROOT/assets/icons/"*.svg "$VENDOR_DIR/icons/"

# Stage required TTF fonts
REQUIRED_FONTS=(
  "Inter-Variable.ttf"
  "SourceSerif4-Variable.ttf"
  "SourceSerif4-Italic-Variable.ttf"
  "Manrope-Variable.ttf"
  "IBMPlexSans-Variable.ttf"
  "SourceSans3-Variable.ttf"
  "Literata-Variable.ttf"
  "Literata-Italic-Variable.ttf"
  "Inter-Bold.ttf"
  "Inter-Italic.ttf"
  "Inter-BoldItalic.ttf"
  "Manrope-Regular.ttf"
  "Manrope-Bold.ttf"
  "IBMPlexSans-Bold.ttf"
  "IBMPlexSans-Italic.ttf"
  "SourceSans3-Regular.ttf"
  "SourceSans3-Bold.ttf"
  "SourceSans3-Italic.ttf"
  "SourceSerif4-Bold.ttf"
  "SourceSerif4-Italic.ttf"
  "Literata-Bold.ttf"
  "Literata-Italic.ttf"
  "NotoSansArabic-Regular.ttf"
  "NotoSansArabic-Bold.ttf"
  "NotoSansHebrew-Regular.ttf"
  "NotoSansHebrew-Bold.ttf"
)
for font in "${REQUIRED_FONTS[@]}"; do
  if [ ! -f "$GPUI_RS_ROOT/assets/fonts/$font" ]; then
    echo "error: missing required font $GPUI_RS_ROOT/assets/fonts/$font" >&2
    exit 1
  fi
  cp "$GPUI_RS_ROOT/assets/fonts/$font" "$VENDOR_DIR/fonts/$font"
done

# Stage CSL styles if present
if [ -d "$REPO_ROOT/data/styles" ] && compgen -G "$REPO_ROOT/data/styles/*.csl" > /dev/null; then
  mkdir -p "$VENDOR_DIR/styles"
  cp "$REPO_ROOT/data/styles/"*.csl "$VENDOR_DIR/styles/"
fi

# Stage Windows application icon
cp "$GPUI_RS_ROOT/assets/icon.ico" "$VENDOR_DIR/icon.ico"

# Verify zero AGPL translators or citeproc-js in default bundle
test ! -d "$VENDOR_DIR/translators"
test ! -f "$VENDOR_DIR/citeproc_commonjs.js"

echo "[fast-portable] Built $APP_DIR ($(du -sh "$APP_DIR" | awk '{print $1}'))"
