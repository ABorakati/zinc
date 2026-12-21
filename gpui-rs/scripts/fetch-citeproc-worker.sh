#!/bin/bash
# Download, SHA-256 verify, extract, and smoke-test the pinned Static Hermes
# `zinc-citeproc-worker` binary for the current host platform.
#
# Usage:
#   bash gpui-rs/scripts/fetch-citeproc-worker.sh [dest_dir]
#
# Prints the absolute path to the extracted `zinc-citeproc-worker[.exe]` binary on stdout;
# all diagnostic logs go to stderr so callers can capture the path cleanly.
# Keep URLs and SHA-256 digests in sync with gpui-rs/crates/zn-cite-runtime/src/citeproc_install.rs.
set -euo pipefail

VERSION="v0.1.0"
BASE_URL="https://github.com/ABorakati/zinc-citeproc-worker/releases/download/${VERSION}"
DEST="${1:-${RUNNER_TEMP:-/tmp}/zinc-citeproc-worker}"

OS_RAW="${RUNNER_OS:-$(uname -s)}"
ARCH_RAW="${RUNNER_ARCH:-$(uname -m)}"

case "$OS_RAW" in
  Windows|MINGW*|MSYS*|CYGWIN*)
    TARGET="x86_64-pc-windows-msvc"
    ARCHIVE="zinc-citeproc-worker-${TARGET}.zip"
    BIN="zinc-citeproc-worker.exe"
    SHA256="bdea87f731edd3989085252a6f52524bb8999eca4d60f36fa47c2e7e918bdfcc"
    IS_WINDOWS=1
    ;;
  Linux)
    TARGET="x86_64-unknown-linux-gnu"
    ARCHIVE="zinc-citeproc-worker-${TARGET}.tar.gz"
    BIN="zinc-citeproc-worker"
    SHA256="b040e2aa2ed415742261295a05a61270063c7a84bb3e06d6b36524f9ea48cdca"
    IS_WINDOWS=0
    ;;
  macOS|Darwin)
    case "$ARCH_RAW" in
      ARM64|arm64|aarch64)
        TARGET="aarch64-apple-darwin"
        SHA256="94e79dee0754e44707661491063984cf3cd291215abed097c6f9236593e2f8d2"
        ;;
      X64|x86_64|amd64)
        TARGET="x86_64-apple-darwin"
        SHA256="db053fe78f3d34a7dc6e6e650f1a6983f22d0701e9c427bcc37d2b773d9d9329"
        ;;
      *)
        echo "Unsupported macOS architecture: $ARCH_RAW" >&2
        exit 1
        ;;
    esac
    ARCHIVE="zinc-citeproc-worker-${TARGET}.tar.gz"
    BIN="zinc-citeproc-worker"
    IS_WINDOWS=0
    ;;
  *)
    echo "Unsupported OS: $OS_RAW" >&2
    exit 1
    ;;
esac

mkdir -p "$DEST"
WORKER_PATH="$DEST/$BIN"
STAMP_PATH="$DEST/.sha256"

if [ -f "$WORKER_PATH" ] && [ -f "$STAMP_PATH" ] && [ "$(cat "$STAMP_PATH")" = "$SHA256" ]; then
  echo "[fetch-citeproc-worker] Using cached $BIN ($VERSION, $TARGET)" >&2
else
  URL="${BASE_URL}/${ARCHIVE}"
  echo "[fetch-citeproc-worker] Downloading $URL" >&2
  curl --proto '=https' --tlsv1.2 -fsSL --retry 3 --retry-delay 2 "$URL" -o "$DEST/$ARCHIVE"

  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$DEST" && printf '%s  %s\n' "$SHA256" "$ARCHIVE" | sha256sum -c - >&2)
  else
    (cd "$DEST" && printf '%s  %s\n' "$SHA256" "$ARCHIVE" | shasum -a 256 -c - >&2)
  fi

  if [ "$IS_WINDOWS" -eq 1 ]; then
    if command -v unzip >/dev/null 2>&1; then
      unzip -qo "$DEST/$ARCHIVE" "$BIN" -d "$DEST" >&2
    else
      WIN_ARCHIVE="$DEST/$ARCHIVE"
      WIN_DEST="$DEST"
      if command -v cygpath >/dev/null 2>&1; then
        WIN_ARCHIVE="$(cygpath -w "$DEST/$ARCHIVE")"
        WIN_DEST="$(cygpath -w "$DEST")"
      fi
      pwsh -NoProfile -Command "Expand-Archive -LiteralPath '$WIN_ARCHIVE' -DestinationPath '$WIN_DEST' -Force" >&2
    fi
  else
    tar -xzf "$DEST/$ARCHIVE" -C "$DEST" "$BIN"
    chmod +x "$WORKER_PATH"
  fi

  rm -f "$DEST/$ARCHIVE"
  printf '%s' "$SHA256" > "$STAMP_PATH"
fi

if [ ! -f "$WORKER_PATH" ]; then
  echo "[fetch-citeproc-worker] Expected binary missing at $WORKER_PATH" >&2
  exit 1
fi

PING_OUT="$(printf '{"id":1,"op":"ping"}\n' | "$WORKER_PATH")"
echo "[fetch-citeproc-worker] Smoke ping: $PING_OUT" >&2
case "$PING_OUT" in
  *'"ok":true'*) ;;
  *)
    echo "[fetch-citeproc-worker] Worker ping failed: $PING_OUT" >&2
    exit 1
    ;;
esac

if [ "$IS_WINDOWS" -eq 1 ] && command -v cygpath >/dev/null 2>&1; then
  cygpath -m "$WORKER_PATH"
else
  (cd "$DEST" && printf '%s/%s\n' "$(pwd)" "$BIN")
fi
