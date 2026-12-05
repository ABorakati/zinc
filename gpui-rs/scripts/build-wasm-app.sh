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
  "$GPUI_RS_ROOT/assets/vendor/citeproc/citeproc_commonjs.js"; do
  if [ -n "$candidate" ] && [ -f "$candidate" ]; then
    CITEPROC_SRC="$candidate"
    break
  fi
done
if [ -z "$CITEPROC_SRC" ]; then
  echo "Error: could not find citeproc_commonjs.js (set ZN_CITEPROC_JS, or restore gpui-rs/assets/vendor/citeproc/)." >&2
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

SQLITE_SRC_DIR="$GPUI_RS_ROOT/assets/sqlite-wasm"
if [ ! -d "$SQLITE_SRC_DIR" ]; then
  echo "Error: could not find sqlite-wasm assets directory (expected gpui-rs/assets/sqlite-wasm)." >&2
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
  # The Zinc Connector's library page. Everything comes from gpui-rs (crates/zn-gpui-web/extension, assets/sqlite-wasm) and
  # core/native (zn-core-wasm), plus the Zotero reader from reader-host/dist when it has been built. The connector (a separate
  # repository) packs this folder with `scripts/package.ts --library <OUT_DIR>`.
  EXT_SRC_DIR="$WEB_CRATE_DIR/extension"

  # MV3: the page of the full-tab library has no inline script, and index.html is the same page under the name the connector uses.
  mv -f "$OUT_DIR/index.html" "$OUT_DIR/library.html"

  # the browser library's database owner: the offscreen document and the module worker it starts
  for ext_file in offscreen.html offscreen.js db-worker.js; do
    cp "$EXT_SRC_DIR/$ext_file" "$OUT_DIR/$ext_file"
  done

  # the Rust core the worker runs (migrations and the library's /api routes): zn-core-wasm from core/native
  CORE_ROOT="$REPO_ROOT/core/native"
  CORE_ARGS=(
    build
    --manifest-path "$CORE_ROOT/Cargo.toml"
    --target-dir "$CORE_ROOT/target"
    -p zn-core-wasm
    --target wasm32-unknown-unknown
  )
  if [ "$RELEASE" -eq 1 ]; then
    CORE_ARGS+=(--release)
  fi
  if [ "$OFFLINE" -eq 1 ]; then
    CORE_ARGS+=(--offline)
  fi
  echo "[build-wasm-app] Running: cargo ${CORE_ARGS[*]}"
  cargo "${CORE_ARGS[@]}"
  CORE_WASM="$CORE_ROOT/target/wasm32-unknown-unknown/$PROFILE_DIR/zn_core_wasm.wasm"
  if [ ! -f "$CORE_WASM" ]; then
    echo "Error: expected wasm binary not found at: $CORE_WASM" >&2
    exit 1
  fi
  mkdir -p "$OUT_DIR/core-wasm"
  wasm-bindgen --target web --no-typescript --out-dir "$OUT_DIR/core-wasm" "$CORE_WASM"

  # Zotero's reader for EPUBs and web snapshots (reader-host), a page of its own: library/reader/index.html?attachment=<key>&host=<name>
  # opens in a new tab. Copied from reader-host/dist (ZN_READER_DIST picks another build), minus the document worker (30 MB, layout
  # analysis of PDFs), pdf/ (PDF.js, only for PDFs, which open in the app's own reader) and host.js, which is rebuilt as one
  # classic script. zn-bridge.js is loaded first: it sends host.js's /api requests over the connector's native messaging.
  READER_DIST="${ZN_READER_DIST:-$REPO_ROOT/reader-host/dist}"
  READER_OUT="$OUT_DIR/reader"
  rm -rf "$READER_OUT"
  if [ -f "$READER_DIST/reader.js" ]; then
    mkdir -p "$READER_OUT"
    for entry in "$READER_DIST"/* "$READER_DIST"/.[!.]*; do
      [ -e "$entry" ] || continue
      case "$(basename "$entry")" in
        document-worker|pdf|reader.html|index.html|host.js) continue ;;
      esac
      cp -R "$entry" "$READER_OUT/"
    done

    if command -v bun >/dev/null 2>&1; then
      bun build "$REPO_ROOT/reader-host/src/host.js" --outfile "$READER_OUT/host.js" --minify --target browser --format iife
    else
      cp "$READER_DIST/host.js" "$READER_OUT/host.js"
    fi

    cp "$EXT_SRC_DIR/zn-bridge.js" "$READER_OUT/zn-bridge.js"
    READER_SCRIPT='<script src="reader.js"></script>'
    if ! grep -qF "$READER_SCRIPT" "$REPO_ROOT/reader-host/src/index.html"; then
      echo "Error: reader-host/src/index.html changed: put zn-bridge.js before reader.js" >&2
      exit 1
    fi
    awk -v needle="$READER_SCRIPT" -v bridge='<script src="zn-bridge.js"></script>' '
      { i = index($0, needle) }
      i { print substr($0, 1, i - 1) bridge; print "\t" needle substr($0, i + length(needle)); next }
      { print }
    ' "$REPO_ROOT/reader-host/src/index.html" > "$READER_OUT/index.html"
  else
    echo "Warning: reader-host/dist not found (build it with reader-host/build.sh, or set ZN_READER_DIST): EPUBs and snapshots will not open in a tab." >&2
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
