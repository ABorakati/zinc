# Packaging Zinc with `cargo-packager`

Zinc uses [`cargo-packager`](https://github.com/crabnebula-dev/cargo-packager) to build native desktop installers and bundles for Windows, macOS, and Linux from one configuration (`[package.metadata.packager]` in [`gpui-rs/crates/zn-gpui-app/Cargo.toml`](../crates/zn-gpui-app/Cargo.toml)), using only **Cargo** and **Bun** (no Node, npm, or Inno Setup required for the new path).

The previous Windows Inno Setup script ([`package-windows.ps1`](package-windows.ps1)) and legacy shell scripts ([`package-macos.sh`](package-macos.sh), [`package-linux.sh`](package-linux.sh)) are kept in place for side-by-side comparison during migration.

---

## 1. Prerequisites

### All platforms
1. **Rust toolchain** (2024 edition) and **PowerShell 7 (`pwsh`)**.
2. Install `cargo-packager`:
   ```powershell
   cargo install cargo-packager --locked
   ```
   > Installing from crates.io with `cargo install` also unpacks `cargo-packager`'s default `installer.nsi` into `~/.cargo/registry/src`, which [`package.ps1`](package.ps1) uses on Windows to wire all four NSIS lifecycle hooks.
3. **`citeproc_commonjs.js`**: either install `core/` dependencies (`cd core && bun install`) or point `ZN_CITEPROC_JS` at a local `citeproc_commonjs.js`.

### Windows (NSIS installer)
- **NSIS (`makensis`)** (auto-downloaded by `cargo-packager` if not on `PATH`, or install via `winget install NSIS.NSIS`).
- **.NET SDK** + **Bun** to build the Word COM add-in (`word/build.ps1`). Pass `-SkipWord` if you only want to package the desktop app.
- Optional: a sibling `zotero-next-connector` checkout (or `ZN_CONNECTOR_DIR`) with `build/manifestv3/manifest.json` to bundle the unpacked Chrome/Edge MV3 extension alongside the native host.
- Optional code signing: set `ZN_SIGN_CERT` (PFX path or certificate SHA-1 thumbprint), plus optional `ZN_SIGN_PASSWORD` and `ZN_SIGN_TIMESTAMP`.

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

## 2. Building Packages

Run [`gpui-rs/scripts/package.ps1`](package.ps1) from the repository root on the target OS. Outputs (plus `.sha256` and `.version` sidecars) are written to `gpui-rs/dist/packager/`.

### Windows (`.exe` NSIS installer)
```powershell
pwsh gpui-rs/scripts/package.ps1
```
Useful flags:
- `-SkipWord` / `-SkipConnector`: omit the Word add-in or browser connector during quick local packaging tests.
- `-Offline`: pass `--offline` to Cargo.
- `-SkipBuild`: reuse already-built release binaries.
- `-Version 0.2.0`: override the version stamp (defaults to `gpui-rs/Cargo.toml` or `ZN_RELEASE`).
- `-NsisTemplate <path>`: supply a specific base `installer.nsi` if `cargo-packager` was installed as a prebuilt binary without `~/.cargo/registry/src`.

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

---

## 3. What Moved from Inno Setup (and Key Choices)

| Feature | Previous Inno Setup (`package-windows.ps1`) | `cargo-packager` NSIS (`package.ps1` + `hooks.nsh`) |
| --- | --- | --- |
| **Per-user install (no admin)** | `PrivilegesRequired=lowest`, `%LOCALAPPDATA%\Programs\Zinc` | `install-mode = "currentUser"` (no admin; NSIS default path `%LOCALAPPDATA%\Zinc`) |
| **Optional components page** | Checkboxes for App (fixed), Word add-in, Browser connector | **Changed:** `cargo-packager`'s NSIS has no optional-components page, so the Word add-in and browser connector files are **always installed** and **registered by default** for the current user (`HKCU`). |
| **Closing running Zinc** | Prompts OK/Cancel (or closes gracefully in `/SILENT`, 15 s timeout) | Kept in `NSIS_HOOK_PREINSTALL` & `NSIS_HOOK_PREUNINSTALL` (`hooks.nsh` + `preinstall-section`) |
| **Connector host move-aside** | Ends `zotero-next-host.exe`, deletes old `.old-*`, renames locked host to `.old-<timestamp>` | Kept in `NSIS_HOOK_PREINSTALL` & `zinc-installer-helper.ps1` |
| **Word running check** | Prompts Yes/No/Cancel interactively; skips silently | **Simplified:** skips Word add-in registration/unregistration with a `DetailPrint` log line whenever `WINWORD.EXE` is running (leaving existing COM registration untouched) |
| **Add-in & connector scripts** | Runs `connector\install.ps1` and `word\install.ps1` post-install, `uninstall.ps1` on uninstall, sets `HKCU\Software\ZoteroNextWord\Launcher` | Kept in `NSIS_HOOK_POSTINSTALL` & `NSIS_HOOK_PREUNINSTALL` via `zinc-installer-helper.ps1` (64-bit `Sysnative` PowerShell 5.1) |
| **`zinc:` URL protocol** | Custom `[Registry]` entries under `HKCU\Software\Classes\zinc` | Handled natively on Windows, macOS, and Linux via `deep-link-protocols` |
| **File associations** | None | None (not registered previously) |
| **Library-safe uninstall** | Prompts to remove settings/logs (default No = keep); protects `*.sqlite*`, `*.db`, `library.json` target, unreadable `library.json`, root `storage\`, reparse points | Kept in `NSIS_HOOK_PREUNINSTALL` + `zinc-installer-helper.ps1`. **`appdata-paths` is intentionally omitted** because `cargo-packager`'s built-in `appdata-paths` deletes folders with `RMDir /r`, which could wipe a user's SQLite library. |
| **Legacy Bun cleanup** | Deletes `zotero-next-gpui.exe`, `zhw.exe`, `zn_pdf.dll`, `reader-host`, `note-host`, `pdfium-licenses` | Kept in `NSIS_HOOK_PREINSTALL` |
| **Shortcuts** | Start Menu + optional Desktop shortcut + Connector how-to shortcut | Start Menu & Desktop shortcuts from `cargo-packager` NSIS + Connector how-to shortcut in `NSIS_HOOK_POSTINSTALL` |

---

## 4. What Is Not Done Yet

- **Native `installer-hooks` in `cargo-packager`:** `cargo-packager 0.11.8` only exposes `preinstall-section` and `template` (unlike Tauri v2's `tauri-bundler`, which added `installer-hooks`). Until `cargo-packager` adds `installer-hooks`, `package.ps1` patches the installed `installer.nsi` to `!include` [`gpui-rs/packaging/nsis/hooks.nsh`](../packaging/nsis/hooks.nsh). Bare `cargo packager --release` without `package.ps1` runs `PreInstall` and `PreUninstall` via `preinstall-section`, but skips `PostInstall` registration.
- **Portable archives & auto-update feed:** `cargo-packager` produces installers/bundles (`.exe`, `.app`, `.dmg`, `.deb`, `.AppImage`) rather than the portable Windows `.zip`, macOS `.app.zip` updater archive, or Linux `.tar.gz` — and `/ZNRELAUNCH` silent relaunch after auto-update is not yet wired into NSIS.
- **Word file lock during in-place upgrade:** Inno Setup skipped copying `word/addin/*` when Word was open; NSIS copies all resources unconditionally, so closing Microsoft Word before upgrading is recommended.
- **macOS signing / notarisation & Windows release cutover:** The CI job `package-cargo-packager` in [`.github/workflows/gpui-rs.yml`](../../.github/workflows/gpui-rs.yml) builds and uploads test artifacts alongside the existing `package` job; it is not yet attached to GitHub Releases.
- **Linux/macOS closed-app connector & Word add-in:** Still Windows-only, same as before.
