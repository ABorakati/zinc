# Troubleshooting and FAQ

First look at the [log](logs-and-reports.md). **Tools > Report a problem...** gathers the relevant part for you.

## The app will not open my library

- **"This library was opened by a newer version of Zinc".** The library file was migrated by a newer build than the one you are running. Nothing was changed. Install the newer version ([Updates](updates.md)).
- **A migration failed.** The library file is unchanged (the migration runs in one transaction that is rolled back). The message names the backup `library.backup-v<from>-to-v<to>-<time>.sqlite` that was made next to the library first. See [Database and migrations](../developer-guide/database.md).
- **"The library was not upgraded".** The disk that holds the library is too full for the backup and the upgrade. The message says how many MB are needed. Your library has not been changed: free some space and start Zinc again.
- **The first-run screen appears every time.** The saved library path points at a file that is not there, for example on an unplugged drive. The screen says so. Reconnect the drive, or open or import another library ([First run](first-run.md)).

## The browser connector or a Zotero plugin says Zotero is not running

Zinc answers the official Zotero Connector, Better BibTeX tools and the Zotero 10 Local Web API on port **23119**, and the official LibreOffice Zotero plugin and WordCraft on port **23116**.

- **Check live status:** Open **Settings > Integrations** and check **Live Zotero Port Status**. Make sure the matching port toggle is turned on and shows **Active**.
- **Zotero is already open:** Only one app can hold port 23119 or 23116 at a time. When Zotero holds a port, Settings shows **Port busy**; quit Zotero and Zinc takes over automatically within a second.
- **Zinc was closed:** By default, closing the window stops the local ports. Set **Settings > Integrations > When Zinc closes** to **Background daemon** or **System tray** (and optionally enable **Start background service at login**) so plugins keep working with the window closed. See [Existing Zotero plugins & tools](zotero-plugins.md).
- On Windows you can also use the native-messaging Zinc Connector, which does not need either program running ([Adding items](adding-items.md)).

## Port 23120 is busy

The core API normally uses 23120. If another copy of Zinc already holds it, the new process takes another free port.

## Zinc does not start on Linux

Run it from a terminal and read the error.

