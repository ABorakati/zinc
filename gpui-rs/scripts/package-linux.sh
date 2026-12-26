#!/usr/bin/env bash
# Package the native Rust GPUI Zinc app for Linux (x64/arm64 AppImage + portable .tar.gz).
#
# Usage:
#   gpui-rs/scripts/package-linux.sh [--version <ver>] [--arch <x64|arm64>] [--offline] [--skip-build] [--out <dir>]

set -euo pipefail

VERSION="${ZN_RELEASE:-}"
ARCH=""
OFFLINE=0
SKIP_BUILD=0
OUT_DIR=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      VERSION="$2"
      shift
      ;;
    --arch)
      ARCH="$2"
      shift
      ;;
    --offline)
      OFFLINE=1
      ;;
    --skip-build)
      SKIP_BUILD=1
      ;;
    --out)
      OUT_DIR="$2"
      shift
      ;;
    -h|--help)
      echo "Usage: $0 [--version <ver>] [--arch <x64|arm64>] [--offline] [--skip-build] [--out <dir>]"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
  shift
done

if [ -z "$ARCH" ]; then
  case "$(uname -m)" in
    arm64|aarch64) ARCH="arm64" ;;
    *) ARCH="x64" ;;
  esac
else
  case "$ARCH" in
    arm64|aarch64) ARCH="arm64" ;;
    x64|x86_64|amd64) ARCH="x64" ;;
    *)
      echo "Error: unsupported --arch '$ARCH' (expected x64 or arm64)" >&2
      exit 1
      ;;
  esac
fi

if [ "$ARCH" = "arm64" ]; then
  APPIMAGE_ARCH="aarch64"
else
  APPIMAGE_ARCH="x86_64"
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GPUI_RS_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$GPUI_RS_ROOT/.." && pwd)"
BUNDLE_DIR="$GPUI_RS_ROOT/dist/zinc"

if [ -z "$OUT_DIR" ]; then
  OUT_DIR="$GPUI_RS_ROOT/dist/release"
fi

# 1. Resolve version and build stamp
if [ -z "$VERSION" ]; then
  VERSION="$(awk -F'"' '/^version[[:space:]]*=/{print $2; exit}' "$GPUI_RS_ROOT/Cargo.toml")"
  [ -n "$VERSION" ] || VERSION="0.1.0"
fi
VERSION="${VERSION#v}"

GIT_SHA="$(git -C "$REPO_ROOT" rev-parse --short=8 HEAD 2>/dev/null || echo "00000000")"
BUILD_DATE="$(date -u +%Y%m%d)"
BUILD_STAMP="${VERSION}+${GIT_SHA}-${BUILD_DATE}"

echo "[package-linux] Arch: $ARCH ($APPIMAGE_ARCH) | Version: $VERSION | Stamp: $BUILD_STAMP"

# 2. Build & stage standalone Bun-free/Node-free distribution
BUNDLE_ARGS=(--release)
[ "$OFFLINE" -eq 1 ] && BUNDLE_ARGS+=(--offline)
[ "$SKIP_BUILD" -eq 1 ] && BUNDLE_ARGS+=(--skip-build)
bash "$SCRIPT_DIR/bundle-standalone.sh" "${BUNDLE_ARGS[@]}"

if [ ! -f "$BUNDLE_DIR/zinc-gpui" ]; then
  echo "Error: expected binary not found at $BUNDLE_DIR/zinc-gpui" >&2
  exit 1
fi
if [ ! -f "$BUNDLE_DIR/zinc" ]; then
  echo "Error: expected CLI binary not found at $BUNDLE_DIR/zinc" >&2
  exit 1
fi

write_metadata() {
  local artifact="$1"
  local leaf
  leaf="$(basename "$artifact")"
  local sha
  if command -v sha256sum >/dev/null 2>&1; then
    sha="$(sha256sum "$artifact" | awk '{print $1}')"
  else
    sha="$(shasum -a 256 "$artifact" | awk '{print $1}')"
  fi
  printf '%s  %s\n' "$sha" "$leaf" > "${artifact}.sha256"
  printf '%s\n' "$BUILD_STAMP" > "${artifact}.version"
  echo "[package-linux] SHA-256 ($leaf): $sha"
}

# 3. Assemble AppDir (FHS layout: usr/bin/zinc-gpui + usr/share/zinc/vendor/)
mkdir -p "$OUT_DIR"
APPDIR="$OUT_DIR/Zinc.AppDir"
rm -rf "$APPDIR"
mkdir -p \
  "$APPDIR/usr/bin" \
  "$APPDIR/usr/share/zinc" \
  "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/256x256/apps"

