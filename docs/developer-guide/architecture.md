# Architecture

Zinc is a pure-Rust reference manager for Windows, Linux, macOS and the browser that reads and writes a Zotero-format library kept in one SQLite file. On desktop, the entire application — GPUI interface, SQLite/FTS5 library engine, PDF renderer, citation engine, background sync, local HTTP/MCP servers, and Wasmtime plugin host — runs inside **one native Rust executable (`zinc-gpui`)** with zero Bun or Node runtime required. The exact same Rust UI codebase also compiles to WebAssembly (`zn-gpui-web`) over `gpui_web` + `gpui_wgpu` + `@sqlite.org/sqlite-wasm` for the browser edition.

A few components live outside the main process on Windows: the Microsoft Word COM add-in (`word/`), the pure-Rust browser connector native-messaging host (`zn-connector-host`), and lazy OS web views (`wry`) used for HTML snapshots, EPUBs, and institutional sign-in.

This page is the map. Details are in [Building](building.md), [Testing](testing.md), [Database](database.md), [HTTP API](http-api.md), [Zotero port compatibility & background daemon](zotero-port-compat.md) and [Translators](translators.md).

## Overview

```mermaid
flowchart LR
  subgraph proc["zinc-gpui : one native Rust process (zero Bun/Node)"]
    subgraph ui["gpui-rs UI crates (Zed GPUI 1.32)"]
      app["zn-gpui-app + zn-ui-chrome + zn-ui-theme"]
      views["zn-ui-list + zn-ui-itempane + zn-ui-settings"]
      reader["zn-ui-reader : hayro 0.10 + vello 0.12 PDF & Reading View"]
      state["zn-ui-state : reactive AppState"]
    end
    subgraph core["core/native shared Rust crates (zero-copy in-process)"]
      dbcore["zn-db + zn-search (FTS5) + zn-ops + zn-notes"]
      meta["zn-io + zn-bbt + zn-cite + zn-pdf + zn-pdf-annot"]
      sync["zn-sync + zn-connector + zn-zport + zn-mcp + zn-plugin-sup"]
    end
    subgraph rt["gpui-rs runtime & service crates"]
      svc["zn-services : HTTP/MCP, Zotero port, sync, Full Text"]
      cite["zn-cite-runtime : citeproc-rs (default) + Hayagriva + Static Hermes sidecar"]
      wasm["zn-wasm-runtime : Wasmtime 51 plugins + Lumen WASM translators"]
    end
    app --- state
    views --- state
    reader --- state
    state <-->|"direct Rust calls"| core
    state <--> rt
    rt <--> core
  end

  db[("library.sqlite : WAL + FTS5")]
  dbcore --> db

  wv["zn-ui-webview : lazy wry native webview (WebView2 / WebKitGTK / WKWebView)"]
  app -->|"snapshots, EPUBs, sign-in"| wv

  api["port 23120 : /api, /mcp & /api/internal"]
  zp["port 23119 : Zotero Connector, BBT & Local API v3"]
  wp["port 23116 : LibreOffice & WordCraft TCP"]
  svc --- api
  svc --- zp
  svc --- wp
  mcpc["MCP clients"] --> api
  conn["Zotero Connector / Obsidian / pyzotero"] --> zp
  lo["LibreOffice Zotero plugin / WordCraft"] --> wp

  word["Word add-in : C#, WebView2 sidebar"]
  word -->|"read-only SQLite"| db
  word -->|"HTTP: citation formatting, optional library calls"| api
  agents["AI agents"] -->|"MCP on 23125"| word

  host["zn-connector-host : zinc-host.exe (pure Rust)"]
  ext["Zinc Connector extension"] -->|"native messaging"| host
  host -->|"embeds zn-connector + zn-db"| db

  subgraph web["Browser WebAssembly edition (zn-gpui-web)"]
    wui["Same gpui-rs UI + hayro + citeproc-rs (default), citeproc-js (page JS engine) and hayagriva via gpui_web + gpui_wgpu"]
    wdb[("@sqlite.org/sqlite-wasm")]
    wui --> wdb
  end
```

## Repository layout

