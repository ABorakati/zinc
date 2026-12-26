#!/usr/bin/env bash
# Installs the packages in <dir> the way a person does and runs `zinc` from a terminal. The command is an option: no
# install or start may add it, but a start corrects the link of a person who has it. On Linux it also checks that a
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
  [ ! -L /usr/local/bin/zinc ] || { echo "The installer added the zinc command unasked" >&2; exit 1; }
  mkdir "$TMP/bin"
  ln -s /Applications/Zinc.app/Contents/MacOS/zinc "$TMP/bin/zinc"
  export PATH="$TMP/bin:$PATH"
  test -f /Applications/Zinc.app/Contents/MacOS/connector/extension/manifest.json
  check "installer package"
  pkill -f Zinc.app/Contents/MacOS/zinc-gpui || true
  exit 0
fi

# Starts Zinc and waits until it has updated an old copy of the browser extension.
LINK="$HOME/.local/bin/zinc"
RECORD="${XDG_CONFIG_HOME:-$HOME/.config}/zotero-next-gpui/command-link"
export PATH="$HOME/.local/bin:$PATH"
start_zinc() {
  local extension="$ZN_DATA_DIR/zinc-browser-extension"
  rm -rf "$extension"
  mkdir -p "$extension"
  echo '{"version":"0.0.0","old":true}' > "$extension/manifest.json"
  timeout 60 xvfb-run -a "$1" --db "$TMP/library.sqlite" > "$TMP/zinc.log" 2>&1 &
  local pid=$!
  for _ in $(seq 250); do
    grep -q '"old"' "$extension/manifest.json" || break
    sleep 0.2
  done
  sleep 1
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  grep -q '"manifest_version"' "$extension/manifest.json" && [ -f "$extension/background.js" ] \
    || { echo "Zinc did not update the browser extension" >&2; ls -R "$extension" >&2; tail -n 40 "$TMP/zinc.log" >&2; exit 1; }
}

# Starts Zinc without the command, then with a link that an older copy of Zinc made.
try() {
  local target="${3:-$2}"
  rm -f "$LINK" "$RECORD"
  start_zinc "$2"
  [ ! -L "$LINK" ] || { echo "Zinc added the command unasked" >&2; exit 1; }
  mkdir -p "$(dirname "$LINK")" "$(dirname "$RECORD")"
  ln -s /old/Zinc.AppImage "$LINK"
  printf %s /old/Zinc.AppImage > "$RECORD"
  start_zinc "$2"
  [ "$(readlink "$LINK")" = "$target" ] || { echo "Zinc did not correct the link: $(readlink "$LINK")" >&2; exit 1; }
  check "$1"
}
mkdir "$TMP/tar"
tar -C "$TMP/tar" -xzf "$DIR"/Zinc-*-linux-*.tar.gz
test -f "$(ls -d "$TMP"/tar/*/connector/extension)/manifest.json"
try "tar.gz" "$(ls "$TMP"/tar/*/zinc-gpui)" "$(ls "$TMP"/tar/*/zinc)"

cp "$DIR"/Zinc-linux-*.AppImage "$TMP/Zinc.AppImage"
chmod +x "$TMP/Zinc.AppImage"
try "AppImage" "$TMP/Zinc.AppImage"
rm -f "$LINK" "$RECORD"
