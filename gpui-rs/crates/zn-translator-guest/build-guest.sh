#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
RUNTIME_ASSETS="$SCRIPT_DIR/../zn-wasm-runtime/assets"
TARGET_DIR="${CARGO_TARGET_DIR:-/var/tmp/target-translator-guest}"

mkdir -p "$RUNTIME_ASSETS"

(
  cd "$SCRIPT_DIR"
  CARGO_TARGET_DIR="$TARGET_DIR" nice -n 19 ionice -c3 \
    cargo build --target wasm32-unknown-unknown --release -j 4
)

WASM_PATH="$TARGET_DIR/wasm32-unknown-unknown/release/translator_guest.wasm"
OUT_GZ="$RUNTIME_ASSETS/translator_guest.wasm.gz"

gzip -9 -n -c "$WASM_PATH" > "$OUT_GZ"
ls -lh "$WASM_PATH" "$OUT_GZ"
