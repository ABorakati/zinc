#!/usr/bin/env bash
# End-to-end macOS & Linux Velopack update verifier using real `vpk` and real `UpdateMac`/`UpdateNix`.
#
# Builds a tiny standalone Rust probe app (linking the exact `velopack` crate version declared in
# `gpui-rs/Cargo.toml`) at versions 0.5.5 and 0.6.0, packs both into a single throwaway releases
# directory with `vpk pack` (generating real full + delta `.nupkg` packages, `releases.<ch>.json`,
# and real Velopack `UpdateMac`/`UpdateNix`), extracts/copies 0.5.5 into a temp directory (never
# touching `/Applications` or user data), runs 0.5.5 against the local 0.6.0 releases directory,
# and exits non-zero unless the updated installed app reports version 0.6.0.
#
# Usage:
#   gpui-rs/scripts/test-velopack-e2e.sh [--offline] [--keep-temp] [--timeout <sec>]
#     [--version1 <ver>] [--version2 <ver>] [--probe-055 <bin>] [--probe-060 <bin>]

set -euo pipefail

VERSION1="0.5.5"
VERSION2="0.6.0"
PACK_ID="ZincE2EProbe"
PACK_TITLE="Zinc E2E Probe"
PROBE_055=""
PROBE_060=""
TIMEOUT_SEC=90
OFFLINE=0
KEEP_TEMP=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version1)
      VERSION1="$2"
      shift
      ;;
    --version2)
      VERSION2="$2"
      shift
      ;;
    --probe-055)
      PROBE_055="$2"
      shift
      ;;
    --probe-060)
      PROBE_060="$2"
      shift
      ;;
    --timeout)
      TIMEOUT_SEC="$2"
      shift
      ;;
    --offline)
      OFFLINE=1
      ;;
    --keep-temp)
      KEEP_TEMP=1
      ;;
    -h|--help)
      echo "Usage: $0 [--offline] [--keep-temp] [--timeout <sec>] [--version1 <ver>] [--version2 <ver>] [--probe-055 <bin>] [--probe-060 <bin>]"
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
ICON_PNG="$GPUI_RS_ROOT/assets/icon.png"

OS_NAME="$(uname -s)"
case "$(uname -m)" in
  arm64|aarch64) ARCH="arm64" ;;
  *) ARCH="x64" ;;
esac

case "$OS_NAME" in
  Darwin)
    CHANNEL="osx-${ARCH}"
    RUNTIME="osx-${ARCH}"
    ;;
  Linux)
    CHANNEL="linux-${ARCH}"
    RUNTIME="linux-${ARCH}"
    ;;
  *)
    echo "Error: unsupported OS '$OS_NAME' (expected Darwin or Linux)" >&2
    exit 1
    ;;
esac

# 1. Locate real `vpk` CLI
VPK_BIN=""
if command -v vpk >/dev/null 2>&1; then
  VPK_BIN="$(command -v vpk)"
elif [ -x "$HOME/.dotnet/tools/vpk" ]; then
  VPK_BIN="$HOME/.dotnet/tools/vpk"
else
  echo "Error: vpk was not found on PATH or at $HOME/.dotnet/tools/vpk. Install it with: dotnet tool install -g vpk" >&2
  exit 1
fi

WORK_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/zn-velopack-e2e.XXXXXX")"
RELEASES_DIR="$WORK_ROOT/releases"
STAGE1="$WORK_ROOT/stage-v1"
STAGE2="$WORK_ROOT/stage-v2"
INSTALL_DIR="$WORK_ROOT/install"
FAKE_HOME="$WORK_ROOT/home"
RECEIPT_PATH="$WORK_ROOT/update-receipt.txt"

