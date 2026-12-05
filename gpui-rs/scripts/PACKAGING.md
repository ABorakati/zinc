# Packaging Zinc with `cargo-packager`

Zinc uses [`cargo-packager`](https://github.com/crabnebula-dev/cargo-packager) to build native desktop installers and bundles for Windows, macOS, and Linux from one configuration (`[package.metadata.packager]` in [`gpui-rs/crates/zn-gpui-app/Cargo.toml`](../crates/zn-gpui-app/Cargo.toml)), using only **Cargo** and **Bun** (no Node or npm).

On Windows the installer is built from Zinc's own NSIS script, [`packaging/nsis/installer.nsi`](../packaging/nsis/installer.nsi), which cargo-packager renders and compiles (the `template` key under `[package.metadata.packager.nsis]`). The previous Inno Setup script ([`package-windows.ps1`](package-windows.ps1)) and the legacy shell scripts ([`package-macos.sh`](package-macos.sh), [`package-linux.sh`](package-linux.sh)) are kept in place while the two Windows installers are compared; the Windows package job in CI still builds the Inno one.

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
- Optional: a sibling `zotero-next-connector` checkout (or `ZN_CONNECTOR_DIR`) with `build/manifestv3/manifest.json` to bundle the unpacked Chrome/Edge extension alongside the native host.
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
| `Zinc-<version>-win-x64.zip` (+ `.sha256`, `.version`) | portable copy (`zinc-gpui.exe`, `vendor/`, `version.txt`) |

Useful flags:
- `-SkipWord` / `-SkipConnector`: leave the Word add-in or the browser connector out of the installer (quick local tests).
- `-Offline`: pass `--offline` to Cargo.
- `-SkipBuild`: reuse already built release binaries.
- `-Version 0.2.0`: override the version (defaults to `ZN_RELEASE`, else `gpui-rs/Cargo.toml`).

How it fits together:
1. `package.ps1` fixes the version and build stamp, exports `ZN_BUNDLE_DIR` (`gpui-rs/dist/zinc`), `ZN_COMPONENTS_DIR` (`gpui-rs/dist/packager-components`) and `ZN_BUILD_STAMP`, then runs `cargo packager --release` in `gpui-rs/crates/zn-gpui-app`.
2. cargo-packager runs `before-packaging-command`, [`stage-packager.ps1`](stage-packager.ps1): it builds the app with `bundle-standalone.ps1`, writes `version.txt`, builds and stages the Word add-in and the connector host, and copies the installer helper. The Word add-in and connector are built by the same functions as the Inno path ([`windows-packaging-common.ps1`](windows-packaging-common.ps1)), so both installers carry the same payload.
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
| Connector host in use | A browser restarts `zotero-next-host.exe` within a second of ending it: it is moved aside as `.old-<timestamp>` and deleted on a later install. |
| Test hooks | `/ZNTESTHIVE="file"` registers the Word add-in into a private registry hive; `/ZNAPPDATA="dir"` redirects the settings folder of the cleanup. |

Windows PowerShell 5.1 runs [`zinc-installer-helper.ps1`](../packaging/nsis/zinc-installer-helper.ps1) for closing programs, the connector and Word registrations, and the library-safe settings cleanup (it never deletes `*.sqlite*`, `*.db`, a `library.json` target folder or `storage\`).

---

## 4. Not verified by a local build

The installer script and packaging scripts were written without running `makensis`, `cargo packager` or an installer. The CI job `package-cargo-packager` in [`.github/workflows/gpui-rs.yml`](../../.github/workflows/gpui-rs.yml) builds the Windows installer and uploads it as `zinc-gpui-rs-windows-packager`; the release job does not read that artifact yet.
