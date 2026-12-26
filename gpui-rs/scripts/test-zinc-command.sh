#!/usr/bin/env bash
# Installs the packages in <dir> the way a person does and runs `zinc` from a terminal. For a throwaway
# computer such as a GitHub runner: it writes to ~/.local/bin (Linux) or installs Zinc (macOS).
#   bash gpui-rs/scripts/test-zinc-command.sh gpui-rs/dist/release
set -euo pipefail

DIR="$(cd "${1:?usage: $0 <folder with the packages>}" && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
export ZN_DATA_DIR="$TMP/data"
: > "$TMP/library.sqlite"

# Starts `zinc` by name and expects an answer that only Zinc itself can give.
check() {
  local found
  found="$(command -v zinc)"
  echo "[zinc-command] $1: $found -> $(readlink "$found" || true)"
  zinc --library-file "$TMP/library.sqlite" list-libraries | tee "$TMP/answer.json"
  grep -q '"My Library"' "$TMP/answer.json"
}

if [ "$(uname -s)" = Darwin ]; then
  sudo installer -pkg "$DIR"/*-Setup.pkg -target /
  export PATH="/usr/local/bin:$PATH"
  [ "$(readlink /usr/local/bin/zinc)" = /Applications/Zinc.app/Contents/MacOS/zinc ]
  check "installer package"
  pkill -f Zinc.app/Contents/MacOS/zinc-gpui || true
  exit 0
fi

# The link that Zinc makes at its start, then the command through that link.
export PATH="$HOME/.local/bin:$PATH"
start_zinc() {
  rm -f "$HOME/.local/bin/zinc"
  timeout 20 xvfb-run -a "$1" --demo > "$TMP/zinc.log" 2>&1 &
  local pid=$!
  for _ in $(seq 100); do
    [ -L "$HOME/.local/bin/zinc" ] && break
    sleep 0.2
  done
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  [ -L "$HOME/.local/bin/zinc" ] || { echo "Zinc made no link" >&2; tail -n 40 "$TMP/zinc.log" >&2; exit 1; }
}
mkdir "$TMP/tar"
tar -C "$TMP/tar" -xzf "$DIR"/Zinc-*-linux-*.tar.gz
start_zinc "$(ls "$TMP"/tar/*/zinc-gpui)"
check "tar.gz"

cp "$DIR"/Zinc-linux-*.AppImage "$TMP/Zinc.AppImage"
chmod +x "$TMP/Zinc.AppImage"
start_zinc "$TMP/Zinc.AppImage"
[ "$(readlink "$HOME/.local/bin/zinc")" = "$TMP/Zinc.AppImage" ]
check "AppImage"
rm -f "$HOME/.local/bin/zinc"
