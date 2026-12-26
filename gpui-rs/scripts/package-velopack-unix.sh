#!/usr/bin/env bash
# Package the native Rust GPUI Zinc app for macOS (arm64/x64) and Linux (x64/arm64) using Velopack (`vpk`).
#
# Usage:
#   gpui-rs/scripts/package-velopack-unix.sh \
#     [--version <ver>] [--arch <arm64|x64>] [--offline] [--skip-build] \
#     [--download-github <repoUrl>] [--release-notes <path>] [--out <dir>]

set -euo pipefail

VERSION="${ZN_RELEASE:-}"
ARCH=""
OFFLINE=0
SKIP_BUILD=0
DOWNLOAD_REPO=""
RELEASE_NOTES=""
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
    --download-github)
      DOWNLOAD_REPO="$2"
      shift
      ;;
    --release-notes)
      RELEASE_NOTES="$2"
      shift
      ;;
    --out)
      OUT_DIR="$2"
      shift
      ;;
    -h|--help)
      echo "Usage: $0 [--version <ver>] [--arch <arm64|x64>] [--offline] [--skip-build] [--download-github <repoUrl>] [--release-notes <path>] [--out <dir>]"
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

# 1. Resolve version, architecture, OS channel, and build stamp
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
else
  case "$ARCH" in
    arm64|aarch64) ARCH="arm64" ;;
    x64|x86_64|amd64) ARCH="x64" ;;
    *)
      echo "Error: unsupported --arch '$ARCH' (expected arm64 or x64)" >&2
      exit 1
      ;;
  esac
fi

OS_NAME="$(uname -s)"
case "$OS_NAME" in
  Darwin)
    CHANNEL="osx-${ARCH}"
    ;;
  Linux)
    CHANNEL="linux-${ARCH}"
    ;;
  *)
    echo "Error: unsupported OS '$OS_NAME' (expected Darwin or Linux)" >&2
    exit 1
    ;;
esac

GIT_SHA="$(git -C "$REPO_ROOT" rev-parse --short=8 HEAD 2>/dev/null || echo "00000000")"
BUILD_DATE="$(date -u +%Y%m%d)"
BUILD_STAMP="${ZN_BUILD_STAMP:-${VERSION}+${GIT_SHA}-${BUILD_DATE}}"
BUNDLE_VERSION="$(echo "$VERSION" | sed -E 's/[^0-9.]+/./g; s/^\.|\.$//g')"

export ZN_RELEASE="$VERSION"
export ZN_BUILD_STAMP="$BUILD_STAMP"

# 2. Locate Velopack CLI (`vpk`)
VPK_BIN=""
if command -v vpk >/dev/null 2>&1; then
  VPK_BIN="$(command -v vpk)"
elif [ -x "$HOME/.dotnet/tools/vpk" ]; then
  VPK_BIN="$HOME/.dotnet/tools/vpk"
else
  echo "Error: vpk was not found on PATH or at $HOME/.dotnet/tools/vpk. Install it with: dotnet tool install -g vpk" >&2
  exit 1
fi

echo "[package-velopack] OS: $OS_NAME | Arch: $ARCH | Version: $VERSION | Stamp: $BUILD_STAMP | vpk: $VPK_BIN"

# 3. Build & stage standalone Bun-free/Node-free distribution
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
if [ ! -f "$BUNDLE_DIR/zinc-host" ]; then
  echo "Error: expected connector host binary not found at $BUNDLE_DIR/zinc-host" >&2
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
  echo "[package-velopack] SHA-256 ($leaf): $sha"
}

# 4. Prepare clean output directory and optionally download previous Velopack release for deltas
rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

