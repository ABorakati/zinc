# Install

Zinc runs on Windows, Linux and macOS. Each release on the **Releases** page of the repository has one download per system. The repository and its releases are public, so downloading needs no GitHub sign-in.

| System | Download | Needs |
| --- | --- | --- |
| Windows 10 or 11, 64-bit | `Zinc-<version>-win-x64-setup.exe` | Nothing else. No administrator rights. |
| Linux, 64-bit (x86-64) | `Zinc-<version>-x86_64.AppImage` | A desktop on X11 or Wayland (through XWayland). For snapshots, EPUBs and the note editor: GTK 4 and WebKitGTK 6. |
| macOS 13 or later, Apple Silicon | `Zinc-<version>-arm64.dmg` | Nothing else. Intel Macs are not supported. |

Some parts are Windows only for now: the Microsoft Word COM add-in, the Zinc browser connector's native-messaging helper, and the built-in sign-in window for Find Full Text. On Windows, Linux and macOS, Zinc works directly with the official Zotero Connector, the official LibreOffice Zotero plugin, WordCraft, Better BibTeX tools and Zotero 10 Local API tools over Zotero's standard local ports — including with the window closed when you turn on the background daemon or system tray (see [Existing Zotero plugins & tools](zotero-plugins.md)).

## Windows

1. Download `Zinc-<version>-win-x64-setup.exe`. Earlier releases were named `Zinc-Setup-<version>.exe` (version 0.1.2 and earlier: `ZoteroNext-Setup-<version>.exe`).
2. Run it. If Windows shows **Windows protected your PC** (SmartScreen), click **More info**, then **Run anyway**. The installer is not code-signed yet, so Windows does not know the publisher.
3. Choose the components and tasks:
   - **Word add-in**: ticked by default. See [The Word add-in](word.md). Untick it if you do not use Word.
   - **Browser connector**: ticked by default. It saves pages from Chrome or Edge even when Zinc is closed. You load the extension yourself once; see [Adding items](adding-items.md).
   - A desktop shortcut (optional).
4. Finish. Start **Zinc** from the Start menu.

The program goes into `%LOCALAPPDATA%\Programs\Zinc`, with a Start-menu shortcut and an entry named **Zinc** in **Apps & features** (under the current user). Older builds used `%LOCALAPPDATA%\Programs\Zotero Next`. The installer never touches your library, your settings or your logs.

### Upgrading

Run a newer installer over the old one, or let the app update itself ([Updates](updates.md); versions 0.1.11 and later can do this, earlier ones need the installer). Files are replaced in place and your choice of components is remembered. If Zinc is running, the installer asks to close it. A silent install closes it for you and fails if the app does not close. If Word is open, the installer leaves an installed add-in as it is. If a copy from an older Zinc installer is found, the new installer closes Zinc, removes that copy and installs the new one. Your library, attachments and settings are kept, and you never end up with two copies of Zinc.

### Silent install

For scripted installs:

```
Zinc-<version>-win-x64-setup.exe /S
```

Useful extras: `/COMPONENTS="app"`, `"app,word"` or `"app,word,connector"`, `/TASKS="desktopicon"`, `/ZNRELAUNCH` (start Zinc again after a silent install) and `/DIR="<folder>"`. The standard NSIS switch `/D=<folder>` also works, but it must be the last switch and takes no quotes. Without `/COMPONENTS`, an update keeps the components you already have, and a new install gets all three. The earlier switches `/VERYSILENT`, `/SILENT` and `/SUPPRESSMSGBOXES` still mean silent, and `/NORESTART` and `/LOG=` are ignored, so Zinc copies installed with the older installer can still update. The installer has no log switch.

### Uninstall

