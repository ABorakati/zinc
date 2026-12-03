# Comparison with Zotero 10

Zinc reads and writes a Zotero library and speaks the same connector protocol, but it is a different program. Some things Zotero does are not here yet, and a few things here Zotero does not do.

The feature-by-feature grid and benchmark tables are kept in one place, the repository README, under **Benchmarks** and **Feature comparison with Zotero 10**:

[Feature comparison with Zotero 10 (repository README)](https://github.com/ABorakati/zinc#feature-comparison-with-zotero-10)

It is checked against an installed Zotero 10.0.7, so this page does not repeat the grid.

## Where the two differ in approach

- **Pure-Rust native interface.** Zinc (`gpui-rs`) is a single native Rust executable drawn on the GPU by Zed's GPUI, with no browser engine in the main window and no Bun or Node runtime. With the same 12,454-item library open, it uses one process and ~261 MB working set (194 MB private RAM) against Zotero 10's three processes and 783 MB, and ships in a 62 MB program folder against Zotero's 241 MB. HTML snapshots, EPUBs and institutional sign-in use a lazy native OS web view (`wry`: WebView2 on Windows, WKWebView on macOS, WebKitGTK on Linux). See [Architecture](../developer-guide/architecture.md).
- **Pure-Rust PDF reader and Reading View.** Pages render natively with `hayro 0.8` (no PDFium binary required, ~15.9 ms at 2× HiDPI), and the continuous Reading View reflows an article in pure Rust in under a millisecond (~0.46 ms) with figures, tables and citations as interactive cards.
- **A Zotero-compatible citation formatter, and Zotero's own as an option.** The default, citeproc-rs, is a rewrite in Rust of citeproc-js, the formatter Zotero uses. In real Word it gave Zotero's exact result for all 84 citations and reference-list entries we checked, in six styles (APA, Vancouver, IEEE, Chicago notes, OSCOLA and Nature). Across all 2,867 official styles, 97.8% of 5,728 test citations and reference lists come out exactly as Zotero's formatter makes them, and the rest are known mistakes in Zotero's formatter that it does not copy. For exactly what Zotero prints, mistakes included, choose **Zotero's formatter** (citeproc-js) in Settings > Cite. A third choice, **Quick preview** (Hayagriva), is the fastest but handles fewer style details. The default works the same in the desktop app and in the browser edition. See [Formatting mode](citations.md#formatting-mode).
- **Same data, same ports.** It imports a Zotero data folder ([First run](first-run.md)), keeps in step with the local Zotero database or zotero.org ([Sync](sync.md)), runs Zotero's own translators ([translators runtime](../developer-guide/translators.md)), and answers the Zotero connector on port 23119 while Zotero itself is not running ([Adding items](adding-items.md)).
- **Item list.** An item with attachments or notes has a twisty that opens them as child rows, in Cards and in the Classic table, as in Zotero. Settings > Appearance > Sidebars shows, hides and reorders the sidebar groups and item pane sections.
- **Sandboxed WebAssembly plugins.** Zinc runs `zinc:plugin@0.1.0` plugins inside an embedded Wasmtime runtime with Install and Uninstall directly in Settings and the Plugin Manager ([Plugins](plugins.md)). Existing Zotero XPI plugins cannot run directly and must be ported.
- **Your library in a browser tab.** The exact same Rust GPUI interface compiles to WebAssembly (`zn-gpui-web`), so the Zinc Connector can open your library in a browser tab where you can search and edit items, collections, tags, notes and PDF annotations. Zotero has no such view. See [Adding items](adding-items.md#your-library-in-the-browser).
- **Agents.** A built-in MCP server for the library and another for Word ([MCP](mcp.md)).
- **Platforms.** Windows 10 and 11 (x64), Linux (x64) and macOS (Apple Silicon and Intel). The Word add-in and Word MCP server, auto-update, the Zinc browser connector's helper, and the built-in institution sign-in window are Windows only.
