#!/usr/bin/env bash
# Package the native Rust GPUI Zinc app for macOS (Zinc.app, .dmg, and .app.zip updater archive).
#
# Usage:
#   gpui-rs/scripts/package-macos.sh [--version <ver>] [--arch <arm64|x64>] [--offline] [--skip-build] [--out <dir>]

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
      echo "Usage: $0 [--version <ver>] [--arch <arm64|x64>] [--offline] [--skip-build] [--out <dir>]"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
  shift
done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GPUI_RS_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$GPUI_RS_ROOT/.." && pwd)"
BUNDLE_DIR="$GPUI_RS_ROOT/dist/zinc"

if [ -z "$OUT_DIR" ]; then
  OUT_DIR="$GPUI_RS_ROOT/dist/release"
fi

# 1. Resolve version, build stamp, and architecture
if [ -z "$VERSION" ]; then
  VERSION="$(awk -F'"' '/^version[[:space:]]*=/{print $2; exit}' "$GPUI_RS_ROOT/Cargo.toml")"
  [ -n "$VERSION" ] || VERSION="0.1.0"
fi
VERSION="${VERSION#v}"

if [ -z "$ARCH" ]; then
  case "$(uname -m)" in
    arm64|aarch64) ARCH="arm64" ;;
    *) ARCH="x64" ;;
  esac
fi

GIT_SHA="$(git -C "$REPO_ROOT" rev-parse --short=8 HEAD 2>/dev/null || echo "00000000")"
BUILD_DATE="$(date -u +%Y%m%d)"
BUILD_STAMP="${VERSION}+${GIT_SHA}-${BUILD_DATE}"
BUNDLE_VERSION="$(echo "$VERSION" | sed -E 's/[^0-9.]+/./g; s/^\.|\.$//g')"

echo "[package-macos] Version: $VERSION | Arch: $ARCH | Stamp: $BUILD_STAMP"

# 2. Build & stage standalone Bun-free/Node-free distribution
BUNDLE_ARGS=(--release)
[ "$OFFLINE" -eq 1 ] && BUNDLE_ARGS+=(--offline)
[ "$SKIP_BUILD" -eq 1 ] && BUNDLE_ARGS+=(--skip-build)
bash "$SCRIPT_DIR/bundle-standalone.sh" "${BUNDLE_ARGS[@]}"

if [ ! -f "$BUNDLE_DIR/zinc-gpui" ]; then
  echo "Error: expected binary not found at $BUNDLE_DIR/zinc-gpui" >&2
  exit 1
fi
if [ ! -f "$BUNDLE_DIR/zinc-cli" ]; then
  echo "Error: expected CLI binary not found at $BUNDLE_DIR/zinc-cli" >&2
  exit 1
fi

# 3. Assemble Zinc.app bundle
mkdir -p "$OUT_DIR"
STAGE_DIR="$OUT_DIR/stage-macos"
rm -rf "$STAGE_DIR"
APP_DIR="$STAGE_DIR/Zinc.app"
MACOS_DIR="$APP_DIR/Contents/MacOS"
RESOURCES_DIR="$APP_DIR/Contents/Resources"
mkdir -p "$MACOS_DIR" "$RESOURCES_DIR"

