#!/usr/bin/env bash
# Build the pure-Rust Zinc GPUI WebAssembly app (`zn-gpui-web`) using
# `gpui_web` + `gpui_wgpu` + `@sqlite.org/sqlite-wasm`.
#
# Usage:
#   gpui-rs/scripts/build-wasm-app.sh [--release] [--offline] [--target web|extension] [--out <dir>]

set -euo pipefail

TARGET="web"
OUT_DIR=""
RELEASE=0
OFFLINE=0

usage() {
  cat <<'EOF'
Usage: build-wasm-app.sh [--release] [--offline] [--target web|extension] [--out <dir>]

Options:
  --release             Build with the Cargo release profile (default: debug)
  --offline             Pass --offline to cargo build
  --target <target>     Target bundle layout: web (default) or extension
  --out <dir>           Output directory (default: gpui-rs/dist/<target>)
  -h, --help            Show this help message
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --release)
      RELEASE=1
      ;;
    --offline)
      OFFLINE=1
      ;;
    --target)
      if [ "$#" -lt 2 ]; then
        echo "Error: --target requires an argument (web|extension)" >&2
        exit 1
      fi
      TARGET="$2"
      shift
      ;;
    --target=*)
      TARGET="${1#*=}"
      ;;
    --out)
      if [ "$#" -lt 2 ]; then
        echo "Error: --out requires a directory argument" >&2
        exit 1
      fi
      OUT_DIR="$2"
      shift
      ;;
    --out=*)
      OUT_DIR="${1#*=}"
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
  shift
done

case "$TARGET" in
  web|extension) ;;
  *)
    echo "Error: invalid --target '$TARGET' (expected 'web' or 'extension')" >&2
    exit 1
    ;;
esac

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GPUI_RS_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$GPUI_RS_ROOT/.." && pwd)"
WEB_CRATE_DIR="$GPUI_RS_ROOT/crates/zn-gpui-web"

if [ -z "$OUT_DIR" ]; then
  OUT_DIR="$GPUI_RS_ROOT/dist/$TARGET"
fi
CITEPROC_JS_DIR="$GPUI_RS_ROOT/crates/zn-cite-runtime/js"

# citeproc-js ships with the web build (found the same way as the desktop bundle). Fail early.
CITEPROC_SRC=""
for candidate in \
  "${ZN_CITEPROC_JS:-}" \
  "$REPO_ROOT/core/node_modules/citeproc/citeproc_commonjs.js"; do
  if [ -n "$candidate" ] && [ -f "$candidate" ]; then
    CITEPROC_SRC="$candidate"
    break
  fi
done
if [ -z "$CITEPROC_SRC" ]; then
  echo "Error: could not find citeproc_commonjs.js (set ZN_CITEPROC_JS or run 'bun install' in core/)." >&2
  exit 1
fi
PKG_DIR="$OUT_DIR/pkg"
SQLITE_OUT_DIR="$OUT_DIR/sqlite"

CARGO_ARGS=(
  build
  --manifest-path "$GPUI_RS_ROOT/Cargo.toml"
  --target-dir "$GPUI_RS_ROOT/target"
  -p zn-gpui-web
  --target wasm32-unknown-unknown
)
if [ "$RELEASE" -eq 1 ]; then
  CARGO_ARGS+=(--release)
fi
if [ "$OFFLINE" -eq 1 ]; then
  CARGO_ARGS+=(--offline)
fi

echo "[build-wasm-app] Running: cargo ${CARGO_ARGS[*]}"
cargo "${CARGO_ARGS[@]}"

if [ "$RELEASE" -eq 1 ]; then
  PROFILE_DIR="release"
else
  PROFILE_DIR="debug"
fi

WASM_PATH="$GPUI_RS_ROOT/target/wasm32-unknown-unknown/$PROFILE_DIR/zn_gpui_web.wasm"
if [ ! -f "$WASM_PATH" ]; then
  echo "Error: expected wasm binary not found at: $WASM_PATH" >&2
  exit 1
fi

mkdir -p "$PKG_DIR" "$SQLITE_OUT_DIR"

