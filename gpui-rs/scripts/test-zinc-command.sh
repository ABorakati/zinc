#!/usr/bin/env bash
# Installs the packages in <dir> the way a person does and runs `zinc` from a terminal. On Linux it also checks that a
# start updates the browser extension's folder. For a throwaway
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
  test -f /Applications/Zinc.app/Contents/MacOS/connector/extension/manifest.json
  check "installer package"
  pkill -f Zinc.app/Contents/MacOS/zinc-gpui || true
  exit 0
fi

# What Zinc does at its start: it makes the link, and updates an old copy of the browser extension.
export PATH="$HOME/.local/bin:$PATH"
start_zinc() {
  local extension="$ZN_DATA_DIR/zinc-browser-extension"
  rm -rf "$HOME/.local/bin/zinc" "$extension"
  mkdir -p "$extension"
  echo '{"version":"0.0.0","old":true}' > "$extension/manifest.json"
  timeout 60 xvfb-run -a "$1" --db "$TMP/library.sqlite" > "$TMP/zinc.log" 2>&1 &
  local pid=$!
  for _ in $(seq 250); do
    [ -L "$HOME/.local/bin/zinc" ] && ! grep -q '"old"' "$extension/manifest.json" && break
    sleep 0.2
  done
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  [ -L "$HOME/.local/bin/zinc" ] || { echo "Zinc made no link" >&2; tail -n 40 "$TMP/zinc.log" >&2; exit 1; }
  grep -q '"manifest_version"' "$extension/manifest.json" && [ -f "$extension/background.js" ] \
    || { echo "Zinc did not update the browser extension" >&2; ls -R "$extension" >&2; tail -n 40 "$TMP/zinc.log" >&2; exit 1; }
}
mkdir "$TMP/tar"
tar -C "$TMP/tar" -xzf "$DIR"/Zinc-*-linux-*.tar.gz
test -f "$(ls -d "$TMP"/tar/*/connector/extension)/manifest.json"
start_zinc "$(ls "$TMP"/tar/*/zinc-gpui)"
check "tar.gz"

cp "$DIR"/Zinc-linux-*.AppImage "$TMP/Zinc.AppImage"
chmod +x "$TMP/Zinc.AppImage"
start_zinc "$TMP/Zinc.AppImage"
[ "$(readlink "$HOME/.local/bin/zinc")" = "$TMP/Zinc.AppImage" ]
check "AppImage"
rm -f "$HOME/.local/bin/zinc"
