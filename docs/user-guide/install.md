# Install

Zinc runs on Windows, Linux, macOS, and directly in your browser. Each release on the **Releases** page of the repository is public and needs no GitHub sign-in.

| Platform | Recommended download | Also available | Needs |
| --- | --- | --- | --- |
| Windows 10 or 11, 64-bit | `Zinc-win-Setup.exe` | `Zinc-win-Portable.zip` | Nothing else. No administrator rights. |
| Linux, 64-bit (x86-64) | `Zinc-linux-x64.AppImage` | `Zinc-<version>-linux-x64.tar.gz` | Ubuntu 24.04, Debian 13, Fedora 40 or newer, and [a few system libraries](#linux). |
| macOS 13+, Apple Silicon | `Zinc-osx-arm64-Setup.pkg` | `Zinc-osx-arm64-Portable.zip` | Nothing else. Intel Macs are not supported. |
| Browser / Web (All OS) | `Zinc-Web-Chrome-<version>.zip` / `Zinc-Web-Firefox-<version>.xpi` | [Host the web app yourself](#host-the-web-app-yourself) | Chrome, Edge, Brave, Vivaldi, or Firefox. Zero local server required for the extension. |

On Windows, Linux, and macOS, Zinc works with the unified **Zinc Web** browser extension (supporting both Desktop connector mode and standalone browser-only WASM mode), the bundled **`zinc-host`** native-messaging host (`org.zinc.connector_host`, kept up to date automatically on Desktop startup), the official Zotero Connector (`:23119`), LibreOffice Writer / WordCraft (`:23116`), Better BibTeX tools, and Zotero 10 Local API tools — including with the window closed when the background daemon or system tray is enabled (see [Existing Zotero plugins & tools](zotero-plugins.md)). The Microsoft Word COM add-in is Windows-only; on macOS and Linux, use LibreOffice/WordCraft, Quick Cite Anywhere (`Cmd+Shift+Y` / `Ctrl+Alt+K`), or the Document Citation Scanner.

If Zinc is already running, starting it again brings the open window to the front.

## Windows

1. Download `Zinc-win-Setup.exe` (or `Zinc-win-Portable.zip` for a portable folder).
2. Run `Zinc-win-Setup.exe`. If Windows SmartScreen warns about an unknown publisher, click **More info**, then **Run anyway**.
3. Follow the **First-Run Setup** wizard to create/import a library, choose your citation engine, set up the Word add-in and browser connector, and turn on AI Chat if you want it.

The Velopack installer places Zinc in `%LOCALAPPDATA%\Zinc` without administrator rights and never touches your library, settings, or logs on upgrade or uninstall.

### Upgrading & Uninstalling

Zinc checks for and applies updates automatically ([Updates](updates.md)). You can also run a newer `Zinc-win-Setup.exe` over an existing install. To uninstall, use **Apps & features** (the entry is **Zinc**) — your library files are never removed.

## Linux

Zinc needs a system with glibc 2.39 or later: Ubuntu 24.04, Debian 13, Fedora 40, or newer (`ldd --version` shows yours). Installing libraries does not help on an older system such as Ubuntu 22.04 or Debian 12, because glibc is part of the system itself. Upgrade it, or use [Zinc Web](#browser-extension-recommended-default) in your browser.

Zinc also uses some libraries from your system and does not start without them, even if you never open a web tab. Many desktops already have them. To install any that are missing:

| System | Command |
| --- | --- |
| Ubuntu 24.04, Debian 13 or newer | `sudo apt install libwebkit2gtk-4.1-0 libxkbcommon-x11-0 libasound2t64` |
| Fedora | `sudo dnf install webkit2gtk4.1 libxkbcommon-x11 alsa-lib vulkan-loader` |
| Arch | `sudo pacman -S --needed webkit2gtk-4.1 libxkbcommon-x11 alsa-lib openssl-3 vulkan-icd-loader` |

These bring in the others Zinc needs, such as GTK 3. On another system, install its packages for WebKitGTK 4.1 (not 6.0), GTK 3, OpenSSL 3, ALSA, Vulkan, `libxcb` and `libxkbcommon` with X11 support. If Zinc still does not start, run it from a terminal: the error names the missing file.

The AppImage is a single file that runs without root or administrator rights.

1. Download `Zinc-linux-x64.AppImage`.
2. Make it executable: `chmod +x Zinc-linux-x64.AppImage`, or enable *Allow executing file as program* in your file manager.
3. Run it. If FUSE is unavailable, download `Zinc-<version>-linux-x64.tar.gz`, extract it, and run `./zinc-<version>-linux-x64/zinc-gpui`.

To add Zinc to your applications menu, keep the AppImage in a permanent folder (such as `~/AppImages` or `~/Applications`) and use Gear Lever, AppImageLauncher, or a `.desktop` launcher.

Zinc updates itself in place via Velopack ([Updates](updates.md)) when the AppImage lives in a writable folder. Settings and logs stay in the Zinc settings folder under `~/.config`. Libraries stay where you create them (by default in the Zinc data folder under `~/.local/share`).

## macOS

Zinc runs on Apple Silicon Macs with macOS 13 or later. With [Homebrew](https://brew.sh):

```sh
brew install --cask aborakati/tap/zinc
```

Then start at step 2 below. Zinc updates itself, so you do not need `brew upgrade`. To remove the app, run `brew uninstall --cask zinc`.

Without Homebrew:

1. Download `Zinc-osx-arm64-Setup.pkg` and run it (or unzip `Zinc-osx-arm64-Portable.zip` and drag **Zinc.app** to `/Applications`).
2. Because the build is ad-hoc signed rather than Apple-notarized yet, approve the first launch in Gatekeeper: right-click **Zinc.app** → **Open** → **Open**. On macOS 15+, try opening it once, then open **System Settings → Privacy & Security** and click **Open Anyway**.
3. Follow First-Run Setup to open or import a library and configure connectors.

Zinc updates itself via Velopack ([Updates](updates.md)). Settings and logs stay in the Zinc settings folder under `~/Library/Application Support`.

## Browser Extension & Web Edition (All Platforms)

### Browser Extension (Recommended default)

**Zinc Web** is a clean-room MV3 browser extension: `Zinc-Web-Chrome-<version>.zip` for **Chrome, Edge, Brave and Vivaldi**, and `Zinc-Web-Firefox-<version>.xpi` for **Firefox**. It works in two modes:

- **Standalone browser-only mode** (zero desktop install or local server): saves into a library kept in the browser. **Open Zinc library** shows it in a tab with the PDF reader, reading view and citations. The tab is read-only.
- **Desktop connector mode**: when Desktop Zinc is installed, saves straight into your Desktop library (over HTTP when open, or through `zinc-host` when closed) and adds **Open in Zinc** and **Open in Web** buttons right in the popup for pages already in your library.

To install the extension with the desktop app (version 0.9.4 or later):

1. Open Zinc and click **Get Zinc Extension** in **Settings > Integrations** (or on the first-run screen). Zinc creates the extension folder, opens it and copies its path. No zip is needed.
   - Windows: `%LOCALAPPDATA%\zinc-browser-extension`
   - macOS: `~/Library/Application Support/zinc-browser-extension`
   - Linux: `~/.local/share/zinc-browser-extension`
2. In Chrome, Edge, Brave or Vivaldi, type `chrome://extensions` (or `edge://extensions` in Edge) in the address bar. Turn on **Developer mode**, click **Load unpacked**, and paste that path. Keep **Developer mode** on.
3. Pin the **Zinc** toolbar button. Click it on any journal article, preprint, or PDF to save, or jump to the saved item with **Open in Zinc** or **Open in Web**. Right-click it and choose **Open Zinc library** to view your library in a browser tab (read-only: make changes in the desktop app).

After a Zinc update, Zinc updates that folder for you. Open the **Zinc** button in your browser and click **Reload** (or click the reload arrow on the extensions page).

Already loaded an older copy from your own unzipped folder? Do not remove the old extension first. Just click **Load unpacked** and pick the new folder above. It takes over and keeps your settings and any browser-only library.

Without the desktop app, download `Zinc-Web-Chrome-<version>.zip` from the **Releases** page, unzip it to a permanent folder, and load it with **Load unpacked**. For Firefox, open `about:addons`, open the gear menu, click **Install Add-on From File…**, and choose `Zinc-Web-Firefox-<version>.xpi`. If Firefox says the file is not verified, use `about:debugging#/runtime/this-firefox` and **Load Temporary Add-on** instead.

If you uninstall Zinc, the extension folder stays on disk so the extension keeps working in browser-only mode. You can delete that folder after you remove the extension from your browser.

#### Native messaging host (`zinc-host`) auto-update

Every Desktop installer (Linux AppImage, macOS `.app` / `.pkg`, and Windows Setup) bundles **`zinc-host`** (`org.zinc.connector_host`), the native-messaging helper that lets the extension talk to your Desktop library while the app is closed. Register it once from **Settings > Integrations > Install browser connector**. On every Desktop startup afterwards, Zinc automatically keeps the installed host (such as `~/.local/bin/zinc-host` on Linux, outside the AppImage mount) and your browser native-messaging manifests up to date — while preserving any custom or unpacked extension IDs you registered.

### Host the web app yourself

Releases do not include the web app as a download. To host it on a static web server, university intranet, or `localhost`:

1. Build it from the source code: `bash gpui-rs/scripts/build-wasm-app.sh --release`, or `gpui-rs/scripts/build-wasm-app.ps1 -Release` on Windows. The result is in `gpui-rs/dist/web`.
2. Upload that folder to any static host (GitHub Pages, Cloudflare Pages, Netlify, Nginx, Caddy) or run `python3 -m http.server 8080` inside the folder and open `http://localhost:8080` (browsers block WebAssembly over `file://`; no COOP/COEP headers are required).
3. Your library persists in that origin's IndexedDB (`zinc-web-storage`). Only one tab saves it: a second tab opens read-only. Append `?open=demo` to jump into the reader or `?theme=system` to follow OS light/dark mode.

## Install with an AI agent

An agent with a shell (such as Claude Code, Codex, or Antigravity) can install Zinc and the Browser Extension for you. Give it this page and ask it to follow this section. The **Download** page has a ready-to-copy prompt.

The steps below are written for the agent.

1. **Detect the platform.** Identify whether the user is on Windows (x64), Linux (x86-64), macOS (Apple Silicon), or wants a browser-only install (any OS, including ChromeOS / Intel Mac). If the user wants a desktop build on an unsupported CPU (such as Intel Mac or Linux ARM64), tell them and offer the Browser Extension instead.
2. **Ask the user what they want installed.**
   - **Desktop app + Browser Extension** (recommended default on Windows, Linux, and macOS),
   - **Browser Extension only** (works offline in Chrome/Edge/Firefox with zero local server), or
   - **Desktop app only**.
   - On Windows, if they plan to set up the Microsoft Word COM add-in, ask them to close Word first.
3. **Download the release asset(s)** from the latest release, https://github.com/ABorakati/zinc/releases/latest (public, no sign-in needed). With the GitHub CLI:

   ```sh
   # Desktop asset patterns:
   #   Windows: "Zinc-win-Setup.exe" (or "Zinc-win-Portable.zip")
   #   Linux:   "Zinc-linux-x64.AppImage" (or "Zinc-*-linux-x64.tar.gz")
   #   macOS:   "Zinc-osx-arm64-Setup.pkg" (or "Zinc-osx-arm64-Portable.zip")
   # Browser Extension (recommended default for browser/web):
   #   Chrome, Edge, Brave, Vivaldi: "Zinc-Web-Chrome-*.zip"
   #   Firefox:                      "Zinc-Web-Firefox-*.xpi"
   gh release download --repo ABorakati/zinc --pattern "<pattern>" --dir <temporary folder> --clobber
   ```

   Also download the matching `*.sha256` file for desktop assets and verify the SHA-256 checksum (or run `gh attestation verify <file> -R ABorakati/zinc`). Without `gh`, fetch `https://api.github.com/repos/ABorakati/zinc/releases/latest` and download matching `assets[].browser_download_url` entries.

4. **Install the Desktop app** (if selected):
   - **Windows** (PowerShell):

     ```powershell
     $setup = Get-ChildItem <temporary folder> -Filter "Zinc-win-Setup.exe" | Select-Object -Last 1
     Start-Process $setup.FullName -Wait -ArgumentList '--silent'
     Test-Path "$env:LOCALAPPDATA\Zinc\current\zinc-gpui.exe"   # must be True; if not, report failure
     ```

   - **Linux**: move `Zinc-linux-x64.AppImage` to a permanent folder the user agrees to (for example `~/AppImages/Zinc-linux-x64.AppImage` or `~/Applications/Zinc-linux-x64.AppImage`) and run `chmod +x` on it. Zinc needs glibc 2.39 or later (`ldd --version`); on an older system, stop and say so. Then check that `ldconfig -p` lists `libwebkit2gtk-4.1.so.0`, `libxkbcommon-x11.so.0`, `libasound.so.2` and `libssl.so.3`. Zinc does not start without them: if one is missing, show the user the command for their system from the [Linux](#linux) section — never install system packages without asking.
   - **macOS**: if `brew` is installed, run `brew install --cask aborakati/tap/zinc` (no download needed). Otherwise install the `.pkg` with user confirmation or unzip `Zinc-osx-arm64-Portable.zip` into `/Applications/Zinc.app`:

     ```sh
     ditto -xk <temporary folder>/Zinc-osx-arm64-Portable.zip /tmp/zinc-mac
     ditto /tmp/zinc-mac/Zinc.app /Applications/Zinc.app
     ```

     Do not strip quarantine flags or change Gatekeeper settings. Tell the user to open Zinc the first time with right-click → **Open** (or **System Settings → Privacy & Security → Open Anyway** on macOS 15+).

5. **Prepare the Browser Extension** (if selected):
   - **With the Desktop app (0.9.4 or later) on Chrome, Edge, Brave or Vivaldi:** no download or unzip is needed. Tell the user to click **Get Zinc Extension** in **Settings > Integrations** (or on the first-run screen), which creates and updates the folder automatically:
     - **Windows**: `%LOCALAPPDATA%\zinc-browser-extension`
     - **macOS**: `~/Library/Application Support/zinc-browser-extension`
     - **Linux**: `~/.local/share/zinc-browser-extension`
   - **Browser-only (no Desktop app) on Chrome, Edge, Brave or Vivaldi:** extract `Zinc-Web-Chrome-*.zip` into a permanent folder (never `/tmp`, because the browser reads it from disk on every launch), such as `~/Applications/Zinc-Extension` on Linux/macOS or `%LOCALAPPDATA%\Zinc\extension` on Windows, and check that `manifest.json` is directly inside it:

     ```sh
     mkdir -p ~/Applications/Zinc-Extension
     unzip -qo <temporary folder>/Zinc-Web-Chrome-*.zip -d ~/Applications/Zinc-Extension
     test -f ~/Applications/Zinc-Extension/manifest.json
     ```

     ```powershell
     $extDir = "$env:LOCALAPPDATA\Zinc\extension"
     New-Item -ItemType Directory -Force -Path $extDir | Out-Null
     Expand-Archive -Path (Get-ChildItem <temporary folder> -Filter "Zinc-Web-Chrome-*.zip" | Select-Object -First 1).FullName -DestinationPath $extDir -Force
     Test-Path "$extDir\manifest.json"
     ```

   - **Firefox:** keep `Zinc-Web-Firefox-*.xpi` in a permanent folder.

6. **Never touch security settings.** Do not change SmartScreen, Gatekeeper, browser policies, or any OS security setting.
7. **Hand over the final browser & first-run steps to the user.** Browsers do not let external scripts load unpacked extensions, so give the user the folder path and these steps:
   - **Start Desktop Zinc** (if installed) and complete the **First-Run Setup** wizard (choose or import a library, pick a citation engine, register connectors, and optionally connect Zotero Sync). Do not copy, move, or edit the user's Zotero data folder or existing library files yourself.
   - **Load the Browser Extension:** open `chrome://extensions` or `edge://extensions`, turn on **Developer mode**, click **Load unpacked**, and pick the extension folder. Keep **Developer mode** on. If an older unpacked copy is already loaded from another folder, do not remove it first; just load the new folder so settings and any browser-only library are kept. For Firefox, open `about:addons` > gear menu > **Install Add-on From File…** and choose the `.xpi`. After a Zinc update, click **Reload** inside the Zinc popup (or the reload arrow on the extensions page).
8. **Connect the agent to the library via MCP (optional).** Ask the user first. They must turn on **Settings > AI > Let other AI apps use your library** in Zinc themselves; it is off for new users, and an agent must not change it for them. When Desktop Zinc is running, its MCP server listens on `http://127.0.0.1:23120/mcp` (and stdio is available via `--mcp-stdio`) on Windows, Linux, and macOS:

   ```sh
   claude mcp add --transport http zinc --scope user http://127.0.0.1:23120/mcp
   ```

   See [MCP for AI agents](mcp.md) for stdio and Word MCP options; never print secret tokens.
9. **Clean up.** Delete the temporary download folder once verification succeeds (keep the permanent AppImage and Browser Extension folders intact).

## Checking a download

All desktop packages, `Zinc-Web-Chrome-<version>.zip`, and `Zinc-Web-Firefox-<version>.xpi` are built in GitHub Actions and ship with GitHub build provenance attestations (and `.sha256` checksum files for desktop binaries). Verify any downloaded file with the [GitHub CLI](https://cli.github.com/):

```bash
gh attestation verify Zinc-linux-x64.AppImage -R ABorakati/zinc
gh attestation verify Zinc-Web-Chrome-0.8.0.zip -R ABorakati/zinc
```

## Notes

- **Windows:** web tabs and the rich note editor use Microsoft Edge WebView2 (preinstalled on Windows 11); the Word COM add-in uses .NET Framework 4.8.
- **macOS:** web tabs use the system's WebKit; nothing extra to install.
- **Linux:** web tabs use WebKitGTK 4.1, which Zinc also needs in order to start (see [Linux](#linux)).
