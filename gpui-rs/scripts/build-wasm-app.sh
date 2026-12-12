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

# citeproc-js is optional in the web build (citeproc-rs is compiled into WASM by default).
# Only bundle citeproc_commonjs.js when explicitly opted in via ZN_CITEPROC_JS or ZN_BUNDLE_CITEPROC_JS=1.
CITEPROC_SRC=""
if [ -n "${ZN_CITEPROC_JS:-}" ] && [ -f "${ZN_CITEPROC_JS}" ]; then
  CITEPROC_SRC="${ZN_CITEPROC_JS}"
elif [ "${ZN_BUNDLE_CITEPROC_JS:-0}" = "1" ] && [ -f "$GPUI_RS_ROOT/assets/vendor/citeproc/citeproc_commonjs.js" ]; then
  CITEPROC_SRC="$GPUI_RS_ROOT/assets/vendor/citeproc/citeproc_commonjs.js"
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

# citeproc-web.js: when citeproc-js is explicitly opted in, concatenate the wrapper + citeproc_commonjs.js + glue.
# Otherwise emit a tiny no-op stub so index.html loads cleanly without 404s and Zinc uses built-in citeproc-rs.
if [ -n "$CITEPROC_SRC" ]; then
  cat "$CITEPROC_JS_DIR/citeproc_wrap_head.js" "$CITEPROC_SRC" \
    "$CITEPROC_JS_DIR/citeproc_wrap_tail.js" "$CITEPROC_JS_DIR/citeproc_helpers.js" \
    "$CITEPROC_JS_DIR/citeproc_session.js" \
    > "$OUT_DIR/citeproc-web.js"
  echo "[build-wasm-app] Staged optional citeproc-web.js ($(wc -c < "$OUT_DIR/citeproc-web.js" | tr -d '[:space:]') bytes)"
else
  printf '%s\n' "// Optional citeproc-js is not bundled in this build; Zinc uses built-in citeproc-rs." > "$OUT_DIR/citeproc-web.js"
  echo "[build-wasm-app] Skipping optional citeproc-js (built-in citeproc-rs is active; set ZN_CITEPROC_JS to bundle citeproc-web.js)"
fi

if [ "$TARGET" = "extension" ]; then
  # The Zinc browser extension's library page. Everything comes from gpui-rs (crates/zn-gpui-web/extension, assets/sqlite-wasm),
  # core/native (zn-core-wasm), and the in-repo clean-room reader (extension/dist/reader). Pack this folder into the
  # extension with `bun extension/build.ts --library <OUT_DIR>`.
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

  # Clean-room reader for EPUBs and web snapshots (extension/reader), a page of its own: library/reader/index.html?attachment=<key>&host=<name>
  # opens in a new tab. Built via `bun extension/build.ts --reader-only` when extension/dist/reader is absent (ZN_READER_DIST picks another
  # build). zn-bridge.js is loaded before reader.js: it sends /api requests over the extension's native-host or browser-library bridge.
  READER_DIST="${ZN_READER_DIST:-$REPO_ROOT/extension/dist/reader}"
  READER_OUT="$OUT_DIR/reader"
  rm -rf "$READER_OUT"
  if [ -z "${ZN_READER_DIST:-}" ] && [ ! -f "$READER_DIST/reader.js" ] && [ -f "$REPO_ROOT/extension/reader/reader.ts" ]; then
    if command -v bun >/dev/null 2>&1; then
      echo "[build-wasm-app] Building clean-room reader via bun extension/build.ts --reader-only"
      bun "$REPO_ROOT/extension/build.ts" --reader-only
    else
      echo "Warning: bun not found; cannot build extension/dist/reader automatically." >&2
    fi
  fi
  if [ -f "$READER_DIST/reader.js" ]; then
    mkdir -p "$READER_OUT"
    for entry in "$READER_DIST"/* "$READER_DIST"/.[!.]*; do
      [ -e "$entry" ] || continue
      cp -R "$entry" "$READER_OUT/"
    done

    cp "$EXT_SRC_DIR/zn-bridge.js" "$READER_OUT/zn-bridge.js"
    if [ ! -f "$READER_OUT/index.html" ]; then
      echo "Error: expected reader index.html not found at: $READER_OUT/index.html" >&2
      exit 1
    fi
    if ! grep -qF 'zn-bridge.js' "$READER_OUT/index.html"; then
      if ! grep -qE '<script[^>]*src=["'"'"'](\./)?reader\.js["'"'"'][^>]*>' "$READER_OUT/index.html"; then
        echo "Error: $READER_DIST/index.html does not reference reader.js: cannot inject zn-bridge.js before it" >&2
        exit 1
      fi
      awk '
        BEGIN { inserted = 0 }
        !inserted && match($0, /<script[^>]*src=["'\''](\.\/)?reader\.js["'\''][^>]*>/) {
          prefix = substr($0, 1, RSTART - 1)
          rest = substr($0, RSTART)
          if (prefix ~ /^[ \t]*$/) {
            print prefix "<script src=\"zn-bridge.js\"></script>"
            print prefix rest
          } else {
            print prefix "<script src=\"zn-bridge.js\"></script>" rest
          }
          inserted = 1
          next
        }
        { print }
        END { if (!inserted) exit 1 }
      ' "$READER_OUT/index.html" > "$READER_OUT/index.html.tmp"
      mv -f "$READER_OUT/index.html.tmp" "$READER_OUT/index.html"
    fi
  else
    echo "Warning: extension/dist/reader not found (build it with bun extension/build.ts --reader-only, or set ZN_READER_DIST): EPUBs and snapshots will not open in a tab." >&2
  fi
fi

OUT_WASM="$PKG_DIR/zn_gpui_web_bg.wasm"
if [ ! -f "$OUT_WASM" ]; then
  echo "Error: expected wasm-bindgen output not found at: $OUT_WASM" >&2
  exit 1
fi

# Binaryen's wasm-opt -O3 shrinks and speeds up the bundles (the Rust code is compiled with +simd128, see
# gpui-rs/.cargo/config.toml, so --all-features is required). It is optional: skipped when wasm-opt is not on PATH,
# or when ZN_SKIP_WASM_OPT=1 (quick debug iterations). A failed wasm-opt keeps the unoptimized file.
optimize_wasm() {
  local wasm_file="$1"
  [ -f "$wasm_file" ] || return 0
  local before after tmp
  before="$(wc -c < "$wasm_file" | tr -d '[:space:]')"
  tmp="$wasm_file.opt"
  if wasm-opt -O3 --all-features "$wasm_file" -o "$tmp"; then
    mv -f "$tmp" "$wasm_file"
    after="$(wc -c < "$wasm_file" | tr -d '[:space:]')"
    echo "[build-wasm-app] wasm-opt -O3: $(basename "$wasm_file") ${before} -> ${after} bytes"
  else
    rm -f "$tmp"
    echo "Warning: wasm-opt failed on $wasm_file; keeping the unoptimized binary." >&2
  fi
}

if [ "${ZN_SKIP_WASM_OPT:-0}" = "1" ]; then
  echo "[build-wasm-app] Skipping wasm-opt (ZN_SKIP_WASM_OPT=1)"
elif command -v wasm-opt >/dev/null 2>&1; then
  optimize_wasm "$OUT_WASM"
  optimize_wasm "$OUT_DIR/core-wasm/zn_core_wasm_bg.wasm"
else
  echo "[build-wasm-app] Skipping wasm-opt (not installed; install binaryen to shrink and speed up the wasm bundles)"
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