cleanup() {
  if [ "$OS_NAME" = "Linux" ]; then
    rm -rf "/var/tmp/velopack/${PACK_ID}" >/dev/null 2>&1 || true
  fi
  if [ "$KEEP_TEMP" -eq 1 ]; then
    echo "[test-velopack-e2e] Keeping temp dir: $WORK_ROOT"
  else
    rm -rf "$WORK_ROOT" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

mkdir -p "$RELEASES_DIR" "$STAGE1" "$STAGE2" "$INSTALL_DIR" "$FAKE_HOME"

build_probe() {
  local ver="$1"
  local out_bin="$2"
  local crate_dir="$3"
  local target_dir="$4"
  local cargo_args=(build --manifest-path "$crate_dir/Cargo.toml" --target-dir "$target_dir")
  if [ "$OFFLINE" -eq 1 ]; then
    cargo_args+=(--offline)
  fi
  echo "[test-velopack-e2e] Building probe v${ver}..."
  PROBE_VERSION="$ver" cargo "${cargo_args[@]}"
  cp "$target_dir/debug/zinc-e2e-probe" "$out_bin"
  chmod 755 "$out_bin"
}

# 2. Prepare v1 and v2 probe executables
BIN1="$WORK_ROOT/zinc-e2e-probe-v1"
BIN2="$WORK_ROOT/zinc-e2e-probe-v2"

if [ -n "$PROBE_055" ] && [ -n "$PROBE_060" ]; then
  cp "$PROBE_055" "$BIN1"
  cp "$PROBE_060" "$BIN2"
  chmod 755 "$BIN1" "$BIN2"
else
  VELOPACK_VER="$(awk -F'"' '/^velopack[[:space:]]*=/{print $2; exit}' "$GPUI_RS_ROOT/Cargo.toml")"
  if [ -z "$VELOPACK_VER" ]; then
    echo "Error: could not determine velopack version from gpui-rs/Cargo.toml" >&2
    exit 1
  fi

  CRATE_DIR="$WORK_ROOT/probe-crate"
  TARGET_DIR="$WORK_ROOT/probe-target"
  mkdir -p "$CRATE_DIR/src"

  cat > "$CRATE_DIR/Cargo.toml" <<EOF
[package]
name = "zinc-e2e-probe"
version = "0.1.0"
edition = "2021"

[dependencies]
velopack = "=${VELOPACK_VER}"
EOF

  cat > "$CRATE_DIR/src/main.rs" <<'EOF'
use std::env;
use std::fs;
use std::path::PathBuf;
use velopack::{sources::FileSource, UpdateCheck, UpdateManager, VelopackApp};

const PROBE_VERSION: &str = match option_env!("PROBE_VERSION") {
    Some(v) => v,
    None => "0.0.0",
};

fn main() {
    VelopackApp::build().run();

    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--print-version") {
        let manifest_ver = velopack::locator::auto_locate_app_manifest(
            velopack::locator::LocationContext::FromCurrentExe,
        )
        .ok()
        .map(|loc| loc.get_manifest_version_full_string())
        .unwrap_or_else(|| "unmanaged".to_owned());
        println!("probe={PROBE_VERSION} manifest={manifest_ver}");
        return;
    }

    if args.first().map(String::as_str) == Some("--update-from") {
        let source_dir = args.get(1).expect("missing --update-from <dir>");
        let receipt_path = args
            .iter()
            .position(|a| a == "--receipt")
            .and_then(|idx| args.get(idx + 1))
            .map(PathBuf::from)
            .expect("missing --receipt <path>");

        let um = UpdateManager::new(FileSource::new(source_dir), None, None)
            .expect("UpdateManager::new failed");
        match um.check_for_updates().expect("check_for_updates failed") {
            UpdateCheck::UpdateAvailable(info) => {
                let target_ver = info.TargetFullRelease.Version.clone();
                let used_delta = !info.DeltasToTarget.is_empty();
                um.download_updates(&info, None)
                    .expect("download_updates failed");
                fs::write(
                    &receipt_path,
                    format!(
                        "from={PROBE_VERSION}\nto={target_ver}\ndelta={used_delta}\n"
                    ),
                )
                .expect("write receipt");
                um.wait_exit_then_apply_updates(&*info, true, false, Vec::<String>::new())
                    .expect("wait_exit_then_apply_updates failed");
            }
            UpdateCheck::NoUpdateAvailable | UpdateCheck::RemoteIsEmpty => {
                panic!("expected update from {PROBE_VERSION} in {source_dir}, found none");
            }
        }
        return;
    }

    eprintln!("usage: zinc-e2e-probe --print-version | --update-from <dir> --receipt <path>");
    std::process::exit(2);
}
EOF

  build_probe "$VERSION1" "$BIN1" "$CRATE_DIR" "$TARGET_DIR"
  build_probe "$VERSION2" "$BIN2" "$CRATE_DIR" "$TARGET_DIR"
fi

shopt -s nullglob

