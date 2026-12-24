#!/usr/bin/env bash
# Stage a 100% self-contained, Bun-free and Node-free Zinc GPUI standalone distribution
# on macOS and Linux into gpui-rs/dist/zinc/.

set -euo pipefail

RELEASE=0
FAST=0
OFFLINE=0
SKIP_BUILD=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --release)
      RELEASE=1
      ;;
    --debug)
      RELEASE=0
      ;;
    --fast)
      # The app with the quicker `fast-portable` profile, the small connector host as released.
      RELEASE=1
      FAST=1
      ;;
    --offline)
      OFFLINE=1
      ;;
    --skip-build)
      SKIP_BUILD=1
      ;;
    -h|--help)
      echo "Usage: $0 [--release|--fast|--debug] [--offline] [--skip-build]"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
  shift
done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GPUI_RS_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$GPUI_RS_ROOT/.." && pwd)"
MANIFEST_PATH="$GPUI_RS_ROOT/Cargo.toml"
TARGET_DIR="$GPUI_RS_ROOT/target"
HOST_MANIFEST_PATH="$REPO_ROOT/core/native/Cargo.toml"
HOST_TARGET_DIR="$REPO_ROOT/core/native/target"

if [ "$RELEASE" -eq 1 ]; then
  PROFILE_DIR="release"
else
  PROFILE_DIR="debug"
fi

HOST_PROFILE_DIR="$PROFILE_DIR"
if [ "$FAST" -eq 1 ]; then
  PROFILE_DIR="fast-portable"
fi

BUNDLE_DIR="$GPUI_RS_ROOT/dist/zinc"
VENDOR_DIR="$BUNDLE_DIR/vendor"

echo "[bundle-standalone] Profile: $PROFILE_DIR"

# 1. Build zinc-gpui and zinc-host binaries
if [ "$SKIP_BUILD" -eq 0 ]; then
  CARGO_ARGS=(
    build
    -p zn-gpui-app
    --bin zinc-gpui
    --manifest-path "$MANIFEST_PATH"
    --target-dir "$TARGET_DIR"
  )
  HOST_CARGO_ARGS=(
    build
    -p zn-connector-host
    --bin zinc-host
    --manifest-path "$HOST_MANIFEST_PATH"
    --target-dir "$HOST_TARGET_DIR"
  )
  if [ "$RELEASE" -eq 1 ]; then
    CARGO_ARGS+=(--profile "$PROFILE_DIR")
    HOST_CARGO_ARGS+=(--release)
  fi
  if [ "$OFFLINE" -eq 1 ]; then
    CARGO_ARGS+=(--offline)
    HOST_CARGO_ARGS+=(--offline)
  fi

  echo "[bundle-standalone] Running: cargo ${CARGO_ARGS[*]}"
  cargo "${CARGO_ARGS[@]}"

  echo "[bundle-standalone] Running: cargo ${HOST_CARGO_ARGS[*]}"
  cargo "${HOST_CARGO_ARGS[@]}"
fi

BINARY_SRC="$TARGET_DIR/$PROFILE_DIR/zinc-gpui"
if [ ! -f "$BINARY_SRC" ]; then
  echo "Error: expected built binary not found at: $BINARY_SRC" >&2
  exit 1
fi

HOST_BINARY_SRC="$HOST_TARGET_DIR/$HOST_PROFILE_DIR/zinc-host"
if [ ! -f "$HOST_BINARY_SRC" ]; then
  echo "Error: expected built connector host binary not found at: $HOST_BINARY_SRC" >&2
  exit 1
fi

# 2. Prepare clean bundle directory
rm -rf "$BUNDLE_DIR"
mkdir -p "$VENDOR_DIR/icons" "$VENDOR_DIR/fonts"

# 3. Copy standalone executables; on Linux fetch the ONNX Runtime loaded on first AI use,
#    and on macOS copy any linked ONNX Runtime dylib from the build directory.
cp "$BINARY_SRC" "$BUNDLE_DIR/zinc-gpui"
chmod +x "$BUNDLE_DIR/zinc-gpui"
if [ "$(uname -s)" = "Linux" ]; then
  bash "$SCRIPT_DIR/fetch-onnxruntime.sh" "$BUNDLE_DIR"
else
  for rt_lib in "$TARGET_DIR/$PROFILE_DIR"/libonnxruntime*.dylib*; do
    if [ -f "$rt_lib" ]; then
      cp -L "$rt_lib" "$BUNDLE_DIR/"
      echo "[bundle-standalone] Staged runtime library $(basename "$rt_lib")"
    fi
  done
fi
cp "$HOST_BINARY_SRC" "$BUNDLE_DIR/zinc-host"
chmod +x "$BUNDLE_DIR/zinc-host"
if [ ! -f "$BUNDLE_DIR/zinc-host" ]; then
  echo "Error: staged connector host binary not found at: $BUNDLE_DIR/zinc-host" >&2
  exit 1