if [ -n "$DOWNLOAD_REPO" ]; then
  DL_ARGS=(
    download github
    --repoUrl "$DOWNLOAD_REPO"
    --channel "$CHANNEL"
    --outputDir "$OUT_DIR"
  )
  if [ -n "${GITHUB_TOKEN:-}" ]; then
    DL_ARGS+=(--token "$GITHUB_TOKEN")
  fi
  echo "[package-velopack] Checking previous Velopack releases from $DOWNLOAD_REPO (channel: $CHANNEL)..."
  if ! "$VPK_BIN" "${DL_ARGS[@]}"; then
    echo "[package-velopack] Warning: could not download previous Velopack release (expected if no prior Velopack release exists); continuing without delta base." >&2
  fi
fi

# 5. Stage app payload into gpui-rs/dist/velopack-stage
STAGE_DIR="$GPUI_RS_ROOT/dist/velopack-stage"
rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR"
cp "$BUNDLE_DIR/zinc-gpui" "$STAGE_DIR/zinc-gpui"
chmod 755 "$STAGE_DIR/zinc-gpui"
cp "$BUNDLE_DIR/zinc" "$STAGE_DIR/zinc"
chmod 755 "$STAGE_DIR/zinc"
for rt_lib in "$BUNDLE_DIR"/*.so* "$BUNDLE_DIR"/*.dylib*; do
  [ -f "$rt_lib" ] && cp -L "$rt_lib" "$STAGE_DIR/"
done
cp "$BUNDLE_DIR/zinc-host" "$STAGE_DIR/zinc-host"
chmod 755 "$STAGE_DIR/zinc-host"
cp -R "$BUNDLE_DIR/vendor" "$STAGE_DIR/vendor"
[ ! -d "$BUNDLE_DIR/connector" ] || cp -R "$BUNDLE_DIR/connector" "$STAGE_DIR/connector"
printf '%s\n' "$BUILD_STAMP" > "$STAGE_DIR/version.txt"

shopt -s nullglob

if [ "$OS_NAME" = "Darwin" ]; then
  META_DIR="$GPUI_RS_ROOT/dist/velopack-meta"
  rm -rf "$META_DIR"
  mkdir -p "$META_DIR"

  # Build Zinc.icns from icon.png via sips & iconutil
  ICON_PNG="$GPUI_RS_ROOT/assets/icon.png"
  ICON_ICNS="$META_DIR/Zinc.icns"
  if [ ! -f "$ICON_PNG" ]; then
    echo "Error: expected icon.png not found at $ICON_PNG" >&2
    exit 1
  fi
  ICONSET_DIR="$META_DIR/Zinc.iconset"
  mkdir -p "$ICONSET_DIR"
  for sz in 16 32 128 256 512; do
    sips -z "$sz" "$sz" "$ICON_PNG" --out "$ICONSET_DIR/icon_${sz}x${sz}.png" >/dev/null
    sz2=$((sz * 2))
    sips -z "$sz2" "$sz2" "$ICON_PNG" --out "$ICONSET_DIR/icon_${sz}x${sz}@2x.png" >/dev/null
  done
  iconutil -c icns "$ICONSET_DIR" -o "$ICON_ICNS"
  rm -rf "$ICONSET_DIR"
  if [ ! -s "$ICON_ICNS" ] || [ "$(head -c 4 "$ICON_ICNS")" != "icns" ]; then
    echo "Error: generated macOS icon at $ICON_ICNS is missing or invalid (expected 'icns' magic)" >&2
    exit 1
  fi

  INFO_PLIST="$META_DIR/Info.plist"
  cat > "$INFO_PLIST" <<EOF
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

  SIGN_IDENTITY="${ZN_MACOS_SIGN_IDENTITY:-${APPLE_SIGN_IDENTITY:-}}"
  if [ -z "$SIGN_IDENTITY" ] && command -v codesign >/dev/null 2>&1; then
    echo "[package-velopack] No signing identity set; ad-hoc signing staged binaries for Apple Silicon compatibility..."
    codesign --force --deep --sign - "$STAGE_DIR/zinc-gpui"
    codesign --force --deep --sign - "$STAGE_DIR/zinc"
    codesign --force --deep --sign - "$STAGE_DIR/zinc-host"
  fi

  PACK_ARGS=(
    pack
    --packId Zinc
    --packTitle Zinc
    --packVersion "$VERSION"
    --packDir "$STAGE_DIR"
    --mainExe zinc-gpui
    --icon "$ICON_ICNS"
    --plist "$INFO_PLIST"
    --runtime "osx-$ARCH"
    --channel "$CHANNEL"
    --outputDir "$OUT_DIR"
  )
  if [ -n "$SIGN_IDENTITY" ]; then
    PACK_ARGS+=(--signAppIdentity "$SIGN_IDENTITY")
  fi
  if [ -n "$RELEASE_NOTES" ] && [ -f "$RELEASE_NOTES" ]; then
    PACK_ARGS+=(--releaseNotes "$RELEASE_NOTES")
  fi

  echo "[package-velopack] Running: vpk ${PACK_ARGS[*]}"
  "$VPK_BIN" "${PACK_ARGS[@]}"
  rm -rf "$META_DIR"

  # Let the installer, which runs as an administrator, make the `zinc` command. Another
  # program's `zinc` stays; an install for one person only fails here and changes nothing.
  for pkg in "$OUT_DIR"/*.pkg; do
    if [ -n "$SIGN_IDENTITY" ] && pkgutil --check-signature "$pkg" >/dev/null 2>&1; then
      echo "Error: $pkg is signed, and adding the zinc command would break that" >&2
      exit 1
    fi
    PKG_TMP="$GPUI_RS_ROOT/dist/velopack-pkg-tmp"
    rm -rf "$PKG_TMP"
    pkgutil --expand "$pkg" "$PKG_TMP"
    POSTINSTALL="$(ls "$PKG_TMP"/*.pkg/Scripts/postinstall)"
    { head -n 1 "$POSTINSTALL"; cat <<'EOF'; tail -n +2 "$POSTINSTALL"; } > "$POSTINSTALL.new"
link=/usr/local/bin/zinc
case "$(readlink "$link" 2>/dev/null)" in
  */Zinc.app/Contents/MacOS/zinc) rm -f "$link" ;;
