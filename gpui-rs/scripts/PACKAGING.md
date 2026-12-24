# Packaging Zinc with `cargo-packager`

Zinc uses [`cargo-packager`](https://github.com/crabnebula-dev/cargo-packager) to build native desktop installers and bundles for Windows, macOS, and Linux from one configuration (`[package.metadata.packager]` in [`gpui-rs/crates/zn-gpui-app/Cargo.toml`](../crates/zn-gpui-app/Cargo.toml)), using only **Cargo** and **Bun** (no Node or npm).

On Windows the installer is built from Zinc's own NSIS script, [`packaging/nsis/installer.nsi`](../packaging/nsis/installer.nsi), which cargo-packager renders and compiles (the `template` key under `[package.metadata.packager.nsis]`). The macOS and Linux release files still come from the shell scripts [`package-macos.sh`](package-macos.sh) and [`package-linux.sh`](package-linux.sh); cargo-packager also builds macOS and Linux packages in CI as an extra.

---

## 1. Prerequisites

### All platforms
1. **Rust toolchain** (2024 edition) and **PowerShell 7 (`pwsh`)**.
2. Install `cargo-packager`:
   ```powershell
   cargo install cargo-packager --locked
   ```
3. **`citeproc_commonjs.js`**: either install `core/` dependencies (`cd core && bun install`) or point `ZN_CITEPROC_JS` at a local `citeproc_commonjs.js`.

### Windows (NSIS installer)
- **NSIS**: cargo-packager downloads NSIS and its plug-ins itself (needs internet access the first time).
- **.NET SDK** + **Bun** (and `bun install` in `core/`) to build the Word COM add-in (`word/build.ps1`). Pass `-SkipWord` to leave the add-in out.
- Optional: an unpacked Chrome/Edge extension build in `extension/dist/` (or `ZN_CONNECTOR_DIR`) with `manifest.json` to bundle alongside the native host.
- Optional code signing: set `ZN_SIGN_CERT` (PFX path or certificate SHA-1 thumbprint), plus optional `ZN_SIGN_PASSWORD` and `ZN_SIGN_TIMESTAMP`. `zinc-gpui.exe`, the Word add-in DLL, the connector host and the setup `.exe` are signed (the uninstaller inside the installer is not).

### macOS (`.app` and `.dmg`)
- Xcode Command Line Tools (`xcode-select --install`).

### Linux (`.deb` and `.AppImage`)
- GTK / WebKitGTK / Vulkan build libraries (see `.github/workflows/gpui-rs.yml`):
  ```bash
  sudo apt-get install -y pkg-config libgtk-3-dev libwebkit2gtk-4.1-dev \
    libxkbcommon-dev libxkbcommon-x11-dev libxcb-xkb-dev libvulkan-dev \
    libasound2-dev libfontconfig1-dev libssl-dev file
  ```

---

## 2. Building packages

Run [`gpui-rs/scripts/package.ps1`](package.ps1) from the repository root on the target OS.

### Windows (`.exe` installer and portable `.zip`)
```powershell
pwsh gpui-rs/scripts/package.ps1
```
Outputs go to `gpui-rs/dist/release/`, with the names the update feed, the release job and the download page use:

| File | What |
| --- | --- |
| `Zinc-<version>-win-x64-setup.exe` (+ `.sha256`, `.version`) | per-user installer |
| `Zinc-<version>-win-x64.zip` (+ `.sha256`, `.version`) | portable copy (`zinc-gpui.exe`, the DLLs it loads, `vendor/`, `version.txt`) |

Useful flags:
- `-SkipWord` / `-SkipConnector`: leave the Word add-in or the browser connector out of the installer (quick local tests).
- `-Offline`: pass `--offline` to Cargo.
- `-SkipBuild`: reuse already built release binaries.
- `-Version 0.2.0`: override the version (defaults to `ZN_RELEASE`, else `gpui-rs/Cargo.toml`).

How it fits together:
1. `package.ps1` fixes the version and build stamp, exports `ZN_BUNDLE_DIR` (`gpui-rs/dist/zinc`), `ZN_COMPONENTS_DIR` (`gpui-rs/dist/packager-components`) and `ZN_BUILD_STAMP`, then runs `cargo packager --release` in `gpui-rs/crates/zn-gpui-app`.
2. cargo-packager runs `before-packaging-command`, [`stage-packager.ps1`](stage-packager.ps1): it builds the app with `bundle-standalone.ps1`, writes `version.txt`, builds and stages the Word add-in and the connector host (with the shared functions in [`windows-packaging-common.ps1`](windows-packaging-common.ps1)), and copies the installer helper.
3. cargo-packager renders `installer.nsi` and runs `makensis`. The template reads the environment variables above, so a bare `cargo packager` fails with a message; use `package.ps1`.
4. `package.ps1` renames the installer, signs it, builds the portable zip, and writes the `.sha256` and `.version` files.

### macOS (`.app` and `.dmg`)
```powershell
pwsh gpui-rs/scripts/package.ps1
# Or directly:
cd gpui-rs/crates/zn-gpui-app && cargo packager --release --formats app,dmg
```

### Linux (`.deb` and `.AppImage`)
```powershell
pwsh gpui-rs/scripts/package.ps1
# Or directly:
cd gpui-rs/crates/zn-gpui-app && cargo packager --release --formats deb,appimage
```
macOS and Linux packages and their sidecar files are written to `gpui-rs/dist/packager/`.

---

## 3. The Windows installer

| Feature | Behaviour |
| --- | --- |
| Install | Per user into `%LOCALAPPDATA%\Programs\Zinc`, no administrator rights. Components: Zinc, Microsoft Word add-in, browser connector (all on by default) and an optional desktop shortcut. `zinc:` URL protocol and Start menu shortcut under `HKCU`. |
| Update or reinstall over an NSIS install | Closes a running Zinc, replaces the program folders, keeps the components that are installed (a silent run without `/COMPONENTS`) and re-registers the add-in and connector. |
| Replacing an Inno Setup install | Detects the old uninstall entry (`HKCU\...\Uninstall\{C4D2B7A0-5E31-4F68-9A1B-3D8E6F20A5C7}_is1`), closes Zinc, runs the old `unins000.exe` silently (`/VERYSILENT /SUPPRESSMSGBOXES /NORESTART`, run in place with `_?=`) which keeps the library, attachments and settings, then installs into the same folder. If the old uninstaller does not finish, the installer installs over its folder and removes the old uninstall entry. Either way there is one Zinc. |
| Silent install | `Setup.exe /S [/COMPONENTS="app,word,connector"] [/TASKS="desktopicon"] [/DIR="folder"] [/ZNRELAUNCH]`. `/ZNRELAUNCH` starts Zinc again after a silent install (what the updater passes). |
| Old Inno switches | `/VERYSILENT`, `/SILENT` and `/SUPPRESSMSGBOXES` also mean silent; `/NORESTART` and `/LOG=` are ignored. An already installed Zinc downloads the new installer and runs it with these switches, so existing installs can update. New builds send `/S`. |
| Uninstall | `uninstall.exe` in the install folder (also **Apps & features**). Removes the program files, registrations, shortcuts and registry entries. Never deletes a library or attachments. Interactive: asks whether to also remove settings and logs (default No). Silent: `uninstall.exe /S [/REMOVEDATA]`. |
| Microsoft Word open | The add-in cannot change while Word runs: a window asks to close Word (Yes retry, No leave the add-in as it is, Cancel stop); a silent run leaves the add-in as it is. |
| Connector host in use | A browser restarts `zinc-host.exe` within a second of ending it: it is moved aside as `.old-<timestamp>` and deleted on a later install. |
| Test hooks | `/ZNTESTHIVE="file"` registers the Word add-in into a private registry hive; `/ZNAPPDATA="dir"` redirects the settings folder of the cleanup. |

Windows PowerShell 5.1 runs [`zinc-installer-helper.ps1`](../packaging/nsis/zinc-installer-helper.ps1) for closing programs, the connector and Word registrations, and the settings cleanup. The cleanup deletes only the known files (`ui-state.json`, `startup.json`, `pane-layout.json` and the `logs\` files `zinc.log`, `zinc.log.1` to `.3`, `last-crash.log`, `.running`), then removes `logs\` and the settings folder if they are empty, and only inside real folders (never through a junction). It never reads `library.json` and never deletes `*.sqlite*`, `*.db`, `storage\`, attachments, `library.json` or any unknown file or folder. The Word add-in is only unregistered on uninstall (its `-RemoveData` is never used). A component the installer does not offer (built with `-SkipWord` or `-SkipConnector`) is left alone on an update: an installed Word add-in or connector is neither removed nor stopped.

[`test-windows-installer.ps1`](test-windows-installer.ps1) checks this end to end. Run it with PowerShell 7.4+ on Windows. It renders `installer.nsi` with fixture payloads (no Zinc build), compiles it with `makensis` (pass `-MakensisPath`, or let it use `makensis` on `PATH` or the NSIS that cargo-packager downloaded), and runs the installers in a scratch folder under `gpui-rs/dist/` with private registry keys, shortcut folders and settings folder.

---

## ONNX Runtime on Windows and Linux

`zinc-gpui` does not link ONNX Runtime on Windows or Linux. It loads Microsoft's library (`onnxruntime.dll` on Windows, `libonnxruntime.so` on Linux) from its own folder when an AI feature is first used, so the program starts on processors without AVX2. (macOS still links ONNX Runtime with CoreML.)

- **Windows**: `fetch-onnxruntime.ps1` downloads Microsoft's DirectML build (`onnxruntime.dll`) and `DirectML.dll` (pinned by SHA-256) with their licence files; `bundle-standalone.ps1` runs it.
- **Linux**: `fetch-onnxruntime.sh` downloads Microsoft's CPU-only build (`libonnxruntime.so`, pinned by SHA-256) with its licence files; `bundle-standalone.sh` runs it.

For `cargo run`, run the script once into the build folder:

```powershell
pwsh gpui-rs/scripts/fetch-onnxruntime.ps1 -Into gpui-rs/target/debug
```

```bash
bash gpui-rs/scripts/fetch-onnxruntime.sh gpui-rs/target/debug
```

Tests that load a model need `ORT_DYLIB_PATH` set to the full path of `onnxruntime.dll` or `libonnxruntime.so`. `test-old-cpu.ps1` (Windows) and `test-old-cpu.sh` (Linux) check under Intel's emulator that a staged build starts on processors without AVX2 and without AVX.

## 4. CI

The `package (windows-latest)` job in [`.github/workflows/gpui-rs.yml`](../../.github/workflows/gpui-rs.yml) runs `package.ps1` and uploads the installer, the portable zip and their `.sha256` and `.version` files as `zinc-gpui-rs-windows-latest`; the `release` job attaches them to a release. The `package cargo-packager` job builds the macOS and Linux packages (`.dmg`, `.deb`, `.AppImage`) as `zinc-cargo-packager-*`, which the release job does not read. Install the installer that CI built and look at the real app before you tag a release.