- **`GLIBC_2.39' not found`** (or another `GLIBC` or `GLIBCXX` number): the system is too old for Zinc. It needs Ubuntu 24.04, Debian 13, Fedora 40, or newer.
- **`cannot open shared object file`**: a system library is missing. Install the packages listed under [Linux](install.md#linux).

## Web tabs or rich notes do not appear

They use the system web view and the note editor build. When the note editor is not available, notes fall back to a plainer Markdown editor ([Notes and web tabs](notes-and-web-tabs.md)).

- **Windows.** The web view is Microsoft Edge WebView2, preinstalled on Windows 11.
- **macOS.** It is the system's WKWebView. There is nothing to install.
- **Linux.** It is WebKitGTK 4.1, which works inside the Zinc window only in an X11 session. On Wayland, use **Open in Browser** instead.

## Find Full Text, or add from URL, finds nothing

Add from URL runs Zotero's translators and falls back to a plain webpage item when none matches. A translator is limited to 60 seconds and 25 HTTP requests ([translators](../developer-guide/translators.md)). Some publishers need your institution's sign-in for full text ([Find Full Text](find-full-text.md)).

## Windows says the publisher is unknown, or macOS will not open Zinc

The installers are not code-signed yet, so both systems warn you the first time.

- **Windows (SmartScreen).** Click **More info**, then **Run anyway**.
- **macOS.** Open the **Applications** folder, right-click **Zinc**, choose **Open**, then **Open** again. On macOS 15 and later, if there is no **Open** button, try to open Zinc once, then go to **System Settings > Privacy & Security** and click **Open Anyway**.
- **Linux.** There is no warning. If the AppImage will not start, run `chmod +x` on it, or allow it to run as a program in the file manager's properties.

## Word

The Word add-in and the Word MCP server are Windows only.

- **The sidebar does not appear.** Check that the **Word add-in** component was installed ([Install](install.md)) and see [The Word add-in](word.md).
- **Open in Zinc opens the PDF instead of selecting the item.** That is intended. Zinc opens the item's PDF, else its EPUB, else its web snapshot. Only an item with no file is selected in the **Library** tab ([The Word add-in](word.md#open-in-zinc)).
- **"Zinc was started but did not answer" or "Zinc stopped as soon as it was started".** To cite while Zinc is closed, the add-in starts Zinc's engine in the background, without a window. This message means the engine could not start. Open Zinc, check that it shows your library, then try again in Word.
- **"Zinc is not running and was not found".** The add-in cannot find the Zinc program. Install Zinc, or reinstall the add-in from **Settings > Integrations** if you moved Zinc.
- **A citation in Word looks different from Zotero's.** The default formatter, citeproc-rs, matches Zotero's formatter in 97.8% of our test citations and reference lists across all 2,867 official styles. The rest are known mistakes in Zotero's formatter that it does not copy, so a citation can differ from what Zotero prints. For exactly Zotero's output, open **Settings > Cite > Formatting mode** and choose **Zotero's formatter** (citeproc-js), then click **Refresh all** in Word ([Formatting mode](citations.md#formatting-mode)).
- **Updating a long document is slow.** In the sidebar's gear panel, turn off **Automatically update citations**. New or edited citations then show a dashed underline until you click **Refresh all** ([Delayed updates](word.md#delayed-updates)).
- **"Track Changes locked: citations can't be changed".** Tracking is locked in the document. Unlock it under **Review > Track Changes > Lock Tracking**, or work on a copy ([Tables and Track Changes](word.md#tables-and-track-changes)).
- **An agent gets 401 from the Word MCP.** It needs the bearer token from the add-in's token file, and requests from a browser (with an `Origin` header) are refused ([MCP](mcp.md)).

## Other AI apps

- **"Zinc does not let other AI apps use the library now", or an assistant cannot connect to Zinc.** Turn on **Settings > AI > Let other AI apps use your library**, then restart or reconnect the assistant ([MCP](mcp.md#turn-it-on)).

## Sync

- **Changes do not reach zotero.org.** Check that **Send changes to zotero.org** is on and that your API key allows writing. If local Zotero uses the same account, Zinc reads Zotero directly and sends its own changes through zotero.org ([Sync](sync.md#using-both-together)).
- **Attachment files are missing after switching to zotero.org.** Check that **Attachment files** is not set to **Don't sync files**, and that your API key allows file access. The default is **Download only**, so files added in Zinc are not sent. Use the **Online-only files** check before you clear zotero.org storage.

## AI Chat

AI Chat is in the desktop app only and stays off until you turn it on.

- **No assistant, or one is missing.** Click **Add assistant…** to install one from the list, or click **Refresh assistants** in **Chat settings** after you install one yourself.
- **Not signed in.** Pick one of the sign-in choices that the chat shows in place of the message box.
- **Needs an add-on.** Click **Set up** next to Claude Code or Codex to see the exact files, sizes and folder before downloading, or click **Set up by hand**.
- **Usage limit reached.** The limit comes from the assistant's provider under your account. Wait until it resets or switch assistants. See [AI Chat](ai-chat.md).

## Updates are not offered

- **Version 0.1.10 or earlier.** These cannot update themselves. Install a newer release by hand ([Install](install.md)); from 0.1.11 on, Zinc updates itself.
- **A build run from source, or one without an update key,** never updates ([Updates](updates.md)).
- **"Could not install the update", or "has to be installed by hand".** On Linux the AppImage must be started from its own file, in a folder you can write to. On macOS Zinc must be in Applications (or another writable folder), not run from the disk image. Otherwise install the new release by hand ([Install](install.md)).
- **Nothing is offered.** Press **Check now** under **Settings > System > Updates**; it works even with **Check automatically** off. Leave **Update feed** empty unless you mean to use another one.

## FAQ

**Does it change my Zotero data?** Import only reads the Zotero data folder. Writing changes back into Zotero's database is a separate setting, **Write changes into Zotero** ([Sync](sync.md)).

**Where is my library?** In a single `.sqlite` file. **Settings > Files and folders > Library location** shows the path ([First run](first-run.md)).

**Is anything sent over the network without my asking?** Logs stay on your computer. The app contacts the update feed (the latest GitHub release) unless you turn off **Check automatically**, sync services only when you turn them on, and sites you add items from.

**Can I use it on macOS or Linux?** Yes. There is a Linux x64 AppImage and a macOS disk image for Apple Silicon (macOS 13 or later). See [Install](install.md). The Word add-in is Windows only; the browser connector helper (`zinc-host`) and auto-update work on all three systems.

**Can I use it with the official Zotero Connector or other Zotero plugins?** Yes. Zinc listens on Zotero's own local ports (`23119` for the official Zotero Connector, Better BibTeX tools and Zotero 10 Local Web API v3; `23116` for the official LibreOffice Zotero plugin and WordCraft) on Windows, Linux and macOS, with an optional background daemon or system tray so they keep working when the window is closed. See [Existing Zotero plugins & tools](zotero-plugins.md). The Zinc Web extension also works with the app closed via `zinc-host` ([Adding items](adding-items.md)).

**How do I report a bug?** [Logs and Report a problem](logs-and-reports.md).