| Path | What is in it |
| --- | --- |
| `gpui-rs/` | The pure-Rust GPUI desktop and WebAssembly workspace (`zn-gpui-app`, `zn-gpui-web`, `zn-cli`, UI crates, `zn-services`, `zn-updater`, `zn-cite-runtime`, `zn-wasm-runtime`, `zn-ui-tests`, `zn-bench`), bundled assets (variable fonts, Lucide SVG icons), and packaging/WASM build scripts |
| `core/native/` | Shared pure-Rust core workspace (`zn-base`, `zn-db`, `zn-search`, `zn-ops`, `zn-notes`, `zn-pdf`, `zn-pdf-annot`, `zn-cite`, `zn-io`, `zn-bbt`, `zn-zport`, `zn-sync`, `zn-connector`, `zn-mcp`, `zn-plugin-sup`, `zn-core`, `zn-connector-host`, plus N-API/WASM bindings) |
| `core/` | Reference TypeScript core, database schema and migrations, earlier vendor fetcher (`fetch-zotero-vendor.ts`; the Rust `zinc-vendor` in `gpui-rs/crates/zn-bench` replaces it), MCP stdio entry point, and integration/fuzz tests |
| `gpui-ui/` | Legacy Bun/SolidJS/GPUIX desktop frontend and historical packaging/benchmark scripts |
| `word/` | `addin/` (C# COM add-in, .NET Framework 4.8), `sidebar/` (TypeScript sidebar and agent API), `harness/` (test harness), `build.ps1`, `install.ps1`, `uninstall.ps1` |
| `connector-host/` | Registry install/uninstall scripts for Chrome and Edge native messaging (the pure-Rust host binary is built from `core/native/crates/zn-connector-host`) |
| `extension/` | Clean-room MV3 browser extension (`Apache-2.0`): background worker, content script, popup, options, EPUB/snapshot reader (`reader/`), and Bun bundler (`build.ts`) |
| `note-host/` | Host page for Zotero's note editor (`build.sh`, `src/`, `dist/`) |
| `vendor/` | Upstream Zotero repositories cloned by build scripts (git-ignored) |
| `website/` | Project website sources (Astro): product pages and the docs |
| `docs/` | Documentation: `user-guide/`, `developer-guide/`, `screenshots/` |
| `data/` | Local developer library directory (git-ignored; never commit or script against it) |
| `.github/workflows/` | CI, desktop release packaging, website deployment, and nightly fuzz runs |

## The pure-Rust GPUI workspace (`gpui-rs/`)

All desktop and browser UI code lives in `gpui-rs/crates/`:

| Crate | Role |
| --- | --- |
| `zn-gpui-app` | Desktop entry point (`zinc-gpui` binary), headless `--serve` daemon, cross-platform system tray (`--tray`: Win32, macOS `NSStatusBar`, Linux D-Bus `StatusNotifierItem` + `dbusmenu`), top-level `ZincApp` root view, keybindings, window chrome, and native theme sync |
| `zn-gpui-web` | Browser WebAssembly entry point (`cdylib`), mounting the exact same `ZincApp` over `gpui_web` + `gpui_wgpu` + `@sqlite.org/sqlite-wasm` |
| `zn-ui-theme` | Theme tokens (light/dark, typography scale, semantic colours), bundled variable fonts, 233 Lucide SVG icons, reusable GPUI primitives |
| `zn-ui-state` | Reactive `AppState` entity, library queries, mutations, background job dispatch, plugin lifecycle hooks, and UI preferences |
| `zn-ui-chrome` | Toolbar, collection sidebar, tabs, modals (including the Plugin Manager), command palette, and toast notifications |
| `zn-ui-list` | Virtualised Cards view and sortable Classic table, multi-level sorting, grouping, inline child rows, drag-and-drop |
| `zn-ui-itempane` | Right-hand metadata inspector, tags, collections, attachments, child notes, and plugin item-pane sections |
| `zn-ui-reader` | Native PDF reader (`hayro 0.10` + GPU `vello 0.12` with CPU SIMD fallback), high-zoom tiling, scanned-PDF OCR, annotation overlays, hover reference/figure cards, document intelligence, and pure-Rust continuous Reading View |
| `zn-ui-webview` | Lazy cross-platform embedded native web views via `wry` (WebView2 on Windows, WebKitGTK on Linux, WKWebView on macOS) for HTML snapshots, EPUBs, and institutional sign-in |
| `zn-ui-settings` | Settings window covering Appearance, Library, Sync, Better BibTeX, ZotMoov, Reader, Citations, Integrations, and Plugins (Install/Uninstall UI) |
| `zn-services` | In-process local HTTP API (`http_server.rs` on `ureq-proto`, port 23120, `/api` and `/mcp`), Zotero 10 HTTP port (23119: Connector, BBT, Local Web API v3), Word Processor TCP server (23116: LibreOffice & WordCraft), daemon handoff & OS login autostart, zotero.org & local-Zotero sync, Find Full Text, OAuth and DB watcher |
| `zn-cli` | `zinc`, the command line. It starts `zinc-gpui --command-stdio` (`--mcp-stdio` without the check for the "Other AI apps" switch), asks for `tools/list` and builds its commands from the answer with `clap`, so it names no tool and a new tool needs no change here |
| `zn-updater` | Signed auto-updater: update feed, verified download, installing it, and the Velopack backend |
| `zn-cite-runtime` | Three CSL formatting engines behind `CiteRuntimeEngine`, chosen in Settings > Cite (the saved preference defaults to `CiteprocRs` in `zn-ui-state`): **citeproc-rs** (default; a Rust rewrite of citeproc-js, the `citeproc` git dependency in `gpui-rs/Cargo.toml`, also built for `wasm32`), optional **citeproc-js** (Zotero's own engine) executed out-of-process by the standalone ahead-of-time compiled **Static Hermes** sidecar (`zinc-citeproc-worker`, NDJSON v1 over stdin/stdout, downloaded & SHA-256 verified on demand — zero V8 or Brimstone JS engine embedded in Zinc), and pure-Rust **Hayagriva** (`zn-cite`, "Quick preview"). On `wasm32` citeproc-js runs on the page's JavaScript engine through wasm-bindgen (`web_citeproc.rs`, loaded from `citeproc-web.js`). Hayagriva also takes over per call when citeproc-js is missing or fails. See [Citation engines](#citation-engines) |
| `zn-wasm-runtime` | Embedded **Wasmtime 51** component-model host for sandboxed `zinc:plugin@0.1.0` plugins (install, AOT compilation cache, capability grants, uninstall) plus sandboxed **Lumen** WebAssembly guest (`zn-translator-guest`) for optional Zotero web translators |
| `zn-ui-tests` | Headless GPUI end-to-end and integration tests |
| `zn-bench` | Automated Rust benchmark harness measuring DB/FTS5 search, citations, PDF rendering, Reading View reflow, startup, and RAM; its `zinc-cite-bench` binary compares the citation engines and `zinc-cite-api` serves the document API for the real-Word tests (see [Building](building.md#running-benchmarks-zn-bench)) |

### Optional AI Chat crates (`zn-chat-*`)

Desktop AI Chat is split across four crates under `gpui-rs/crates/` and wired together by `chat_controller.rs` in `zn-gpui-app`. When AI Chat is disabled, no discovery runs, no subprocess spawns and no broker socket binds.

| Crate | Role |
| --- | --- |
| `zn-chat-discovery` | Finds installed ACP-capable assistants (`PATH`, custom command and Zinc's `ai-chat-addons` folder) without starting them. Its `addon` module is the only part that accesses npm, and only after explicit confirmation, checking SHA-512 checksums before unpacking. Its `own_servers` module starts an assistant without the Zinc MCP servers its user added to it |
| `zn-chat-acp` | Standalone Agent Client Protocol client and subprocess runner on `agent-client-protocol`. Launches the user's unmodified executable directly (no shell, no stored tokens) and streams session events back to the controller |
| `zn-chat-broker` | Source-scoped MCP session broker between the agent process and Zinc's library. Serves only granted read tools and approval-gated proposal tools (`propose_*`), with typed projections (no file paths or tokens) and one-shot digest-checked commits |
| `zn-chat-ui` | WASM-safe declarative sidebar widget (`ChatSidebarView`) built from Ely GPUI Components. Sanitises untrusted Markdown, strips HTML and image loads, allows only broker-trusted `cite:` links and emits typed events to the controller |

## Citation engines

`zn-cite-runtime` formats citations and reference lists with one of three engines. Settings > Cite picks the engine and the choice is saved with the other preferences. citeproc-rs is the default.

- **citeproc-rs** comes from the `citeproc` and `citeproc-locales` crates, a git dependency on a fork (`ABorakati/citeproc-rs`, branch `main`) in `gpui-rs/Cargo.toml`. `zn-cite-runtime` uses it two ways. One-shot formatting goes through `CiteRuntime::format_items_citeproc_rs_for`. Documents keep one persistent session per document (`citeproc::ZincDocSession`, `cite_session.rs`), the same session model as citeproc-js. If a citeproc-rs session fails, the runtime falls back to a session that re-formats the whole document.
- **citeproc-js** is the engine Zotero uses. On desktop it runs in an optional standalone ahead-of-time compiled **Lean Static Hermes** sidecar (`ABorakati/zinc-citeproc-worker`, `shermes_worker.rs`, NDJSON v1 over `stdin`/`stdout` with Rust ICU4X 2.2.0 collation, watchdog kill on timeout, and 320 MiB session heap eviction), eliminating both embedded V8 (40.7 MB) and Brimstone (8.2 MB) from Zinc itself while running **4.4–9.6× faster** than Brimstone at **3.9× lower peak RSS** (`4.32 ms` cold spawn+ping; `913 ms` vs `6,898 ms` first APA; `24.9 ms` vs `110.4 ms` warm APA3; `477 ms` vs `4,569 ms` 50-item bibliography; `1.99 ms` incremental cluster update; `265 MiB` vs `1,040 MB` peak RSS; `2.7–2.8 MB` on-demand archive). Documents round-trip with Zotero without citations changing.
- **Hayagriva** (`zn-cite`) reads the same style files but is a separate implementation, so details can differ from Zotero. It does not return per-entry bibliography data, so the Word sidebar would show the bibliography as one block.

Everything that formats a document follows the engine chosen in Settings: the Word add-ins (COM and Office.js, through `POST /api/cite/document*` in `zn-services`) and the browser connector. Both local servers (ports 23120 and 23119) share the one `CiteRuntime` the app hands over (test `both_servers_share_the_apps_citation_engine` in `zn-services`). If Hayagriva is chosen, documents use citeproc-rs instead (`CiteRuntime::set_document_engine`). A request that names an engine (`engine`: `citeproc-rs`, `citeproc-js` or `hayagriva`) overrides that. The sidebar's `citeEngine` setting and the tests use this.

MCP `add_items` works in three steps, so that a slow website never holds up a save from the browser or Word: look everything up without a database connection (`zn-services/src/mcp_add.rs`: 8 at a time, with limits per site and 50 seconds in all), write all papers in one transaction (`save_add_items` in `zn-mcp`), then download PDFs outside the lock (4 at a time, 45 seconds in all). Web pages go through `AppPageResolver` in `zn-ui-state`, the same code as the app's add by link. `/api/add/identifier` and `/api/add/url` do not work this way yet: they hold the writer during the lookup.

The MCP formatting tools (`zinc-gpui --mcp-stdio`) read the Settings engine on each call. `format_bibliography` with `format: "rtf"` always uses citeproc-rs, and `format_document` uses citeproc-rs when Hayagriva is chosen (`gpui-rs/crates/zn-gpui-app/src/mcp_cite.rs`).

Items reach every engine through `zotero_item_to_csl_json` (`csl_convert.rs`). Like Zotero with "Include URLs of paper articles in references" off, it drops `URL` and `accessed` from a journal, magazine or newspaper article that has page numbers, so styles do not print "[Internet] ... Available from". Turning on "Include URLs of paper articles in references" (Settings > Cite) keeps both fields.

Parity: `gpui-rs/crates/zn-cite-runtime/tests/citeproc_parity.rs` formats the same documents with citeproc-js and citeproc-rs and lists the known differences. The real-Word comparison with Zotero's formatter is described in [Testing](testing.md#word-with-real-word).

## Shared core crates (`core/native/`)

Rather than routing UI reads over loopback HTTP or crossing an FFI/IPC boundary, `gpui-rs` links the `core/native/` Rust crates directly into the binary:

- **Storage and search**: `zn-base` (shared types and `SqlBackend` trait), `zn-db` (`rusqlite` with bundled modern SQLite in WAL mode, items, collections, tags, notes, annotations, storage paths), and `zn-search` (FTS5 full-text index and query engine).
- **Domain logic**: `zn-ops` (duplicate detection/merging, batch operations), `zn-notes`, `zn-io` (native RIS, BibTeX, CSL JSON, EndNote XML, PubMed, RDF, MODS importers/exporters), `zn-bbt` (Better BibTeX key formulas, pin management, auto-export), and `zn-cite` (`hayagriva` integration and CSL helpers).
- **PDF and annotations**: `zn-pdf` and `zn-pdf-annot` (built on `hayro-syntax` / `hayro-interpret` 0.8 for geometry, text extraction, and Zotero-compatible annotation persistence).
- **External protocols and plugins**: `zn-sync` (zotero.org Web API v3 and local `zotero.sqlite` sync), `zn-connector` & `zn-zport` (Zotero Connector protocol and BBT JSON-RPC/CAYW endpoints), `zn-mcp` (MCP tool definitions and handlers), `zn-plugin-sup` (plugin manifest validation, permissions, and supervisor state), and `zn-connector-host` (standalone pure-Rust native-messaging host binary for Chrome/Edge).

Settings, state files and the default library live in per-OS directories: `%APPDATA%` on Windows, `~/Library/Application Support` on macOS, and `$XDG_CONFIG_HOME` / `$XDG_DATA_HOME` on Linux. An explicit `APPDATA` environment variable overrides the location on every OS (used by tests and isolated benchmarks).

## Ports

| Port | Owner | Purpose |
| --- | --- | --- |
| 23120 | `zn-services::connector_server` | Core HTTP API under `/api`, Zotero 10 Local Web API v3 (`/api/users/*`, `/api/groups*`), MCP endpoint `/mcp`, UI reveal routes (`/api/ui/reveal`, `/api/ui/selection`), and daemon handoff routes (`/api/internal/{role,handoff}`). If occupied, Zinc binds a free loopback port. |
| 23119 | `zn-services::connector_server` | Zotero-compatible HTTP port for the official Zotero Connector extension, Better BibTeX HTTP/JSON-RPC endpoints, and Zotero 10's Local Web API v3 (writes need a key that the user grants). Falls back to an ephemeral port if Zotero holds 23119 and retries every 250 ms. |
| 23116 | `zn-services::word_processor_server` | Zotero-compatible binary-framed TCP port for the official LibreOffice Zotero plugin and WordCraft. Falls back to an ephemeral port if Zotero holds 23116 and retries every 500 ms. |
| 23125 | `word/addin/McpServer.cs` | The Word add-in's own MCP server (bearer-token authenticated, loopback only, rejects requests with an `Origin` header). Follows the "Other AI apps" switch: `AiApps.cs` reads the same `ai.json` as the core on each request. |

Details of the routes and protocols are in [HTTP API](http-api.md) and [Zotero port compatibility & background daemon](zotero-port-compat.md).

## PDF rendering and Reading View

The PDF reader (`zn-ui-reader`) uses pure-Rust **`hayro` 0.10** for both page rasterization and text/layout extraction — no external PDFium shared library and no JavaScript document worker.

- Opening a 3-page PDF and extracting words takes ~4.0 ms; rasterizing a page at 2× HiDPI (`1224×1584`) takes ~15.9 ms on background worker threads so the GPUI UI thread stays responsive.
- Document intelligence (bibliography references, inline citations, figures and tables) runs in ~1.1 ms, full-document search in ~0.07 ms, and continuous Reading View structured reflow in ~0.46 ms.
- Because `hayro` is pure Rust, the exact same PDF rendering and Reading View pipeline runs natively on Windows, Linux, macOS and inside the browser WebAssembly bundle (`zn-gpui-web`).

## Sandboxed WebAssembly plugins

`zn-wasm-runtime` embeds **Wasmtime 51** (with Cranelift and the WebAssembly Component Model) directly inside `zinc-gpui` — no separate sidecar process is needed.

- Plugins target the `zinc:plugin@0.1.0` WIT world and can be installed directly from `.znplugin`, `.zplugin`, or `.zip` archives, a `manifest.json` file, or an unpacked folder via Settings > Plugins or the Plugin Manager modal.
- Compiled components are cached locally for fast startup, capability grants are enforced on every host call, and two-step **Uninstall** cleanly stops the component and removes its installed files, preferences, grants, and data directory without touching the library.

## Web views (`zn-ui-webview`)

GPUI renders the main application natively on the GPU. Only HTML snapshots, EPUBs, and institutional library sign-in need a web engine. `zn-ui-webview` uses `wry` (WebView2 on Windows, WebKitGTK on Linux, `WKWebView` on macOS) and creates web views lazily on first use, destroying them when closed so idle library browsing pays zero browser memory overhead.

## Browser WebAssembly edition (`zn-gpui-web`)

`gpui-rs/crates/zn-gpui-web` compiles `zn-gpui-app` and its UI crates to `wasm32-unknown-unknown` using `gpui_web` + `gpui_wgpu` (WebGPU / WebGL2 rendering in a canvas) paired with `@sqlite.org/sqlite-wasm` for SQLite storage. The release bundle (`30.7 MB` raw / `10.4 MB` gzip) embeds all 6 variable fonts, 233 Lucide icons, `hayro`, `hayagriva`, and the full desktop interface. All three citation engines are available. citeproc-rs and Hayagriva are compiled into the wasm module. citeproc-js runs on the page's own JavaScript engine: the web build ships `citeproc-web.js` (built by `build-wasm-app.*` from `citeproc_commonjs.js` plus the same glue file the desktop JS workers use, `zn-cite-runtime/js/citeproc_helpers.js`), `zn-cite-runtime` calls it through `wasm-bindgen`, and falls back to `hayagriva` per call if it is absent or throws.

- As a standalone web page, it runs a read-only demo library.
- Packaged as the Zinc Connector extension's library page (`-Target extension`), `extension-bridge.js` bridges the page to either the connector's native messaging host or the browser library: an offscreen document (`extension/offscreen.js`) that owns a module worker (`extension/db-worker.js`) running SQLite on OPFS with `zn-core-wasm`. The frames and what the worker serves are in `gpui-rs/crates/zn-gpui-web/extension/CONTRACT.md`.

## External Windows components

### Word add-in (`word/`)

| Part | Technology | Role |
| --- | --- | --- |
| `word/addin/` | C#, .NET Framework 4.8, COM add-in (per-user HKCU, no admin rights) | Hosts the sidebar in a Custom Task Pane, reads the library read-only through `winsqlite3.dll`, and runs the Word MCP server on port 23125 |
| `word/sidebar/` | TypeScript, bundled by `build.ts` | Sidebar UI, citation hover popup, and hidden WebView2 agent host for MCP tools |
| `word/harness/` | C# | End-to-end test harness |

The sidebar does not format citations itself. It sends each document to Zinc's document API (`POST /api/cite/document*`) and writes back what Zinc returns, so Zinc must be running, and the engine is the one chosen in Settings (see [Citation engines](#citation-engines) and the [design note](../design/word-formatting-through-zinc.md)). The Office.js add-in in `word/officejs/` hosts the same sidebar.

### Browser connector host (`core/native/crates/zn-connector-host`)

`zinc-host.exe` is a pure-Rust native-messaging host launched by Chrome or Edge for the Zinc Connector extension. It embeds `zn-connector` and `zn-db` directly against the library SQLite file so saving pages, PDFs and references works with Zinc closed. `connector-host/install.ps1` and `uninstall.ps1` register and remove its HKCU native-messaging manifest.

The host does no citation formatting: its `/api/cite/*` and `/api/translate/*` routes answer 501 ("this route requires the desktop app").

### Open in Zinc: showing an item from outside the app

When the Word add-in or connector popup triggers **Open in Zinc**:

1. The caller launches `zinc-gpui.exe` if the app is not running (`GET /api/internal/role` answers `daemon` when only the windowless engine is), waits for port 23120, and sends `POST /api/ui/reveal` with `{key, open: true}`.
2. `zn-services` records the reveal request with a monotonic sequence number and resolves the best readable attachment (PDF, EPUB, or HTML snapshot).
3. `zn-ui-state` drains service events, selects the item (switching to My Library if filtered out), scrolls the list to it, and opens the attachment tab when `open` is true.

## Legacy Bun/SolidJS frontend (`gpui-ui/`)

Before the pure-Rust `gpui-rs/` rewrite, Zinc ran as a TypeScript/SolidJS app on Bun (`gpui-ui/`) using GPUIX (`@gpuix/native`), a Rust/PDFium cdylib (`gpui-ui/native/pdf`), and a separate `zhw` Wasmtime sidecar (`plugin-host-wasmtime`). Those directories remain in the repository for reference and legacy tests, while `gpui-rs/` and `core/native/` are the primary architecture for all current builds.
