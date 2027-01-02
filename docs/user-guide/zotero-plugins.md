# Existing Zotero plugins & tools

Zinc listens on the same local ports that Zotero 10 uses, so existing Zotero browser extensions, word-processor plugins, citation scripts and note-taking integrations can connect to Zinc unchanged — on Windows, Linux and macOS.

You do not need to install separate Zinc-only versions of these tools. Close Zotero, open Zinc (or leave Zinc's background service running), and your existing Zotero tools talk to your Zinc library automatically.

## What works over Zotero's ports

Zinc serves two standard Zotero loopback ports on your computer (`127.0.0.1`, never reachable from the network):

| Port | What connects to it | What you can do |
| --- | --- | --- |
| **23119** (HTTP) | **Official Zotero Connector** (Chrome, Edge, Firefox, Safari) | Save articles, PDFs and snapshots straight into your selected Zinc collection, and use connector-based document integrations. |
| **23119** (HTTP) | **Zotero 10 Local Web API tools** (`/api/users/0/...`, `/api/groups/...`) | Read items, collections, tags, saved searches, BibTeX/CSL JSON exports, PDFs and full text from **Obsidian Zotero Integration / ZotLit**, `pyzotero(local=True)`, Raycast/Alfred extensions, Pandoc/LaTeX scripts and third-party Zotero MCP servers. |
| **23119** (HTTP) | **Better BibTeX tools** (`/better-bibtex/...`) | Pull `.bib`/CSL exports, query JSON-RPC and format citations from Pandoc filters, Obsidian, VS Code, Emacs, Vim and Typst. See [Better BibTeX](better-bibtex.md). |
| **23116** (TCP) | **Official LibreOffice Zotero plugin** & **WordCraft** | Insert and edit citations, insert and refresh bibliographies, change document citation styles and unlink citations using Zinc's native dialogs. |

**What does not run on these ports:** Zotero `.xpi` extensions that load inside Zotero's own application window cannot run directly in Zinc. For in-app extensions, Zinc uses sandboxed [Plugins](plugins.md) instead — and two of the most common Zotero plugins, [Better BibTeX](better-bibtex.md) and [ZotMoov attachment storage](zotmoov-storage.md), are already built in.

## Running side by side with Zotero

Only one program on your computer can listen on port 23119 or 23116 at a time.

- **Zotero closed:** Zinc claims both ports when it starts and shows **Active on :23119** and **Active on :23116** in **Settings > Integrations**.
- **Zotero already open:** Zinc still starts normally without errors, shows **Port 23119 busy** or **Port 23116 busy** in **Settings > Integrations**, and leaves the ports to Zotero while Zotero is open.
- **Automatic takeover:** As soon as you close Zotero, Zinc detects that the ports are free within a second and takes over automatically — no restart needed.

If you want to keep Zotero handling your plugins while using Zinc at the same time, switch off **Use Zotero's HTTP port (23119)** or **Use Zotero's Word Processor port (23116)** in **Settings > Integrations**.

## Settings > Integrations

Open **Settings** (**Ctrl+,**) > **Integrations** to see live port status and control how Zinc answers Zotero tools:

| Setting | Default | What it does |
| --- | --- | --- |
| **Live Zotero Port Status** | — | Live badges for **Zotero HTTP Port (23119)** and **Word Processor Port (23116)**: *Active*, *Port busy* (with guidance when Zotero holds it), *Starting…* or *Off*. |
| **Use Zotero's HTTP port (23119)** | On | Answers the official Zotero Connector, Better BibTeX tools and Zotero 10 integrations on `127.0.0.1:23119`. |
| **Enable Zotero 10 Local API (`/api/users/0`)** | On | Serves Zotero 10's Local Web API v3 on port 23119 (and on Zinc's local API port 23120), for reading your library. A program that wants to change it [has to ask you first](#programs-that-want-to-change-your-library). When active, shows `http://127.0.0.1:23119/api/users/0/items` with a **Copy URL** button. |
| **Programs that may change your library** | None | The programs you gave **Always Allow**, with the name each one gave itself and the day. **Remove** ends it at once. |
| **Use Zotero's Word Processor port (23116)** | On | Lets the official LibreOffice Zotero plugin and WordCraft insert and refresh citations directly from Zinc. |
| **When Zinc closes** | Quit completely | Chooses whether closing the window stops Zinc completely, hands off to a tiny **Background daemon**, or keeps Zinc in the **System tray**. |
| **Start Zinc's citation engine when an app needs it** | On, or off when Zotero is on your computer | Lets Word, LibreOffice, WordCraft and your browser use your library while Zinc is closed. See [below](#citing-while-zinc-is-closed). |
| **Start background service at login** | Off | Automatically starts Zinc's background service when you sign in so Zotero plugins work before you open the window. |

## Citing while Zinc is closed

With **Start Zinc's citation engine when an app needs it** on, you do not have to open Zinc before you cite. When Word, LibreOffice, WordCraft or your browser asks for Zinc, your computer starts a small engine without a window. It stops by itself after 15 minutes without use. When you open Zinc, the window takes over from the engine, and when you close it your computer waits for the next request again.

- **With Zotero on your computer** the switch starts off, because both programs use ports 23119 and 23116 and only one can have them. If you turn it on, Zotero's browser and word-processor plugins reach Zinc instead of Zotero, even while Zinc is closed. Turn it off to give the ports back.
- **On Linux** this needs systemd, which most distributions use. On other systems, and **on Windows**, nothing can start the engine on request. There it starts when you sign in and keeps running, and closing the Zinc window leaves it running, even with **Quit completely**. **Settings > Integrations** says so on those computers. If you choose **Quit** from the menu, it starts again the next time you sign in or open and close Zinc.
- **Before you delete Zinc**, turn the switch off so that your computer stops listening for it.
- **While documents or note folders are watched** ([Citations](citations.md)), the engine also starts when you sign in and does not stop after 15 minutes, because no app asks for it. Closing the Zinc window leaves it running, even with **Quit completely** (not on macOS, where Zinc itself stays open). Without any other background setting it does not use Zotero's ports. When you remove the last document and folder, this ends. **Start background service at login** stays as you set it.

**When a program asks for access.** A program that wants to use or change your library, or to open an attachment that can run code, needs your permission. If the Zinc window is closed, a small window asks you. Choose **Allow access** only if you started that program yourself just now. If you refuse or do not answer within a minute, no new window opens for a minute, and for longer each time it happens again. Open Zinc to be asked again at once.

## Keeping plugins working when the window is closed

Under **Settings > Integrations > When Zinc closes**, you choose what happens to Zinc itself:

- **Quit completely** (default): Closes Zinc. Ports 23119 and 23116 are free for other programs, unless apps may start the citation engine (see above). On macOS the red close button only closes the window and Zinc stays in the Dock, as Mac apps do: click its Dock icon to bring the library back, and choose **Quit Zinc** (`Cmd+Q`) to stop Zinc and free the ports.
- **Background daemon**: Closes the desktop window and keeps a lightweight headless service running in the background. Browser saves, Local API reads, Better BibTeX exports and word-processor refreshes keep working without a window on screen. If LibreOffice or WordCraft asks for a citation picker or Document Preferences dialog, Zinc opens only a compact floating picker window—leaving the main library closed—and exits the picker cleanly once your citation is inserted while the background daemon stays running. Reopening Zinc takes the ports back from the daemon cleanly (waiting for any in-progress citation update to finish first).
- **System tray**: Keeps Zinc tucked in your taskbar tray (Windows), menu bar (macOS) or desktop panel tray (Linux GNOME, KDE and COSMIC) for instant reopening and interactive citation dialogs. Triggering a citation opens only the standalone floating picker window while the main library stays minimized in the tray. Hovering the tray icon shows which ports are active; its menu offers **Open Zinc**, **Integrations Settings…** and **Quit Zinc**.

Turn on **Start background service at login** to launch your chosen background mode automatically when you sign in to your computer:

- With **System tray** selected, Zinc starts into the tray at login.
- With **Background daemon** (or **Quit completely**) selected, Zinc starts the headless background service at login.

## LibreOffice Writer and WordCraft

Both the official **LibreOffice Zotero plugin** and **WordCraft** communicate with Zotero over TCP port `23116`. Because Zinc implements that protocol directly, they work on Windows, Linux and macOS with no custom Zinc extension to install.

### Setup

1. Install or keep the official **Zotero LibreOffice Integration** extension in LibreOffice Writer (or use **WordCraft** with its built-in Zotero support).
2. Close Zotero if it is running.
3. Start Zinc (or enable its background service) and confirm **Word Processor Port (23116)** shows **Active on :23116** in **Settings > Integrations**.

### Using it

Click any Zotero toolbar action in LibreOffice Writer or WordCraft:

- **Add/Edit Citation:** Opens Zinc's standalone floating **Add Citation** picker directly over your document without raising the main library window. Search your library by title, author, year or citation key; press **Enter** (or click items) to build a multi-citation cluster, optionally add a page/locator, prefix, suffix or suppress author, and click **Insert Citation** (or press **Enter** on an empty search box).
- **Document Preferences:** Opens Zinc's standalone floating **Document Preferences** dialog to pick a CSL citation style (APA, Vancouver, IEEE, Chicago, Nature and any installed style), choose a language, pick **Footnotes** or **Endnotes** for note styles, and toggle automatic citation updates.
- **Add/Edit Bibliography**, **Refresh**, **Unlink Citations (Remove Codes)** and **Add Note:** Run directly against your document.

![Compact floating Add Citation picker over WordCraft searching the library](../screenshots/citation-picker-compact.png)

*The standalone floating Add Citation picker opens compactly over your editor—without lifting the main Zinc library window behind it—whether Zinc is open, minimized to the system tray, or running as a background daemon.*

![Expanded floating Add Citation picker with two selected references and locator, prefix, suffix and suppress-author options](../screenshots/citation-picker-expanded.png)

*Selecting references expands the floating picker smoothly to show the citation cluster chips and per-item locator, prefix, suffix and suppress-author controls.*

![Floating Document Preferences dialog over WordCraft showing CSL style filter, language selector and footnote/endnote options](../screenshots/document-preferences-floating.png)

*Document Preferences lets you choose a citation style, locale and note/update options directly over your document.*

Citations use the same Zotero field format and the citation formatter you chose under **Settings > Cite** ([Formatting mode](citations.md#formatting-mode)), so documents move cleanly back and forth between Zinc and Zotero.

For Microsoft Word on Windows, see [The Word add-in](word.md) for Zinc's dedicated Word sidebar and Word MCP server.

### If no window opens

With only the background service running, Zinc opens the citation window itself. If it cannot (for example, the service started before your desktop did, so it has no display), the document says "Zinc is not showing its citation dialog. Open Zinc and try again" within 20 seconds and is left as it was. Open Zinc once and repeat the command.

## ArtCraft office apps: WordCraft, DeckCraft and GridCraft

No plugin is needed for any of them, but only WordCraft can cite live:

| | WordCraft (documents) | DeckCraft (slides) | GridCraft (sheets) |
| --- | --- | --- | --- |
| Add or edit a citation, add a bibliography, change style, refresh, unlink, insert a note | Yes, from its **Citations** tab | No | No |
| Move citations between the text, footnotes and endnotes | Yes, in **Document Preferences** | No | No |
| Paste a citation or reference list copied from Zinc | Yes | Text only | Text only |
| Zinc can update the pasted citation later | Yes, when it scans the saved .docx or .odt file | No | No |

In a saved .docx or .odt file, from WordCraft or any other word processor, Zinc finds rich citations by their link and updates only their text. A pasted reference list has no such mark, so Zinc leaves it as it is: paste it again when it changes. In LibreOffice, save as .odt. Its .docx files can lose part of a citation's link, and Zinc then reports the citation and keeps its text.

DeckCraft and GridCraft 0.20 keep only the text of what you paste and drop the hidden link that Zinc needs to find a citation again. If you change style or edit a reference, paste the citation again.

## Browser connectors

The official **Zotero Connector** works in Chrome, Edge, Firefox and Safari on Windows, Linux and macOS via port `23119`. Click the Zotero save button on any journal article, book page or search results list, and it saves metadata, PDFs and snapshots directly into your Zinc library (into whichever collection is currently selected).

On Windows, you can also use the dedicated **Zinc Connector** native-messaging extension, which adds a save popup and opens your library in a browser tab without running a background service. See [Adding items](adding-items.md#the-browser-connector).

## Zotero 10 Local Web API tools (Obsidian, pyzotero, Raycast)

When **Enable Zotero 10 Local API (`/api/users/0`)** is on, Zinc answers Zotero Web API v3 requests at `http://127.0.0.1:23119/api/users/0/...` (and `/api/groups/...` for synced group libraries).

Examples of tools that work with this endpoint:

- **Obsidian** plugins such as Zotero Integration and ZotLit (configured for Zotero's local API or Better BibTeX on port 23119)
- **Python scripts** using `pyzotero`:

```python
from pyzotero import zotero
zot = zotero.Zotero(0, "user", local=True)
items = zot.top(limit=10)
```

- **Command-line checks** with `curl`:

```bash
curl "http://127.0.0.1:23119/api/users/0/items/top?limit=5"
curl "http://127.0.0.1:23119/api/users/0/items?format=bibtex&limit=10"
```

- **Raycast, Alfred and third-party Zotero MCP servers** that query Zotero's local API on port 23119.

Requests for formatted citations or bibliographies (`format=bib`, `include=bib`, `include=citation`) return an HTTP 400 error if the requested style is not installed or cannot be used, rather than blank text. On the `/settings` endpoints, Zinc connects `tagColors` directly to your library's coloured tags (stored locally in Zinc; not yet synced to Zotero or zotero.org) and refuses unsupported settings with HTTP 501 instead of accepting writes that would not sync.

### Programs that want to change your library

Any program on your computer can **read** your library through this address. To **change** it, a program needs a key, and only you can give it one. This works as in Zotero 10, so a tool made for Zotero 10 needs no changes.

When a program asks, Zinc shows **Let a program change your library?** with the name the program gives itself. If the Zinc window is closed and Zinc runs in the background, a small window asks. You can choose:

- **Deny:** the program gets no key. Closing the question, `Escape` and no answer within a minute mean the same.
- **Allow:** the program can make one change. One change can concern many papers.
- **Always Allow:** the program can change anything, also later, until you click **Remove** next to its name under **Settings > Integrations > Programs that may change your library**.

The buttons that say yes work only after the question has been in front for a moment without typing, so you cannot agree by accident. Dialogs, menus and messages of [plugins](plugins.md) wait until you have answered.

- **The name is only what the program says.** Zinc cannot check it. Say yes only if you started the program yourself just now.
- **Browser extensions** need a key here too. The save button of the Zotero Connector and of Zinc's own extension uses another address and works as before, without a question.
- **Web pages** can neither read, change nor ask. Zinc accepts only requests to `127.0.0.1`, `localhost` or `[::1]`.
- **Not more than five questions a minute.** After you say no twice in a row, Zinc asks nothing for a minute, then for longer each time. The program is told when to try again.

**What this does not protect against.** A program that runs on your computer under your name can also open the library file itself, or use a key that another program saved. The question stops programs and AI assistants that behave normally from changing your library without your knowledge. It does not stop malware.

#### If you write scripts

Before this version, a script could write to `/api/users/...` and `/api/groups/...` without a key. Now it gets an error until you change it:

| Answer | Meaning |
| --- | --- |
| `428` | The `Zotero-Server-ID` header is missing. Every answer has it, for example the one to `GET /api/` |
| `412` | The `Zotero-Server-ID` is of another library, or the paper changed in the meantime |
| `401` | The key is missing, was used up or was removed. Ask for a new one |
| `429` | Too many questions. Wait as long as `Retry-After` says |

With `pyzotero` 1.18 or later:

```python
from pyzotero import zotero
zot = zotero.Zotero(0, "user", local=True)
answer = zot.authorize_local("My script")   # Zinc asks you
zot.create_items([{"itemType": "book", "title": "A new book"}])
```

If you chose **Always Allow**, save `answer["key"]` where only you can read it, and pass it as `local_api_key` the next time. A script that runs while you are away needs such a key, because nobody can answer the question.

With `curl`:

```bash
id=$(curl -si http://127.0.0.1:23119/api/ | tr -d '\r' | awk 'tolower($1) == "zotero-server-id:" {print $2}')
curl -X POST http://127.0.0.1:23119/api/local/authorize \
  -H "Zotero-Server-ID: $id" -H "Content-Type: application/json" -d '{"appName": "My script"}'
curl -X POST http://127.0.0.1:23119/api/users/0/items \
  -H "Zotero-Server-ID: $id" -H "Zotero-API-Key: the key from the last answer" \
  -H "Content-Type: application/json" -d '[{"itemType": "book", "title": "A new book"}]'
```

## Troubleshooting

- **A plugin says "Zotero is not running".** Open **Settings > Integrations** and check **Live Zotero Port Status**. Make sure the matching port toggle is turned on and shows **Active**. If you closed Zinc, set **When Zinc closes** to **Background daemon** or **System tray**.
- **Badge shows "Port 23119 busy" or "Port 23116 busy".** Zotero (or another application) is currently holding that port. Close Zotero; Zinc takes over automatically within a second.
- **Local API returns HTTP 403.** Turn on **Enable Zotero 10 Local API (`/api/users/0`)** under **Settings > Integrations**, or make sure your tool is not sending a web-page `Origin` header.
- **A script gets HTTP 428 or 401.** It wants to change your library and has no key. See [If you write scripts](#if-you-write-scripts).
- **LibreOffice dialog did not pop to the front.** When running in **Background daemon** mode, Zinc opens a window automatically to display the picker. If your desktop focus-stealing prevention keeps it behind LibreOffice, switch to the Zinc window or use **System tray** mode.

For technical details on routes, headers, wire framing and CLI flags, see [Zotero port compatibility & background daemon](../developer-guide/zotero-port-compat.md).