if [ "$OS_NAME" = "Darwin" ]; then
  # 3a. macOS: build minimal icon + Info.plist, pack v1 & v2, verify UpdateMac swaps .app
  META_DIR="$WORK_ROOT/meta"
  mkdir -p "$META_DIR"

  ICON_ARGS=()
  if [ -f "$ICON_PNG" ] && command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
    ICONSET_DIR="$META_DIR/Probe.iconset"
    mkdir -p "$ICONSET_DIR"
    for sz in 16 32 128 256 512; do
      sips -z "$sz" "$sz" "$ICON_PNG" --out "$ICONSET_DIR/icon_${sz}x${sz}.png" >/dev/null
      sz2=$((sz * 2))
      sips -z "$sz2" "$sz2" "$ICON_PNG" --out "$ICONSET_DIR/icon_${sz}x${sz}@2x.png" >/dev/null
    done
    iconutil -c icns "$ICONSET_DIR" -o "$META_DIR/Probe.icns"
    rm -rf "$ICONSET_DIR"
    ICON_ARGS=(--icon "$META_DIR/Probe.icns")
  fi

  write_plist() {
    local ver="$1"
    local out_plist="$2"
    cat > "$out_plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>zinc-e2e-probe</string>
  <key>CFBundleIdentifier</key>
  <string>org.zinc.e2eprobe</string>
  <key>CFBundleName</key>
  <string>${PACK_TITLE}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${ver}</string>
  <key>CFBundleVersion</key>
  <string>${ver}</string>
</dict>
</plist>
EOF
  }

  cp "$BIN1" "$STAGE1/zinc-e2e-probe"
  cp "$BIN2" "$STAGE2/zinc-e2e-probe"
  chmod 755 "$STAGE1/zinc-e2e-probe" "$STAGE2/zinc-e2e-probe"
  if command -v codesign >/dev/null 2>&1; then
    codesign --force --deep --sign - "$STAGE1/zinc-e2e-probe"
    codesign --force --deep --sign - "$STAGE2/zinc-e2e-probe"
  fi

  write_plist "$VERSION1" "$META_DIR/Info-v1.plist"
  write_plist "$VERSION2" "$META_DIR/Info-v2.plist"

  echo "[test-velopack-e2e] Packing macOS v${VERSION1}..."
  "$VPK_BIN" pack \
    --packId "$PACK_ID" \
    --packTitle "$PACK_TITLE" \
    --packVersion "$VERSION1" \
    --packDir "$STAGE1" \
    --mainExe zinc-e2e-probe \
    --plist "$META_DIR/Info-v1.plist" \
    "${ICON_ARGS[@]}" \
    --runtime "$RUNTIME" \
    --channel "$CHANNEL" \
    --outputDir "$RELEASES_DIR"

  # Preserve v1 .app before v2 overwrites the portable archive
  APP_ZIPS=("$RELEASES_DIR"/*.zip)
  APPS=("$RELEASES_DIR"/*.app)
  if [ "${#APP_ZIPS[@]}" -gt 0 ]; then
    ditto -x -k "${APP_ZIPS[0]}" "$INSTALL_DIR"
  elif [ "${#APPS[@]}" -gt 0 ]; then
    cp -R "${APPS[0]}" "$INSTALL_DIR/"
  else
    echo "Error: no .app or .zip artifact produced for macOS v${VERSION1}" >&2
    exit 1
  fi

  INSTALLED_APPS=("$INSTALL_DIR"/*.app)
  if [ "${#INSTALLED_APPS[@]}" -ne 1 ]; then
    echo "Error: expected one extracted .app in $INSTALL_DIR, found ${#INSTALLED_APPS[@]}" >&2
    exit 1
  fi
  INSTALLED_APP="${INSTALLED_APPS[0]}"
  INSTALLED_EXE="$INSTALLED_APP/Contents/MacOS/zinc-e2e-probe"
  if command -v codesign >/dev/null 2>&1; then
    codesign --force --deep --sign - "$INSTALLED_APP"
  fi

  echo "[test-velopack-e2e] Packing macOS v${VERSION2}..."
  "$VPK_BIN" pack \
    --packId "$PACK_ID" \
    --packTitle "$PACK_TITLE" \
    --packVersion "$VERSION2" \
    --packDir "$STAGE2" \
    --mainExe zinc-e2e-probe \
    --plist "$META_DIR/Info-v2.plist" \
    "${ICON_ARGS[@]}" \
    --runtime "$RUNTIME" \
    --channel "$CHANNEL" \
    --outputDir "$RELEASES_DIR"

  if [ ! -f "$RELEASES_DIR/releases.${CHANNEL}.json" ]; then
    echo "Error: missing releases.${CHANNEL}.json in $RELEASES_DIR" >&2
    exit 1
  fi
  FULL_NUPKGS=("$RELEASES_DIR"/*"$VERSION2"*-full.nupkg)
  DELTA_NUPKGS=("$RELEASES_DIR"/*"$VERSION2"*-delta.nupkg)
  echo "[test-velopack-e2e] Packed macOS v${VERSION1} -> v${VERSION2} (full=${#FULL_NUPKGS[@]}, delta=${#DELTA_NUPKGS[@]})"

  BEFORE_OUT="$(HOME="$FAKE_HOME" "$INSTALLED_EXE" --print-version)"
  if [[ "$BEFORE_OUT" != *"probe=${VERSION1}"* ]] || [[ "$BEFORE_OUT" != *"manifest=${VERSION1}"* ]]; then
    echo "Error: unexpected pre-update version output: '$BEFORE_OUT'" >&2
    exit 1
  fi
  echo "[test-velopack-e2e] Pre-update check OK: $BEFORE_OUT"

  HOME="$FAKE_HOME" "$INSTALLED_EXE" --update-from "$RELEASES_DIR" --receipt "$RECEIPT_PATH"
  if [ ! -f "$RECEIPT_PATH" ]; then
    echo "Error: update receipt missing at $RECEIPT_PATH" >&2
    exit 1
  fi
  echo "[test-velopack-e2e] Update receipt:"
  cat "$RECEIPT_PATH"

  DEADLINE=$((SECONDS + TIMEOUT_SEC))
  LAST_OUT=""
  UPDATED=0
  while [ "$SECONDS" -lt "$DEADLINE" ]; do
    if [ -x "$INSTALLED_EXE" ]; then
      LAST_OUT="$(HOME="$FAKE_HOME" "$INSTALLED_EXE" --print-version 2>&1 || true)"
      if [[ "$LAST_OUT" == *"probe=${VERSION2}"* ]] && [[ "$LAST_OUT" == *"manifest=${VERSION2}"* ]]; then
        UPDATED=1
        break
      fi
    fi
    sleep 0.25
  done

  if [ "$UPDATED" -ne 1 ]; then
    echo "Error: macOS Velopack update did not reach v${VERSION2} within ${TIMEOUT_SEC}s (last output: '$LAST_OUT')" >&2
    exit 1
  fi
  echo "[test-velopack-e2e] SUCCESS: real vpk + UpdateMac updated ${VERSION1} -> ${VERSION2} ($LAST_OUT)"
else
  # 3b. Linux: stage minimal .AppDir for v1 & v2, pack both, verify UpdateNix swaps AppImage
  stage_appdir() {
    local bin="$1"
    local ver="$2"
    local appdir="$3"
    mkdir -p \
      "$appdir/usr/bin" \
      "$appdir/usr/share/applications" \
      "$appdir/usr/share/icons/hicolor/256x256/apps"
    cp "$bin" "$appdir/usr/bin/zinc-e2e-probe"
    chmod 755 "$appdir/usr/bin/zinc-e2e-probe"

    cat > "$appdir/org.zinc.e2eprobe.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=${PACK_TITLE}
X-AppImage-Version=${ver}
Exec=zinc-e2e-probe %U
Icon=org.zinc.e2eprobe
Terminal=false
Categories=Utility;
StartupWMClass=org.zinc.e2eprobe
EOF
    cp "$appdir/org.zinc.e2eprobe.desktop" "$appdir/usr/share/applications/org.zinc.e2eprobe.desktop"

    if [ -f "$ICON_PNG" ]; then
      cp "$ICON_PNG" "$appdir/org.zinc.e2eprobe.png"
      cp "$ICON_PNG" "$appdir/.DirIcon"
      cp "$ICON_PNG" "$appdir/usr/share/icons/hicolor/256x256/apps/org.zinc.e2eprobe.png"
    fi

    cat > "$appdir/AppRun" <<'EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
export PATH="${HERE}/usr/bin:${PATH}"
exec "${HERE}/usr/bin/zinc-e2e-probe" "$@"
EOF
    chmod 755 "$appdir/AppRun"
  }

  APPDIR1="$STAGE1/${PACK_ID}.AppDir"
  APPDIR2="$STAGE2/${PACK_ID}.AppDir"
  stage_appdir "$BIN1" "$VERSION1" "$APPDIR1"
  stage_appdir "$BIN2" "$VERSION2" "$APPDIR2"

  ICON_ARGS=()
  [ -f "$ICON_PNG" ] && ICON_ARGS=(--icon "$ICON_PNG")

  echo "[test-velopack-e2e] Packing Linux v${VERSION1}..."
  "$VPK_BIN" pack \
    --packId "$PACK_ID" \
    --packTitle "$PACK_TITLE" \
    --packVersion "$VERSION1" \
    --packDir "$APPDIR1" \
    --mainExe zinc-e2e-probe \
    "${ICON_ARGS[@]}" \
    --runtime "$RUNTIME" \
    --channel "$CHANNEL" \
    --outputDir "$RELEASES_DIR"

  V1_APPIMAGES=("$RELEASES_DIR"/*.AppImage)
  if [ "${#V1_APPIMAGES[@]}" -ne 1 ]; then
    echo "Error: expected one .AppImage in $RELEASES_DIR after packing v${VERSION1}, found ${#V1_APPIMAGES[@]}" >&2
    exit 1
  fi
  INSTALLED_APPIMAGE="$INSTALL_DIR/${PACK_ID}.AppImage"
  cp "${V1_APPIMAGES[0]}" "$INSTALLED_APPIMAGE"
  chmod 755 "$INSTALLED_APPIMAGE"

  echo "[test-velopack-e2e] Packing Linux v${VERSION2}..."
  "$VPK_BIN" pack \
    --packId "$PACK_ID" \
    --packTitle "$PACK_TITLE" \
    --packVersion "$VERSION2" \
    --packDir "$APPDIR2" \
    --mainExe zinc-e2e-probe \
    "${ICON_ARGS[@]}" \
    --runtime "$RUNTIME" \
    --channel "$CHANNEL" \
    --outputDir "$RELEASES_DIR"

  if [ ! -f "$RELEASES_DIR/releases.${CHANNEL}.json" ]; then
    echo "Error: missing releases.${CHANNEL}.json in $RELEASES_DIR" >&2
    exit 1
  fi
  FULL_NUPKGS=("$RELEASES_DIR"/*"$VERSION2"*-full.nupkg)
  DELTA_NUPKGS=("$RELEASES_DIR"/*"$VERSION2"*-delta.nupkg)
  echo "[test-velopack-e2e] Packed Linux v${VERSION1} -> v${VERSION2} (full=${#FULL_NUPKGS[@]}, delta=${#DELTA_NUPKGS[@]})"

  BEFORE_OUT=""
  if ! BEFORE_OUT="$(APPIMAGE_EXTRACT_AND_RUN=1 "$INSTALLED_APPIMAGE" --print-version 2>&1)"; then
    echo "Error: failed to execute v${VERSION1} AppImage ($INSTALLED_APPIMAGE): $BEFORE_OUT" >&2
    exit 1
  fi
  if [[ "$BEFORE_OUT" != *"probe=${VERSION1}"* ]] || [[ "$BEFORE_OUT" != *"manifest=${VERSION1}"* ]]; then
    echo "Error: unexpected pre-update version output: '$BEFORE_OUT'" >&2
    exit 1
  fi
  echo "[test-velopack-e2e] Pre-update check OK: $BEFORE_OUT"

  APPIMAGE_EXTRACT_AND_RUN=1 "$INSTALLED_APPIMAGE" --update-from "$RELEASES_DIR" --receipt "$RECEIPT_PATH"
  if [ ! -f "$RECEIPT_PATH" ]; then
    echo "Error: update receipt missing at $RECEIPT_PATH" >&2
    exit 1
  fi
  echo "[test-velopack-e2e] Update receipt:"
  cat "$RECEIPT_PATH"

  DEADLINE=$((SECONDS + TIMEOUT_SEC))
  LAST_OUT=""
  UPDATED=0
  while [ "$SECONDS" -lt "$DEADLINE" ]; do
    if [ -x "$INSTALLED_APPIMAGE" ]; then
      LAST_OUT="$(APPIMAGE_EXTRACT_AND_RUN=1 "$INSTALLED_APPIMAGE" --print-version 2>&1 || true)"
      if [[ "$LAST_OUT" == *"probe=${VERSION2}"* ]] && [[ "$LAST_OUT" == *"manifest=${VERSION2}"* ]]; then
        UPDATED=1
        break
      fi
    fi
    sleep 0.25
  done

  if [ "$UPDATED" -ne 1 ]; then
    echo "Error: Linux Velopack update did not reach v${VERSION2} within ${TIMEOUT_SEC}s (last output: '$LAST_OUT')" >&2
    exit 1
  fi
  echo "[test-velopack-e2e] SUCCESS: real vpk + UpdateNix updated ${VERSION1} -> ${VERSION2} ($LAST_OUT)"
fi
