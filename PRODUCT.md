# Product

<!-- impeccable:product-schema 1 -->

## Platform

web (the project website in `website/`, published on GitHub Pages at `https://aborakati.github.io/zinc/`; the product itself is a pure-Rust cross-platform desktop and browser WebAssembly app)

## Users

Researchers, clinicians, and writers who already keep a Zotero library and want a faster native desktop and browser app that stays compatible with Zotero, Word citations, and AI agents. Zinc started as the author's own daily Zotero replacement and is developed as an open-source side project (MIT OR Apache-2.0, no warranty).

## Product Purpose

Zinc is a fast, native reference manager for Windows, Linux, macOS, and the browser that works with an existing Zotero library: it imports or syncs the library, reads and annotates PDFs, saves from the browser, hosts sandboxed WebAssembly plugins, and cites into Word. It exists because Zotero is slow to start and search on a large library. Success is daily use in place of Zotero without losing data or Zotero compatibility.

## Positioning

The same Zotero library, on a pure-Rust engine: a single native Rust process (Zed's GPUI, pure-Rust `hayro 0.8` PDF rendering and reflow, `hayagriva` CSL + embedded QuickJS fallback, embedded Wasmtime plugins) with zero Bun or Node runtime, compiling from the same UI codebase to desktop and browser WebAssembly (`gpui_web` + `gpui_wgpu` + `@sqlite.org/sqlite-wasm`). Measured against Zotero 10.0.7 on a 12,454-item library: window 0.63 s vs 1.83 s, library ready 0.65 s vs 16.3 s, search 2–106 ms vs 1.9–2.0 s, working set 261 MB (194 MB private RAM) vs 783 MB, Reading View reflow 0.46 ms vs 5–6 s. Saving, citing, and agent access keep working with the app closed. Lead claim for the site: speed.

## Operating Context

Windows 10/11 x64, Linux x64, macOS Apple Silicon, and modern browsers (Chrome/Edge/Firefox via WebAssembly). Works alongside desktop Zotero (local sync) or zotero.org (Web API sync), Microsoft Word (COM add-in with sidebar + Office.js preview), Chrome/Edge (MV3 connector + native messaging host), and AI agents over MCP.

## Capabilities and Constraints

- Library: Cards and Classic table views, coloured/pinned collections, saved searches, group libraries, tags, duplicates, My Publications, Better BibTeX keys and auto-export, ZotMoov-style storage, Zotero translators, Find Full Text with institution sign-in, Locate engines.
- Reader: Pure-Rust `hayro 0.8` PDF rendering (no PDFium binary required), annotations, sub-millisecond reflowed Reading View with figure/table/reference cards, citation/figure hover cards; notes; snapshot and EPUB tabs.
- Extensibility: Sandboxed WebAssembly plugins (`zinc:plugin@0.1.0`) powered by Wasmtime with Install/Uninstall in Settings and the Plugin Manager.
- Browser edition: The exact pure-Rust GPUI app compiled to WebAssembly (`zn-gpui-web`), runnable standalone as a live web demo or inside the browser connector.
- Current limits: Existing Zotero XPI plugins must be ported to Zinc's WebAssembly format; Word COM add-in and closed-app browser connector are Windows-only (Office.js preview is cross-platform); no Google Docs integration; LibreOffice Writer sidebar is Windows preview only.
- Public repository (`https://github.com/ABorakati/zinc`), public GitHub Releases with build attestations, dual-licensed under MIT OR Apache-2.0.

## Brand Commitments

- Name "Zinc"; app icon in `gpui-rs/assets/icon.svg` (red "Zn" mark). Must state it is not affiliated with the Zotero project.
- Voice: plain, factual, honest about limits (the README states where Zinc is worse, e.g. larger FTS5 index database size or Zotero XPI plugin incompatibility).

## Evidence on Hand

- Benchmarks and the feature grid in `README.md` (measured with `gpui-rs/crates/zn-bench` `--release` and `gpui-ui/scripts/bench-vs-zotero.ts`); the site reads them from the README at build time.
- Screenshots in `docs/screenshots/` (demo library of public papers; light and dark) and the live browser WebAssembly demo mounted at `/demo/` (`/app-demo/`).
- No invented testimonials, users, or press claims.

## Product Principles

1. Numbers over adjectives: every speed or memory claim comes from the README's measured tables.
2. Honest about trade-offs: show where Zotero is better as plainly as where Zinc is.
3. Zotero-compatible first: never imply the user must leave Zotero or lose data.
4. One source of truth: site content that duplicates the README is generated from it.