esac
if [ ! -e "$link" ] && [ ! -L "$link" ]; then
  mkdir -p /usr/local/bin && ln -s "$2/Zinc.app/Contents/MacOS/zinc" "$link"
fi 2>/dev/null
EOF
    mv "$POSTINSTALL.new" "$POSTINSTALL"
    chmod 755 "$POSTINSTALL"
    sh -n "$POSTINSTALL"
    rm -f "$pkg"
    pkgutil --flatten "$PKG_TMP" "$pkg"
    rm -rf "$PKG_TMP"
    echo "[package-velopack] The installer adds the zinc command: $pkg"
  done

  # Ensure any bundled .app inside portable zip archives carries an ad-hoc signature when unsigned
  # so macOS on Apple Silicon does not reject it on launch.
  if [ -z "$SIGN_IDENTITY" ] && command -v codesign >/dev/null 2>&1; then
    for app_bundle in "$OUT_DIR"/*.app; do
      codesign --force --deep --sign - "$app_bundle"
    done
    if command -v ditto >/dev/null 2>&1; then
      for zip_artifact in "$OUT_DIR"/*.zip; do
        SIGN_TMP="$GPUI_RS_ROOT/dist/velopack-codesign-tmp"
        rm -rf "$SIGN_TMP"
        mkdir -p "$SIGN_TMP"
        ditto -x -k "$zip_artifact" "$SIGN_TMP"
        SIGNED_ANY=0
        for app_bundle in "$SIGN_TMP"/*.app; do
          codesign --force --deep --sign - "$app_bundle"
          SIGNED_ANY=1
        done
        if [ "$SIGNED_ANY" -eq 1 ]; then
          rm -f "$zip_artifact"
          ditto -c -k --sequesterRsrc "$SIGN_TMP" "$zip_artifact"
        fi
        rm -rf "$SIGN_TMP"
      done
    fi
  fi

  if [ ! -f "$OUT_DIR/releases.${CHANNEL}.json" ]; then
    echo "Error: expected Velopack feed not found at $OUT_DIR/releases.${CHANNEL}.json" >&2
    exit 1
  fi
  FULL_NUPKGS=("$OUT_DIR"/*-full.nupkg)
  if [ "${#FULL_NUPKGS[@]}" -eq 0 ]; then
    echo "Error: expected Velopack full package (*-full.nupkg) not found in $OUT_DIR" >&2
    exit 1
  fi

  # Verify the packaged macOS .app bundle declares CFBundleIconFile and ships a valid matching .icns
  # inside Contents/Resources/ (so macOS Dock/Finder never falls back to a generic icon).
  verify_macos_app_icon() {
    local app_bundle="$1"
    local plist="$app_bundle/Contents/Info.plist"
    if [ ! -f "$plist" ]; then
      echo "Error: macOS bundle missing Info.plist: $app_bundle" >&2
      exit 1
    fi
    local icon_file
    icon_file="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIconFile' "$plist" 2>/dev/null || true)"
    if [ -z "$icon_file" ]; then
      echo "Error: CFBundleIconFile missing in $plist" >&2
      exit 1
    fi
    local res_dir="$app_bundle/Contents/Resources"
    local resolved=""
    if [ -f "$res_dir/$icon_file" ]; then
      resolved="$res_dir/$icon_file"
    elif [ -f "$res_dir/${icon_file}.icns" ]; then
      resolved="$res_dir/${icon_file}.icns"
    fi
    if [ -z "$resolved" ] || [ ! -s "$resolved" ] || [ "$(head -c 4 "$resolved")" != "icns" ]; then
      echo "Error: macOS bundle icon '$icon_file' missing or invalid in $res_dir (found: $(ls -1 "$res_dir" 2>/dev/null | tr '\n' ' '))" >&2
      exit 1
    fi
    echo "[package-velopack] Verified macOS .app icon: $resolved (CFBundleIconFile=$icon_file)"
  }

  VERIFIED_MACOS_APP=0
  for app_bundle in "$OUT_DIR"/*.app; do
    verify_macos_app_icon "$app_bundle"
    VERIFIED_MACOS_APP=1
  done
  if [ "$VERIFIED_MACOS_APP" -eq 0 ] && command -v ditto >/dev/null 2>&1; then
    for zip_artifact in "$OUT_DIR"/*.zip; do
      VERIFY_TMP="$GPUI_RS_ROOT/dist/velopack-icon-verify-tmp"
      rm -rf "$VERIFY_TMP"
      mkdir -p "$VERIFY_TMP"
      ditto -x -k "$zip_artifact" "$VERIFY_TMP"
      for app_bundle in "$VERIFY_TMP"/*.app; do
        verify_macos_app_icon "$app_bundle"
        VERIFIED_MACOS_APP=1
      done
      rm -rf "$VERIFY_TMP"
    done
  fi
  if [ "$VERIFIED_MACOS_APP" -eq 0 ]; then
    echo "Error: could not locate packaged macOS .app bundle to verify icon" >&2
    exit 1
  fi

  for artifact in "$OUT_DIR"/*.pkg "$OUT_DIR"/*.zip; do
    write_metadata "$artifact"
  done

  echo ""
  echo "[package-velopack] SUCCESS: macOS Velopack release artifacts written to $OUT_DIR"
else
  ICON_PNG="$GPUI_RS_ROOT/assets/icon.png"
  if [ ! -f "$ICON_PNG" ]; then
    echo "Error: expected icon.png not found at $ICON_PNG" >&2
    exit 1
  fi

  # Assemble a complete .AppDir so vpk uses our org.zinc.app.desktop (with
  # StartupWMClass=org.zinc.app and Icon=org.zinc.app) and standard hicolor
  # 256x256 PNG icon instead of generating Zinc.desktop (StartupWMClass=Zinc).
  # Verified against vpk 1.2.161 (Velopack.Packaging.Unix.dll): when --packDir
  # ends in .AppDir, LinuxPackCommandRunner.PreprocessPackDir copies our AppDir
  # and still locates usr/bin/zinc-gpui, writes sq.version, and injects UpdateNix
  # afterwards so Linux Velopack auto-updates work identically.
  APPDIR="$GPUI_RS_ROOT/dist/Zinc.AppDir"
  rm -rf "$APPDIR"
  mkdir -p \
    "$APPDIR/usr/bin" \
    "$APPDIR/usr/share/applications" \
    "$APPDIR/usr/share/icons/hicolor/256x256/apps"

  cp "$BUNDLE_DIR/zinc-gpui" "$APPDIR/usr/bin/zinc-gpui"
  chmod 755 "$APPDIR/usr/bin/zinc-gpui"
  cp "$BUNDLE_DIR/zinc" "$APPDIR/usr/bin/zinc"
  chmod 755 "$APPDIR/usr/bin/zinc"
  for rt_lib in "$BUNDLE_DIR"/*.so*; do
    [ -f "$rt_lib" ] && cp -L "$rt_lib" "$APPDIR/usr/bin/"
  done
  cp "$BUNDLE_DIR/zinc-host" "$APPDIR/usr/bin/zinc-host"
  chmod 755 "$APPDIR/usr/bin/zinc-host"
  cp -R "$BUNDLE_DIR/vendor" "$APPDIR/usr/bin/vendor"
  [ ! -d "$BUNDLE_DIR/connector" ] || cp -R "$BUNDLE_DIR/connector" "$APPDIR/usr/bin/connector"
  printf '%s\n' "$BUILD_STAMP" > "$APPDIR/usr/bin/version.txt"

  cat > "$APPDIR/org.zinc.app.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Zinc
GenericName=Reference Manager
Comment=A fast reference manager that works with your Zotero library
X-AppImage-Version=${VERSION}
Exec=zinc-gpui %U
Icon=org.zinc.app
Terminal=false
Categories=Office;Education;Science;
Keywords=zotero;references;citations;bibliography;pdf;
StartupWMClass=org.zinc.app
MimeType=x-scheme-handler/zinc;
EOF
  cp "$APPDIR/org.zinc.app.desktop" "$APPDIR/usr/share/applications/org.zinc.app.desktop"
  cp "$APPDIR/org.zinc.app.desktop" "$STAGE_DIR/org.zinc.app.desktop"

  cp "$ICON_PNG" "$APPDIR/org.zinc.app.png"
  cp "$ICON_PNG" "$APPDIR/.DirIcon"
  cp "$ICON_PNG" "$APPDIR/usr/share/icons/hicolor/256x256/apps/org.zinc.app.png"

  # Verify Linux AppDir desktop entry + icon files before handing to vpk
  for desk_file in "$APPDIR/org.zinc.app.desktop" "$APPDIR/usr/share/applications/org.zinc.app.desktop"; do
    if ! grep -qx 'StartupWMClass=org.zinc.app' "$desk_file" || ! grep -qx 'Icon=org.zinc.app' "$desk_file"; then
      echo "Error: Linux desktop file $desk_file missing StartupWMClass=org.zinc.app or Icon=org.zinc.app" >&2
      exit 1
    fi
  done
  for png_file in \
    "$APPDIR/org.zinc.app.png" \
    "$APPDIR/.DirIcon" \
    "$APPDIR/usr/share/icons/hicolor/256x256/apps/org.zinc.app.png"; do
    if [ ! -s "$png_file" ] || [ "$(od -An -tx1 -N4 "$png_file" | tr -d ' \n')" != "89504e47" ]; then
      echo "Error: Linux AppDir icon missing or invalid PNG: $png_file" >&2
      exit 1
    fi
  done
  echo "[package-velopack] Verified Linux AppDir desktop entry and PNG icons"

  cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
# Started through a link called `zinc`: the command line (zn-gpui-app's command_link.rs).
if [ "$(basename "${ARGV0:-}")" = zinc ] && [ "$(basename "${APPIMAGE:-}")" != zinc ]; then
  HERE="$(dirname "$(readlink -f "$0")")"
  export LD_LIBRARY_PATH="${HERE}/usr/bin${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  exec "${HERE}/usr/bin/zinc" "$@"
fi
if [ -n "${APPIMAGE:-}" ] && [ -n "${APPDIR:-}" ]; then
  MD5=$(printf '%s' "file://$APPIMAGE" | md5sum | cut -d' ' -f1)
  mkdir -p "$HOME/.cache/thumbnails/normal" "$HOME/.cache/thumbnails/large" >/dev/null 2>&1 || true
  cp "$APPDIR/org.zinc.app.png" "$HOME/.cache/thumbnails/normal/$MD5.png" >/dev/null 2>&1 || true
  cp "$APPDIR/org.zinc.app.png" "$HOME/.cache/thumbnails/large/$MD5.png" >/dev/null 2>&1 || true
  xdg-icon-resource forceupdate >/dev/null 2>&1 || true
fi
HERE="$(dirname "$(readlink -f "$0")")"
export PATH="${HERE}/usr/bin:${PATH}"
export LD_LIBRARY_PATH="${HERE}/usr/bin${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "${HERE}/usr/bin/zinc-gpui" "$@"
EOF
  chmod 755 "$APPDIR/AppRun"

  PACK_ARGS=(
    pack
    --packId Zinc
    --packTitle Zinc
    --packVersion "$VERSION"
    --packDir "$APPDIR"
    --mainExe zinc-gpui
    --icon "$ICON_PNG"
    --categories "Office;Education;Science;"
    --runtime "linux-${ARCH}"
    --channel "$CHANNEL"
    --outputDir "$OUT_DIR"
  )
  if [ -n "$RELEASE_NOTES" ] && [ -f "$RELEASE_NOTES" ]; then
    PACK_ARGS+=(--releaseNotes "$RELEASE_NOTES")
  fi

  echo "[package-velopack] Running: vpk ${PACK_ARGS[*]}"
  "$VPK_BIN" "${PACK_ARGS[@]}"
  rm -rf "$APPDIR"

  if [ ! -f "$OUT_DIR/releases.${CHANNEL}.json" ]; then
    echo "Error: expected Velopack feed not found at $OUT_DIR/releases.${CHANNEL}.json" >&2
    exit 1
  fi
  FULL_NUPKGS=("$OUT_DIR"/*-full.nupkg)
  if [ "${#FULL_NUPKGS[@]}" -eq 0 ]; then
    echo "Error: expected Velopack full package (*-full.nupkg) not found in $OUT_DIR" >&2
    exit 1
  fi

  # Also build portable Linux tarball (.tar.gz) from the staged payload
  TAR_PARENT="$GPUI_RS_ROOT/dist/velopack-tar"
  TAR_DIR="$TAR_PARENT/zinc-${VERSION}-linux-${ARCH}"
  rm -rf "$TAR_PARENT"
  mkdir -p "$TAR_DIR"
  cp -R "$STAGE_DIR"/. "$TAR_DIR/"

  TAR_PATH="$OUT_DIR/Zinc-${VERSION}-linux-${ARCH}.tar.gz"
  rm -f "$TAR_PATH"
  tar -C "$TAR_PARENT" -czf "$TAR_PATH" "zinc-${VERSION}-linux-${ARCH}"
  rm -rf "$TAR_PARENT"

  for artifact in "$OUT_DIR"/*.AppImage "$OUT_DIR"/*.tar.gz; do
    write_metadata "$artifact"
  done

  echo ""
  echo "[package-velopack] SUCCESS: Linux Velopack release artifacts written to $OUT_DIR"
fi
