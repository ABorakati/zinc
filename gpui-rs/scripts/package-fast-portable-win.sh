#!/usr/bin/env bash
# Fast on-demand Windows x64 portable ZIP builder via `cargo-xwin` on Linux.
#
# Cross-compiles Zinc (`zinc_app.dll`, and the starter that becomes `zinc-gpui.exe`) for
# `x86_64-pc-windows-msvc` using `--profile fast-portable`
# (`lto = "off"`, `codegen-units = 16`, `--no-default-features`: skips ThinLTO, V8 archive link,
# Velopack updater, and C# Word add-in) and stages a standalone `Zinc-win-Portable.zip` with all
# bundled icons, fonts, CSL styles, and `icon.ico` for rapid UI testing.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GPUI_RS_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$GPUI_RS_ROOT/.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$GPUI_RS_ROOT/target}"
TARGET_TRIPLE="x86_64-pc-windows-msvc"
PROFILE="fast-portable"

VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$GPUI_RS_ROOT/Cargo.toml" | head -n 1)"
SHORT_SHA="$(git -C "$REPO_ROOT" rev-parse --short=8 HEAD 2>/dev/null || echo "local")"
BUILD_DATE="$(date -u +%Y%m%d)"
BUILD_STAMP="${VERSION}+${SHORT_SHA}-${BUILD_DATE}-fast-portable"

export ZN_RELEASE="$VERSION"
export ZN_BUILD_STAMP="$BUILD_STAMP"

echo "[fast-portable] Cross-compiling zinc-gpui.exe and zinc.exe ($TARGET_TRIPLE, profile=$PROFILE) | $BUILD_STAMP"
cargo xwin build \
  --manifest-path "$GPUI_RS_ROOT/Cargo.toml" \
  --locked \
  --target "$TARGET_TRIPLE" \
  --profile "$PROFILE" \
  --no-default-features \
  -p zn-gpui-dll \
  -p zn-starter \
  -p zn-cli \
  --target-dir "$TARGET_DIR"

APP_DLL_SRC="$TARGET_DIR/$TARGET_TRIPLE/$PROFILE/zinc_app.dll"
STARTER_SRC="$TARGET_DIR/$TARGET_TRIPLE/$PROFILE/zinc-starter.exe"
for built in "$APP_DLL_SRC" "$STARTER_SRC"; do
  if [ ! -f "$built" ]; then
    echo "error: expected built file not found at $built" >&2
    exit 1
  fi
done
CLI_SRC="$TARGET_DIR/$TARGET_TRIPLE/$PROFILE/zinc.exe"
if [ ! -f "$CLI_SRC" ]; then
  echo "error: expected built CLI binary not found at $CLI_SRC" >&2
  exit 1
fi

STAGE_ROOT="$GPUI_RS_ROOT/dist/fast-portable-stage"
APP_DIR="$STAGE_ROOT/Zinc-win-Portable"
VENDOR_DIR="$APP_DIR/vendor"
OUT_DIR="$GPUI_RS_ROOT/dist/fast-portable"

rm -rf "$STAGE_ROOT" "$OUT_DIR"
mkdir -p "$APP_DIR/bin" "$VENDOR_DIR/icons" "$VENDOR_DIR/fonts" "$OUT_DIR"

cp "$STARTER_SRC" "$APP_DIR/zinc-gpui.exe"
cp "$APP_DLL_SRC" "$APP_DIR/zinc_app.dll"
cp "$CLI_SRC" "$APP_DIR/bin/zinc.exe"
printf '%s' "$BUILD_STAMP" > "$APP_DIR/version.txt"

# Prune final linked executable outputs before CI target-dir caching so only .rlib/.rmeta/build/.fingerprint
# artifacts (including [patch.crates-io] gpui, hayro, vello, and core/native crates) are persisted.
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  rm -f "$APP_DLL_SRC" "$STARTER_SRC" "$TARGET_DIR/$TARGET_TRIPLE/$PROFILE/"zinc_app.* "$TARGET_DIR/$TARGET_TRIPLE/$PROFILE/deps/"zinc_app.* \
    "$TARGET_DIR/$TARGET_TRIPLE/$PROFILE/zinc_starter.pdb" "$TARGET_DIR/$TARGET_TRIPLE/$PROFILE/deps/zinc_starter-"* \
    "$CLI_SRC" "$TARGET_DIR/$TARGET_TRIPLE/$PROFILE/zinc.pdb" "$TARGET_DIR/$TARGET_TRIPLE/$PROFILE/deps/zinc-"*
fi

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

ZIP_OUT="$OUT_DIR/Zinc-win-Portable.zip"
(
  cd "$APP_DIR"
  zip -qr "$ZIP_OUT" .
)
sha256sum "$ZIP_OUT" | awk '{print $1 "  Zinc-win-Portable.zip"}' > "$ZIP_OUT.sha256"
printf '%s\n' "$BUILD_STAMP" > "$ZIP_OUT.version"

echo "[fast-portable] Built $ZIP_OUT ($(du -h "$ZIP_OUT" | awk '{print $1}'))"