cp "$BUNDLE_DIR/zinc-gpui" "$MACOS_DIR/zinc-gpui"
chmod 755 "$MACOS_DIR/zinc-gpui"
cp "$BUNDLE_DIR/zinc-cli" "$MACOS_DIR/zinc-cli"
chmod 755 "$MACOS_DIR/zinc-cli"
for rt_lib in "$BUNDLE_DIR"/*.dylib*; do
  [ -f "$rt_lib" ] && cp -L "$rt_lib" "$MACOS_DIR/"
done
cp -R "$BUNDLE_DIR/vendor" "$RESOURCES_DIR/vendor"
printf '%s\n' "$BUILD_STAMP" > "$RESOURCES_DIR/version.txt"

# Build Zinc.icns from icon.png if sips & iconutil are available
ICON_PNG=""
for candidate in \
  "$GPUI_RS_ROOT/assets/icon.png"; do
  if [ -f "$candidate" ]; then
    ICON_PNG="$candidate"
    break
  fi
done
if [ -n "$ICON_PNG" ] && command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
  ICONSET_DIR="$OUT_DIR/Zinc.iconset"
  rm -rf "$ICONSET_DIR"
  mkdir -p "$ICONSET_DIR"
  for sz in 16 32 128 256 512; do
    sips -z "$sz" "$sz" "$ICON_PNG" --out "$ICONSET_DIR/icon_${sz}x${sz}.png" >/dev/null
    sz2=$((sz * 2))
    sips -z "$sz2" "$sz2" "$ICON_PNG" --out "$ICONSET_DIR/icon_${sz}x${sz}@2x.png" >/dev/null
  done
  iconutil -c icns "$ICONSET_DIR" -o "$RESOURCES_DIR/Zinc.icns"
  rm -rf "$ICONSET_DIR"
fi

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleDisplayName</key>
	<string>Zinc</string>
	<key>CFBundleExecutable</key>
	<string>zinc-gpui</string>
	<key>CFBundleIconFile</key>
	<string>Zinc</string>
	<key>CFBundleIdentifier</key>
	<string>org.zinc.app</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>Zinc</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>${VERSION}</string>
	<key>CFBundleURLTypes</key>
	<array>
		<dict>
			<key>CFBundleURLName</key>
			<string>org.zinc.app</string>
			<key>CFBundleURLSchemes</key>
			<array>
				<string>zinc</string>
			</array>
		</dict>
	</array>
	<key>CFBundleVersion</key>
	<string>${BUNDLE_VERSION}</string>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.productivity</string>
	<key>LSMinimumSystemVersion</key>
	<string>13.0</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSHumanReadableCopyright</key>
	<string>Apache-2.0. Not affiliated with the Zotero project.</string>
</dict>
</plist>
EOF

# 4. Code sign Zinc.app (Developer ID if ZN_MAC_SIGN_IDENTITY is set, else ad-hoc for Apple Silicon)
if command -v codesign >/dev/null 2>&1; then
  if [ -n "${ZN_MAC_SIGN_IDENTITY:-}" ]; then
    echo "[package-macos] Signing Zinc.app with Developer ID identity..."
    codesign --force --sign "$ZN_MAC_SIGN_IDENTITY" --options runtime --timestamp "$MACOS_DIR/zinc-cli"
    codesign --force --sign "$ZN_MAC_SIGN_IDENTITY" --options runtime --timestamp "$APP_DIR"
  else
    echo "[package-macos] Ad-hoc signing Zinc.app..."
    codesign --force --sign - "$MACOS_DIR/zinc-cli"
    codesign --force --sign - "$APP_DIR"
  fi
  codesign --verify --strict --verbose=2 "$APP_DIR"
fi

write_metadata() {
  local artifact="$1"
  local leaf
  leaf="$(basename "$artifact")"
  local sha
  if command -v shasum >/dev/null 2>&1; then
    sha="$(shasum -a 256 "$artifact" | awk '{print $1}')"
  else
    sha="$(sha256sum "$artifact" | awk '{print $1}')"
  fi
  printf '%s  %s\n' "$sha" "$leaf" > "${artifact}.sha256"
  printf '%s\n' "$BUILD_STAMP" > "${artifact}.version"
  echo "[package-macos] SHA-256 ($leaf): $sha"
}

# 5. Create updater archive: Zinc-<version>-<arch>.app.zip (preserving symlinks & signature)
ZIP_PATH="$OUT_DIR/Zinc-${VERSION}-${ARCH}.app.zip"
rm -f "$ZIP_PATH"
if command -v ditto >/dev/null 2>&1; then
  ditto -c -k --sequesterRsrc --keepParent "$APP_DIR" "$ZIP_PATH"
else
  (cd "$STAGE_DIR" && zip -qry "$ZIP_PATH" "Zinc.app")
fi
write_metadata "$ZIP_PATH"

# 6. Create compressed DMG with /Applications drag-install symlink
ln -s /Applications "$STAGE_DIR/Applications"
DMG_PATH="$OUT_DIR/Zinc-${VERSION}-${ARCH}.dmg"
rm -f "$DMG_PATH"
if command -v hdiutil >/dev/null 2>&1; then
  hdiutil create \
    -volname "Zinc" \
    -srcfolder "$STAGE_DIR" \
    -ov \
    -format UDZO \
    -fs HFS+ \
    "$DMG_PATH"
  write_metadata "$DMG_PATH"
else
  echo "[package-macos] Warning: hdiutil not available; skipped .dmg creation." >&2
fi

rm -rf "$STAGE_DIR"

echo ""
echo "[package-macos] SUCCESS: macOS release artifacts written to $OUT_DIR"
