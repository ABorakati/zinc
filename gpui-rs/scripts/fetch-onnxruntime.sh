#!/usr/bin/env bash
# Put Microsoft's CPU-only ONNX Runtime (`libonnxruntime.so`) and its licence files into a folder.
#
# Zinc loads libonnxruntime.so from beside zinc-gpui when an AI feature is first used. The NuGet
# package is pinned by SHA-256 and cached in a temporary folder.
#
# Usage:
#   bash gpui-rs/scripts/fetch-onnxruntime.sh <into-dir> [cache-dir]

set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ] || [ "$1" = "-h" ] || [ "$1" = "--help" ]; then
  echo "Usage: $0 <into-dir> [cache-dir]" >&2
  exit "$([ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ] && echo 0 || echo 2)"
fi

INTO="$1"
CACHE_DIR="${2:-${TMPDIR:-/tmp}/zinc-onnxruntime}"

PACKAGE_ID="microsoft.ml.onnxruntime"
VERSION="1.24.4"
SHA256="4b978d5065b85e7004b6c6f60ca494bd978fbe6836cbf0a0b52d82b61ab99638"
NUPKG_NAME="${PACKAGE_ID}.${VERSION}.nupkg"
URL="https://api.nuget.org/v3-flatcontainer/${PACKAGE_ID}/${VERSION}/${NUPKG_NAME}"

mkdir -p "$CACHE_DIR" "$INTO"
NUPKG_PATH="${CACHE_DIR}/${NUPKG_NAME}"

verify_sha256() {
  local file="$1"
  printf '%s  %s\n' "$SHA256" "$file" | sha256sum -c - >/dev/null 2>&1
}

if [ ! -f "$NUPKG_PATH" ] || ! verify_sha256 "$NUPKG_PATH"; then
  TMP_NUPKG="${NUPKG_PATH}.tmp.$$"
  trap 'rm -f "$TMP_NUPKG"' EXIT
  echo "[fetch-onnxruntime] Downloading $URL"
  curl --proto '=https' --tlsv1.2 -fsSL --retry 3 --retry-delay 2 "$URL" -o "$TMP_NUPKG"
  if ! verify_sha256 "$TMP_NUPKG"; then
    actual="$(sha256sum "$TMP_NUPKG" | cut -d' ' -f1)"
    rm -f "$TMP_NUPKG"
    echo "[fetch-onnxruntime] SHA-256 of $NUPKG_NAME is $actual, expected $SHA256" >&2
    exit 1
  fi
  mv -f "$TMP_NUPKG" "$NUPKG_PATH"
  trap - EXIT
fi

extract_entry() {
  local entry="$1"
  local dest="$2"
  local tmp="${dest}.tmp.$$"
  if ! unzip -p "$NUPKG_PATH" "$entry" > "$tmp" || [ ! -s "$tmp" ]; then
    rm -f "$tmp"
    echo "[fetch-onnxruntime] $NUPKG_NAME has no $entry" >&2
    exit 1
  fi
  mv -f "$tmp" "$dest"
}

extract_entry "runtimes/linux-x64/native/libonnxruntime.so" "${INTO}/libonnxruntime.so"
chmod 755 "${INTO}/libonnxruntime.so"
extract_entry "LICENSE" "${INTO}/onnxruntime-LICENSE.txt"
extract_entry "ThirdPartyNotices.txt" "${INTO}/onnxruntime-ThirdPartyNotices.txt"

echo "[fetch-onnxruntime] libonnxruntime.so is in $INTO"
