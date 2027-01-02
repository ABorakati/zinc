<p align="center"><img src="gpui-rs/assets/icon.svg" width="96" alt="Zinc logo"></p>

<h1 align="center">Zinc</h1>

<p align="center">
  <a href="https://aborakati.github.io/zinc/"><strong>Website</strong></a> ·
  <a href="https://aborakati.github.io/zinc/app-demo/">Try in Browser</a> ·
  <a href="https://aborakati.github.io/zinc/download/">Download</a> ·
  <a href="https://aborakati.github.io/zinc/features/">Features</a> ·
  <a href="https://aborakati.github.io/zinc/compare/">Compare</a> ·
  <a href="https://aborakati.github.io/zinc/user-guide/install/">Docs</a> ·
  <a href="https://github.com/ABorakati/citeproc-rs">citeproc-rs</a>
</p>

**Zinc is a fast, modern, Zotero-compatible reference manager for Windows, Linux, macOS and the browser. It reads and writes your Zotero library.** Built as a pure-Rust application on Zed's GPUI, it shows a library of 12,000 papers about a third of a second after the start (Zotero 11: 3.6 s), searches it in milliseconds, uses less memory than Zotero, and keeps saving references and inserting Word citations when the app is closed. It reads and syncs your Zotero data, runs Zotero's own translators, hosts sandboxed WebAssembly plugins, and includes a built-in MCP server for AI agents.

