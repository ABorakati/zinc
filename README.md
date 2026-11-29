<p align="center"><img src="gpui-ui/assets/icon.svg" width="96" alt="Zinc logo"></p>

<h1 align="center">Zinc</h1>

**Zinc is a fast, modern, Zotero-compatible reference manager for Windows, Linux, macOS and the browser. It reads and writes your Zotero library.** Built as a pure-Rust application on Zed's GPUI, it opens in ~0.6 seconds, searches a 12,400-item library in milliseconds, uses a third of Zotero's working memory, and keeps saving references and inserting Word citations when the app is closed. It reads and syncs your Zotero data, runs Zotero's own translators, hosts sandboxed WebAssembly plugins, and includes a built-in MCP server for AI agents.

[![CI](https://github.com/ABorakati/zinc/actions/workflows/ci.yml/badge.svg)](https://github.com/ABorakati/zinc/actions/workflows/ci.yml)
<!-- The badges below are static. -->
![Platforms: Windows, Linux, macOS](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux%20%7C%20macOS-0078D4)
![Zotero-compatible](https://img.shields.io/badge/Zotero-compatible-CC2936?logo=zotero&logoColor=white)
![UI: Zed GPUI (Pure Rust)](https://img.shields.io/badge/UI-Zed%20GPUI%20(Pure%20Rust)-084CCF?logo=zedindustries&logoColor=white)
![Runtime: Native Rust](https://img.shields.io/badge/runtime-Native%20Rust-B7410E?logo=rust&logoColor=white)
![Native PDF: Pure Rust hayro](https://img.shields.io/badge/native%20PDF-Pure%20Rust%20hayro-B7410E?logo=rust&logoColor=white)
![Plugins: Wasmtime WASM](https://img.shields.io/badge/plugins-Wasmtime%20WASM-654FF0?logo=webassembly&logoColor=white)
[![Licence: AGPL-3.0-or-later](https://img.shields.io/badge/licence-AGPL--3.0--or--later-A42E2B?logo=gnu&logoColor=white)](LICENSE)
![Built with Claude Code](https://img.shields.io/badge/built%20with-Claude%20Code-D97757?logo=claude&logoColor=white)

![The library window in cards view, with collections on the left and the item pane on the right](docs/screenshots/library-cards-light.png)

Everything in the screenshots on this page comes from a demo library of well-known public papers, made only for these pictures.

## Why Zinc

- **A name of its own.** The project was called Zotero Next. Zotero is a trademark of the Corporation for Digital Scholarship, so the app needed a name that is not Zotero's.
- **Zn.** Zn is the chemical symbol for zinc, and ZN was already the project's short name. It still is, in its settings and environment variables.
- **Zinc keeps iron from rusting.** It is the metal used to galvanise iron. The entire application is written in Rust on GPUI, and its job is to keep your library in good shape.
- **It keeps the Z.** The name still sits next to Zotero.

## What is different

Zinc opens the same kind of library as Zotero and speaks the same connector protocol. What differs is the engine underneath: a single native Rust binary with zero JavaScript desktop runtime, no browser engine in the main window, and a pure-Rust PDF and citation stack. The numbers below compare it with an installed **Zotero 10.0.7** on one Windows 11 x64 machine, using a copy of a real library with 12,454 top-level items. The full tables, ranges and method are under [Benchmarks](#benchmarks).

### Fast

| | Zotero 10.0.7 | Zinc |
| --- | --- | --- |
| Window on screen | 1.83 s | 0.63 s |
| Library ready | 16.3 s | 0.65 s |
| Search a 12.4k-item library | 1.9 to 2.0 s | 2 to 106 ms |

Start-up is nearly 3 times faster to a window and 25 times faster to a usable library, with tight run-to-run variance (0.61 to 0.70 s). Searches answer roughly 18 to 950 times faster against the same library: 2 ms for a specific term, 37 ms for FTS5 full-text search, and 106 ms for a broad common word matching over 3,400 items. In the pure-Rust PDF reader, 2× HiDPI page rasterization takes 15.9 ms and structured Reading View reflow takes 0.46 ms (down from 5 to 6 s with the old JS document worker).

### Light

- **One native Rust process, zero Bun/Node runtime.** Zinc runs as a single native executable (`zinc-gpui.exe`, 53.0 MB) where Zotero 10 ran three processes. The library window is drawn directly on the GPU through Zed's GPUI instead of a web view.
- **One-third of Zotero's working memory.** Working set is 261 MB (194 MB private RAM) against 783 MB for Zotero with the same 12,454-item library open — and 4.1× lower private RAM than Zinc's earlier Bun AOT build (791 MB).
- **Smaller program folder, larger index database.** The standalone program folder is 62 MB against 241 MB for Zotero. The library SQLite file is larger (399 MB against 175 MB) because it maintains precomputed FTS5 full-text tables and a different schema layout.

### Modern

- A pure-Rust native interface drawn by [Zed's GPUI](https://www.gpui.rs) that compiles from the same codebase to desktop and browser WebAssembly: a **Cards** view with authors, venue, tags and one-click actions, and a sortable **Classic** table. Light and dark themes, coloured and pinned collections, your own sections, and grouping and multi-level sorting.
- A pure-Rust PDF reader on `hayro 0.8` (no PDFium binary required) with annotations, a **reflowed reading view** that lays out in under a millisecond and shows figures and tables as cards, and clickable reference and citation cards.
- Sandboxed WebAssembly plugins (`zinc:plugin@0.1.0`) powered by an embedded Wasmtime runtime, with **Install Plugin…** and two-step **Uninstall** built directly into Settings and the Plugin Manager.
- Drag files onto the window or a collection to add them, paste identifiers straight into the list, and drag citations into Word, a browser or an email.

### Works with the app closed

- **Save references from Chrome or Edge.** The browser connector fork talks to a small pure-Rust native host, so pages, PDFs and references are saved straight into your library with the app closed. They sync the next time it runs. A popup under the toolbar button picks the collection, removes or cancels a save, and opens the item in the app.
- **Browse your library in a browser tab.** The connector opens the same pure-Rust GPUI interface, compiled to WebAssembly, on your library through the same host. You can search it and change items, collections, tags and notes there. PDFs open there with `hayro`, and annotations made there are saved. EPUBs and web snapshots open in Zotero's reader in a new tab. The host refuses sync, integration and anything that acts on the computer or names a local file.
- **Cite in Word.** The Word add-in reads your library file directly and read-only. Searching, inserting citations and building a bibliography work with the app closed. The app starts only if you click **Open in Zinc** on a cited item, and that opens the item's PDF, EPUB or snapshot in Zinc's reader, or selects the item in the list when it has no file.
- **Ask an agent.** The library's MCP server also runs over stdio against the library file with the app closed.

### Built-in MCP for AI agents

The library has an MCP server in the core, with no plug-in to install. An agent such as Claude Code can search metadata, notes and PDF full text, read items and annotations, organise collections and tags, and format bibliographies in any CSL style. The Word add-in has its own MCP server, so an agent can also read and edit the citations in an open document. Neither server is reachable from other computers. See [MCP for AI agents](#mcp-for-ai-agents). No MCP server was found in the Zotero 10 install.

### Still your Zotero library

It imports your Zotero data folder (read only), keeps in step with a local Zotero or with zotero.org, runs Zotero's own translators, and works with the official Zotero Connector. Better BibTeX-style citation keys and auto-export, and ZotMoov-style file storage, are built in.

It is not a full replacement yet: existing Zotero XPI plugins must be ported to Zinc's sandboxed WebAssembly plugin format, there is no LibreOffice or Google Docs integration, and on Linux and macOS there is no Word add-in or closed-app connector yet. The [feature comparison](#feature-comparison-with-zotero-10) lists every difference.

## Contents

- [Why Zinc](#why-zinc)
- [What it is](#what-it-is)
- [Features](#features)
- [Screenshots](#screenshots)
- [Benchmarks](#benchmarks)
- [Feature comparison with Zotero 10](#feature-comparison-with-zotero-10)
- [Install](#install)
- [First run](#first-run)
- [The Word add-in](#the-word-add-in)
- [The browser connector](#the-browser-connector)
- [MCP for AI agents](#mcp-for-ai-agents)
- [Building from source](#building-from-source)
- [Repository layout](#repository-layout)
- [Acknowledgements](#acknowledgements)

## What it is

Zinc keeps a Zotero-format library (items, collections, tags, notes, annotations) in a local SQLite file and runs as a single pure-Rust application on desktop and in the browser.

- **The pure-Rust app** is `gpui-rs/`. It is a Cargo workspace built directly on [Zed's GPUI](https://www.gpui.rs) (`gpui` 1.30), with no Bun or Node runtime required at runtime. The same Rust UI codebase compiles to a native desktop executable (`zn-gpui-app` -> `zinc-gpui`) and to the browser WebAssembly edition (`zn-gpui-web` over `gpui_web` + `gpui_wgpu` + `@sqlite.org/sqlite-wasm`).
- **The shared Rust core** is `core/native/`. Its crates (`zn-db`, `zn-search`, `zn-ops`, `zn-pdf`, `zn-pdf-annot`, `zn-cite`, `zn-io`, `zn-bbt`, `zn-zport`, `zn-sync`, `zn-connector`, `zn-mcp`, `zn-plugin-sup`, `zn-core`) are linked directly into `zinc-gpui` with zero-copy in-process calls, while `zn-services` serves the local HTTP API, MCP endpoint, Zotero Connector port, and background sync.
- **PDF, citations, translators and plugins** all live in Rust: pure-Rust `hayro 0.8` rasterizes PDFs and extracts text/structure (no PDFium DLL); pure-Rust `hayagriva` formats standard CSL styles in milliseconds with an embedded QuickJS-NG (`rquickjs`) `citeproc-js` fallback for any custom CSL style and Zotero web translators; and an embedded **Wasmtime** host (`zn-wasm-runtime`) runs sandboxed `zinc:plugin@0.1.0` WebAssembly components with Install/Uninstall in Settings.
- **Legacy frontend**: `gpui-ui/` is the earlier Bun/SolidJS/GPUIX desktop frontend, kept in the repository alongside the TypeScript `core/` reference implementation and test suites.

## Features

### Library

- Two views: **Cards** (title, authors, venue, tags and one-click actions) and a **Classic** sortable table. In both, an item with attachments or notes has a twisty that opens them as child rows under it, as in Zotero.
- **Make the list yours**: choose what each card shows and Comfortable or Compact density, pick the table's columns from Zotero's full list, group the list by year, item type or publication, sort on up to four levels, and hide or show the side panes. Under Settings, Appearance, Sidebars, show, hide and reorder the sidebar groups and the item pane's sections. Unread items get a dot.
- **Organise collections your way**: give each collection a **colour** and an **icon** (book, star, flask, microscope and more), **pin** favourites to the top, and **group collections into your own named sections**, or group them by colour.
- Quick search (title/creator/year, all fields, or full text), Advanced Search and saved searches, coloured tags, duplicate detection and merging, trash, and **My Publications**.

### PDF reader

- A pure-Rust native reader on `hayro 0.8` (no PDFium binary required): fit-width, fit-page, spreads, rotate, full-document search, thumbnails and outline, dark and sepia page tints, and printing.
- **Annotations**: highlight, underline, note, ink, image and eraser, with colours, tags and comments. They are stored in the library, so they sync.
- **Hover a citation** such as `[3]` or "Vaswani et al., 2017" to see the reference: title, details and abstract, with **Add to library** (or **Open in library**) and a full-text lookup. Click to pin the card.
- **Hover "Figure 2" or "Table 3"** to see the figure itself, its caption and its page, with **Go to figure**.
- **Hover an entry in the bibliography** to see where the paper cites it, with the surrounding sentences.
- **Side panels** for the paper's **References** (the resolved bibliography, with a filter), **Figures & Tables** (thumbnails; click to jump) and **Supplementary** files, next to Outline, Thumbnails and Annotations.
- **Reading view**: a pure-Rust reflowed article layout built from the PDF in under a millisecond (`0.46 ms`), with your own font (Source Serif 4, Literata, the system font, or any font installed on the computer), size, spacing, width and theme. Each font and theme button previews itself. Figures and tables stay in place as cards, and citations and figure mentions are links, with **Back** to return.
- Page tools: delete and rotate pages.

### Notes and web

- A rich note editor (child notes and standalone notes), and "add note from annotations".
- Web tabs for saved snapshots and EPUB books (via `wry` native web views, created lazily on demand).

### Sync and storage

- **Two sync routes**, one active at a time: your **local Zotero** data folder, or **zotero.org** through the Web API (API key kept in the system's credential store: Windows Credential Manager, the macOS Keychain or the Secret Service on Linux; never in the database). zotero.org sync includes **group libraries**: groups appear under *Group Libraries* in the sidebar, with their collections, and read-only groups are never edited or uploaded to.
- Linked and stored files, with your own attachment folder (see [ZotMoov file storage](#zotmoov-file-storage)).
- **Find Full Text** and **Locate** engines, and "Cite" from any row.

### Getting references in and out

- **Zotero's translators, built in**: add from a URL, import and export in any format a Zotero translator handles (executed in an embedded QuickJS-NG runtime). RIS, BibTeX, CSL JSON, EndNote XML, PubMed, Zotero RDF and MODS also have fast native Rust importers.
- **Fast citation engine**: pure-Rust `hayagriva` formats standard CSL styles in milliseconds (5.5 ms warm APA 7th), with an embedded QuickJS-NG `citeproc-js` fallback for any custom CSL XML style.

### Better BibTeX

Built in, no plugin to install:

- **Citation keys** on every item, made from a key formula in BBT's own language (functions such as `auth`, `year`, `shorttitle`, filters such as `.lower`, alternatives with `|`). Pin a key to keep it; duplicates get a postfix.
- **Better BibTeX, Better BibLaTeX, Better CSL JSON and Better CSL YAML** exports for an item, a collection or the whole library.
- **Automatic exports**: a `.bib` or CSL file kept in step with a collection or the library, on change or when idle, written atomically.
- **BBT's HTTP endpoints** on port 23119 (cite-as-you-write, JSON-RPC, export URLs), so Pandoc filters and citation pickers in Obsidian, VS Code, Emacs and vim keep working.

### ZotMoov file storage

Built in, no plugin to install:

- **Keep attachments in your own folder** (for example in OneDrive), as linked files, with a subfolder pattern in ZotMoov's wildcards such as `{%a}/{%y}`. One click applies ZotMoov's defaults.
- New files from the browser, imports and Find Full Text **go there automatically**, named `Author - Year - Title` from their item and tagged `zotmoov`.
- **Move or copy existing attachments** there with a preview first, convert linked files back to stored files, and delete files with their items.
- **Attach Newest File** from a folder such as Downloads.
- Moves are safe: each file is copied, checked, recorded, and only then removed; online-only OneDrive files and files in use are skipped.

### Around the app

- **Sandboxed WebAssembly plugins**: embedded Wasmtime host (`zinc:plugin@0.1.0`) with **Install Plugin…** (`.znplugin`, `.zip`, or plugin folder), toggle switches, and two-step **Uninstall** directly in Settings > Plugins and the Plugin Manager modal.
- **Word add-in** with a sidebar and its own MCP server.
- **Browser connector**: the Zotero connector port (23119), or a native-messaging fork of the connector backed by a pure-Rust host (`zn-connector-host`) that works even when the app is closed, with a save popup and your library in a browser tab.
- **MCP server** in the core, so AI agents can search and manage the library.
- A per-user **Windows installer** with **signed auto-update**, an **AppImage** and tarball for Linux, a **disk image** for macOS, crash logging and versioned database migrations.

## Screenshots

| | |
| --- | --- |
| ![Library, dark theme](docs/screenshots/library-cards-dark.png) | ![Classic table view](docs/screenshots/classic-table-dark.png) |
| Cards view, dark theme | Classic table, grouped by year |
| ![PDF reader with annotations, light](docs/screenshots/pdf-reader-annotations-light.png) | ![PDF reader with annotations, dark](docs/screenshots/pdf-reader-annotations-dark.png) |
| PDF reader with the annotations panel | The same, dark page tint |
| ![Reading view showing a table](docs/screenshots/reading-view-table.png) | ![Reader settings](docs/screenshots/settings-reader-dark.png) |
| Reading view with a table as a card | Settings, Reader section |

The sidebar in the first screenshot shows coloured collections with icons, a pinned group and user-made sections.

## Benchmarks

Start-up, memory, search, citation and PDF speed, measured on one Windows 11 x64 machine. Numbers move from run to run on a busy machine (the ranges below show by how much), so read them as a guide, not a promise.

### Zinc against Zotero 10

The same library in both programs: a copy of a real library with 12,454 top-level items (82 collections, 36,051 tags; ~28.5k rows counting attachments and notes). Zotero is the installed **Zotero 10.0.7** (Windows x64) on a copy of its own data folder; Zinc is the pure-Rust `gpui-rs` `--release` build (`zinc-gpui.exe`) on a copy of the same library. Three runs of each, the app closed between runs, results shown as **median (range)**.

| Measure | Zotero 10.0.7 | Zinc |
| --- | --- | --- |
| Window on screen | 1.83 s (1.81 to 1.89) | 0.63 s (0.61 to 0.70) |
| Library ready (local data API answers) | 16.3 s (16.2 to 16.4) | 0.65 s (0.62 to 0.71) |
| Memory, working set, whole process tree | 783 MB (757 to 887) | 261 MB (259 to 264) |
| Processes | 3 | 1 |
| Search through the local API, common word (3.4k to 5.1k hits) | 1872 ms (1823 to 1890) | 106 ms (95 to 372) |
| Search through the local API, specific term (77 to 550 hits) | 1957 ms (1940 to 1967) | 2 ms (2 to 15) |
| Search through the local API, FTS5 full-text (543 hits) | 2036 ms (1926 to 2043) | 37 ms (36 to 63) |
| Program folder | 241 MB | 62 MB |
| Library database | 175 MB | 399 MB |

*How measured* (Zotero baseline from `gpui-ui/scripts/bench-vs-zotero.ts`; pure-Rust Zinc measured with `gpui-rs/crates/zn-bench` `--release` against the same 12,454-item library copy):

- **Window on screen**: time from starting the process until the first visible top-level window owned by it or its children appears. For Zotero that first window is its main window before the library is shown; the window titled with the library appeared at 4.6 s (4.5 to 4.7). For Zinc (`zinc-gpui.exe`), cold launch took 0.70 s and warm launches took 0.61 to 0.63 s.
- **Library ready**: time until the program's local data API answers a request for one top-level item (Zotero: `/api/users/0/items/top?limit=1`; Zinc: `/api/items?limit=1`). Zotero 10's API gave an error and then stopped answering when called before its start-up finished, so the first request is sent only after its main window shows the library.
- **Memory**: working set (the memory the app holds in RAM) summed over the whole process tree after the library is open. Zinc runs its UI, SQLite database, HTTP/MCP services, PDF engine and Wasmtime host in one native Rust process (261 MB working set; 194 MB private bytes).
- **Search**: repeated timed queries with full results read (`limit=25` for API requests; FTS5 full-text search across notes and extracted PDF text). These compare end-to-end query latency on the same 12,454-item library copy; Zotero and Zinc index slightly different fields and hit counts, so compare them as "one search request", not identical SQL work.
- **Sizes**: the program folder (`C:\Program Files\Zotero`; Zinc's standalone `gpui-rs/dist/zinc/` folder with `zinc-gpui.exe`, 26 font files (8 variable fonts, static Bold and Italic faces, and Noto Sans Arabic and Hebrew) and 233 Lucide SVG icons) and the library database file (`zotero.sqlite`; Zinc's SQLite library with FTS5 tables). They hold different things, so database sizes are not like-for-like.
- **Isolation**: Zotero ran from a new profile (`-profile`, `-no-remote`) on a copy with sync, updates and background renaming off. Zinc ran on a read-only/throwaway copy with sync off and isolated settings folders. Neither real library was modified.

### Zinc on its own

Pure-Rust `zn-bench` (`--release`) measurements on the 12,454-item / 82-collection / 36,051-tag library copy, plus the release WebAssembly build (`zn-gpui-web`):

| Measure | Result |
| --- | --- |
| Standalone executable (`zinc-gpui.exe`) | 53.0 MB (program folder ~62 MB with fonts and icons) |
| Window on screen (cold / warm median) | 698 ms cold / 630 ms warm (range 609 to 698 ms) |
| Private RAM / Working set (median) | 194 MB private (190 to 196 MB) / 261 MB working set (259 to 264 MB) |
| Initial 200-item page load | 8.0 ms |
| Group by year (62 buckets) | 70.0 ms |
| Citation format, pure-Rust Hayagriva APA 7th (warm) | 5.5 ms (QuickJS `citeproc-js` fallback: 146 ms APA / 40 ms Vancouver) |
| PDF open + word extract (`hayro 0.8`, 3 pages) | 4.0 ms |
| PDF page rasterize at 2× HiDPI (`1224×1584`, `hayro 0.8`) | 15.9 ms |
| Reading View structured reflow (pure Rust) | 0.46 ms (down from 5 to 6 s with the JS document worker) |
| Refs / figures / citations analysis | 1.1 ms |
| Full-document PDF search | 0.07 ms |
| Browser WebAssembly bundle (`zn-gpui-web`, `--release`) | 30.7 MB raw / 10.4 MB gzip |

Private RAM is **4.1× lower** than the earlier Bun AOT build (`194 MB` vs `791 MB`). The browser WebAssembly bundle (`zn-gpui-web`) includes its fonts (4 variable fonts, static Bold and Italic faces, and Noto Sans Arabic and Hebrew), 233 Lucide icons, `hayro`, `hayagriva`, SQLite WASM, and the full desktop UI compiled from the same Rust codebase.

*How measured:* run `cargo run --release -p zn-bench -- --db <path-to-library-COPY.sqlite> --exe target/release/zinc-gpui.exe` inside `gpui-rs/`. `zn-bench` refuses to touch a live library database and runs all benchmarks against an isolated copy.

## Feature comparison with Zotero 10

✅ yes, ⚠️ partly, ❌ no. "Zotero 10" means the desktop app (checked against version 10.0.7) with no extra plugins unless noted. The Zotero column was checked against the files of an installed Zotero 10.0.7 (its interface strings, preferences and code). "Unverified" means the install could not confirm the point.

| Area | Zotero 10 | Zinc | Notes |
| --- | :---: | :---: | --- |
| Library, collections and sub-collections | ✅ | ✅ | Collection colours, icons, pins and sections are extras, kept locally and not synced. |
| Saved searches | ✅ | ⚠️ | Work locally and import from Zotero. They do not sync to zotero.org. |
| Tags, tag colours, automatic tags | ✅ | ✅ | |
| PDF reader and annotations | ✅ | ⚠️ | Pure-Rust `hayro 0.8` renderer: highlight, underline, note, ink, image, eraser. Zotero 10 also has a Text annotation tool, which Zinc does not. Printing a PDF from Zinc does not include reader annotations. |
| Reading view (reflowed article) | ✅ | ✅ | Zotero 10 has a Reading Mode button for PDFs and web snapshots. Zinc reflows PDFs in pure Rust (0.46 ms) with figures and tables as cards, and reference and citation cards. |
| Read Aloud | ✅ | ❌ | Zotero 10: text-to-speech with local voices; its online voices need a Zotero login. |
| Notes | ✅ | ✅ | Rich editor, child and standalone notes. |
| Attachments and notes under items in the list | ✅ | ✅ | A twisty opens child rows, in Cards and in the Classic table. |
| Snapshots and EPUB | ✅ | ✅ | Opened in web tabs. |
| Sync with zotero.org | ✅ | ⚠️ | Items, collections, tags, notes, annotations and files. Your own library and your group libraries (read-only groups never upload). |
| Sync through a local Zotero | n/a | ✅ | Reads and writes the Zotero data folder. |
| Word plugin | ✅ | ✅ | Word only, with a sidebar. |
| LibreOffice plugin | ✅ | ❌ | Zotero 10 ships the LibreOffice extension. Not planned for Zinc. |
| Google Docs | ✅ | ❌ | Zotero 10 handles Google Docs through the browser connector (the install has the integration code); not tested end to end, so unverified. Not planned for Zinc. |
| Browser connector | ✅ | ✅ | Works with the official connector on port 23119, or with the native-messaging fork, which also opens your library in a browser tab where you can edit it. |
| Translators, import and export | ✅ | ✅ | Zotero's own translators (in QuickJS-NG), plus native Rust importers for common formats. |
| Citation styles | ✅ | ✅ | Pure-Rust `hayagriva` CSL engine (5.5 ms) with embedded QuickJS-NG `citeproc-js` fallback for any CSL style. |
| Drag citations into other apps | ✅ | ✅ | Drop items on Word, a browser or an email to insert the Quick Copy text; Shift gives a citation instead of a bibliography entry. Windows only in Zinc. |
| Institutional access for PDFs | ✅ | ✅ | Zotero 10 uses library proxy settings. Zinc adds a sign-in window for OpenAthens, Shibboleth and library proxies, and keeps the session between runs. |
| Better BibTeX | ⚠️ | ✅ | In Zotero it is a third-party plugin. Zotero 10 has a Citation Key field, but no key formulas, pinned keys or auto-export were found in its own files. Built in here: keys, exports, auto-export, endpoints. |
| ZotMoov | ⚠️ | ✅ | A third-party plugin in Zotero. Zotero 10 has built-in file renaming, but no move-to-folder feature was found. The ideas are built in here. |
| Find Full Text | ✅ | ✅ | Zotero calls it Find Available PDF. |
| Locate engines | ✅ | ✅ | Zotero calls them Lookup Engines. |
| Duplicate detection and merge | ✅ | ✅ | |
| My Publications | ✅ | ✅ | |
| Group libraries | ✅ | ⚠️ | Synced through zotero.org: sidebar section, collections, items, tags and adding items. Not yet for group Trash, saved searches or a local-Zotero route. |
| Plugins and extensions | ✅ | ⚠️ | Sandboxed `zinc:plugin@0.1.0` WebAssembly plugins hosted in Wasmtime with Install/Uninstall in Settings and the Plugin Manager; existing Zotero XPI plugins must be ported. |
| macOS and Linux | ✅ | ⚠️ | Linux x86-64 (AppImage and tarball) and macOS (disk image). The Word add-in, the closed-app connector, auto-update and the Find Full Text sign-in window are Windows only. For Zotero 10 this is unverified: the install checked here is the Windows build. |
| Mobile apps | ✅ | ❌ | Unverified for Zotero 10 (a desktop install cannot show it). Sync through zotero.org and use Zotero's own mobile apps. |
| Local API for other programs | ✅ | ✅ | Zotero 10: an HTTP API on the Zotero Connector port, off by default (a preference turns it on). Zinc: the core's HTTP API on port 23120 and connector port 23119. |
| MCP server for AI agents | ❌ | ✅ | In the core, and in the Word add-in. No MCP server was found in the Zotero 10 install. |

## Install

### Windows

1. Open the **Releases** page of this repository (it is public, so you need no sign-in) and download `Zinc-<version>-win-x64-setup.exe` (or the portable `Zinc-<version>-win-x64.zip`).
2. Run it. It installs **per user**, into `%LOCALAPPDATA%\Programs\Zinc`. It does not need administrator rights and does not touch your library.
3. Windows SmartScreen will warn that the publisher is unknown, because the installer is not code-signed yet. Click **More info**, then **Run anyway**.
4. The Setup wizard has optional **Word add-in** and **Browser connector** components (both ticked by default). You can also tick a desktop shortcut.

Updating is the same: run a newer installer over the top, or let the app's signed auto-update do it. Uninstalling removes the program files only, and asks before removing settings and logs. It never removes a library. Details on the installer and packaging are in [Building from source](docs/developer-guide/building.md).

### Linux

Download `Zinc-<version>-x86_64.AppImage` (or `Zinc-<version>-linux-x64.tar.gz`), make it executable (`chmod +x`) and run it. It runs natively on Wayland and X11. Snapshots, EPUBs and web views use WebKitGTK when installed; without it those open in their default app. To update, replace the file with a newer one.

### macOS

Download `Zinc-<version>-arm64.dmg` (or `-x64.dmg` for Intel; macOS 13 or later), open it and drag Zinc to Applications. It is not notarised yet, so open it the first time with right-click > **Open**. To update, drag a newer Zinc over it.

On Linux and macOS the Word add-in, the closed-app browser connector, auto-update and the Find Full Text sign-in window are not available yet. The official Zotero Connector works while Zinc is open. All desktop packages are built by `gpui-rs/scripts/package-{windows.ps1,linux.sh,macos.sh}`.

### With an AI agent

An agent with a shell, such as Claude Code, can install Zinc on any of the three: point it at the "Install with an AI agent" steps in the [install guide](docs/user-guide/install.md#install-with-an-ai-agent). It downloads the release with the GitHub CLI, installs and checks it, and leaves the steps that need you (choosing a library, loading the browser extension) to you.

### The browser edition

Each release also ships the pure-Rust browser edition compiled from the exact same GPUI codebase (`gpui-rs/crates/zn-gpui-web` using `gpui_web` + `gpui_wgpu` + `@sqlite.org/sqlite-wasm`): a `30.7 MB` raw / `10.4 MB` gzip WebAssembly bundle containing its fonts (4 variable fonts, static Bold and Italic faces, and Noto Sans Arabic and Hebrew), 233 Lucide icons, `hayro`, `hayagriva`, SQLite WASM and the full desktop UI. It runs in a recent Chrome, Edge, Firefox or Safari on Linux, macOS or Windows. Unzip it, serve the folder over HTTP (for example `python3 -m http.server 8080`) and open `http://localhost:8080`; browsers do not run WebAssembly from a file opened on disk. On its own, as a plain web page, it runs a read-only demo library. To use your own library in a browser, use the Zinc Connector (see [The browser connector](#the-browser-connector)). Build it with `gpui-rs/scripts/build-wasm-app.ps1 -Release` (Windows) or `gpui-rs/scripts/build-wasm-app.sh --release` (Linux/macOS).

## First run

On a new machine the app shows a short first-run screen with three choices:

- **Import from Zotero**: copies your Zotero library into a Zinc library, with progress. Your Zotero data is only read.
- **Open an existing library**: pick a Zinc library file.
- **Start an empty library**.

The choice is saved. You can pick another library later under Settings, Files and folders, Library location.

## The Word add-in

An add-in for desktop Word (.NET Framework 4.8) with a ribbon tab and a side panel for your library. It inserts live, Zotero-compatible citation fields and a bibliography using the same citation styles as the app, and it can refresh them. It can edit a citation (locator, prefix, suffix, several items), split or merge citations, edit the bibliography, and shows the full reference in a popup beside the cursor.

**It works with the app closed.** The add-in reads your library file directly, in read-only mode. The app is only started on demand, when you click **Open in Zinc** on a cited item.

It also runs a small **MCP server** so an AI agent can read the open document and manage its citations. Install it with the installer's "Word add-in" component, or build it from `word/` (see [`CONTRIBUTING.md`](CONTRIBUTING.md)). Details are in the [Word add-in guide](docs/user-guide/word.md).

## The browser connector

Two routes put web pages and references into the library:

1. **The Zotero connector port.** While the app runs it answers on port 23119 like Zotero does, so the official Zotero Connector extension works. Only one program can own that port, so close desktop Zotero first.
2. **The native-messaging fork (Chrome and Edge, Windows).** A fork of the connector talks to the pure-Rust native host (`zn-connector-host`, installed as `zotero-next-host.exe`), so you can save pages, PDFs and references **while the app is closed**. They go straight into the library and sync the next time the app runs. The installer registers the host and shows how to load the extension. The extension's source is its own repository, [ABorakati/zinc-connector](https://github.com/ABorakati/zinc-connector) (branch `zotero-next`), a fork of [zotero/zotero-connectors](https://github.com/zotero/zotero-connectors) under the same AGPL-3.0 licence.

   With the fork, clicking the toolbar button saves the page and opens a popup under the button: choose or search the target collection, **Cancel** or **Remove** the save (to the Trash), or **Open PDF**, **Open in Zinc** and **Open library**. Right-click the button and choose **Open Zinc library** to browse and edit your library in a browser tab. A computer has one library: the app's, when the app is installed. A library held in the browser can be moved into the app. The helper refuses account routes (sync, integrations), routes that act on the computer (open a URL, reveal a file, raw files, Mendeley import) and any request that names a local path or linked file. See [Adding items](docs/user-guide/adding-items.md#the-browser-connector).

## MCP for AI agents

The core has an MCP server (search, read items and full text, annotations, collections, tags, bibliographies):

- over HTTP at `/mcp` on the core's loopback address (port 23120) while the app runs, and
- over stdio with the app closed: `bun core/scripts/mcp-stdio.ts --db <path-to-library.sqlite>` (from a source checkout). It opens the library file directly, and the database's write-ahead logging lets it coexist with the running app.

The Word add-in has its own MCP server for the open document. The core's server accepts loopback connections only. Setup commands for Claude Code and the full tool list are in [MCP for AI agents](docs/user-guide/mcp.md) (user guide) and `core/MCP.md`.

## Building from source

Building the pure-Rust desktop app requires only the **Rust toolchain** (`cargo`, Rust 2024 edition) — no Bun, Node, or npm is needed at build time or run time. For the WebAssembly browser edition, add the `wasm32-unknown-unknown` target and `wasm-bindgen-cli`. The Windows installer needs Inno Setup 7, and the Word add-in needs the .NET SDK (both Windows only). Full instructions are in [Building from source](docs/developer-guide/building.md) and [`CONTRIBUTING.md`](CONTRIBUTING.md).

```bash
# Run the pure-Rust workspace tests
cd gpui-rs && cargo test

# Run the app against a COPY of a library (never point it at your live library)
cargo run --release -p zn-gpui-app -- --db /path/to/library-COPY.sqlite

# Or launch with the built-in demo library
cargo run --release -p zn-gpui-app -- --demo
```

Package standalone releases (zero Bun/Node artifacts):

```bash
# Windows (portable ZIP + Inno Setup installer; add -IncludeWord -IncludeConnector for full setup)
pwsh gpui-rs/scripts/package-windows.ps1

# Linux (AppImage + portable .tar.gz)
bash gpui-rs/scripts/package-linux.sh

# macOS (Zinc.app + .dmg + .app.zip)
bash gpui-rs/scripts/package-macos.sh

# Browser WebAssembly edition (zn-gpui-web -> gpui-rs/dist/web/)
pwsh gpui-rs/scripts/build-wasm-app.ps1 -Release    # Windows
bash gpui-rs/scripts/build-wasm-app.sh --release    # Linux / macOS
```

Run the pure-Rust benchmark suite against a library copy:

```bash
cd gpui-rs
cargo run --release -p zn-bench -- --db /path/to/library-COPY.sqlite --exe target/release/zinc-gpui.exe
```

If you also work on the legacy Bun/SolidJS frontend (`gpui-ui/`), the TypeScript core test suite (`core/`), the Word sidebar (`word/sidebar/`), or the Astro website (`website/`), see [Building from source](docs/developer-guide/building.md) for Bun setup steps.

## Repository layout

| Path | What is in it |
| --- | --- |
| `gpui-rs/` | The pure-Rust GPUI desktop and WebAssembly app: `crates/` (UI, reader, settings, webview, `zn-services`, `zn-cite-runtime`, `zn-wasm-runtime`, `zn-gpui-app`, `zn-gpui-web`, `zn-ui-tests`, `zn-bench`), `assets/` (fonts, icons), and `scripts/` (standalone bundling, packaging, WASM builds) |
| `core/native/` | Shared pure-Rust core crates (`zn-base`, `zn-db`, `zn-search`, `zn-ops`, `zn-notes`, `zn-pdf`, `zn-pdf-annot`, `zn-cite`, `zn-io`, `zn-bbt`, `zn-zport`, `zn-sync`, `zn-connector`, `zn-mcp`, `zn-plugin-sup`, `zn-core`, `zn-connector-host`) linked directly into `gpui-rs` |
| `core/` | Reference TypeScript core, migrations, vendor scripts (`fetch-zotero-vendor.ts`), MCP stdio script, and fuzz/integration tests |
| `gpui-ui/` | Legacy Bun/SolidJS/GPUIX frontend and historical benchmark/packaging scripts |
| `word/` | The Word add-in (`addin/`, C#), its sidebar (`sidebar/`, TypeScript) and a test harness |
| `connector-host/` | Installation scripts and legacy Bun wrapper for the browser connector native-messaging host (the pure-Rust host lives in `core/native/crates/zn-connector-host`) |
| `reader-host/` | The page for Zotero's web reader, used by snapshot and EPUB tabs |
| `note-host/` | The page for the note editor |
| `vendor/` | Upstream Zotero repositories fetched by build scripts (git-ignored) |
| `website/` | The project website (Astro): home, features, compare and download pages, plus these docs. Published at <https://aborakati.github.io/zinc/>; to run it locally, from the repo root: `bun run docs:dev` |
| `docs/` | User-guide and developer-guide pages (`user-guide/`, `developer-guide/`) and the pictures in this README (`screenshots/`) |
| `.github/workflows/` | CI, release packaging, website deployment and nightly fuzz runs |
| `CONTRIBUTING.md` | How to run the CI checks locally |

## Acknowledgements

Zinc stands on other people's work.

- **[Zotero](https://www.zotero.org)**: the data model and schema, the translators and translation framework, the connector protocol, and the web reader and note editor. Zotero is a project of the Corporation for Digital Scholarship.
- **[Zed](https://zed.dev) GPUI** (`gpui-unofficial`, `gpui_web`, `gpui_wgpu`): the pure-Rust GPU UI framework powering both the desktop app and the WebAssembly browser edition.
- **[hayro](https://github.com/LaurenzV/hayro)**: pure-Rust PDF parsing, text extraction and 2× HiDPI page rendering.
- **[hayagriva](https://github.com/typst/hayagriva)** and **[citeproc-js](https://github.com/Juris-M/citeproc-js)** (via **[rquickjs](https://github.com/DelSkayn/rquickjs)** / QuickJS-NG): CSL citation formatting and Zotero translator execution.
- **[Wasmtime](https://wasmtime.dev)**: WebAssembly component runtime powering sandboxed `zinc:plugin@0.1.0` plugins.
- **[wry](https://github.com/tauri-apps/wry)** and **[rusqlite](https://github.com/rusqlite/rusqlite)**: native OS web views and embedded SQLite with FTS5.
- **[Better BibTeX](https://retorque.re/zotero-better-bibtex/)** and **[ZotMoov](https://github.com/wileyyugioh/zotmoov)**: the concepts behind citation keys, auto-export and file moving.
- **[GPUIX](https://github.com/remorses/gpuix)**, **[Quiet.md](https://github.com/s1dashu/quiet-md)** (MIT), **[PDFium](https://pdfium.googlesource.com/pdfium/)**, [Bun](https://bun.sh) and [Solid](https://www.solidjs.com): used in the legacy `gpui-ui/` frontend and tooling.

This is an independent project and is not affiliated with or endorsed by Zotero.

## Licence

Zinc is licensed under the **GNU Affero General Public License, version 3 or later** ([`LICENSE`](LICENSE)), the same licence as Zotero. The Zotero code that is built into it (translators, translate framework, utilities, schema, web reader and note editor) is AGPL-3.0 as well. See [`core/vendor/zotero/README.md`](core/vendor/zotero/README.md) (the folder is created by `bun core/scripts/fetch-zotero-vendor.ts`); fuller notices travel with each vendored folder. Code adapted from MIT-licensed projects, such as Better BibTeX, keeps its own notice.

## A side project, with no warranty

Zinc is a personal side project, built for fun to fix my own pain points with reference management. I probably won't have time to maintain it in the usual way or to review every issue and pull request. It comes with **no warranty of any kind**: I can't guarantee the safety of anyone's library or the correctness of their citations, so keep backups. If you would like to take it forward and maintain it properly as an open-source project, please get in touch. See [`CONTRIBUTING.md`](CONTRIBUTING.md).