Use **Apps & features** (the entry is **Zinc**), or run `uninstall.exe /S` from the install folder. Add `/REMOVEDATA` to remove settings and logs too. The uninstaller removes the program files and its registry entries (and the Word add-in's registration). Run by hand, it then asks whether to also remove settings and logs (the default is No). A silent run keeps them unless you pass `/REMOVEDATA`. Removing them deletes `%APPDATA%\zotero-next-gpui` apart from any `*.sqlite` and `*.db` files, the web tabs' WebView2 profile, and the Word add-in's own data folders. A library is never removed.

## Linux

The AppImage is one file that runs without installing anything.

1. Download `Zinc-<version>-x86_64.AppImage`.
2. Make it executable: `chmod +x Zinc-<version>-x86_64.AppImage`, or allow it to run as a program in the file manager's properties.
3. Run it. Linux shows no warning for it.

To add Zinc to the applications menu, use an AppImage manager such as Gear Lever or AppImageLauncher, or keep the file somewhere permanent and create a launcher for it.

Zinc runs on X11, and on Wayland desktops through XWayland, because it places the web view's window itself. Snapshots, EPUBs and the rich note editor need GTK 4 and WebKitGTK 6 (on Debian and Ubuntu, the package `libwebkitgtk-6.0-4`). Without them, those open in their default app instead; the library, the PDF reader and sync do not need them. Printing uses GTK's print dialog and CUPS.

Zinc updates itself ([Updates](updates.md)) if you can write to the folder that holds the AppImage. To update by hand, download the newer AppImage and replace the old file. To uninstall, delete the file. Settings and logs stay in `~/.config/zotero-next-gpui`, and a library you created stays where you put it (by default `~/.local/share/zotero-next/library.sqlite`).

## macOS

1. Download `Zinc-<version>-arm64.dmg` and open it.
2. Drag **Zinc** to **Applications**.
3. The app is not notarised by Apple yet, so macOS says it cannot check it. The first time, open the **Applications** folder, right-click **Zinc** and choose **Open**, then **Open** again. On macOS 15 and later, if there is no **Open** button, try to open Zinc once, then go to **System Settings > Privacy & Security** and click **Open Anyway**.

Zinc updates itself ([Updates](updates.md)) once it is in Applications or another folder you can write to. To update by hand, drag the newer Zinc over the old one. To uninstall, move Zinc to the Bin. Settings and logs stay in `~/Library/Application Support/zotero-next-gpui`, and a library you created stays where you put it (by default `~/Library/Application Support/zotero-next/library.sqlite`).

## The browser edition

Each release also has `Zinc-Web-<tag>.zip`: the same interface and core built for the browser, with GPUI, SQLite and PDFium compiled to WebAssembly and Zotero's layout analysis for the reader. It runs in a recent Chrome, Edge, Firefox or Safari on any system.

1. Download `Zinc-Web-<tag>.zip` (`ZoteroNext-Web-<tag>.zip` up to 0.1.2) from the **Releases** page and unzip it.
2. In the unzipped folder, start a static web server, for example `python3 -m http.server 8080`. Browsers only run WebAssembly and workers over `http://`, so opening `index.html` from disk does not work.
3. Open `http://localhost:8080`. Add `?open=demo` to open the demo article in the PDF reader, and `&view=reading` for its reading view.

For now the browser edition opens a demo library of well-known papers and keeps changes only until you close the tab. Web tabs, sync, importing files and anything else that needs your disk are in the desktop app only. The same build runs on the website's Demo page.

## Install with an AI agent

An agent with a shell, such as Claude Code, can do the install for you. Give it this page and ask it to follow this section. The **Download** page has a prompt to copy.

The steps below are written for the agent.

1. **Find the system.** Windows (x64), Linux (x86-64) or macOS (Apple Silicon). Any other system or CPU is not supported: tell the user and stop.
2. **Ask the user first.** On Windows, ask which parts they want: the app, the Word add-in and the browser connector (the default is all three). If they want the Word add-in, ask them to close Word. A silent install leaves the add-in as it is while Word is open.
3. **Download the release asset** from the latest release, https://github.com/ABorakati/zinc/releases/latest (public, no sign-in needed). With the GitHub CLI:

   ```sh
   # pattern: Windows "Zinc-*-win-x64-setup.exe", Linux "Zinc-*-x86_64.AppImage", macOS "Zinc-*-arm64.dmg"
   gh release download --repo ABorakati/zinc --pattern "<pattern>" --dir <temporary folder> --clobber
   ```

   Without `gh`, read the file names from https://api.github.com/repos/ABorakati/zinc/releases/latest (`assets[].browser_download_url`) and download the one that matches.

4. **Install it.**
   - **Windows** (PowerShell), with the parts the user chose:

     ```powershell
     $setup = Get-ChildItem <temporary folder> -Filter "Zinc-*-win-x64-setup.exe" | Select-Object -Last 1
     Start-Process $setup.FullName -Wait -ArgumentList '/S', '/COMPONENTS="app,word,connector"'
     Test-Path "$env:LOCALAPPDATA\Programs\Zinc\zinc-gpui.exe"   # must be True; if not, tell the user the install failed
     ```

     There is no administrator prompt, and a silent install shows no SmartScreen warning.
   - **Linux**: move the AppImage to a folder the user agrees to (for example `~/Applications`), then `chmod +x` it. Check that WebKitGTK 6 is installed (`ldconfig -p | grep libwebkitgtk-6.0`). If it is not, tell the user which package provides it on their distribution; do not install system packages without asking.
   - **macOS**: mount the image, copy the app, and unmount it:

     ```sh
     hdiutil attach -nobrowse -mountpoint /tmp/zinc-dmg <temporary folder>/Zinc-*-arm64.dmg
     ditto /tmp/zinc-dmg/Zinc.app /Applications/Zinc.app
     hdiutil detach /tmp/zinc-dmg
     ```

     Do not remove the quarantine flag or change Gatekeeper settings. Tell the user to open Zinc the first time with right-click > **Open**.
5. **Never touch security settings.** Do not change SmartScreen, Gatekeeper or any other security setting.
6. **Hand over to the user.** These steps need a person:
   - **Start Zinc** and choose a library (see [First run](first-run.md)). Importing from Zotero only reads the Zotero data folder. Do not copy, move or edit the Zotero data folder or a library file yourself.
   - **Windows, if they chose the browser connector: load the extension.** A browser does not let a program add an extension. Tell the user: open `edge://extensions` or `chrome://extensions`, turn on **Developer mode**, click **Load unpacked**, and pick `%LOCALAPPDATA%\Programs\Zinc\connector\extension`. The extension id must be `pakgagonakcalfbmckaolkpidcojacaf`.
   - **Linux and macOS: saving from the browser and citing in LibreOffice / WordCraft.** Suggest the official Zotero Connector (and the official LibreOffice Zotero plugin or WordCraft). They work with Zinc over Zotero's ports (`23119` and `23116`), and turning on **Background daemon** or **System tray** under **Settings > Integrations** keeps them working when Zinc's window is closed ([Existing Zotero plugins & tools](zotero-plugins.md)).
7. **Connect the agent to the library (optional).** Ask the user first. When Zinc is running, its library MCP server answers on `http://127.0.0.1:23120/mcp` on every system. For Claude Code:

   ```sh
   claude mcp add --transport http zotero-next-http --scope user http://127.0.0.1:23120/mcp
   ```

   On Windows the Word add-in has its own MCP server, which needs a token from a file. Follow [MCP for AI agents](mcp.md) and never print the token.
8. **Clean up.** Delete the temporary folder (the download and the log) once the install has worked.

## Checking a download

The Linux AppImage, the macOS disk image, the Zinc Connector zips and the browser edition's zip are built by GitHub Actions, and from 0.1.18 each comes with a GitHub attestation: a signed record of the workflow and commit that built it. With the [GitHub CLI](https://cli.github.com/) installed:

```bash
gh attestation verify Zinc-0.1.18-x86_64.AppImage -R ABorakati/zinc
```

The Windows installer is built outside GitHub Actions and has no attestation. Its SHA-256 is in the `.json` file next to it on the release page.

## Notes

- Windows: web tabs and the rich note editor use Microsoft Edge WebView2, preinstalled on Windows 11; see [Troubleshooting](troubleshooting.md) if they do not appear. The Word add-in is built for .NET Framework 4.8 and works with desktop Word.
- macOS: web tabs and the note editor use the system's WebKit; nothing to install.
