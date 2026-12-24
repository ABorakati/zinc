#!/usr/bin/env bash
# Fail when the packaged zinc-gpui binary cannot start on a processor without AVX2 or AVX.
#
# Runs a command that does nothing (`--precompile-js` without a folder: usage line, exit 2) under
# Intel's Software Development Emulator, which stops at the first instruction the chosen processor
# does not have. That covers everything that runs before `main` (issue #35).
#
# Usage:
#   bash gpui-rs/scripts/test-old-cpu.sh <staged-dir> [sde64-path]

set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ] || [ "$1" = "-h" ] || [ "$1" = "--help" ]; then
  echo "Usage: $0 <staged-dir> [sde64-path]" >&2
  exit "$([ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ] && echo 0 || echo 2)"
fi

DIR="$1"
SDE="${2:-}"
EXE="${DIR}/zinc-gpui"

if [ ! -f "$EXE" ]; then
  echo "[test-old-cpu] Expected binary not found at: $EXE" >&2
  exit 1
fi

WORK="${TMPDIR:-/tmp}/zinc-old-cpu"
mkdir -p "$WORK"

if [ -z "$SDE" ]; then
  NAME="sde-external-10.17.0-2026-12-02-lin"
  ARCHIVE="${WORK}/${NAME}.tar.xz"
  SHA512="9c6d0d012648cb50eadb63d9fcb5813ae0d5dd253ac86201618e88742dfe5a30d6d184c8255243cb8a2047d6c36c772f40aa6fca5676c2858c30ef6b667cda43"
  URL="https://downloadmirror.intel.com/934942/${NAME}.tar.xz"

  if [ ! -f "$ARCHIVE" ]; then
    echo "[test-old-cpu] Downloading $URL"
    curl --proto '=https' --tlsv1.2 -fsSL --retry 3 --retry-delay 2 "$URL" -o "$ARCHIVE"
  fi
  if ! printf '%s  %s\n' "$SHA512" "$ARCHIVE" | sha512sum -c - >/dev/null 2>&1; then
    rm -f "$ARCHIVE"
    echo "[test-old-cpu] SHA-512 of the Intel SDE download does not match" >&2
    exit 1
  fi
  if [ ! -x "${WORK}/${NAME}/sde64" ]; then
    tar -xf "$ARCHIVE" -C "$WORK"
  fi
  SDE="${WORK}/${NAME}/sde64"
fi

FAILED=()
# Sandy Bridge: AVX but no AVX2. Nehalem: neither.
for chip in snb nhm; do
  # The emulator now and then cannot place its own memory and gives up before the program starts
  # (seen once in 27 runs). Only that message is worth another try.
  for _ in 1 2 3; do
    rc=0
    output="$("$SDE" "-$chip" -- "$EXE" --precompile-js 2>&1)" || rc=$?
    [[ "$output" == *"overlapping with existing Pin mapping"* ]] || break
  done
  if [ "$rc" -ne 2 ] || [[ "$output" == *"SDE-ERROR"* ]]; then
    printf '%s\n' "$output"
    FAILED+=("$chip")
  else
    echo "[test-old-cpu] -$chip starts"
  fi
done

if [ "${#FAILED[@]}" -gt 0 ]; then
  echo "[test-old-cpu] zinc-gpui uses instructions these processors do not have: ${FAILED[*]}" >&2
  exit 1
fi
