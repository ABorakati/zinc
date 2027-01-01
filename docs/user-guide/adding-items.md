# Adding items

There are several ways to get a reference into the library. The **Add** button in the toolbar (the blue **+ Add** button) lists most of them:

| Menu entry | Shortcut | What it does |
|---|---|---|
| **Add Item by Identifier…** | none (give it one in [Settings > Shortcuts](settings.md#shortcuts)) | Looks up one or more identifiers. |
| **Add from URL…** | none | Captures metadata and PDFs from a web page using Zinc's built-in Rust extractor, WASM site extractors, or optional Zotero translators. |
| **New Item…** | `Ctrl+Shift+N` | Creates an empty item of a type you pick. |
| **New Standalone Note** | `Ctrl+Shift+O` | Creates a note that has no parent item (see [Notes](notes-and-web-tabs.md)). |

New items go into the collection you have selected, or into **My Library** when no collection is selected.

## Drag files in, paste identifiers

**Drag and drop.** Drop files anywhere on the window. A file dropped on a collection in the sidebar is added to that collection. A file dropped on the item pane is attached to the paper shown there, and a file dropped on an expanded paper in the list, or on the attachments below it, is attached to that paper. Elsewhere, each file becomes a stored attachment of its own, and a PDF is then recognised in the background (see [Retrieve Metadata for PDF](#retrieve-metadata-for-pdf)). The Trash takes no files.

To import a list of references, such as a `.bib` or `.ris` file, use **Import…** instead (see [Import and export](import-export.md)).

**Paste.** With the item list focused, press `Ctrl+V` when the clipboard contains only identifiers (DOIs, PMIDs, PMCIDs, arXiv IDs, ISBNs, or `doi.org`, arXiv and PubMed links). They are added straight away, exactly as if you had used **Add Item by Identifier…**.

## Add by identifier

Choose **Add > Add Item by Identifier…**, or paste identifiers into the list (above). If the clipboard holds identifiers the box is pre-filled with them. Enter one or several identifiers separated by new lines or commas, then click **Add**.

| Kind | Examples | Looked up in |
|---|---|---|
| DOI | `10.1038/171737a0`, `https://doi.org/10.1038/171737a0` | Crossref |
| PMID | `31452104`, `PMID: 31452104` | PubMed |
| PMCID | `PMC1234567` | Europe PMC |
| arXiv ID | `arXiv:1706.03762`, `1706.03762v7`, an `arxiv.org/abs/` link | arXiv |
| ISBN | `978-0-13-468599-1` (ISBN-10 and ISBN-13) | Open Library and Google Books |

A summary appears when the lookup finishes: how many items were added, how many were already in the library, and how many failed (with the reason). If some identifiers fail, the box keeps only those so you can correct and retry. The first new item is selected afterwards.

To add papers from a script, or to let an AI assistant do it, see [Command line](command-line.md#add-papers) and [MCP for AI agents](mcp.md#adding-papers).

Two settings under **Settings > General > Adding items** affect this and the other add routes:

- **Automatically attach associated PDFs when adding items**: after adding, runs [Find Full Text](find-full-text.md) on the new items.
- **Automatically tag items with keywords and subject headings**: adds tags from keywords and subject headings found in the fetched metadata.

## Add from URL

Choose **Add > Add from URL…**, paste the address of an article, book, video, encyclopedia entry or other web page, and click **Add**. Zinc fetches the page once over an SSRF-guarded connection and resolves it through a unified priority pipeline:

1. **Installed WASM web-extractor plugins** (`.znplugin` components targeting `zinc:plugin/web-extractor@0.1.0`): run first for sites where you installed a dedicated sandboxed extractor (for example, `youtube-extractor`). Errors or traps are isolated per plugin.
2. **Built-in pure-Rust HTML metadata extractor + identifier enrichment** (default, Apache-2.0): parses Highwire / Google Scholar (`citation_*`), PRISM, Schema.org JSON-LD and microdata (including `VideoObject`, `VisualArtwork`, `Book`, `Report`, `DefinedTerm`, `Preprint`), COinS, Dublin Core, OpenGraph, and `<link rel=alternate>` feeds in ~0.2–2 ms with zero JavaScript, then enriches any discovered DOI, PMID, PMCID, arXiv ID or ISBN via Crossref, PubMed, Europe PMC, arXiv and Open Library and promotes full-text PDF links to attachments.
3. **Optional user-synced Zotero site translators** (AGPL-3.0, not bundled): if you download Zotero's community translators in **Settings > Plugins > Web Extractors & Site Translators**, matching site translators run in Zinc's sandboxed WebAssembly translator runtime on bespoke pages without scholarly meta tags — or ahead of built-in extraction when **Prefer installed Zotero site translators** is turned on.
4. **Generic webpage fallback**: if no richer source matches, Zinc saves the page with its title and link.

- A bare address such as `example.org/paper` is accepted; the scheme is added for you.
- See [Plugins](plugins.md#web-extractors-and-optional-zotero-translators) and [Translators](../developer-guide/translators.md) for how WASM extractors and optional Zotero translators work.

## New items and attachments

**New Item…** shows a searchable list of item types. Pick one and an empty item is created in the current collection and selected, ready to fill in on the item pane.

Right-click an item to add something below it: **Add Note**, and **Add Attachment** with **Attach File…**, **Link to File…** or **Attach Link to URI…**. The section **Attachments** of the item pane has buttons for the same: **Attach File…**, **Link to File…** and **Attach Web Link…**. **Duplicate Item** copies the item's fields, creators, tags and collections (not its attachments, notes or annotations). **Duplicate Item** and **Create Parent Item…** are also in the **…** (More) menu at the top of the item pane. After one item is duplicated, or a new parent item is created, its title opens for editing so you can rename it right away.

- **Attach File**: a copy of the file is kept in the library's storage folder, and is synced with the library. The original stays where it is. You give the full path (or use **Browse…**).
- **Link to File**: you give the full path (or use **Browse…**); the file stays where it is, and is not synced.
- **Attach Link to URI**: an address and an optional title.

## Retrieve Metadata for PDF

When you add a standalone PDF (by dropping it), the app tries to identify it: it looks for a DOI or arXiv ID in the first pages, and otherwise searches by the likely title. If it finds the work it creates a parent item and moves the PDF under it; if the work is already in your library the PDF is attached to that item. A small panel at the bottom-left of the window shows each PDF as waiting, looking up, "Parent item created", "Attached to existing item", or "No match found".

This is on by default. You can run it yourself on a standalone PDF with **Retrieve Metadata for PDF** in the item menu. For a standalone attachment or note that is not a PDF, use **Create Parent Item…**, which asks for a DOI, ISBN, PMID or arXiv ID, or lets you create an empty parent of an item type you choose.

## The browser connector

To save from a web page with the browser's own button, install a connector extension. Two routes work across Windows, Linux and macOS, and they can be used side by side.

### Route 1: the Zotero port (23119)

Zinc answers on `127.0.0.1:23119`, the port the Zotero desktop client uses, so the official **Zotero Connector** extension works with it unchanged on Windows, Linux and macOS. Items, PDFs and snapshots saved from the extension appear in the library, and the extension's progress window offers your collections as targets, those of your groups too. The library or collection you have open in the app is used as the default. A group that you may not edit is not offered: while it is open, items go into **My Library**. If a group does not allow files, the item is saved without them, and a PDF alone goes into **My Library**.

How this route behaves:

- Only one app can hold port 23119 at a time. If Zotero is already open, Zotero answers while it runs, and Zinc automatically takes over within a second as soon as Zotero closes. Check **Settings > Integrations** to see live port status.
- If a second copy of Zinc is already running, it owns the port and the first window shows the same library.
- If the browser cannot download a paper's PDF, or the page has none, and the paper has a DOI, Zinc looks for an open-access copy in the sources chosen under **Settings > Find Full Text** ([Find Full Text](find-full-text.md#open-access-sources)). A slow search can finish after the extension's window has reported a failure; the PDF then still appears in the library.
- The Connector saves a page once. To save the same paper again, for example after you removed it from Zinc, reload the web page first. Until then the extension only shows its window from the first save again.
- To keep saving from the official Zotero Connector after you close the Zinc window, set **Settings > Integrations > When Zinc closes** to **Background daemon** or **System tray** (and optionally turn on **Start background service at login**). See [Existing Zotero plugins & tools](zotero-plugins.md) for details, including LibreOffice, WordCraft and the Zotero 10 Local Web API.

The Zinc Word add-in on Windows does not use port 23119 — it talks to Zinc on port 23120 (see [Word](word.md)). LibreOffice and WordCraft use Zotero's word-processor port 23116. All of these format citations with the formatter chosen in **Settings > Cite** (see [Formatting mode](citations.md#formatting-mode)).

### Route 2: Zinc Web browser extension (Desktop connector + standalone WASM mode)

Zinc ships its own unified, clean-room Manifest V3 browser extension (**Zinc Web**, `extension/`, `Apache-2.0`) for **Chrome, Edge, Brave, Vivaldi and Firefox** on Windows, Linux and macOS. It supports both **Desktop connector mode** and **standalone browser-only WASM mode** through a three-tier waterfall:

1. **Desktop HTTP** (when Desktop Zinc is open);
2. **Native Messaging Host** (`zinc-host`, host ID `org.zinc.connector_host`, works with Desktop Zinc closed);
3. **Standalone browser-only WASM library** (your full Zinc library compiled to WebAssembly inside the extension with IndexedDB storage and a clean-room EPUB and web-snapshot reader — works offline with zero local server or desktop install).

**Bundled `zinc-host` and automatic updates.** The native-messaging host **`zinc-host`** (`org.zinc.connector_host`) is bundled inside every Desktop installer (Linux AppImage, macOS `.app`, and Windows installer). On Desktop startup, Zinc automatically keeps the installed host (such as `~/.local/bin/zinc-host` on Linux) and browser native-messaging manifests up to date across Chrome, Chromium, Edge, Brave, Vivaldi and Firefox, while preserving any custom or unpacked extension IDs you have registered.

To register the native-messaging host or load an unpacked copy of the extension, open **Settings > Integrations** and use **Browser connector**:

1. Click **Install browser connector** (one click on Windows, Linux or macOS). This installs `zinc-host` and writes the native-messaging manifests for your browsers.
2. From desktop version 0.9.4, click **Get Zinc Extension** in **Settings > Integrations** (or on the first-run screen). No zip is needed. In Chrome or Edge, type `chrome://extensions` or `edge://extensions` in the address bar. Turn on **Developer mode**, choose **Load unpacked**, and paste the path. Keep **Developer mode** on. Without the desktop app, unzip `Zinc-Web-Chrome-<version>.zip` from the release page. In Firefox, add `Zinc-Web-Firefox-<version>.xpi`. See [Install](install.md#browser-extension-recommended-default).
3. **Uninstall** removes the native-messaging host and manifests. Remove the extension in the browser as well. If you uninstall Zinc, the extension folder stays so the extension keeps working in browser-only mode. You can delete it after you remove the extension.

#### Saving with the popup, Open in Zinc, and Open in Web

Click the Zinc button in the browser's toolbar. The extension detects bibliographic metadata (and forwards the browser tab's favicon so Zinc can pre-warm the card's frameless website icon immediately) and opens a popup under the button in the app's light or dark theme:

![The save popup: the saved article and its PDF, the collection, and Open PDF, Open in Zinc and Open library](../screenshots/connector-popup-light.png)

- **When a page is already in your library**: an *In your library* banner shows immediately with quick actions:
  - **Open PDF** (when a PDF is attached) or **Attach PDF** (when the current page is a PDF or offers one);
  - **Open in Zinc**: raises the Desktop app (starting it if closed), expands any collapsed groups, scrolls to and focuses the item in both **Table** and **Cards** views, and opens the PDF when present;
  - **Open in Web**: opens or focuses the item directly in **Zinc Web** (via `?item=` / `#item=` deep links) without reloading the WebAssembly app when a Zinc Web tab is already open.
- **While saving**: pick a **Collection**, add **Tags**, choose whether to attach a PDF, or select multiple results on search pages. **Cancel** stops the save; **Remove** moves items created by that save to the Trash.

#### Your library in the browser

![Your library in a browser tab: collections, the item list and an item's details](../screenshots/web-library-item-dark.png)

Right-click the Zinc button and choose **Open Zinc library**, or click **Open in Web** in the popup. Your library opens in a browser tab running the same pure-Rust GPUI interface compiled to WebAssembly:

- **The tab is read-only.** It shows a copy of your library, and changes made there could not be saved. Make changes in the desktop app.
- **With Desktop Zinc installed**: the tab shows your Desktop library, read through Desktop HTTP or `zinc-host`, so it works even with Desktop Zinc closed. Changes made in the Desktop app appear automatically.
- **Standalone browser-only mode (no Desktop app)**: the tab shows the library kept in the browser, with search, collections, tags, notes, PDF reading, Read Aloud (`speechSynthesis`) and `citeproc-rs` citations. Save new items with the Zinc button.
- **Moving a browser library into the app**: if you start in the browser and install Desktop Zinc later, install the browser connector (**Settings > Integrations**), then open the extension's settings page and click **Move your browser library into Zinc**. Items, collections, notes, annotations, tags and files are copied into the desktop library; items already there are skipped. The browser copy stays until you click **Delete the browser copy**.

When connected to Desktop Zinc through `zinc-host`, the helper limits what the browser tab can do: it refuses account routes (sync and integrations), routes that act on the computer (reveal a file, launch external programs, Mendeley import), and requests naming raw local paths. Use the Desktop app for those.

You can also host the web app yourself, with a library you can edit (see [Install](install.md#host-the-web-app-yourself)).

**PDFs, EPUBs and snapshots in the browser tab.** Double-click a PDF attachment to read it (zoom, rotate, search, outline, thumbnails, and Read Aloud via browser `speechSynthesis`). PDFs cannot be annotated in this tab. EPUBs and saved web snapshots open in Zinc's clean-room reader inside the extension.

Desktop-only features not available in the browser tab:

- **Add Note from Annotations**, native system printing, and modifying pages inside a PDF file (rotate/delete pages).
- Local-disk features such as direct `.bib` file editing, two-way `.bib` auto-export sync, and ZotMoov local folder moves.

Things to know:

- The collection offered as the target is the one selected in the app when it is running; otherwise it is the one last chosen in the popup; otherwise **My Library**.
- Word, LibreOffice and Google Docs integration are handled separately from this extension (see [Word](word.md) and [Existing Zotero plugins & tools](zotero-plugins.md)).
- The Zinc Web extension and the official Zotero Connector can both be installed side by side, though keeping just one avoids duplicate save buttons.
- Saved PDFs are stored straight away; their text may be indexed when Desktop Zinc next runs its indexer.

The native host's design, protocol and test setup are described in the repository at `connector-host/README.md`. For developers, see [Architecture](../developer-guide/architecture.md).

### Updates

If you installed Zinc Web from a browser store (Chrome Web Store, Edge Add-ons), the browser updates it by itself and you see no notice.

If you set up Zinc Web from the desktop app (version 0.9.4 or later), Zinc updates the extension folder automatically when the app updates. Open the Zinc button in your browser and click **Reload** (or click the reload arrow on `chrome://extensions` or `edge://extensions`). Keep **Developer mode** on.

To switch from your own unzipped folder to the folder Zinc manages, do not remove the old extension first. Just choose **Load unpacked** and pick the new folder. It takes over and keeps your settings and any browser-only library.

If you loaded it unpacked without the desktop app, download the new zip from the release page, unzip it over your folder, and click **Reload** in the Zinc popup (or the reload arrow on the extensions page).

If you uninstall Zinc, the extension folder stays so that the extension keeps working in browser-only mode. You can delete the folder after you remove the extension.

## After adding

Newly added items are selected so you can check them. Use [Duplicate Items](library.md#duplicates) to merge any copies, and [Find Full Text](find-full-text.md) to attach a PDF if one did not arrive.