[![CI](https://github.com/ABorakati/zinc/actions/workflows/ci.yml/badge.svg)](https://github.com/ABorakati/zinc/actions/workflows/ci.yml)
[![Website](https://img.shields.io/badge/website-aborakati.github.io%2Fzinc-084CCF)](https://aborakati.github.io/zinc/)
[![citeproc-rs](https://img.shields.io/badge/citations-citeproc--rs-B7410E?logo=rust&logoColor=white)](https://github.com/ABorakati/citeproc-rs)
<!-- The badges below are static. -->
![Platforms: Windows, Linux, macOS](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux%20%7C%20macOS-0078D4)
![Zotero-compatible](https://img.shields.io/badge/Zotero-compatible-CC2936?logo=zotero&logoColor=white)
![UI: Zed GPUI (Pure Rust)](https://img.shields.io/badge/UI-Zed%20GPUI%20(Pure%20Rust)-084CCF?logo=zedindustries&logoColor=white)
![Runtime: Native Rust](https://img.shields.io/badge/runtime-Native%20Rust-B7410E?logo=rust&logoColor=white)
![Native PDF: Pure Rust hayro](https://img.shields.io/badge/native%20PDF-Pure%20Rust%20hayro-B7410E?logo=rust&logoColor=white)
![Plugins: Wasmtime WASM](https://img.shields.io/badge/plugins-Wasmtime%20WASM-654FF0?logo=webassembly&logoColor=white)
[![Licence: Apache-2.0](https://img.shields.io/badge/licence-Apache--2.0-084CCF)](LICENSE-APACHE)
![Built with Claude Code](https://img.shields.io/badge/built%20with-Claude%20Code-D97757?logo=claude&logoColor=white)

![The library window in cards view, with collections on the left and the item pane on the right](docs/screenshots/library-cards-light.png)

Everything in the screenshots on this page comes from a demo library of well-known public papers, made only for these pictures. The article in the AI Chat pictures is made up.

## Why Zinc

- **A name of its own.** Zinc works with Zotero but is a separate project. Zotero is a trademark of the Corporation for Digital Scholarship.
- **Zn.** Zn is the chemical symbol for zinc, and ZN was already the project's short name. You will still see it in settings.
- **Zinc keeps iron from rusting.** Galvanised steel has a coat of zinc. This Zinc is written in the Rust programming language, and its job is to keep your library in good shape.
- **It keeps the Z**, so it still sits next to Zotero in an alphabetical list.

## What is different

Zinc opens the same kind of library as Zotero and speaks the same connector protocol. What differs is the engine underneath: a single native Rust binary with no Node or Bun runtime, no browser engine in the main window, and a pure-Rust PDF and citation stack. The numbers below compare it with **Zotero 11.0.1**, on one Linux computer and with the same 12,000 made-up papers in both. The full tables, ranges and method are under [Benchmarks](#benchmarks).

### Fast

| | Zotero 11.0.1 | Zinc 0.10.4 |
| --- | --- | --- |
| Start until your papers are shown | 3.59 s | 0.36 s |
| Search for an author, from the last letter | 0.72 s | 0.22 s |
| Cite in a document with 200 citations, from Enter until it is finished | 0.75 s | 0.33 s |
| Memory in use | 427 MB | 315 MB |

![Zotero 11 and Zinc starting side by side, in real time: Zinc shows 12,000 papers after 0.36 s, Zotero after 3.59 s](docs/screenshots/film-start.gif)

*Both apps starting with the same 12,000 papers on one Linux computer, in real time (Zotero 11.0.1, Zinc 0.10.4).*

![Zotero 11 and Zinc adding a citation in LibreOffice side by side, in real time: Zinc shows the paper after 1.0 s, Zotero after 2.2 s](docs/screenshots/film-cite.gif)

*Both apps adding a citation in LibreOffice on one Linux computer, in real time, from a made-up library of 12,000 papers (Zotero 11.0.1, Zinc 0.10.4). The search is typed at 12 letters a second in both. [All times](#citing-in-libreoffice)*

Your papers are there about **10× sooner** after the start, a search is about **3× faster**, and a citation in a long document about **2× faster**. Earlier measurements on Windows with Zotero 10 are under [Benchmarks](#zinc-against-zotero-10). Citations are formatted in pure Rust by [`citeproc-rs`](https://github.com/ABorakati/citeproc-rs) — a 200-citation APA document takes **31 ms** from scratch, against **6.0 s** with the optional `citeproc-js` in Zinc, and changing one item in it takes **4.3 ms** (**0.8 ms** in Vancouver) (see [Citation speed and CSL compatibility](#citation-speed-and-csl-compatibility)). In the pure-Rust PDF reader, pages use hardware-accelerated GPU rendering (`vello`, with automatic CPU SIMD fallback at about 15 ms for a 2× HiDPI 1224×1584 page) and structured Reading View reflow takes 1.2 ms (down from 5 to 6 s with the old JS document worker).

### Light

- **One native Rust process, zero Bun/Node runtime.** Zinc runs as a single native executable (`zinc-gpui.exe`, 161 MB in v0.9.0; 204 MB full installed folder with `zinc-host` and the Word add-in; 78 MB portable `.zip` — vs 241 MB for Zotero 10.0.7), bundling `citeproc-rs`, 63 CSL locales, a text recognition engine for scanned PDFs, GPU PDF shaders, `hayro 0.10`, and `wasmtime` in one executable where Zotero 10 ran three processes (with optional `citeproc-js` running in a standalone Static Hermes sidecar downloaded on demand — no embedded V8 or Brimstone engine). The library window is drawn directly on the GPU through Zed's GPUI instead of a web view.
- **Less memory than Zotero.** With 12,000 papers open, Zinc uses 315 MB and Zotero 11 427 MB, counting every process. With Zotero 10 on Windows it was 248 MB against 783 MB.
- **Larger index database.** The library file is larger than Zotero's (399 MB against 175 MB for one real library), because it keeps a full-text index.

### Modern

- A pure-Rust native interface drawn by [Zed's GPUI](https://www.gpui.rs) that compiles from the same codebase to desktop and browser WebAssembly: a **themed window title bar** (matching active light/dark surfaces while keeping Windows 11 Snap Layouts, macOS traffic lights, and Linux live toggling), **Folio Split** cards (variable per-item heights, responsive 4-tier reflow, lazy PDF page-1 thumbnails and frameless website icons, always-visible controls, aligned tabular publication years), a sortable **Classic** table, and a **resizable Item Pane** (hover-glow splitter, full-width inline PDF preview stage, auto-compact/expand, responsive section tabs). Light and dark themes, coloured and pinned collections, customisable cards and layouts, and grouping and multi-level sorting.
- A pure-Rust PDF reader on `hayro 0.10` (no PDFium binary required) with **hardware-accelerated GPU rendering** (`vello`, with automatic CPU fallback), a **512×512 high-zoom tiled viewport**, **text recognition for scanned PDFs** (Linux needs a one-time download), annotations, a **reflowed Reading View** that lays out in ~1.2 ms with figures and tables as cards, clickable reference and citation cards, and **Read Aloud** across both PDF View and Reading View with free built-in System voices on macOS, Linux, Windows and Zinc Web.
- Direct **`.bib` file support** (`File > Open .bib File…` or `zinc-gpui refs.bib`) and **two-way linked `.bib` collections** backed by a loss-minimizing round-trip engine that preserves `@preamble`, `@string`, `%` comments, untouched entries byte-for-byte, and custom BibTeX fields.
- Sandboxed WebAssembly plugins (`zinc:plugin@0.1.0`) powered by an embedded Wasmtime runtime, with **Install Plugin…** and two-step **Uninstall** built directly into Settings and the Plugin Manager.
- Drag files onto the window or a collection to add them, paste identifiers straight into the list, and drag citations into Word, a browser or an email.

### Works with the app closed

- **Save references from Chrome, Edge, Brave, Vivaldi or Firefox.** Click the **Zinc Web** extension button on a journal page and the paper, its PDF, its details and its site icon go straight into your library, even when Desktop Zinc is closed (via the bundled, auto-updating `zinc-host` native-messaging helper on Windows, Linux and macOS). When a page is already in your library, the popup shows **Open in Zinc** (raises the Desktop app and reveals the item) and **Open in Web** (focuses the item in Zinc Web without reloading WASM).
- **Browse your library in a browser tab (or run browser-only).** Right-click the Zinc Web button to open your whole library in a tab — connected to your Desktop library via `zinc-host`, or running completely standalone offline in IndexedDB with zero local server. You can search it, edit items, collections, tags and notes, read PDFs, EPUBs and web snapshots, add highlights, and listen with Read Aloud.
- **Cite in Word.** The Word add-in reads your library itself, so you can search it, insert citations and build the bibliography without starting Zinc. Zinc opens only when you click **Open in Zinc** on a citation, to show you the paper.
- **Ask an AI assistant.** An assistant such as Claude can search and read your library with Zinc closed.

### Built-in MCP for AI agents

Zinc has a built-in connection for AI assistants (an MCP server with **38 built-in tools**), so there is nothing extra to install. Connect Claude Code or another assistant and ask it to add papers in bulk (`add_items`), find and apply reference updates or preprint upgrades (`find_reference_updates`, `apply_reference_updates`), find papers, read and edit notes, collections, and tags (`manage_notes`, `manage_collections`, `manage_tags`), import and export bibliographies (`import_items`, `export_items`), read highlights and PDFs, inspect, render, annotate, or edit PDF pages (`pdf_inspect`, `pdf_render_page`, `pdf_annotate`, `pdf_edit`), or format a reference list in any style. The Word add-in has its own connection, so an assistant can also check and fix the citations in the document you have open. Both accept connections only from your own computer. Setup is in [MCP for AI agents](#mcp-for-ai-agents). Zotero 10 has nothing like it built in.

### Zinc on the command line

The same tools also work as a `zinc` command, for you and for AI assistants that run commands, if you prefer that to MCP. Add it in **Settings > Integrations > Command line**. Search your library, add a list of DOIs, tag papers or export a reference list, also while Zinc is closed. See the [command-line guide](docs/user-guide/command-line.md).

### Still your Zotero library

Zinc copies your Zotero data folder without changing it, then keeps in step with a local Zotero or with your zotero.org account. You can switch between the two apps, or use both. It saves from journal sites with Zotero's own translators and listens on Zotero 10's standard local ports (`23119` and `23116`), so existing Zotero ecosystem tools — the official **Zotero Connector**, the official **LibreOffice Zotero plugin**, **WordCraft**, **Obsidian** plugins, `pyzotero`, Raycast and **Better BibTeX** tools — work unchanged on Windows, Linux and macOS, including when the Zinc window is closed via the optional background daemon or system tray. Citation keys with automatic `.bib` export (as in Better BibTeX) and your own attachment folder (as in ZotMoov) come built in, so you need neither plugin.

Zinc cannot replace Zotero for everyone yet. In-app Zotero XPI plugins have to be rewritten as sandboxed WebAssembly plugins before they run inside Zinc's UI, and on Linux and macOS the dedicated Microsoft Word COM add-in is Windows only (use LibreOffice/WordCraft, Quick Cite Anywhere or the Document Citation Scanner instead). The [feature comparison](#feature-comparison-with-zotero-10) and [Comparison with other reference managers](docs/user-guide/comparison.md) list the details.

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

- **The pure-Rust app** is `gpui-rs/`. It is a Cargo workspace built directly on [Zed's GPUI](https://www.gpui.rs) (`gpui` 0.3.0, GPUI 2.3), with no Bun or Node runtime required at runtime. The same Rust UI codebase compiles to a native desktop executable (`zn-gpui-app` -> `zinc-gpui`) and to the browser WebAssembly edition (`zn-gpui-web` over `gpui_web` + `gpui_wgpu` + `@sqlite.org/sqlite-wasm`).
- **The shared Rust core** is `core/native/`. Its crates (`zn-db`, `zn-search`, `zn-ops`, `zn-pdf`, `zn-pdf-annot`, `zn-cite`, `zn-io`, `zn-bbt`, `zn-zport`, `zn-sync`, `zn-connector`, `zn-mcp`, `zn-plugin-sup`, `zn-core`) are linked directly into `zinc-gpui` with zero-copy in-process calls, while `zn-services` serves the local HTTP API, MCP endpoint, Zotero Connector port, and background sync.
- **PDF, citations, translators and plugins** all live in Rust: pure-Rust `hayro 0.10` rasterizes PDFs with hardware-accelerated GPU rendering (`vello 0.12`, with automatic CPU SIMD fallback), high-zoom tiling, and text recognition for scanned PDFs (Linux needs a one-time download) (no PDFium DLL); citations and bibliographies come by default from [`citeproc-rs`](https://github.com/ABorakati/citeproc-rs), a pure-Rust rewrite of `citeproc-js` (the CSL engine Zotero itself uses) kept in [ABorakati/citeproc-rs](https://github.com/ABorakati/citeproc-rs), and chosen in Settings > Cite; Zotero's own `citeproc-js` and the pure-Rust `hayagriva` engine are the other two choices. When `citeproc-js` is selected on desktop, Zinc downloads and verifies the standalone ahead-of-time compiled Static Hermes sidecar (`zinc-citeproc-worker`, no embedded V8 or Brimstone engine inside Zinc), and in the browser edition it runs on the page's own JavaScript engine. Optional Zotero web translators run inside a sandboxed WebAssembly Lumen guest (`zn-translator-guest`); and an embedded **Wasmtime 51** host (`zn-wasm-runtime`) runs sandboxed `zinc:plugin@0.1.0` WebAssembly components with Install/Uninstall in Settings.
- **Legacy frontend**: `gpui-ui/` is the earlier Bun/SolidJS/GPUIX desktop frontend, kept in the repository alongside the TypeScript `core/` reference implementation and test suites.

## Features

### Library

- Two views: **Folio Split Cards** (variable per-item heights with zero empty rows, responsive 4-tier reflow across Narrow/Medium/Wide/Spacious panes, always-visible controls, aligned tabular publication years, lazy PDF page-1 thumbnails and frameless website/publisher favicons pre-warmed on add) and a **Classic** sortable table. In both, an item with attachments or notes has a twisty that opens them as child rows under it, as in Zotero; right-click a child row (or press `Shift+F10`) for its own menu, including **Open in Default App**, **Show in folder**, **Rename File…** and **Move to Trash** for just that item.
- **Keep it tidy**: give a file a title of its own without renaming it, and hide the group libraries you do not need (they still sync).
- **Tick off your papers**: a column with a check box for a tag of your choice, such as "To be read".
- **Copy between libraries**: drag items onto a group or onto **My Library**, or choose **Copy to…** and pick a collection. Files, links, annotations and tags come along. If the item is there already, **Merge** adds what is missing and shows both sides where they differ ([Library basics](docs/user-guide/library.md#copy-items-to-another-library)).
- **Make the list yours**: a small **Customise** panel stays open beside the list while you try things, in both views. Pick **Comfortable** or **Compact** density, right-side preview mode (**PDF & Site**, **PDF only**, **Off**), website favicon fetching, selection checkboxes (the top box deselects first when anything is selected), individual fields and individual action buttons (**Open / Find PDF**, **Open webpage**, **Copy Reference**, **Quick Copy**); show more fields such as volume, issue, pages or ISBN, and fields that plugins add, as columns of the table or in a line of their own on the cards, group the list by year, item type or publication, sort on up to four levels, and drag or stack panes in Edit layout mode. The **Item Pane** is resizable with a hover-glow splitter, remembers your chosen PDF preview height (with **Fit height to page** and double-click to open), gives each attachment one card under **Files** (main file first, with a scroll lock padlock and **More actions** menu), remembers collapsed sections, and keeps each paper on the active section tab. Under Settings, Appearance, Sidebars, show, hide and reorder the sidebar groups and the item pane's sections. Unread items get a dot.
- **Organise collections your way**: give each collection a **colour** and an **icon** (book, star, flask, microscope and more), **pin** favourites to the top, and **group collections into your own named sections**, or group them by colour.
- **Semantic & Hybrid search (Zotero `#6012` compatible)**: search by meaning even with zero overlapping keywords, find similar papers locally in the Item Pane (**Similar**), import existing Zotero `embeddings.sqlite` vectors without re-indexing, and run optional local AI embeddings asynchronously off the UI thread on the graphics card across Windows, macOS, and Linux (falling back to the processor automatically). On by default; turn it off in **Settings > AI**.
- **Quick search, structured syntax & nested Advanced Search**: quick search across title/creator/year, all fields, full text (jumping straight to the exact matching PDF and page), or Semantic & Hybrid — with structured shorthands (`by:`, `after:`, `before:`, `tag:`, boolean operators), accent- and typographic-insensitive matching, and redesigned Advanced Search with nested `ALL`/`ANY` groups and result levels (Top-Level Items, Attachments, Annotations, Notes).
- **Links and previews**: a `zinc://` link in your notes or another program selects an item or opens its PDF at a page or highlight. Preview two pages side by side. The previews of nearby papers are drawn in advance, so they appear at once. Drop a file on an item to attach it, and drag sidebar headings into your own order.
- **Batch editing, auto-suggest & discovery**: inline frequency-ranked auto-suggest for authors, journals, publishers, and places; multi-item batch metadata editing; **Cited By** and **Related** discovery alongside local **Similar** papers in the Item Pane; **View on PubMed** / **View on PMC** quick links; Recently Used collections; multi-item Relate/Unrelate; coloured tags, duplicate detection and merging, trash, and **My Publications**.

### PDF reader

- Fit to width or page, two-page spreads, rotation, search across the whole document, thumbnails and outline, dark and sepia page tints, and printing.
- **Fast GPU rendering, high-zoom tiling and text recognition**: hardware-accelerated GPU page rendering (`vello`) with automatic CPU SIMD fallback, a **512×512 high-zoom tiled viewport** for crisp zooming, and **text recognition for scanned PDFs** (Linux needs a one-time download).
- **Annotations & Cite Quote**: highlight, underline, note, ink, image and eraser, with colours, tags, comments, global undo/redo (`Ctrl+Z` / `Ctrl+Y`), and **Cite Quote** to copy or insert a highlighted passage paired with its live citation. They are stored in the library, so they sync.
- **Hover a citation** such as `[3]` or "Vaswani et al., 2017" to see the reference: title, details and abstract, with **Add to library** (or **Open in library**) and a full-text lookup. Click to pin the card.
- **Hover "Figure 2" or "Table 3"** to see the figure itself, its caption and its page, with **Go to figure**.
- **Right-click any other internal link**, such as a reference to a theorem, equation or section, to open a pinned preview card onto the page it points to (in both PDF view and Reading view), at reading size and scrolled to the destination. Scroll in the card to read on, and past its edge to bring in the page before or after, or click **Go to** to jump. Left-click any internal or external link to follow it straight away; right-click an external link to inspect or copy its address.
- **Hover an entry in the bibliography** to see where the paper cites it, with the surrounding sentences.
- **Side panels** for the paper's **References** (the resolved bibliography, with a filter), **Figures & Tables** (thumbnails; click to jump) and **Supplementary** files, next to Outline, Thumbnails and Annotations.
- **Reading view**: the paper reflowed into one column in ~1.2 ms, in your own font (Source Serif 4, Literata, the system font, or any font installed on the computer), size, spacing, width and theme. Each font and theme button previews itself. Sentences that go on in the next column or page stay whole. Figures and tables stay in place as cards (many tables with their rows and columns, though not all), text that nobody can see is left out, documents of up to 2,000 pages are read, highlights and notes work smoothly in the reflowed text, citation hover popups stay out of the way while scrolling, and **Back** returns after following links.
- **Read Aloud**: listen to a paper in **both PDF view and Reading view**, with live sentence shading, word/line marking, auto-scroll, seamless switching between PDF view and Reading view without losing your place, and a **Read** (**Read from here**) button right in the Reading view selection toolbar. Mathematics, units and chemistry are spelled out (E = mc² as "E equals m c squared", SO₄²⁻ as "S O 4 2 minus"), and running headers, citation markers and the reference list are skipped. Free built-in **System voices** across **macOS**, **Linux** (`spd-say` / `espeak-ng`), **Windows** (SAPI) and **Zinc Web** (`speechSynthesis`), plus local **Kokoro** ONNX / OpenAI-compatible servers and cloud providers (**OpenAI**, **Azure Speech**, **Speechify**) ([Read Aloud](docs/user-guide/read-aloud.md)).
- **Open PDFs in another app**: choose **Settings > Reader > Open PDFs with** to open PDFs in your computer's default app or another app you pick instead of Zinc's reader; **Open in Default App** is also in the right-click menu of every paper.
- Page tools: delete and rotate pages.

### AI Chat

Optional and off by default. Turn it on during first setup or in **Settings > AI** (desktop app only).

- **Your whole library**: it searches all your papers and notes by default and can use the same library tools as outside assistants. You can limit a chat to some papers.
- **Your own assistant**: use Claude Code, Codex, Antigravity, OpenCode, Oh My Pi or another assistant. Install one from a searchable list, sign in from the chat, and pick its mode and model from menus under the message box.
- **Hear it**: **Read aloud** under an answer reads it, and "read me the abstract" opens the PDF and starts Read Aloud there.
- **Scans and figures**: the assistant can look at pages of a PDF as pictures, and asks first when there are many. You can give this to another assistant or a cheaper model.
- **Formulas, diagrams and interactive answers**: LaTeX formulas, Mermaid diagrams, sortable tables, charts, paper cards and choices to pick from. When an assistant has a question, pick an option or type your own answer.
- **Linked answers**: citations open the exact line, figure or table in the reader.
- **Add what matters**: selected papers, the open PDF and highlighted text go along with your question. Drag in papers, or attach files and images. Plugins can offer ready-made prompts.
- **Changes with your approval**: ask it to tag, edit, sort or write notes. Zinc's tools change nothing until you click **Allow**. See [AI Chat](docs/user-guide/ai-chat.md).

### Notes and web

- A rich note editor (child notes and standalone notes), a dedicated **full-screen note editor & reader tab** (with Edit, Read, and Source modes), and "add note from annotations". Type or paste a web address or `zinc://` link into a note, and one click opens it.
- A **simplified Card-view `+` New Tab page (`Ctrl+T`)** with full library search options, scope filters (`All`, `PDFs & Docs`, `Notes`), grouping and sorting; **2-pane vertical or horizontal Split Tab View** (drag any tab to the edge or use the tab menu); **movable Library tab**, tab pinning, multiple Library tabs, **Multi-Window (`Ctrl+N`)**, reopen closed tabs (`Ctrl+Shift+T`), searchable **Tabs Switcher (`Ctrl+;`)**, and **Global Undo/Redo (`Ctrl+Z` / `Ctrl+Y`)**.
- Saved web pages and EPUB books open in tabs.

### Sync and storage

- **Two sync routes**, one active at a time: your **local Zotero** data folder, or **zotero.org** through the Web API (API key kept in Windows Credential Manager or the macOS Keychain, and on Linux in a file that only your account can read; never in the database). zotero.org sync includes **group libraries**: groups appear under *Group Libraries* in the sidebar, with their collections, and read-only groups are never edited or uploaded to.
- **In step with your other computers**: with **Sync automatically** on, a change on zotero.org arrives within seconds. Zinc also syncs after your own changes and when you come back to it from another program.
- Linked and stored files, with your own attachment folder (see [ZotMoov file storage](#zotmoov-file-storage)).
- **Find Full Text** and **Locate** engines, and "Copy Reference" from any row.
- **Backups**: a backup every day before syncing, or `zinc backup-library` for your own backup program, as one file or as small text files of which only the changed ones are written again ([Backups](docs/user-guide/sync.md#backups)).

### Getting references in and out

- **Zotero's translators, built in**: add a paper from its web address, and import or export any format a Zotero translator handles. RIS, BibTeX, CSL JSON, EndNote XML, PubMed, Zotero RDF and MODS also have faster importers of their own.
- **Citations in any style**: any CSL style file works, including your journal's own. The default engine, [`citeproc-rs`](https://github.com/ABorakati/citeproc-rs) (a pure-Rust rewrite of `citeproc-js`, Zotero's formatter), passes **814 / 845** cases in the official CSL test suite (vs **813 / 845** for npm `citeproc-js`) and matched Zotero's own result on all **84 / 84** citations and reference-list entries checked in Word across six styles. Across all 2,867 official CSL styles, **97.8%** of 5,728 test citations and reference lists match Zotero's formatter exactly, and every remaining difference is a documented bug in `citeproc-js` ([full differences list](https://github.com/ABorakati/citeproc-rs/blob/main/docs/citeproc-js-differences.md)). Choose `citeproc-js` in Settings > Cite for exact bug-for-bug Zotero parity, or `hayagriva` for a lighter preview. See [Citation speed and CSL compatibility](#citation-speed-and-csl-compatibility) for timings.
- **Citation Manager**: cite from any app with `Ctrl+Alt+K` (`Cmd+Shift+Y` on a Mac), or with the button at the top of Zinc. Copy or insert citations as plain or formatted text, LaTeX, Pandoc or citation keys, in any installed style, as a window or as a sidebar at the edge of the screen. It works with Zinc closed too, and remembers your options ([Citations](docs/user-guide/citations.md)).

### Better BibTeX & Direct `.bib` files

Built in, no plugin to install:

- **Open `.bib` files directly (Standalone `.bib` Library Mode)**: open any `.bib` file via **File > Open .bib File…** or the CLI (`zinc-gpui refs.bib` / `zinc-gpui --bib refs.bib`) into an isolated in-memory workspace without modifying `library.sqlite`, with a live sync banner (**Save** / **Return to Library**), automatic reload on external editor changes (VS Code, Overleaf/git pulls, Neovim), and flush on save/quit.
- **Two-way linked `.bib` collections**: toggle **Two-way sync** on any Better BibTeX automatic export to both write Zinc changes to disk and ingest external `.bib` edits back into the linked collection.
- **Loss-minimizing round-trip engine**: preserves `@preamble`, `@string`, `%` comments, untouched entries byte-for-byte, and unknown/custom BibTeX fields (`bdsk-url-1`, `file`, `groups`, etc.).
- **Citation keys** on every item, made from a key formula in BBT's own language (functions such as `auth`, `year`, `shorttitle`, filters such as `.lower`, alternatives with `|`). Pin a key to keep it; duplicates get a postfix.
- **Better BibTeX, Better BibLaTeX, Better CSL JSON and Better CSL YAML** exports for an item, a collection or the whole library.
- **Automatic exports**: a `.bib` or CSL file kept in step with a collection or the library, on change or when idle, written atomically.
- **BBT's HTTP endpoints** on port 23119 (cite-as-you-write, JSON-RPC, export URLs), so Pandoc filters and citation pickers in Obsidian, VS Code, Emacs and vim keep working.

### ZotMoov file storage

Built in, no plugin to install:

- **Keep attachments in your own folder** (for example in OneDrive), as linked files. One click applies ZotMoov's defaults.
- **Choose how files and folders are called**: pick a name from a list that shows a paper of your library, or put the parts together yourself: authors, year, title, journal, citation key and more. Templates from Zotero work too.
- New files from the browser, imports and Find Full Text **go there automatically**, named `Author - Year - Title` from their item and tagged `zotmoov`.
- **Move or copy existing attachments** there with a preview first, convert linked files back to stored files, and delete files with their items.
- **Attach Newest File** from a folder such as Downloads.
- Moves are safe: each file is copied, checked, recorded, and only then removed; online-only OneDrive files and files in use are skipped.

### Around the app

- **Existing Zotero plugins & tools**: listens on Zotero's own ports (`23119` for the official Zotero Connector, Better BibTeX and Zotero's Local Web API v3 with read/write (a program must ask you before it changes anything) and synced `/settings` support; `23116` for the official LibreOffice Zotero plugin and WordCraft), with automatic port takeover when Zotero closes and an optional **Background daemon** / **System tray** + start-at-login mode across Windows, Linux and macOS ([Existing Zotero plugins & tools](docs/user-guide/zotero-plugins.md)).
- **Plugins in a sandbox**: install a plugin from a file in Settings > Plugins, switch it on or off, or remove it. Each plugin runs in its own sandbox and can only do what you allowed when you installed it. Plugins can also add fields to the list (**Plugin Columns**) and, when permitted, rename attachment files (leaving Zotero's own folder untouched) or set when an item was added. A plugin that may work with the reader can react to text you select in a PDF and add buttons beside it. Plugins can also bring prompts for AI Chat and, if you allow it, tools for assistants. The same installer also loads data-only **language packs** with no code and no permissions ([Plugins](docs/user-guide/plugins.md)).
- **Interface languages**: change the language of Zinc's menus, dialogs and settings under **Settings > Appearance > Language** without restarting (your library data and PDFs are never translated). Zinc stays in English until you pick a language or choose **System language**. Simplified Chinese and Arabic ship as machine translations not yet reviewed by native speakers, with mirrored right-to-left layout for Arabic, tested on Linux only so far; more languages can be installed as data-only `.znplugin` language packs ([Languages](docs/user-guide/languages.md)).
- **Undo and redo**: `Ctrl+Z` (`Cmd+Z` on a Mac) takes back your last change, in a text box or in the library: fields, tags, stars, collections, renamed files, the Trash, saved searches and annotations. If Zinc cannot undo your last change, it says so and leaves the older ones alone.
- **Hide and minimise shortcuts**: on Windows and Linux, `Ctrl+H` minimises all Zinc windows and `Ctrl+M` the current window; on macOS, `Cmd+H` hides Zinc, `Option+Cmd+H` hides other apps and `Cmd+M` minimises the window.
- **Word add-in** with a sidebar and its own MCP server.
- **Browser connector & Zinc Web extension**: the official Zotero Connector works on port 23119, and the unified **Zinc Web** extension (Chrome, Edge, Brave, Vivaldi and Firefox on Windows, Linux and macOS) saves with the app closed via the bundled, auto-updating `zinc-host` native-messaging host, offers **Open in Zinc** and **Open in Web**, and runs a standalone offline WASM library in a browser tab.
- **A connection for AI assistants** (MCP), so an assistant can search and organise your library and add papers to it.
- **A command line** (`zinc`) with the same tools, for terminals and scripts ([Command line](docs/user-guide/command-line.md)).
- A per-user **Windows installer** with **signed auto-update**, **actionable update notifications** (**Download**, progress bar, **Restart to Update**, **Ignore for now**), and **external Word add-in staging** so Windows updates apply cleanly while Word is open; an **AppImage** and tarball for Linux; a **package and portable zip** for macOS; crash logging and versioned database migrations.

## Screenshots

| | |
| --- | --- |
| ![Library, dark theme](docs/screenshots/library-cards-dark.png) | ![Classic table view](docs/screenshots/classic-table-dark.png) |
| Cards view, dark theme | Classic table, grouped by year |
| ![An AI Chat answer with a formula, a flowchart and a chart](docs/screenshots/ai-chat-rich-light.png) | ![The same answer in the dark theme](docs/screenshots/ai-chat-rich-dark.png) |
| AI Chat: a formula, a flowchart and a chart, with links to the paper | The same, dark theme |
| ![An AI Chat answer with a sortable table and choices](docs/screenshots/ai-chat-cards-light.png) | ![A change waiting for approval in AI Chat](docs/screenshots/ai-chat-approve-light.png) |
| AI Chat: a table to sort, and choices for the next question | Nothing changes in the library until you click **Allow** |
| ![PDF reader with annotations, light](docs/screenshots/pdf-reader-annotations-light.png) | ![PDF reader with annotations, dark](docs/screenshots/pdf-reader-annotations-dark.png) |
| PDF reader with the annotations panel | The same, dark page tint |
| ![Reading view showing a table](docs/screenshots/reading-view-table.png) | ![Reader settings](docs/screenshots/settings-reader-dark.png) |
| Reading view with a table as a card | Settings, Reader section |
| ![Semantic & Hybrid Search](docs/screenshots/semantic-hybrid-search-light.png) | ![2-Pane Split Tab View](docs/screenshots/split-tab-view-dark.png) |
| Semantic & Hybrid Search with relevance bars and match badges | 2-Pane Split Tab View (Library + PDF Reader side-by-side) |
| ![New Tab card view](docs/screenshots/new-tab-launcher-light.png) | ![Full-screen Note Editor tab](docs/screenshots/note-editor-tab-dark.png) |
| Simplified Card-view New Tab (`+` / `Ctrl+T`) with full search options | Full-screen Note Editor & Reader tab (Edit / Read / Source) |
| ![The AI page of Settings](docs/screenshots/settings-ai-dark.png) | ![Floating Add Citation picker over WordCraft](docs/screenshots/citation-picker-expanded.png) |
| Settings > AI: AI Chat, tools for other AI apps, and search by meaning (semantic search) | Standalone floating citation picker (LibreOffice / WordCraft) |
| ![Citation Manager](docs/screenshots/citation-manager-light.png) | ![Citation Manager sidebar](docs/screenshots/citation-manager-sidebar-dark.png) |
| Citation Manager: cite from any app, also with Zinc closed (`Ctrl+Alt+K`) | The same as a sidebar at the edge of the screen, dark theme |

The sidebar in the first screenshot shows coloured collections with icons, a pinned group and user-made sections.

## Benchmarks

How long Zinc takes to open, search and show a PDF, and how much memory it uses, Times vary between runs on a busy machine, and the ranges show by how much, so treat them as a guide. The comparison with Zotero 11 was made on Linux, and the older one with Zotero 10 on Windows 11.

### Zinc against Zotero 10

Both apps opened a library with 12,454 items: Zotero a copy of a real one (82 collections, about 28,500 entries counting attachments and notes), Zinc a made-up one. Zotero is **Zotero 10.0.7** as installed on Windows (three runs, baseline); Zinc is the official **v0.9.0** release package (six runs: one first start after unpacking plus five warm launches), measured on 23 December 2026. The table shows the **middle result (range)**, for Zinc of the five warm launches.

| Measure | Zotero 10.0.7 | Zinc |
| --- | --- | --- |
| Window on screen | 1.83 s (1.81 to 1.89) | 0.34 s (0.32 to 0.37) |
| Library ready (local data API answers) | 16.3 s (16.2 to 16.4) | 0.52 s (0.52 to 0.53) |
| Memory, working set, whole process tree | 783 MB (757 to 887) | 248 MB (248 to 248) |
| Processes | 3 | 1 |
| Search through the local API, common word (3.4k to 5.1k hits) | 1872 ms (1823 to 1890) | 13.2 ms (10.8 to 33.2) |
| Search through the local API, specific term (77 to 550 hits) | 1957 ms (1940 to 1967) | 7.6 ms (5.5 to 41.9) |
| Search through the local API, full text of notes and PDFs (543 to 744 hits) | 2036 ms (1926 to 2043) | 7.8 ms (6.6 to 11.4) |
| Save a paper from the browser (from the browser button's request until the paper is in the library) | 165 ms (123 to 266) | 11.2 ms (9.6 to 28.6) |
| Reference list, 50 papers in Vancouver | 118 ms (79.9 to 398) | 15.6 ms (13.7 to 24.4) |
| Reference list, 50 papers in APA | 233 ms (138 to 4527) | 42.9 ms (40.3 to 50.4) |
| Program folder | 241 MB | 204 MB |
| Library database | 175 MB | 399 MB |

*How measured* (Zotero baseline from `gpui-ui/scripts/bench-vs-zotero.ts` on the real 12,454-item library copy; Zinc **v0.9.0** measured directly on `zinc-gpui.exe` against a made-up library with 12,454 items and 7,466 notes, so it holds fewer entries than the real one Zotero opened). Zinc's figures from v0.6.5 used a different made-up library, so a difference from them is not a change in speed or memory: on this library, v0.8.1 and v0.9.0 gave the same results within the ranges shown.

- **Window on screen**: time from starting the process until the first visible top-level window owned by it or its children appears. For Zotero that first window is its main window before the library is shown; the window titled with the library appeared at 4.6 s (4.5 to 4.7). For Zinc v0.9.0 (`zinc-gpui.exe`), the five warm launches took 0.32 to 0.37 s (median 0.34 s); the first start after unpacking took 1.08 s.
- **Library ready**: time until the program's local data API answers a request for one top-level item (Zotero: `/api/users/0/items/top?limit=1`; Zinc: `/api/items?limit=1`). Zotero 10's API gave an error and then stopped answering when called before its start-up finished, so the first request is sent only after its main window shows the library. For Zinc v0.9.0, warm launches answered in 0.52 to 0.53 s (median 0.52 s; first start after unpacking 1.14 s).
- **Memory**: working set (the memory the app holds in RAM) summed over the whole process tree after the library is open. Zinc runs its UI, SQLite database, HTTP/MCP services, PDF engine, OCR and Wasmtime host in one native Rust process (248 MB working set; 160 MB private bytes; peak 264 MB).
- **Search**: repeated timed queries with full results read (`limit=25` for API requests; Zinc's full-text word appears only in notes; 5 runs × 7 queries = 35 samples per query on Zinc v0.9.0). These compare end-to-end query latency on 12,454-item libraries; Zotero and Zinc index slightly different fields and hit counts, so compare them as "one search request", not identical SQL work.
- **Saving and reference lists**: measured on 24 December 2026 with Zinc v0.9.1 against **Zotero 10.0.11**, with `scripts/bench-connector-vs-zotero.ts`. Both programs started five times with a new, empty library and got identical HTTP requests. Saving one paper sends what the browser button sends, without the web page or a PDF. It leaves out the browser's own work. With each app's own browser button and a 12,000-paper library, one PLOS Medicine article showed up in Zinc (a test build of 0.9.2) 0.5 s after the click that saves, in each of three runs, and in Zotero after 1.2, 1.5 and 3.5 s. Both saved the same details, without the PDF. The reference lists come from the same local API in both programs, and all 200 references per style came out the same. Zinc was 7.5 times faster in IEEE and 5.2 times in Nature too. Saving 25 papers in one request varied too much to give one figure (180 to 705 ms in Zotero, 26 to 348 ms in Zinc).
- **Sizes**: the program folder (`C:\Program Files\Zotero`; Zinc v0.9.0's full installed folder, including `connector/zinc-host.exe` and the Word add-in, is **204 MB**, or **170 MB** for `zinc-gpui.exe` + `vendor/` alone; downloadable `Zinc-win-Portable.zip` is **78 MB**) and the real library database file (`zotero.sqlite` at 175 MB vs Zinc's real 12,454-item SQLite library with FTS5 tables at 399 MB). The made-up benchmark library is **306 MB**.
- **Isolation**: Zotero ran from a new profile (`-profile`, `-no-remote`) on a copy with sync, updates and background renaming off. Zinc ran with `ZN_AUTOMATION=1`, isolated `APPDATA`/`LOCALAPPDATA`, and a throwaway copy on port 23919 with sync off. Neither real library was modified.

### Zinc against Zotero 11

**Zotero 11.0.1** and **Zinc 0.10.4** with the same 12,000 made-up papers and their default settings, on 2 January 2027. The middle result, with the slowest run in brackets.

| Measure | Zotero 11.0.1 | Zinc 0.10.4 |
| --- | --- | --- |
| Start: window on screen | 0.82 s (0.83) | 0.27 s (0.28) |
| Start: papers in the list | 3.59 s (3.67) | 0.36 s (0.36) |
| Start: a click selects a paper | 3.74 s (3.81) | 0.40 s (0.43) |
| Search for an author, from the last letter to the list | 0.72 s (0.74) | 0.22 s (0.24) |
| Memory, 30 s after the start | 427 MB | 315 MB |
| Memory, after 36 searches and some scrolling | 478 MB | 423 MB |

*How measured:* on one Linux computer (AMD Ryzen 5 5600G with its built-in graphics, 27 GB memory, Ubuntu 26.04, X11, 1440 x 900 at 60 Hz). A program starts each app, clicks and types, and photographs the screen about 600 times a second, in the same way for both; a single time is right to about 25 ms. Start: five warm starts each, after one that does not count, with the files already in the computer's memory. Search: ten runs, 12 letters a second, and both find the same 23 papers. Memory: one reading of all processes of the app (PSS), no PDF open. Zinc was a release build of the same code without link-time optimisation. Windows and macOS were not measured.

#### Citing in LibreOffice

From the click on **Add/Edit Citation** in LibreOffice Writer, with **Zotero 11.0.1** and **Zinc 0.10.4**, each with the same made-up library of 12,000 papers. The middle result, with the slowest run in brackets.

| Measure | Zotero 11.0.1 | Zinc 0.10.4 |
| --- | --- | --- |
| Short document: citation window on screen | 0.19 s (0.36) | 0.13 s (0.15) |
| Short document: you can type | 0.21 s (0.37) | 0.16 s (0.17) |
| Short document: you can type, first time after a start | 0.42 s (0.48) | 0.26 s (0.27) |
| Short document: the paper is shown, from the last letter of the search | 0.74 s (0.77) | 0.11 s (0.14) |
| Short document: the paper is shown, from the click, typing 12 letters a second | 2.18 s (2.33) | 1.03 s (1.05) |
| 200 citations: you can type | 0.22 s (0.27) | 0.13 s (0.18) |
| 200 citations: from Enter until the document is finished | 0.75 s (0.77) | 0.33 s (0.37) |
| 200 citations: the same for the first citation after a start | 1.54 s (1.62) | 0.39 s (0.45) |

*How measured:* on 2 January 2027 on one Linux computer (X11, LibreOffice 26.8.4). A program clicks, types 12 letters a second and photographs the screen about 600 times a second, in the same way for both apps. Short document: 20 later citations and 5 first ones with Zotero, 10 and 3 with Zinc. 200 citations with a bibliography in APA, 25 pages: 10 and 3 with both. "Finished" is the last message between the app and LibreOffice; both use Zotero's LibreOffice extension. For "from the last letter", the whole search is entered at once; in the row below, most of the time is the typing. Zinc searches with every letter, and Zotero waits for a pause. Word on Windows was not measured again: its [times](#the-word-add-in) are for Zotero 10.

### Zinc on its own

Zinc's own benchmark tools (`zn-bench` and `zinc-cite-bench` built with `--profile fast-portable`), on the same made-up library, plus the v0.9.0 release program and browser extension:

| Measure | Result |
| --- | --- |
| Program file (`zinc-gpui.exe`) | 161 MB (170 MB with fonts and icons; 204 MB full installed folder) |
| Window on screen (first start / warm median) | 1,076 ms first start after unpacking / 336 ms warm (warm 325 to 367 ms) |
| Memory: Zinc's own / total in use (median) | 160 MB private (160 to 160 MB) / 248 MB working set (248 to 248 MB) |
| Show the first 200 items | 1.1 to 1.5 ms |
| Group by year (31 buckets) | 102 to 167 ms |
| Format one citation and its reference list (warm) | `citeproc-rs` 3.2 ms APA / 1.6 ms Vancouver; Hayagriva 4.6 to 4.9 ms APA (full table under [Citation speed and CSL compatibility](#citation-speed-and-csl-compatibility)) |
| Open a 3-page PDF and read out its words | 6.1 to 6.2 ms |
| Draw one PDF page for a high-resolution screen (1224×1584) | 13.7 to 15.7 ms (CPU SIMD fallback; GPU `vello` in interactive reader) |
| Reflow a paper for the reading view | 1.2 ms (5 to 6 s in Zinc's earlier JavaScript build) |
| Find a paper's references, figures and citations | 0.70 to 0.73 ms |
| Full-document PDF search | 0.10 to 0.11 ms |
| Chrome extension download | 21.3 MB (64.2 MB unpacked) |

Zinc needs **160 MB** of memory of its own, about a fifth of the 791 MB its earlier JavaScript build used. The Chrome extension is one 21.3 MB download (64.2 MB unpacked) with the fonts (Arabic and Hebrew included), icons, PDF reader, citation engine, database and the whole desktop interface inside.

*How measured:* the official v0.9.0 `zinc-gpui.exe` was measured for startup, RAM, HTTP API and sizes; in-process `zn-bench` ran twice (the ranges are the middle results of the two runs) and `zinc-cite-bench` once, with `--profile fast-portable` against the isolated 12,454-item copy (`cargo run --profile fast-portable -p zn-bench -- --db <path-to-library-COPY.sqlite>` inside `gpui-rs/`). `zn-bench` does not prewarm the GPU renderer (so PDF rasterization measures the CPU SIMD fallback), and refuses to touch a live library database.

### Citation speed and CSL compatibility

Zinc formats citations and bibliographies by default with **[`ABorakati/citeproc-rs`](https://github.com/ABorakati/citeproc-rs)** — a pure-Rust CSL 1.0.2 and CSL-M processor with 63 bundled CSL locales, Unicode collation and case mapping, HTML/Plain/RTF output, and zero-filesystem embedding across native desktop and `wasm32` browser builds. You can also switch to Zotero's `citeproc-js` or `hayagriva` at any time in **Settings > Cite**.

#### Compatibility with `citeproc-js` and the CSL specification

| Suite | `citeproc-rs` | Notes |
| --- | --- | --- |
| Official CSL test suite (`master` `6eefc5b`) | **814 / 845** passing | npm `citeproc-js` passes **813 / 845** |
| Official CSL styles repo — all 2,867 styles (5,728 jobs) | **97.8%** exact match (**5,556 / 5,728** HTML `97.0%`, **5,551 / 5,728** RTF `96.9%` byte-identical) | Every remaining difference is a documented bug in `citeproc-js` ([`docs/citeproc-js-differences.md`](https://github.com/ABorakati/citeproc-rs/blob/main/docs/citeproc-js-differences.md)) |
| Real Microsoft Word (in Zinc) | **84 / 84** (100%) exact match | Checked against Zotero's `citeproc-js` across APA, Vancouver, IEEE, Chicago notes, OSCOLA, and Nature |

#### Citation formatting speed

| Workload | `citeproc-rs` | `citeproc-js` | Notes |
| --- | ---: | ---: | --- |
| Change one item in an open 200-citation APA document | **4.3 ms** | 4,247 ms | `zinc-cite-bench`; only what the change affects is formatted again |
| Change one item in an open 200-citation Vancouver document | **0.8 ms** | 886 ms | |
| Format a 200-citation APA document from scratch | **31 ms** | 5,958 ms | |
| Bibliography of 1,000 items, APA | **0.25 s** | 22.9 s | |
| 200-citation / 120-item APA open & refresh in Word (formatter only) | **0.06 s** | 5.9 s | Includes starting the `citeproc-js` worker's session |
| Word end-to-end: APA open & refresh (200 citations) | **5.7 s** | 11.7 s | Includes Word COM field updates (most wall-clock time is Word itself) |
| Word end-to-end: APA insert one citation at start | **3.8 s** | 13.4 s | |
| Word end-to-end: Vancouver open & refresh (200 citations) | **5.5 s** | 7.3 s | |
| Word end-to-end: Vancouver insert one citation at start | **8.0 s** | 13.6 s | Renumbers and rewrites all 200 Word fields |

#### Optional `citeproc-js` sidecar: Static Hermes vs removed embedded JS engines

In `v0.7.0`, Zinc removed **all** embedded JavaScript engines (`v8` and `brimstone_core`, `-4,527` net lines) from `zinc-gpui` and moved optional `citeproc-js` execution to an ahead-of-time compiled **[Static Hermes](https://github.com/ABorakati/zinc-citeproc-worker)** sidecar (`zinc-citeproc-worker`, Lean Hermes VM + Rust ICU4X 2.2.0 collation over NDJSON v1, `2.7–2.8 MB` on-demand download, `0 MB` inside `zinc-gpui`). Measured running Zinc's real `citeproc-js` 2.4.63 bundle + `apa.csl` + `vancouver.csl` + `locales-en-US.xml`:

| `citeproc-js` runtime | Binary / added to `zinc-gpui` | First APA | Warm 3-item APA | 50-item APA bib | 50-cite session open | Peak RAM |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **Static Hermes worker `-O3` (`v0.7.0`, Lean + ICU4X, Lin)** | **0 MB in Zinc** (`7.19 MB` / `2.80 MB` gz) | **913 ms** | **24.9 ms** | **477 ms** | **1,839 ms** | **265 MiB** |
| Static Hermes standalone (`52d6dce7`, Lin) | `9.7 MB` (`3.9 MB` gz) | 798 ms | 23.0 ms | 452 ms | 1,272 ms | 256 MiB |
| V8 150.4.0 (+ICU4X, removed in `v0.7.0`, Win) | +40.7 MB | 735 ms | 19.7 ms | 368 ms | 1,052 ms | 247 MB |
| Bun 1.5 `--aot --trim` (Win, evaluated) | 79.4 MB (`33.7 MB` gz) | 550–746 ms | 13–16.5 ms | 286–315 ms | 577–658 ms | 411 MB |
| Porffor alpha-28 (Lin, evaluated) | 9.9 MiB | 1,299 ms | 25.0 ms | 571 ms | 1,708 ms | 232 MiB |
| Hermes interpreter (`52d6dce7`, Lin) | — | 4,022 ms | 78.0 ms | 1,325 ms | 2,507 ms | — |
| Perry v0.5.1665 (Win, evaluated) | 35.9 MB | 5,430 ms | 93.0 ms | 2,231 ms | 7,497 ms | 475 MB |
| Brimstone `d756f875` (removed in `v0.7.0`, Win) | +8.2 MB | 6,898 ms | 110.4 ms | 4,569 ms | 10,137 ms | 1,040 MB |
| Lumen v0.1.8 JIT (Win, evaluated) | 10.7 MB | 9,815 ms | 177.4 ms | 4,226 ms | 13,594 ms | 1,415 MB |

On the shipped Lean `-O3` Static Hermes worker (`4.32 ms` cold spawn+ping; `1.99 ms` incremental cluster update with `wantBibliography=false`; `4/4` FNV byte-identical parity, `8/8` golden, `2/2` collation golden, and `5/5` `localeCompare` via ICU4X 2.2.0), optional `citeproc-js` runs **4.4–9.6× faster** than the removed Brimstone engine at **3.9× lower peak RAM** (`265 MiB` vs `1,040 MB`) and stays within **1.24–1.30× of V8** on formatting while adding **0 MB** to `zinc-gpui` (and default citations stay on built-in `citeproc-rs`, which is still ~8× faster than `citeproc-js`). Windows x64 `v0.1.0` worker binary is `7.52 MB` (`2.73 MB` zip).

Full benchmarks, API examples, and parity documentation live in **[ABorakati/citeproc-rs](https://github.com/ABorakati/citeproc-rs)**.

## Feature comparison with Zotero 10

✅ yes, ⚠️ partly, ❌ no. "Zotero 10" means the desktop app (checked against version 10.0.7) with no extra plugins unless noted. The Zotero column was checked against the files of an installed Zotero 10.0.7 (its interface strings, preferences and code). "Unverified" means the install could not confirm the point.

| Area | Zotero 10 | Zinc | Notes |
| --- | :---: | :---: | --- |
| Library, collections and sub-collections | ✅ | ✅ | Collection colours, icons, pins and sections are extras, kept locally and not synced. |
| Saved searches | ✅ | ⚠️ | Work locally and import from Zotero. They do not sync to zotero.org. |
| Tags, tag colours, automatic tags | ✅ | ✅ | |
| PDF reader and annotations | ✅ | ⚠️ | Highlight, underline, note, ink, image and eraser, hardware-accelerated GPU rendering (`vello`) with CPU fallback, 512×512 high-zoom tiled viewport, and text recognition for scanned PDFs (Linux needs a one-time download). Zotero 10 also has a Text annotation tool, which Zinc does not. Printing a PDF from Zinc leaves out the annotations. |
| Reading view (reflowed article) | ✅ | ✅ | Zotero 10 has a Reading Mode button for PDFs and web snapshots. Zinc reflows PDFs in ~1.2 ms, with figures and tables as cards and previews for references and citations. |
| Read Aloud | ✅ | ✅ | Zotero 10: text-to-speech with local voices; its online voices need a Zotero login. Zinc: works in both **PDF View and Reading View** with live highlighting and view switching; free built-in **System voices** on macOS, Linux (`spd-say`/`espeak-ng`), Windows (SAPI) and Zinc Web (`speechSynthesis`), plus local Kokoro ONNX / OpenAI-compatible servers and cloud providers (OpenAI, Azure Speech, Speechify); mathematics, units and chemistry are spelled out. |
| Notes | ✅ | ✅ | Rich editor, child and standalone notes. |
| Attachments and notes under items in the list | ✅ | ✅ | A twisty opens child rows, in Cards and in the Classic table. |
| Snapshots and EPUB | ✅ | ✅ | Pure-Rust EPUB 2/3 and web-snapshot reader (`zn-epub`), shared across Desktop and the browser extension. |
| Sync with zotero.org | ✅ | ⚠️ | Items, collections, tags, notes, annotations and files. Your own library and your group libraries (read-only groups never upload). |
| Sync through a local Zotero | n/a | ✅ | Reads and writes the Zotero data folder. |
| Word plugin | ✅ | ✅ | Word only, with a sidebar. Same field format as Zotero's plugin, so a document goes back and forth between them. |
| LibreOffice plugin | ✅ | ✅ | Works cross-platform with the official LibreOffice Zotero extension and WordCraft over Zotero's standard port 23116, using Zinc's native Add Citation and Document Preferences dialogs. |
| Google Docs | ✅ | ⚠️ | Zotero Connector integration routes are served on port 23119 with Google Docs origins allowed; end-to-end Google Docs testing is still limited. |
| Browser connector | ✅ | ✅ | Unified clean-room MV3 **Zinc Web** extension (`extension/`, Apache-2.0, Chrome/Edge/Brave/Vivaldi + Firefox) supporting Desktop HTTP, cross-platform auto-updating `zinc-host` (`org.zinc.connector_host`) Native Messaging, **Open in Web** / **Open in Zinc**, and standalone browser-only WASM mode — plus cross-platform support for the official Zotero Connector on port 23119. |
| Translators, import and export | ✅ | ✅ | Built-in pure-Rust HTML metadata extractor + identifier enrichment, sandboxed WASM web-extractor plugins, built-in importers/exporters, and optional one-click sync for Zotero's community translators in Settings > Plugins. |
| Citation styles | ✅ | ✅ | Any CSL style, in the desktop app, Word, and browser WASM. The default engine, citeproc-rs, matched Zotero on all 84 citations and reference lists checked in Word (six styles). Across all 2,867 official styles, 97.8% of test citations and reference lists match Zotero's formatter exactly, and the rest are known mistakes in Zotero's formatter that citeproc-rs does not copy. Optional user-supplied citeproc-js is supported in Settings > Cite. |
| Drag citations into other apps | ✅ | ✅ | Drop items on Word, a browser or an email to insert the Quick Copy text; Shift gives a citation instead of a bibliography entry. Windows only in Zinc. |
| Institutional access for PDFs | ✅ | ✅ | Zotero 10 uses library proxy settings. Zinc adds a sign-in window for OpenAthens, Shibboleth and library proxies, and keeps the session between runs. |
| Better BibTeX & direct `.bib` | ⚠️ | ✅ | In Zotero, Better BibTeX is a third-party plugin and Zotero cannot open `.bib` files directly. Zinc builds in BBT citation keys, exports, auto-export, HTTP endpoints, **Standalone `.bib` library mode** (`File > Open .bib File…` / `zinc-gpui refs.bib`), and **two-way linked `.bib` collections** with a loss-minimizing round-trip engine. |
| ZotMoov | ⚠️ | ✅ | A third-party plugin in Zotero. Zotero 10 has built-in file renaming, but no move-to-folder feature was found. The ideas are built in here. |
| Find Full Text | ✅ | ✅ | Zotero calls it Find Available PDF. |
| Locate engines | ✅ | ✅ | Zotero calls them Lookup Engines. |
| Duplicate detection and merge | ✅ | ✅ | |
| My Publications | ✅ | ✅ | |
| Group libraries | ✅ | ⚠️ | Synced through zotero.org: sidebar section, collections, items, tags, files and adding items. Not yet for group Trash, saved searches or a local-Zotero route. |
| Plugins and extensions | ✅ | ⚠️ | External Zotero plugins & tools (Zotero Connector, LibreOffice plugin, WordCraft, Obsidian/pyzotero/Raycast via Local API, BBT clients) work unchanged on ports 23119 & 23116. In-app Zinc plugins use sandboxed WebAssembly; in-app Zotero XPI plugins must be ported. |
| macOS and Linux | ✅ | ⚠️ | Linux x86-64 (AppImage and tarball) and macOS (Apple Silicon `.pkg`/`.zip`). Auto-update, `zinc-host` native messaging, LibreOffice/WordCraft, Zotero Connector, Local Web API v3 and background daemon / system tray work on all three platforms; the Microsoft Word COM add-in and built-in Find Full Text sign-in window are Windows only. |
| Mobile apps | ✅ | ❌ | Unverified for Zotero 10 (a desktop install cannot show it). Sync through zotero.org and use Zotero's own mobile apps. |
| Local API for other programs | ✅ | ✅ | Zotero 10: Local Web API v3 on port 23119 (off by default). Zinc: serves the same Zotero 10 Local Web API v3 (`/api/users/0/...`, `/api/groups/...`) on port 23119 (on by default, toggle in Settings > Integrations), plus Zinc's own HTTP API on port 23120. In both, a program that wants to change your library has to ask you first. |
| Interface languages | ✅ | ⚠️ | Zinc has English, plus Simplified Chinese and Arabic as machine translations that native speakers have not checked; other languages can be installed as language packs. |
| AI Chat & MCP server | ⚠️ | ✅ | Zotero 10 has no built-in AI chat or MCP server, though third-party AI plugins are available. Zinc adds an optional **AI Chat** sidebar (desktop app only, off by default) that searches the whole library, asks before each change made with its tools, can read answers aloud and look at pages as pictures, and works with Claude Code, Codex, Antigravity, OpenCode, Oh My Pi or an assistant installed from a list, plus **38 built-in MCP tools** (including `add_items`, `find_reference_updates`, `apply_reference_updates`, `manage_notes`, `manage_collections`, `manage_tags`, `export_items`, `import_items`, `pdf_inspect`, `pdf_render_page`, `pdf_annotate`, and `pdf_edit`) and a server in the Word add-in. |
| Command line | ❌ | ✅ | `zinc` (optional) runs the same tools from a terminal, with Zinc open or closed. |

## Install

Download installers for Windows, Linux, macOS and the browser extension from the **[Zinc Download page](https://aborakati.github.io/zinc/download/)** or [GitHub Releases](https://github.com/ABorakati/zinc/releases), or try Zinc straight away in the **[hosted browser demo](https://aborakati.github.io/zinc/app-demo/)** ([overview](https://aborakati.github.io/zinc/demo/)).

### Windows

1. Open the **Releases** page of this repository (it is public, so you need no sign-in) and download `Zinc-win-Setup.exe` (or the portable `Zinc-win-Portable.zip`).
2. Run it. It installs **per user**, into `%LOCALAPPDATA%\Zinc`. It does not need administrator rights and does not touch your library.
3. Windows SmartScreen will warn that the publisher is unknown, because the installer is not code-signed yet. Click **More info**, then **Run anyway**.
4. The installer has optional **Word add-in** and **Browser connector** components (both ticked by default). You can also tick a desktop shortcut.

Updating is the same: run a newer installer over the top, or let the app's signed auto-update do it. If a copy from an older Zinc installer is found, the new installer removes it for you and keeps your library, attachments and settings. Uninstalling (**Apps & features**, entry **Zinc**) removes the program files only, and asks before removing settings and logs. It never removes a library. For scripted installs, add `/S` (silent) and, if you like, `/COMPONENTS="app,word,connector"`, `/ZNRELAUNCH` (start Zinc again afterwards) or `/D=<folder>` (last, no quotes). The earlier `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART` still work. Details on the installer and packaging are in [Building from source](docs/developer-guide/building.md).

### Linux

Download `Zinc-linux-x64.AppImage` (or `Zinc-0.9.4-linux-x64.tar.gz`), make it executable (`chmod +x`) and run it. It runs natively on Wayland and X11, on Ubuntu 24.04, Debian 13, Fedora 40 or newer. Zinc needs WebKitGTK 4.1 and a few other system libraries to start: the [install guide](docs/user-guide/install.md#linux) has the command for your system. To update, replace the file with a newer one.

### macOS

Download `Zinc-osx-arm64-Setup.pkg` (or `Zinc-osx-arm64-Portable.zip`; macOS 13 or later, Apple Silicon), install it or unzip and drag Zinc to Applications. It is not notarised yet: if macOS blocks the first launch, open **System Settings > Privacy & Security** and click **Open Anyway**. To update, install a newer release over it.

With [Homebrew](https://brew.sh): `brew install --cask aborakati/tap/zinc` (the same Apple Silicon app, with the same first-launch step).

On Linux and macOS, the Microsoft Word COM add-in and the built-in Find Full Text sign-in window are Windows only. The unified **Zinc Web** browser extension and its bundled, auto-updating **`zinc-host`** (`org.zinc.connector_host`) native-messaging helper, the official Zotero Connector, the official LibreOffice Zotero plugin, WordCraft, Better BibTeX endpoints, Zotero 10's Local Web API v3, auto-update, and the background daemon / system tray all work on Windows, Linux and macOS (see [Existing Zotero plugins & tools](docs/user-guide/zotero-plugins.md)). All desktop packages are built via Velopack (`gpui-rs/scripts/package-velopack.ps1` on Windows and `gpui-rs/scripts/package-velopack-unix.sh` on Linux/macOS).

### With an AI agent

An agent with a shell, such as Claude Code, can install Zinc on any of the three: point it at the "Install with an AI agent" steps in the [install guide](docs/user-guide/install.md#install-with-an-ai-agent). It downloads the release with the GitHub CLI, installs and checks it, and leaves the steps that need you (choosing a library, loading the browser extension) to you.

### The browser edition

Each release also ships the pure-Rust browser edition compiled from the exact same GPUI codebase (`gpui-rs/crates/zn-gpui-web` using `gpui_web` + `gpui_wgpu` + `@sqlite.org/sqlite-wasm`): a `61.3 MB` raw / `19.9 MB` gzip WebAssembly bundle (`Zinc-Web-Chrome-0.8.0.zip` / `Zinc-Web-Firefox-0.8.0.xpi`) containing its fonts (4 variable fonts, static Bold and Italic faces, and Noto Sans Arabic and Hebrew), 266 Lucide icons, `hayro 0.10`, `hayagriva`, SQLite WASM and the full desktop UI, plus a `citeproc-web.js` file (about 1 MB, `citeproc-js` with the shared formatting glue) that the page loads before the app starts. Like the desktop edition, the browser edition formats citations with `citeproc-rs` by default (the engine is built into the bundle); `citeproc-js` runs from `citeproc-web.js` when chosen in Settings, and `hayagriva` is the fallback if that file is missing or fails. It runs in a recent Chrome, Edge, Firefox or Safari on Linux, macOS or Windows. Unzip it, serve the folder over HTTP (for example `python3 -m http.server 8080`) and open `http://localhost:8080`; browsers do not run WebAssembly from a file opened on disk. On its own, as a plain web page, it runs a read-only demo library. To use your own library in a browser, use the Zinc Connector (see [The browser connector](#the-browser-connector)); its library tab is read-only. Build it with `gpui-rs/scripts/build-wasm-app.ps1 -Release` (Windows) or `gpui-rs/scripts/build-wasm-app.sh --release` (Linux/macOS).

## First run

On a new machine the app shows a short first-run screen with three choices:

- **Import from Zotero**: copies your Zotero library into a Zinc library, with progress. Your Zotero data is only read.
- **Open an existing library**: pick a Zinc library file.
- **Start an empty library**.

The choice is saved. You can pick another library later under Settings, Files & Storage, Library location.

## The Word add-in

An add-in for Word on Windows puts your library in a side panel. Search for a paper, click it, and the add-in inserts the citation and keeps the bibliography up to date in your chosen style. You can add page numbers, a prefix or a suffix, cite several papers together, split or merge citations, and edit the bibliography. Rest the cursor on a citation to see the full reference. The citations use the same field format as Zotero's Word plugin, so a document goes back and forth with Zotero's own plugin.

**It uses the formatter chosen in Settings > Cite** (`citeproc-rs` by default; with Hayagriva chosen, Word uses `citeproc-rs`). In real Word, with both `citeproc-rs` and `citeproc-js`, all 84 of 84 checked citations and reference-list entries came out exactly as `citeproc-js`, Zotero's formatter, makes them, in six styles (APA, Vancouver, IEEE, Chicago notes, OSCOLA and Nature). That check left out one rule that Zotero adds for APA and similar styles: a capital after the colon in a title. Zinc follows it since 0.10.4. Across all 2,867 official styles, 97.8% of 5,728 test citations and reference lists match Zotero's formatter exactly. The rest are known mistakes in Zotero's formatter that `citeproc-rs` does not copy.

**Speed.** Total time in a **visible** Microsoft Word window (version 16.0.20625) on a 200-citation document with 120 items, comparing **Zotero 10.0.11's own Word plug-in** against **Zinc 0.9.3** (installed release builds, default `citeproc-rs` formatter) on one Windows 11 computer. Insert times count from confirming the chosen paper until both the citation and bibliography finish updating.

| Action | Zotero 10.0.11 | Zinc 0.9.3 |
| --- | --- | --- |
| APA: refresh all (200 citations) | 11.4 s (9.9 to 16.3) | 1.2 s (0.75 to 1.66) |
| APA: insert bibliography (120 references) | 10.9 s (8.7 to 11.3) | 2.0 s (1.79 to 2.25) |
| Change style: APA to Vancouver | 15.6 s | 1.6 s (1.28 to 1.97) |
| Change style: Vancouver to APA | 31.5 s | 1.6 s (1.63 to 1.64) |
| APA: insert one citation (first after opening) | 5.6 s | 1.7 s |
| APA: insert one citation (warm) | 2.3 s (2.20 to 2.38) | 1.3 s (1.24 to 1.35) |
| Vancouver: insert one citation at the start (renumbers all 200) | 28.7 s (29.8 s first) | 2.9 s (2.92 to 2.98) |
| Vancouver: insert one citation at the end (warm) | 2.8 s (5.7 s first) | 0.8 s (0.99 s first) |

Most of Zinc's remaining time is Word COM itself: Zinc's own formatting of 200 APA citations takes 0.06 s with `citeproc-rs`, against 5.9 s with `citeproc-js` (which is why Zotero popped up its *"Updating citations in this document is taking a long time"* dialog during both style switches). In Vancouver an insert at the start renumbers, and so rewrites, every citation in Word. If updates in a very long document still get slow, the add-in offers to turn off **Automatically update citations** for it: new or edited citations then show a dashed underline until you click **Refresh all**, as in Zotero.

**It works with the app closed.** The add-in reads your library file directly, in read-only mode. The app is only started on demand, when you click **Open in Zinc** on a cited item.

It also runs a small **MCP server** so an AI agent can read the open document and manage its citations. It needs desktop Word on Windows and .NET Framework 4.8. Install it with the installer's "Word add-in" component, or build it from `word/` (see [`CONTRIBUTING.md`](CONTRIBUTING.md)). Details are in the [Word add-in guide](docs/user-guide/word.md).

## The browser connector

Two routes put web pages and references into the library:

1. **The Zotero connector port.** While the app runs it answers on port 23119 like Zotero does, so the official Zotero Connector extension works. Only one program can own that port, so close desktop Zotero first.
2. **The unified Zinc Web browser extension (Chrome, Edge, Brave, Vivaldi and Firefox — Windows, Linux and macOS).** Zinc's clean-room MV3 extension (`extension/`, `Apache-2.0`) works in both **Desktop connector mode** and **standalone browser-only WASM mode**. When Desktop Zinc is installed, it talks to Desktop HTTP when open or to the pure-Rust native-messaging host **`zinc-host`** (`org.zinc.connector_host`) when closed, so you can save pages, PDFs, references and site favicons **while the app is closed**. `zinc-host` is bundled inside every Desktop installer (AppImage, macOS `.app`, Windows installer) and Desktop startup automatically keeps `~/.local/bin/zinc-host` (on Linux) and browser manifests up to date while preserving custom/unpacked extension IDs.

   Clicking the toolbar button opens a popup under the button: pick a collection and tags, attach a PDF, or save multiple search results. When a page is already in your library, the popup offers **Open PDF** / **Attach PDF**, **Open in Zinc** (raises the Desktop app, expands collapsed groups, scrolls/focuses the item in Table or Cards view, and opens its PDF when present), and **Open in Web** (opens or focuses the item in Zinc Web via `?item=`/`#item=` without reloading WASM). Right-click the toolbar button and choose **Open Zinc library** to browse and edit your library in a browser tab — either linked to Desktop via `zinc-host` or running completely offline in IndexedDB with zero local server. See [Adding items](docs/user-guide/adding-items.md#the-browser-connector).

## MCP for AI agents

The core has an MCP server with **38 built-in tools** (bulk adding with `add_items`, reference updates and preprint upgrades with `find_reference_updates` and `apply_reference_updates`, notes/collections/tags management with `manage_notes`, `manage_collections`, and `manage_tags`, bibliography export/import with `export_items` and `import_items`, search, read items and full text, annotations, bibliographies, plus `pdf_inspect`, `pdf_render_page`, `pdf_annotate`, and `pdf_edit`):

- over HTTP at `/mcp` on the core's loopback address (port 23120) while the app runs, and
- over stdio with the app closed: `zinc-gpui --mcp-stdio [path-to-library.sqlite]`. Zinc starts without a window, answers the assistant and quits when the assistant does. The formatting tools (`format_bibliography` and `format_document`) use the formatter chosen in Settings > Cite, which is citeproc-rs by default.

The Word add-in has its own MCP server for the open document. The core's server accepts loopback connections only. Turn the core's server on for your assistants in **Settings > AI > Let other AI apps use your library** (off for new users). Setup commands for Claude Code and the full tool list are in [MCP for AI agents](docs/user-guide/mcp.md) (user guide) and `core/MCP.md`.

## Building from source

Building the pure-Rust desktop app requires only the **Rust toolchain** (`cargo`, Rust 2024 edition) — no Bun, Node, or npm is needed at build time or run time. For the WebAssembly browser edition, add the `wasm32-unknown-unknown` target and `wasm-bindgen-cli`. Desktop release installers and update packages on Windows, Linux, and macOS are built with **Velopack** (`dotnet tool install -g vpk`), and the Word add-in needs the .NET SDK and Bun (Windows only). Full instructions are in [Building from source](docs/developer-guide/building.md) and [`CONTRIBUTING.md`](CONTRIBUTING.md).

```bash
# Run the pure-Rust workspace tests
cd gpui-rs && cargo test

# Run the app against a COPY of a library (never point it at your live library)
cargo run --release -p zn-gpui-app -- --db /path/to/library-COPY.sqlite

# Or launch with the built-in demo library
cargo run --release -p zn-gpui-app -- --demo
```

Package standalone releases with Velopack (zero Bun/Node runtime artifacts):

```bash
# Windows (Velopack Setup + portable ZIP with Word add-in and browser connector)
pwsh gpui-rs/scripts/package-velopack.ps1

# Linux (Velopack AppImage + update feed; or bash gpui-rs/scripts/package-linux.sh for standalone tarball/AppImage)
bash gpui-rs/scripts/package-velopack-unix.sh

# macOS (Velopack package/bundle org.zinc.app + update feed; or bash gpui-rs/scripts/package-macos.sh for standalone .dmg)
bash gpui-rs/scripts/package-velopack-unix.sh --arch arm64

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
| `gpui-rs/` | The pure-Rust GPUI desktop and WebAssembly app: `crates/` (UI, reader, settings, webview, `zn-services`, `zn-cite-runtime`, `zn-wasm-runtime`, `zn-gpui-app`, `zn-gpui-web`, `zn-cli`, `zn-ui-tests`, `zn-bench`), `assets/` (fonts, icons), and `scripts/` (standalone bundling, packaging, WASM builds) |
| `core/native/` | Shared pure-Rust core crates (`zn-base`, `zn-db`, `zn-search`, `zn-ops`, `zn-notes`, `zn-pdf`, `zn-pdf-annot`, `zn-cite`, `zn-io`, `zn-bbt`, `zn-zport`, `zn-sync`, `zn-connector`, `zn-mcp`, `zn-plugin-sup`, `zn-core`, `zn-connector-host`) linked directly into `gpui-rs` |
| `core/` | The earlier TypeScript core (reference code, migrations, the earlier `fetch-zotero-vendor.ts`, replaced by the Rust `zinc-vendor`, the MCP stdio script) and its fuzz and integration tests. The released app does not run it |
| `gpui-ui/` | The earlier Bun/SolidJS/GPUIX interface and its historical benchmark and packaging scripts. The released app does not run it |
| `word/` | The Word add-in (`addin/`, C#), its sidebar (`sidebar/`, TypeScript) and a test harness |
| `connector-host/` | Installation scripts for the browser connector native-messaging host (the pure-Rust host lives in `core/native/crates/zn-connector-host`) |
| `extension/` | Clean-room MV3 browser extension (`Apache-2.0`), including its EPUB/snapshot reader (`reader/`) and Bun bundler (`build.ts`) |
| `note-host/` | The page for the note editor |
| `vendor/` | Upstream Zotero repositories fetched by build scripts (git-ignored) |
| `website/` | The project website (Astro): home, features, compare and download pages, plus these docs. Published at <https://aborakati.github.io/zinc/>; to run it locally, from the repo root: `bun run docs:dev` |
| `docs/` | User-guide and developer-guide pages (`user-guide/`, `developer-guide/`) and the pictures in this README (`screenshots/`) |
| `.github/workflows/` | CI, release packaging, website deployment and nightly fuzz runs |
| `CONTRIBUTING.md` | How to run the CI checks locally |

Zinc started in TypeScript and moved to Rust in stages. `core/` (outside `core/native/`), `gpui-ui/` and the TypeScript in `connector-host/` are that earlier build. They stay in the repository as a reference and for their tests, and [`.gitattributes`](.gitattributes) leaves them out of GitHub's language count.

## Acknowledgements

Zinc stands on other people's work.

- **[Zotero](https://www.zotero.org)**: the data model and schema, the translators and translation framework, the connector protocol, and the web reader and note editor. Zotero is a project of the Corporation for Digital Scholarship.
- **[Zed](https://zed.dev) GPUI** (`gpui`, `gpui_platform`): the pure-Rust GPU UI framework powering both the desktop app and the WebAssembly browser edition.
- **[hayro](https://github.com/LaurenzV/hayro)**: pure-Rust PDF parsing, text extraction and 2× HiDPI page rendering.
- **[citeproc-rs](https://github.com/cormacrelf/citeproc-rs)** (Zinc uses its own fork, [ABorakati/citeproc-rs](https://github.com/ABorakati/citeproc-rs)): the pure-Rust CSL citation engine that formats citations by default.
- **[citeproc-js](https://github.com/Juris-M/citeproc-js)** (via the optional standalone **[Static Hermes](https://github.com/facebook/hermes)** `zinc-citeproc-worker` sidecar) and **[hayagriva](https://github.com/typst/hayagriva)**: Zotero's own CSL formatter and a pure-Rust formatter, both selectable in Settings. Optional Zotero translators run inside a sandboxed **[Lumen](https://github.com/lucid-softworks/lumen)** WebAssembly guest.
- **[Wasmtime](https://wasmtime.dev)**: WebAssembly component runtime powering sandboxed `zinc:plugin@0.1.0` plugins.
- **[wry](https://github.com/tauri-apps/wry)** and **[rusqlite](https://github.com/rusqlite/rusqlite)**: native OS web views and embedded SQLite with FTS5.
- **[Better BibTeX](https://retorque.re/zotero-better-bibtex/)** and **[ZotMoov](https://github.com/wileyyugioh/zotmoov)**: the concepts behind citation keys, auto-export and file moving.
- **[GPUIX](https://github.com/remorses/gpuix)**, **[Quiet.md](https://github.com/s1dashu/quiet-md)** (MIT), **[PDFium](https://pdfium.googlesource.com/pdfium/)**, [Bun](https://bun.sh) and [Solid](https://www.solidjs.com): used in the legacy `gpui-ui/` frontend and tooling.

This is an independent project and is not affiliated with or endorsed by Zotero.

### Code signing

Free code signing provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/). See the [Code Signing Policy](CODE_SIGNING.md) for team roles, build provenance, and privacy details.

## Licence

Zinc is licensed under the **Apache License, Version 2.0** ([`LICENSE-APACHE`](LICENSE-APACHE)). See [`NOTICE`](NOTICE) for contributor acknowledgements and bundled third-party component notices (`citeproc-rs` under MPL-2.0, 39 unmodified CSL 1.0.2 styles under CC-BY-SA 3.0, GPUI under Apache-2.0, Quiet.md and Better BibTeX design under MIT, bundled fonts and Academicons under SIL OFL 1.1, Lucide icons under ISC, and SQLite in the Public Domain).

Optional user-supplied external components — such as Zotero's translators and translation framework (AGPL-3.0, fetched separately with `zinc-vendor fetch`; see [`docs/developer-guide/translators.md`](docs/developer-guide/translators.md)), `citeproc-js` (CPAL-1.0 / AGPL-3.0), and the separate browser connector repository [ABorakati/zinc-connector](https://github.com/ABorakati/zinc-connector) (AGPL-3.0) — are not bundled in Zinc's source or releases and remain under their own licences.

## A side project, with no warranty

Zinc is a personal side project, built for fun to fix my own pain points with reference management. I probably won't have time to maintain it in the usual way or to review every issue and pull request. It comes with **no warranty of any kind**: I can't guarantee the safety of anyone's library or the correctness of their citations, so keep backups. If you would like to take it forward and maintain it properly as an open-source project, please get in touch. See [`CONTRIBUTING.md`](CONTRIBUTING.md).