cp "$BUNDLE_DIR/zinc-gpui" "$APPDIR/usr/bin/zinc-gpui"
chmod 755 "$APPDIR/usr/bin/zinc-gpui"
cp "$BUNDLE_DIR/zinc" "$APPDIR/usr/bin/zinc"
chmod 755 "$APPDIR/usr/bin/zinc"
for rt_lib in "$BUNDLE_DIR"/*.so*; do
  [ -f "$rt_lib" ] && cp -L "$rt_lib" "$APPDIR/usr/bin/"
done
cp -R "$BUNDLE_DIR/vendor" "$APPDIR/usr/share/zinc/vendor"
printf '%s\n' "$BUILD_STAMP" > "$APPDIR/usr/share/zinc/version.txt"

cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
export ZN_VENDOR_DIR="$HERE/usr/share/zinc/vendor"
export LD_LIBRARY_PATH="$HERE/usr/bin${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
# Started through a link called `zinc`: the command line (zn-engine-ctl's terminal_command.rs).
if [ "$(basename "${ARGV0:-}")" = zinc ] && [ "$(basename "${APPIMAGE:-}")" != zinc ]; then
  exec "$HERE/usr/bin/zinc" "$@"
fi
exec "$HERE/usr/bin/zinc-gpui" "$@"
EOF
chmod 755 "$APPDIR/AppRun"

cat > "$APPDIR/org.zinc.app.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Zinc
GenericName=Reference Manager
Comment=A fast reference manager that works with your Zotero library
Exec=zinc-gpui %U
Icon=org.zinc.app
Terminal=false
Categories=Office;Education;Science;
Keywords=zotero;references;citations;bibliography;pdf;
StartupWMClass=org.zinc.app
MimeType=x-scheme-handler/zinc;
EOF
cp "$APPDIR/org.zinc.app.desktop" "$APPDIR/usr/share/applications/org.zinc.app.desktop"

ICON_PNG=""
for candidate in \
  "$GPUI_RS_ROOT/assets/icon.png"; do
  if [ -f "$candidate" ]; then
    ICON_PNG="$candidate"
    break
  fi
done
if [ -n "$ICON_PNG" ]; then
  cp "$ICON_PNG" "$APPDIR/org.zinc.app.png"
  cp "$ICON_PNG" "$APPDIR/usr/share/icons/hicolor/256x256/apps/org.zinc.app.png"
  ln -sf "org.zinc.app.png" "$APPDIR/.DirIcon"
fi

# 4. Build AppImage if appimagetool is available (no FUSE required via --appimage-extract-and-run)
APPIMAGETOOL="${ZN_APPIMAGETOOL:-}"
if [ -z "$APPIMAGETOOL" ] && command -v appimagetool >/dev/null 2>&1; then
  APPIMAGETOOL="$(command -v appimagetool)"
fi

if [ -n "$APPIMAGETOOL" ]; then
  APPIMAGE_PATH="$OUT_DIR/Zinc-${VERSION}-${APPIMAGE_ARCH}.AppImage"
  rm -f "$APPIMAGE_PATH"
  echo "[package-linux] Building AppImage via $APPIMAGETOOL..."
  ARCH="$APPIMAGE_ARCH" "$APPIMAGETOOL" --appimage-extract-and-run --no-appstream "$APPDIR" "$APPIMAGE_PATH"
  chmod 755 "$APPIMAGE_PATH"
  write_metadata "$APPIMAGE_PATH"
else
  echo "[package-linux] appimagetool not found (set ZN_APPIMAGETOOL or install appimagetool); skipping .AppImage."
fi

# 5. Build portable Linux tarball (.tar.gz)
TAR_STAGE="$OUT_DIR/zinc-${VERSION}-linux-${ARCH}"
rm -rf "$TAR_STAGE"
mkdir -p "$TAR_STAGE"
cp "$BUNDLE_DIR/zinc-gpui" "$TAR_STAGE/zinc-gpui"
chmod 755 "$TAR_STAGE/zinc-gpui"
cp "$BUNDLE_DIR/zinc" "$TAR_STAGE/zinc"
chmod 755 "$TAR_STAGE/zinc"
for rt_lib in "$BUNDLE_DIR"/*.so*; do
  [ -f "$rt_lib" ] && cp -L "$rt_lib" "$TAR_STAGE/"
done
cp -R "$BUNDLE_DIR/vendor" "$TAR_STAGE/vendor"
printf '%s\n' "$BUILD_STAMP" > "$TAR_STAGE/version.txt"
cp "$APPDIR/org.zinc.app.desktop" "$TAR_STAGE/org.zinc.app.desktop"

TAR_PATH="$OUT_DIR/Zinc-${VERSION}-linux-${ARCH}.tar.gz"
rm -f "$TAR_PATH"
tar -C "$OUT_DIR" -czf "$TAR_PATH" "zinc-${VERSION}-linux-${ARCH}"
write_metadata "$TAR_PATH"

rm -rf "$TAR_STAGE" "$APPDIR"

echo ""
echo "[package-linux] SUCCESS: Linux release artifacts written to $OUT_DIR"