echo "[build-wasm-app] Running wasm-bindgen -> $PKG_DIR"
wasm-bindgen --target web --no-typescript --out-dir "$PKG_DIR" "$WASM_PATH"

SQLITE_SRC_DIR=""
for candidate in \
  "$GPUI_RS_ROOT/assets/sqlite-wasm" \
  "$REPO_ROOT/gpui-ui/node_modules/@sqlite.org/sqlite-wasm/dist"; do
  if [ -d "$candidate" ]; then
    SQLITE_SRC_DIR="$candidate"
    break
  fi
done

if [ -z "$SQLITE_SRC_DIR" ]; then
  echo "Error: could not find sqlite-wasm assets directory (checked gpui-rs/assets/sqlite-wasm and gpui-ui/node_modules/@sqlite.org/sqlite-wasm/dist)." >&2
  exit 1
fi

for file in index.mjs sqlite3.wasm sqlite3-opfs-async-proxy.js; do
  src_file="$SQLITE_SRC_DIR/$file"
  if [ ! -f "$src_file" ]; then
    echo "Error: expected @sqlite.org/sqlite-wasm asset not found at: $src_file" >&2
    exit 1
  fi
  cp "$src_file" "$SQLITE_OUT_DIR/$file"
done

for asset in index.html bootstrap.js extension-bridge.js; do
  cp "$WEB_CRATE_DIR/$asset" "$OUT_DIR/$asset"
done

# citeproc-web.js = CommonJS wrapper + citeproc_commonjs.js + shared glue (defines CSL without
# module/require and installs __znFormatItems / __znFormatDocument, plus __znSession for
# per-document sessions). Same text as the desktop.
cat "$CITEPROC_JS_DIR/citeproc_wrap_head.js" "$CITEPROC_SRC" \
  "$CITEPROC_JS_DIR/citeproc_wrap_tail.js" "$CITEPROC_JS_DIR/citeproc_helpers.js" \
  "$CITEPROC_JS_DIR/citeproc_session.js" \
  > "$OUT_DIR/citeproc-web.js"
echo "[build-wasm-app] Staged citeproc-web.js ($(wc -c < "$OUT_DIR/citeproc-web.js" | tr -d '[:space:]') bytes)"

if [ "$TARGET" = "extension" ]; then
  cp "$WEB_CRATE_DIR/index.html" "$OUT_DIR/library.html"

  EXT_DIST_SRC="$REPO_ROOT/gpui-ui/dist-extension"
  if [ -d "$EXT_DIST_SRC" ]; then
    for ext_file in offscreen.html offscreen.js db-worker.js sqlite3.wasm; do
      candidate="$EXT_DIST_SRC/$ext_file"
      if [ -f "$candidate" ]; then
        cp "$candidate" "$OUT_DIR/$ext_file"
      fi
    done
    if [ -d "$EXT_DIST_SRC/reader" ]; then
      rm -rf "$OUT_DIR/reader"
      cp -R "$EXT_DIST_SRC/reader" "$OUT_DIR/reader"
    fi
  fi
fi

OUT_WASM="$PKG_DIR/zn_gpui_web_bg.wasm"
if [ ! -f "$OUT_WASM" ]; then
  echo "Error: expected wasm-bindgen output not found at: $OUT_WASM" >&2
  exit 1
fi

RAW_BYTES="$(wc -c < "$OUT_WASM" | tr -d '[:space:]')"
RAW_MB="$(awk -v b="$RAW_BYTES" 'BEGIN { printf "%.2f", b / 1048576 }')"

if command -v gzip >/dev/null 2>&1; then
  GZIP_BYTES="$(gzip -c "$OUT_WASM" | wc -c | tr -d '[:space:]')"
  GZIP_MB="$(awk -v b="$GZIP_BYTES" 'BEGIN { printf "%.2f", b / 1048576 }')"
  echo "[build-wasm-app] Built pure-Rust GPUI WebAssembly bundle ($TARGET) in $OUT_DIR (${RAW_MB} MB raw, ${GZIP_MB} MB gzip)"
else
  echo "[build-wasm-app] Built pure-Rust GPUI WebAssembly bundle ($TARGET) in $OUT_DIR (${RAW_MB} MB raw)"
fi