fi

# 4. Copy Lucide SVG icons once at package time (no node_modules in dist)
ICONS_SRC=""
for candidate in \
  "${ZN_ICONS_DIR:-}" \
  "$GPUI_RS_ROOT/assets/icons" \
  "$REPO_ROOT/website/node_modules/lucide-static/icons"; do
  if [ -n "$candidate" ] && [ -d "$candidate" ]; then
    ICONS_SRC="$candidate"
    break
  fi
done

if [ -z "$ICONS_SRC" ]; then
  echo "Error: could not find Lucide icons directory (set ZN_ICONS_DIR or check gpui-rs/assets/icons)." >&2
  exit 1
fi

ICON_COUNT=0
for svg in "$ICONS_SRC"/*.svg; do
  [ -f "$svg" ] || continue
  cp "$svg" "$VENDOR_DIR/icons/"
  ICON_COUNT=$((ICON_COUNT + 1))
done
echo "[bundle-standalone] Staged $ICON_COUNT icons from $ICONS_SRC"

# 5. Copy the Google Fonts TTFs (variable fonts, plus static Bold/Italic and Arabic/Hebrew faces)
FONTS_SRC=""
for candidate in \
  "${ZN_FONTS_DIR:-}" \
  "$GPUI_RS_ROOT/assets/fonts"; do
  if [ -n "$candidate" ] && [ -d "$candidate" ]; then
    FONTS_SRC="$candidate"
    break
  fi
done

if [ -z "$FONTS_SRC" ]; then
  echo "Error: could not find bundled fonts directory (set ZN_FONTS_DIR or check gpui-rs/assets/fonts)." >&2
  exit 1
fi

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
FONT_COUNT=0
for font_name in "${REQUIRED_FONTS[@]}"; do
  src_path="$FONTS_SRC/$font_name"
  if [ ! -f "$src_path" ]; then
    echo "Error: missing required font file: $src_path" >&2
    exit 1
  fi
  cp "$src_path" "$VENDOR_DIR/fonts/$font_name"
  FONT_COUNT=$((FONT_COUNT + 1))
done
echo "[bundle-standalone] Staged $FONT_COUNT TTF fonts from $FONTS_SRC"

# 6. Optionally copy citeproc_commonjs.js (citeproc-rs is the built-in default engine;
#    citeproc-js is only bundled when explicitly opted in via ZN_CITEPROC_JS or ZN_BUNDLE_CITEPROC_JS=1).
CITEPROC_SRC=""
if [ -n "${ZN_CITEPROC_JS:-}" ] && [ -f "${ZN_CITEPROC_JS}" ]; then
  CITEPROC_SRC="${ZN_CITEPROC_JS}"
elif [ "${ZN_BUNDLE_CITEPROC_JS:-0}" = "1" ] && [ -f "$GPUI_RS_ROOT/assets/vendor/citeproc/citeproc_commonjs.js" ]; then
  CITEPROC_SRC="$GPUI_RS_ROOT/assets/vendor/citeproc/citeproc_commonjs.js"
fi

STAGED_CITEPROC=0
if [ -n "$CITEPROC_SRC" ]; then
  cp "$CITEPROC_SRC" "$VENDOR_DIR/citeproc_commonjs.js"
  STAGED_CITEPROC=1
  echo "[bundle-standalone] Staged optional citeproc_commonjs.js from $CITEPROC_SRC"
  if [ -f "$(dirname "$CITEPROC_SRC")/LICENSE" ]; then
    cp "$(dirname "$CITEPROC_SRC")/LICENSE" "$VENDOR_DIR/citeproc-LICENSE.txt"
  fi
else
  echo "[bundle-standalone] Skipping optional citeproc_commonjs.js (default engine is citeproc-rs; set ZN_CITEPROC_JS to bundle citeproc-js)"
fi

# 7. Copy CSL styles (if present)
STYLES_SRC="$REPO_ROOT/data/styles"
STYLES_COUNT=0
if [ -d "$STYLES_SRC" ]; then
  for csl in "$STYLES_SRC"/*.csl; do
    [ -f "$csl" ] || continue
    mkdir -p "$VENDOR_DIR/styles"
    cp "$csl" "$VENDOR_DIR/styles/"
    STYLES_COUNT=$((STYLES_COUNT + 1))
  done
fi
echo "[bundle-standalone] Staged $STYLES_COUNT CSL styles"

# 8. Optionally copy Zotero translators (default OFF; native Rust HTML metadata extraction is
#    built in. Only bundle Zotero translators when explicitly opted in via
#    ZN_BUNDLE_ZOTERO_TRANSLATORS=1).
TRANSLATORS_SRC="$REPO_ROOT/core/vendor/zotero/translators"
TRANSLATORS_COUNT=0
if [ "${ZN_BUNDLE_ZOTERO_TRANSLATORS:-0}" = "1" ]; then
  if [ -d "$TRANSLATORS_SRC" ]; then
    for tr in "$TRANSLATORS_SRC"/*.js; do
      [ -f "$tr" ] || continue
      mkdir -p "$VENDOR_DIR/translators"
      cp "$tr" "$VENDOR_DIR/translators/"
      TRANSLATORS_COUNT=$((TRANSLATORS_COUNT + 1))
    done
    echo "[bundle-standalone] Staged $TRANSLATORS_COUNT optional Zotero translators from $TRANSLATORS_SRC"
  else
    echo "[bundle-standalone] Warning: ZN_BUNDLE_ZOTERO_TRANSLATORS=1 set, but translator directory not found: $TRANSLATORS_SRC" >&2
  fi
else
  echo "[bundle-standalone] Skipping optional Zotero translators (native Rust HTML metadata extraction is built in; set ZN_BUNDLE_ZOTERO_TRANSLATORS=1 to bundle)"
fi

# 8b. Precompile any shipped translator JavaScript to QuickJS bytecode with the freshly built
#     binary. Bytecode must match the linked QuickJS exactly, so it is generated here on the
#     packaging machine, never checked in. A failure means the binary is broken.
#     (The standalone citeproc-js worker is already AOT-compiled; no .qbc or .v8snap is produced.)
if [ "$TRANSLATORS_COUNT" -gt 0 ]; then
  echo "[bundle-standalone] Precompiling translator JavaScript to QuickJS bytecode"
  if ! "$BUNDLE_DIR/zinc-gpui" --precompile-js "$VENDOR_DIR"; then
    echo "Error: 'zinc-gpui --precompile-js' failed; the built binary cannot precompile its JavaScript. Refusing to package." >&2
    exit 1
  fi
else
  echo "[bundle-standalone] Skipping QuickJS bytecode precompilation (no shipped translators staged; citeproc-rs and native HTML metadata extraction are built in)"
fi

# 9. Copy window icons (icon.ico + icon.png)
ICON_ICO_SRC=""
for candidate in \
  "$GPUI_RS_ROOT/assets/icon.ico"; do
  if [ -f "$candidate" ]; then
    ICON_ICO_SRC="$candidate"
    break
  fi
done
if [ -n "$ICON_ICO_SRC" ]; then
  cp "$ICON_ICO_SRC" "$VENDOR_DIR/icon.ico"
  echo "[bundle-standalone] Staged vendor/icon.ico from $ICON_ICO_SRC"
else
  echo "Error: required icon.ico not found in gpui-rs/assets" >&2
  exit 1
fi

ICON_PNG_SRC=""
for candidate in \
  "$GPUI_RS_ROOT/assets/icon.png"; do
  if [ -f "$candidate" ]; then
    ICON_PNG_SRC="$candidate"
    break
  fi
done
if [ -n "$ICON_PNG_SRC" ]; then
  cp "$ICON_PNG_SRC" "$VENDOR_DIR/icon.png"
  echo "[bundle-standalone] Staged vendor/icon.png from $ICON_PNG_SRC"
else
  echo "Error: required icon.png not found in gpui-rs/assets" >&2
  exit 1
fi

# 10. Audit: confirm zero bun, node, or node_modules exist in dist/zinc
FORBIDDEN_HITS="$(find "$BUNDLE_DIR" \( \
  -iname 'bun' -o -iname 'bun.exe' -o \
  -iname 'node' -o -iname 'node.exe' -o \
  -iname 'node_modules' -o -iname 'bun.lock' -o -iname 'bun.lockb' -o -iname 'package-lock.json' \
\))"
if [ -n "$FORBIDDEN_HITS" ]; then
  echo "Error: forbidden Bun/Node artifacts found in bundle:" >&2
  echo "$FORBIDDEN_HITS" >&2
  exit 1
fi

# 11. Compute exact bundle size (cross-platform macOS + Linux)
FILE_COUNT="$(find "$BUNDLE_DIR" -type f | wc -l | tr -d ' ')"
HUMAN_SIZE="$(du -sh "$BUNDLE_DIR" | awk '{print $1}')"
if du -sb "$BUNDLE_DIR" >/dev/null 2>&1; then
  TOTAL_BYTES="$(du -sb "$BUNDLE_DIR" | awk '{print $1}')"
else
  # BSD/macOS fallback using stat
  TOTAL_BYTES="$(find "$BUNDLE_DIR" -type f -exec stat -f '%z' {} + | awk '{sum+=$1} END {print sum+0}')"
fi

echo ""
echo "[bundle-standalone] SUCCESS: $BUNDLE_DIR"
echo "[bundle-standalone] Files: $FILE_COUNT | Total size: $HUMAN_SIZE ($TOTAL_BYTES bytes)"
echo "[bundle-standalone] Verified: ZERO bun, node, or node_modules artifacts in gpui-rs/dist/zinc/"
