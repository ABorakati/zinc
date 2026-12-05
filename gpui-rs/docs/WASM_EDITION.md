# Zinc WASM / Browser Edition — Unified Rust Architecture & Compilation Audit

> **Goal:** Compile both **Zinc Desktop** and **Zinc Browser Edition** (Chrome MV3 Extension library tab + Website `/app-demo/`) directly from **one shared Rust codebase** (`core/native` + `gpui-rs`), using Zed's `gpui_web` + `gpui_wgpu`, `zn-core-wasm`, OPFS `opfs-sahpool` / native-host bridge, pure-Rust `hayro` PDF rendering, and pure-Rust `hayagriva` CSL — retiring the separate SolidJS/GPUIX (`gpui-ui`) frontend, `pdfium.wasm`, and Node/JS shims.

---

## 1. Executive Summary (Measured Facts)

Offline `wasm32-unknown-unknown` verification (automated by [`gpui-rs/scripts/check-wasm.ps1`](../scripts/check-wasm.ps1)) confirms:

| Layer | Verified Status (`wasm32-unknown-unknown`, `--offline`) | Notes |
| --- | --- | --- |
| **`core/native` workspace** | **17 / 20 crates PASS** | Every pure-Rust domain crate compiles cleanly today, including `zn-core`, `zn-core-wasm`, `zn-cite` (`hayagriva 0.9.1`), `zn-pdf` (`hayro-interpret 0.8` + `hayro-syntax 0.8`), `zn-pdf-annot`, `zn-notes`, `zn-db`, `zn-sync`, `zn-search`, `zn-ops`, `zn-bbt`, `zn-io`, `zn-zport`, `zn-connector`, `zn-mcp`, `zn-plugin-sup`, `zn-base`. |
| **Full PDF rasterizer (`hayro 0.8.0`)** | **PASS** | `cargo check --offline --manifest-path gpui-rs/Cargo.toml -p hayro --target wasm32-unknown-unknown` exits `0` (`vello_cpu 0.3.0`, `skrifa`, `hayro-jbig2`, `hayro-jpeg2000`, `hayro-ccitt`, `image`). Eliminates `@embedpdf/pdfium` (`pdfium.wasm`, 4.6 MB raw / 2.1 MB gzip). |
| **`zn-core-wasm` tests & exports** | **PASS** | `cargo test --offline -p zn-core-wasm` passes all unit tests; exports `JsSqlBackend`, schema, IO importers/exporters, BBT, references/identifiers/venue/dates, `hayro` PDF & HTML extraction, `zn-pdf-annot`, `zn-notes` HTML↔GFM Markdown, `zn-cite` Hayagriva CSL, migrations, FTS5 search, and coarse `/api/*` dispatch. |
| **`gpui-rs` workspace (`gpui-unofficial 1.30.2` + `gpui_web` + `gpui_wgpu`)** | **PASS (`zn-ui-theme` + `zn-gpui-web`)** | Migrated all 15 `gpui-rs` crates from desktop-only `gpui 0.2.2` to `gpui-unofficial 1.30.2` + `gpui_platform` + single-threaded `gpui_web` (`default-features = false`, zero `wasm_thread`/`SharedArrayBuffer`/COOP+COEP required, builds on stable Rust). `zn-gpui-web` compiles cleanly to `wasm32-unknown-unknown` and renders the Quiet Paper 3-pane UI + live `zn-cite` Hayagriva CSL + `zn-notes` + pure-Rust `hayro 0.8` PDF Reader directly on `<canvas>` via WebGPU/WebGL2 (`gpui-rs/scripts/build-wasm-app.ps1`). Remaining desktop UI crates (`zn-ui-chrome`, `zn-ui-list`, `zn-ui-itempane`, `zn-ui-reader`, `zn-ui-settings`, `zn-gpui-app`) will plug directly into `zn-gpui-web` once the 4 native `AppState`/`FsBackend` seams below are abstracted. |

---

## 2. Concrete `core/native` Crate-by-Crate `wasm32-unknown-unknown` Matrix

Verified offline via:
```powershell
cargo check --offline --manifest-path core/native/Cargo.toml -p <crate> --target wasm32-unknown-unknown --target-dir core/native/target
```

| # | Crate | `wasm32` Status | Key Dependencies / Role | Notes |
| --- | --- | :---: | --- | --- |
| 1 | `zn-base` | **PASS** | `serde`, `serde_json`, `thiserror` | Defines portable `SqlBackend`, `FsBackend`, `HttpBackend`, `Clock` traits (`core/native/crates/zn-base/src/traits.rs`). |
| 2 | `zn-io` | **PASS** | `zn-base`, `unicode-normalization` | EndNote XML, MODS, PubMed/NBIB, RIS, Zotero RDF, BibTeX, CSL-JSON, format detection, LaTeX export. |
| 3 | `zn-bbt` | **PASS** | `zn-base`, `zn-io` | Better BibTeX citekey formula parser/evaluator and BibTeX/BibLaTeX/CSL export. |
| 4 | `zn-cite` | **PASS** | `zn-base`, `hayagriva 0.9.1` | Pure-Rust CSL 1.0.2 citation, document-cluster, and bibliography engine (text/HTML/RTF). |
| 5 | `zn-pdf` | **PASS** | `zn-base`, `hayro-interpret 0.8`, `hayro-syntax 0.8`, `kurbo 0.13` | Pure-Rust PDF text extraction (`pdf-hayro` default feature). |
| 6 | `zn-db` | **PASS** | `zn-base`; `rusqlite 0.37` gated via `#[cfg(not(target_arch = "wasm32"))]` | Full SQLite schema, migrations, items/collections/tags/attachments over `&dyn SqlBackend`. |
| 7 | `zn-search` | **PASS** | `zn-base`, `zn-db`, `zn-pdf` | FTS5 indexing & search, quick search, saved searches, HTML & PDF text extraction. |
| 8 | `zn-ops` | **PASS** | `zn-base`, `zn-db` | Change log, duplicate detection & merging, trash/maintenance. |
| 9 | `zn-sync` | **PASS** | `zn-base`, `zn-db`, `zn-search`, `flate2`, `crc32fast`; `rusqlite` gated | Zotero Web API v3 sync engine, local sync, Zotero SQLite reader/writer, importers. |
| 10 | `zn-zport` | **PASS** | `zn-base`, `zn-bbt`, `zn-db` | Zotero local HTTP/RPC & BBT JSON-RPC protocol handlers. |
| 11 | `zn-connector` | **PASS** | `zn-base`, `zn-io`, `zn-db`, `zn-search`, `zn-ops` | Browser connector save handlers, add-by-identifier, reference parser, fulltext HTML scraper. |
| 12 | `zn-mcp` | **PASS** | `zn-base`, `zn-db`, `zn-search` | MCP tool definitions, integrations helpers, update manifest logic. |
| 13 | `zn-pdf-annot` | **PASS** | `zn-base`, `flate2` (`#![forbid(unsafe_code)]`) | Pure-Rust PDF annotation reader & incremental-update writer (highlight, underline, strike, note, square, freetext, ink). |
| 14 | `zn-plugin-sup` | **PASS** | `zn-base` | Plugin permission risk evaluator & NDJSON JSON-RPC framer. |
| 15 | `zn-notes` | **PASS** | `zn-base` (`#![forbid(unsafe_code)]`) | Pure-Rust Note HTML ↔ GFM Markdown converter, XSS sanitizer, single-pass plain-text/title extractor (replaces `turndown`, `marked`, `linkedom`). |
| 16 | `zn-core` | **PASS** | Re-exports all 15 crates above + coarse `http::route_core_api` | Single portable Rust facade shared by desktop N-API, desktop GPUI, and browser WASM. |
| 17 | `zn-core-wasm` | **PASS** | `zn-core`, `wasm-bindgen 0.2`, `serde_json` | `cdylib` + `rlib` WASM bridge with `JsSqlBackend` (`globalThis.js_sql_*`) and coarse JSON/byte exports. |
| 18 | `zn-onnx` | **FAIL (native-only)** | `ort 2.0.0-rc.15` (`ort-sys`) | Error: `ort-sys@2.0.0-rc.15: no prebuilt binaries available for target wasm32-unknown-unknown`. Desktop ML layout acceleration only (browser uses geometric text-layer fallback or optional WebGPU ONNX in JS). |
| 19 | `zn-core-napi` | **FAIL (native-only)** | `napi 3.12`, `zn-onnx` | Node/Bun native `.node` addon; not used in browsers. |
| 20 | `zn-connector-host` | **FAIL (native-only)** | `zn-core` (`RusqliteBackend`, `NativeFs`) | Standalone OS native-messaging executable (`zotero-next-host.exe`) talking Chrome stdio. |

---

## 3. Complete `gpui-rs` Crate-by-Crate Readiness Audit (14 Crates)

Every member of `gpui-rs/Cargo.toml` was audited at the module level to separate **pure-Rust / GPUI-only UI code** from **native-only blockers**.

| # | Crate | Pure-Rust / GPUI-Only Modules Today | Exact Native-Only Blockers (`file:symbol`) | Browser Strategy |
| --- | --- | --- | --- | --- |
| 1 | **`zn-ui-theme`** | `bidi.rs` (329L, 100% pure Rust), `tokens.rs` (609L, pure color/type tokens + GPUI `Hsla`/`Global`), `primitives.rs` (225L, GPUI-only), `text_input.rs` (773L, GPUI-only) | `gpui 0.2.2`; `subsecond` (already optional `hot-reload` feature in `lib.rs`); `assets.rs` (`std::fs::read` + `std::env::current_exe` for Lucide SVGs & TTF fonts); `platform.rs` (`Command::new("cmd"\|"open"\|"xdg-open"\|"explorer")`, `std::env`); `telemetry.rs` (`std::fs` log files, `std::process::id`, `std::thread::current`) | Disable `hot-reload` on `wasm32`; provide `#[cfg(target_arch = "wasm32")]` `ZincAssets` (bundled icon atlas + fetched/embedded variable TTFs), `platform.rs` (`window.open` / no-op file manager), and `console.*` `telemetry.rs`. |
| 2 | **`zn-ui-list`** | **All 8 modules (100% clean of OS/fs/net/thread!)**: `cards.rs`, `drag.rs`, `fulltext.rs`, `groups.rs`, `lib.rs`, `menus.rs` (pure Rust, no GPUI), `table.rs`, `toolbar.rs` | `gpui 0.2.2` + `zn-ui-state` only | Compiles unchanged once `gpui_web` + `zn-ui-state` compile on `wasm32`. |
| 3 | **`zn-ui-chrome`** | `lib.rs`, `sidebar.rs` (2173L), `top_bar.rs` (1099L) | `gpui 0.2.2`; `overlays.rs` has 3 desktop helper blocks: log-dir creation (`L3666`), local directory picker (`L5695–L5759` `std::env` + `std::fs::read_dir`), OS launcher (`L5787–L5803` `Command::new`) | Route `overlays.rs` file picker to browser `<input type="file">` / `showDirectoryPicker` and URL/file reveal through `zn_ui_theme::platform`. |
| 4 | **`zn-ui-itempane`** | `header.rs`, `lib.rs`, `plugin_view.rs`, `rich_note.rs` (2805L Zotero v9 Rich Note AST + renderer!), `views.rs` | `gpui 0.2.2`; `sections.rs:1668` (`std::fs::metadata` for attachment byte size); `util.rs:902–978` (duplicate `Command::new` URL/file launchers) | Read attachment size from DB/OPFS metadata; consolidate `util.rs` launchers onto `zn_ui_theme::platform`. |
| 5 | **`zn-ui-reader`** | `lib.rs`, `annotation_popup.rs` (590L), `citations_overlay.rs` (2855L, pure citation/popover math + GPUI), `reading_view.rs` (4146L, pure scholarly reflow + GPUI), `right_panel.rs` (1773L), `sidebar.rs` (1422L); `pdf_engine.rs` rasterizer (`hayro 0.8` already verified `wasm32`-clean!) | `gpui 0.2.2`; `pdf_engine.rs:222,2221–2247` (`std::fs::read`/`write` PDF bytes); `ink_and_area.rs:399,528–590` (atomic `std::fs` PDF annotation save); `reader_view.rs:2089–2464` (`Command::new`); `references_engine.rs:8–9` (`ureq` for OpenAlex citing works); `session_and_ops.rs:73–167` (`std::fs` reading-position sidecar); `zn-services` dep | Load/save PDF bytes via `FsBackend` / async blob fetch (OPFS `files.sqlite` or native-host `GET /api/attachments/<key>/file`); run `hayro` rasterization in a dedicated Web Worker; swap `ureq` in `references_engine.rs` for `HttpBackend`; persist reader session in `chrome.storage.local`/OPFS. |
| 6 | **`zn-ui-settings`** | `lib.rs`, `controls.rs` (626L), `sections.rs` (1006L, pure Rust, no GPUI) | `gpui 0.2.2`; `view.rs:1179` (`fs::File::open`), `view.rs:5019–5045` (`Command::new`), plus direct deps on `zn-cite-runtime` and `zn-services` | Route external URLs through `zn_ui_theme::platform`; gate desktop-only sections (Word/LibreOffice integration, local HTTP port, native updater) behind `#[cfg(not(target_arch = "wasm32"))]`. |
| 7 | **`zn-ui-webview`** | `lib.rs` (715L toolbar, tab state, URL classification, GPUI chrome) | `wry 0.53` + `raw-window-handle 0.6` + `std::fs::create_dir_all` isolated cleanly inside `host.rs` (378L) | Gate `host.rs` `wry` backend behind `#[cfg(not(target_arch = "wasm32"))]`; on `wasm32`, mount an HTML `<iframe>` overlay (matching `LogicalBounds`) or open EPUB/snapshot in the extension's `library/reader/index.html` tab (reusing `gpui-ui/web/reader-tab/zn-bridge.ts`). |
| 8 | **`zn-ui-state`** | `lib.rs`, `demo.rs` (213L pure Rust), `types.rs` (612L, GPUI `Pixels`/`Point` + serde structs), pure sort/group/style logic in `collection_style.rs` (1249L) | `backend.rs` (4630L) directly holds `RusqliteBackend`, `Arc<CiteRuntime>`, `TranslatorCatalog`, `PluginHostRuntime`, `ServicesManager`, spawns `std::thread` + `mpsc::Receiver` for fast boot hydration, reads/writes prefs & read-state via `std::fs`; `collection_style.rs` persists JSON via `std::fs` | **Primary architectural seam (Seam 1 + Seam 2):** abstract `AppState` over `Box<dyn SqlBackend>` (or async `DataClient` for worker RPC), inject `FsBackend`/KV store for prefs & collection styles, replace `std::thread` hydration with `cx.background_executor()`, and gate native-only runtimes (`wasmtime`, `tiny_http`). |
| 9 | **`zn-gpui-app`** | `app.rs` (2031L — **zero `std::fs`/`std::net`/`std::thread`**, only 1 Windows OLE drag call at `L140`), core dock/undo/preset state machine in `layout_editor.rs` (1360L) | `gpui 0.2.2`; `main.rs` (`std::env::args`, `subsecond`, `win_native`); `win_native.rs` (890L Windows HWND/DWM/OLE, already `#[cfg(target_os = "windows")]`-scoped); `layout_editor.rs:253–270` (`std::fs` persistence) | Extract `ZincApp` + `layout_editor` into a library target shared by `zinc-gpui` (desktop binary) and `zn-gpui-web` (`cdylib` `#[wasm_bindgen(start)]` mounting `ZincApp` into `gpui_web`). |
| 10 | **`zn-cite-runtime`** | `csl_convert.rs` (827L, 100% pure Zotero→CSL-JSON converter), `generate_bbt_citekey`, `format_items_hayagriva` / `format_document_hayagriva`, style search/catalog filtering in `styles.rs` | `rquickjs 0.15` + `std::thread` (`quickjs_worker.rs`); `ureq` + `std::fs` (`styles.rs` remote Zotero CSL repo fetch & disk scan); `std::time::Instant` in `lib.rs:224` | On `wasm32`, compile with `default-features = false` (omitting `rquickjs` & `ureq`): use pure-Rust **`zn-cite` (Hayagriva 0.9.1)** directly in-process (zero JS runtime needed!), bundle core CSL styles via `include_str!`, and fetch extra styles via `HttpBackend`. (Optional future path: call browser's native JS `citeproc-js` via a Web Worker without QuickJS C bindings.) |
| 11 | **`zn-services`** | `duplicates_service.rs` (103L, pure `&dyn SqlBackend`), pure manifest/version/SHA-256 verification logic in `updater.rs`, pure sync/fulltext algorithms delegated to `zn-sync` & `zn-connector` | `rusqlite 0.37`, `tiny_http 0.12` (`connector_server.rs`, `oauth_and_mendeley.rs`), `ureq 3.5` (`http_client.rs`, `fulltext_finder.rs`, `sync_service.rs`, `updater.rs`), `std::thread` (`db_watcher.rs`, `lib.rs`), `std::process::Command` (`integrations.rs`) | Gate desktop daemon services (`connector_server`, `db_watcher`, `integrations`, `updater` binary download) behind `#[cfg(not(target_arch = "wasm32"))]`. Keep `duplicates_service`, `fulltext_finder` (over `HttpBackend`), and `sync_service` (over `SqlBackend` + `HttpBackend` + extension `declarativeNetRequest` key-stripping rule) portable for Browser Edition. |
| 12 | **`zn-wasm-runtime`** | `plugin_ui.rs` (610L UI tree/action types, minus `SystemTime` timestamps), `translators.rs` header parser (`parse_translator_header`, regex URL matching), `io_bridge.rs` pure `zn-io` import/export helpers | `wasmtime 50.0.3` (`sandbox.rs`, `plugins.rs`), `rquickjs 0.15` (`translator_js.rs`), `ureq 3.5` (`io_bridge.rs`, `translator_js.rs`), `std::fs` & `std::thread` | Desktop-only Wasmtime/QuickJS sandbox. In Browser Edition, extension saves already run Zotero translators in the browser's native JS engine (MV3 content script / connector), and Zinc WASM plugins can run directly in browser WebAssembly + Web Workers using the same `PluginUiTree` types from `plugin_ui.rs`. |
| 13 | **`zn-ui-tests`** | Pure UI harness logic once `gpui::TestAppContext` is available | `rusqlite`, `std::fs`, `std::thread`, desktop `gpui` test platform | Native CI test harness (`cargo test --workspace`); browser E2E uses headless Chrome CDP against the compiled `gpui_web` bundle. |
| 14 | **`zn-bench`** | — | Native benchmark CLI (`rusqlite`, `std::fs`, `std::process`, `std::thread`) | Native-only benchmark binary; excluded from `wasm32` builds. |

---

## 4. Rendering Host Comparison: `gpui_web` + `gpui_wgpu` vs `embedded_gpui` vs Legacy GPUIX/SolidJS

| Dimension | Legacy `gpui-ui` (SolidJS + `@gpuix/native` / `gpuix-web`) | `embedded_gpui` (Embedded / Host-Driven GPUI Bridge) | **Zed `gpui_web` + `gpui_wgpu` (Recommended)** |
| --- | --- | --- | --- |
| **Codebases maintained** | **2 separate UIs** (SolidJS/TSX in `gpui-ui` + Rust GPUI in `gpui-rs`) | 1.5 (Rust GPUI views + custom JS/DOM embedding host & state bridge) | **1 single Rust codebase** (`gpui-rs` + `core/native`) |
| **Rendering pipeline** | SolidJS reconciler → JS/WASM command buffer → `gpuix-web_bg.wasm` (20.1 MB raw / 6.7 MB gzip) → WebGPU | External host owns event loop/canvas surface, marshals input/layout frames into an embedded GPUI instance | Native Rust `ZincApp` compiled directly to `wasm32-unknown-unknown` → `gpui_web` DOM/canvas events → `gpui_wgpu` WebGPU (with WebGL2 fallback) |
| **Custom font loading** | **Broken** in `@gpuix/native@0.11.0` WASM (`registerFont` unimplemented; see `docs/design/gpuix-web-fonts-request.md`) | Requires custom host font plumbing into GPUI's `TextSystem` | **First-class:** `cx.text_system().add_fonts(...)` loads Zinc's variable TTFs (`Inter`, `Source Serif 4`, `Literata`, etc.) identically on desktop and web |
| **PDF rendering & text** | `@embedpdf/pdfium` (`pdfium.wasm`, 4.6 MB raw / 2.1 MB gzip) + optional 30 MB Zotero `document-worker` | Still needs either PDFium or a Rust worker bridge | **Pure-Rust `hayro 0.8`** (`vello_cpu`) already compiled & verified on `wasm32-unknown-unknown` — shares the exact `PdfDocumentData`, text-layer geometry, `citations_overlay`, and `reading_view` reflow code with desktop |
| **Citations & Notes** | JS `citeproc-js` + `turndown` + `marked` + `linkedom` + Node shims (`web/shims/*`) | Depends on whether `zn-core` runs in-process or via JS bridge | **Pure-Rust `zn-cite` (`hayagriva 0.9.1`)** + **`zn-notes`** + **`zn-pdf-annot`** compiled directly into the same WASM workspace |
| **MV3 CSP compliance** | `gpuix-web` glue imports `js_sys::eval` & `__wbindgen_link` blob-worker helper (fragile under MV3 `script-src 'self' 'wasm-unsafe-eval'`) | Custom glue can avoid `eval`, but adds maintenance burden | Standard `wasm-bindgen` + explicit module workers (`'self'`), zero `eval`, zero `blob:` workers |
| **Maintenance effort** | High (double-implementing every feature in TS and Rust) | Medium-high (maintaining a custom GPUI embedding shim across Zed updates) | **Lowest long-term cost:** every UI feature built in `gpui-rs` ships to Desktop AND Browser automatically |

**Migration status (`gpui 0.2.2` → `gpui-unofficial 1.30.2` + `gpui_web` + `gpui_wgpu`):** Completed! The entire `gpui-rs` workspace now runs on `gpui-unofficial 1.30.2` (with `gpui_platform` on desktop and single-threaded `gpui_web` + `gpui_wgpu` on `wasm32-unknown-unknown`). Build the browser bundle offline with `pwsh -NoProfile -File gpui-rs/scripts/build-wasm-app.ps1 -Offline` (output in `gpui-rs/dist/web/`).

---

## 5. How `gpui_web` and `zn-core-wasm` Fit Together

Browser Edition preserves the proven **"one owner for SQLite in OPFS + one library per computer"** architecture from [`docs/design/browser-edition.md`](../../docs/design/browser-edition.md) and [`crates/zn-gpui-web/extension/CONTRACT.md`](../crates/zn-gpui-web/extension/CONTRACT.md) (the wire protocol, moved here from `gpui-ui/web/browser-db/`), while replacing the SolidJS/GPUIX UI and TypeScript core with Rust WASM:

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│  Chrome MV3 Extension Tab (`library.html`) or Website Demo (`/app-demo/`)   │
│                                                                              │
│  ┌────────────────────────────────────────────────────────────────────────┐  │
│  │  `zn-gpui-web.wasm`  (compiled directly from `zn-gpui-app` + 6 UI      │  │
│  │   crates via `gpui_web` + `gpui_wgpu` WebGPU/WebGL2 `<canvas>`)        │  │
│  │  • `zn-ui-chrome`, `zn-ui-list`, `zn-ui-itempane` (Rich Notes),        │  │
│  │    `zn-ui-reader` (Reading View + Citations Overlay), `zn-ui-settings` │  │
│  │  • `zn-cite` (Hayagriva CSL) & `zn-notes` & `zn-bbt` in-process        │  │
│  └───────────────┬───────────────────────────────┬────────────────────────┘  │
│                  │                               │                           │
│   Worker RPC     │                               │ Port frames (`CONTRACT.md`)
│   (ArrayBuffer   │                               │  • Browser-only mode:
│    transfer)     ▼                               │    `chrome.runtime.connect({name: "zinc-db"})`
│  ┌──────────────────────────────┐                │  • Desktop-installed mode:
│  │  PDF Render Worker (module)  │                │    `chrome.runtime.connectNative(...)`
│  │  `hayro 0.8` (`vello_cpu`)   │                ▼
│  │  + `zn-pdf-annot`            │   ┌─────────────────────────────────────┐  │
│  │  Renders pages off-main-     │   │  Offscreen Doc → DB Module Worker   │  │
│  │  thread → BGRA RenderImage   │   │  • `zn-core-wasm.wasm` (`zn-core`)  │  │
│  └──────────────────────────────┘   │  • `JsSqlBackend` → `@sqlite.org/   │  │
│                                     │    sqlite-wasm` (`opfs-sahpool`)    │  │
│                                     │  • `/zinc/library.sqlite`           │  │
│                                     │  • `/zinc/files.sqlite` (blobfs)    │  │
│                                     │  • zotero.org sync + DNR key rule   │  │
│                                     │  • pushes `{t:"changed",dataVersion}`│ │
│                                     └─────────────────────────────────────┘  │
└──────────────────────────────────────────────────────────────────────────────┘
```

### Role split between the two WASM modules
1. **`zn-core-wasm` (`core/native/crates/zn-core-wasm`)** — runs inside the **Offscreen DB Worker** (and in the read-only Website Demo worker). Owns SQLite (`JsSqlBackend` over `opfs-sahpool` or `:memory:`), migrations, FTS5 search, coarse `/api/*` dispatch, BibTeX/RIS/MODS/EndNote/RDF/CSL-JSON import/export, Better BibTeX citekeys, pure-Rust `hayro` PDF text extraction (`extract_pdf_text_json`), PDF annotation reading/writing (`read_pdf_annotations_json`, `write_pdf_annotations_json`), note HTML↔Markdown (`html_to_markdown`, `markdown_to_html`, `note_plain_text_and_title_json`), and Hayagriva CSL (`hayagriva_format_json`, `hayagriva_format_doc_json`, `hayagriva_preview_json`).
2. **`zn-gpui-web` (future entry crate over `gpui-rs`)** — runs on the **Extension Tab main thread** driving the WebGPU `<canvas>` via `gpui_web`. Never opens SQLite directly; talks to the Offscreen DB Worker (or native host) over the existing `zinc-db` frame protocol and delegates heavy PDF page rasterization (`hayro 0.8`) to a dedicated PDF module worker so scrolling stays at 0 long tasks.

---

## 6. The Exact 4 Trait / `cfg` Seams Needed in `gpui-rs`

To compile `zn-gpui-app` + all 6 UI crates cleanly to both Native Desktop and `wasm32-unknown-unknown` without duplicating UI code, introduce exactly **four** narrow seams:

### Seam 1: `SqlBackend` + `FsBackend` + KV Store in `zn-ui-state`
- **Current blocker:** `gpui-rs/crates/zn-ui-state/src/backend.rs` hardcodes `db: RusqliteBackend` (`L54`), reads/writes JSON prefs, `read-state.json`, and `collection-style.json` with `std::fs`, and spawns `std::thread::spawn` + `mpsc::Receiver` (`L91, L169–170`) for startup hydration.
- **Concrete change:**
  1. Replace `db: RusqliteBackend` with `db: Box<dyn zn_base::traits::SqlBackend + Send + Sync>` (or a `LibraryClient` trait that supports both direct native `RusqliteBackend` and async/worker-backed `zinc-db` port RPC on `wasm32`).
  2. Add a small `KvStore` / `FsBackend` injection (using `zn_base::traits::FsBackend`) for `prefs.json`, `collection-style.json`, `read-state.json`, `reader-session.json`, and `layout.json` — native reads/writes under `app_config_dir()`, browser persists to `chrome.storage.local` / OPFS `/zinc/files.sqlite`.
  3. Replace raw `std::thread::spawn` hydration with `cx.background_executor().spawn(...)` (which maps to OS threads on desktop and promises/workers on `gpui_web`).

### Seam 2: `HttpBackend` + `#[cfg(not(target_arch = "wasm32"))]` Runtime Split (`zn-cite-runtime`, `zn-services`, `zn-wasm-runtime`)
- **Current blocker:** Direct `ureq` calls in `zn-ui-reader/src/references_engine.rs`, `zn-cite-runtime/src/styles.rs`, `zn-services/{http_client,fulltext_finder,sync_service,updater}.rs`, `zn-wasm-runtime/{io_bridge,translator_js}.rs`; unconditional `rquickjs` in `zn-cite-runtime`; unconditional `tiny_http` / `wasmtime` in `zn-services` and `zn-wasm-runtime`.
- **Concrete change:**
  1. Route all outbound HTTP through `zn_base::traits::HttpBackend` (already defined in `core/native/crates/zn-base/src/traits.rs:228`): native uses `UreqHttpBackend`, browser uses `fetch` (in worker/tab with MV3 `host_permissions` + DNR header rule).
  2. Make `rquickjs` an optional Cargo feature (`quickjs-citeproc`, enabled on desktop) on `zn-cite-runtime`. On `wasm32`, `CiteRuntime` defaults to `CiteRuntimeEngine::Hayagriva` (`zn-cite`, already `wasm32`-clean) with bundled CSL styles.
  3. Gate desktop-only daemons (`tiny_http` connector/OAuth server, `db_watcher`, `integrations`, native `updater`, `wasmtime`) behind `#[cfg(not(target_arch = "wasm32"))]`. Keep `duplicates_service`, `sync_service`, `fulltext_finder`, and `PluginUiTree` cross-platform; replace `db_watcher` polling with the offscreen worker's `{t: "changed", dataVersion}` push notification.

### Seam 3: Platform Shell, Assets & WebView (`zn-ui-theme` + `zn-ui-webview` + `zn-gpui-app`)
- **Current blocker:** Scattered `std::process::Command::new("cmd"|"open"|"xdg-open"|"explorer")` calls in `zn-ui-theme/src/platform.rs`, `zn-ui-chrome/src/overlays.rs`, `zn-ui-itempane/src/util.rs`, `zn-ui-reader/src/reader_view.rs`, and `zn-ui-settings/src/view.rs`; `std::fs` icon/font loading in `zn-ui-theme/src/assets.rs`; `wry 0.53` + `raw-window-handle` in `zn-ui-webview/src/host.rs`; `win_native.rs` in `zn-gpui-app`.
- **Concrete change:**
  1. Consolidate all external URL / file-open / file-reveal / folder-picker calls behind `zn_ui_theme::platform` (`#[cfg(target_arch = "wasm32")]` uses `window.open` with `noopener`, browser file input / Blob download, and disables OS file-manager reveal).
  2. Add a `#[cfg(target_arch = "wasm32")]` `ZincAssets` implementation serving Lucide SVGs from an embedded/fetched icon bundle and registering variable TTF fonts via `cx.text_system().add_fonts(...)`.
  3. Gate `zn-ui-webview/src/host.rs`'s `wry::WebView` behind `#[cfg(not(target_arch = "wasm32"))]`; on `wasm32`, implement `WebViewHost` by opening EPUB/snapshot attachments in the extension's `library/reader/index.html` tab or positioning a sandboxed `<iframe>` over the GPUI canvas rect.
  4. Keep `zn-gpui-app/src/win_native.rs` (already `#[cfg(target_os = "windows")]` no-op stubs) and disable `hot-reload` (`subsecond`) on `wasm32`.

### Seam 4: `gpui_web` + `gpui_wgpu` Entry Point & Web Worker PDF Rasterization
- **Current blocker:** `gpui 0.2.2` lacks a web platform (`errno-0.3.15` build failure on `wasm32-unknown-unknown`); `zn-ui-reader/src/pdf_engine.rs` reads PDFs via `std::fs::read` and renders synchronously/on desktop threads.
- **Concrete change:**
  1. Upgrade workspace `gpui` dependency to Zed's `gpui` + `gpui_wgpu` + `gpui_web` (desktop targets keep native `gpui` platform; `wasm32` target activates `gpui_web` + `gpui_wgpu`).
  2. Split `zn-gpui-app` into `lib.rs` (`ZincApp`, `layout_editor`, keybindings) + desktop `main.rs` + thin `zn-gpui-web` (`crate-type = ["cdylib"]`) crate exposing `#[wasm_bindgen(start)]` to mount `ZincApp` onto the page `<canvas>`.
  3. Add a dedicated `zn-pdf-worker` WASM module (wrapping `hayro 0.8` + `zn-pdf-annot`) launched as a static MV3 module worker (`'self'`, never `blob:`). `zn-ui-reader` sends `(page_index, scale, appearance)` requests and receives transferred RGBA/BGRA buffers for `gpui::RenderImage`, matching the 0-long-task scrolling characteristics measured in `docs/design/web-connector-wasm.md` §8 while eliminating `pdfium.wasm`.

---

## 7. Phased Implementation Plan

| Phase | Scope | Concrete Deliverables | Verification Gate |
| --- | --- | --- | --- |
| **W0 (Complete)** | Audit & harden `core/native` WASM readiness + `hayro` verification | 17/20 `core/native` crates + `hayro 0.8` verified offline on `wasm32-unknown-unknown`; `zn-core-wasm` exports Hayagriva CSL (`zn-cite`), Notes HTML↔Markdown (`zn-notes`), and PDF annotations (`zn-pdf-annot`) alongside IO/BBT/PDF-extract/DB/FTS5; `gpui-rs/scripts/check-wasm.ps1` + `gpui-rs/docs/WASM_EDITION.md`. | `pwsh -NoProfile -File gpui-rs/scripts/check-wasm.ps1` exits `0` offline. |
| **W1 (1–2 weeks)** | Wire `zn-core-wasm` into the existing Browser DB worker | Load `zn_core_wasm.wasm` inside `gpui-ui/web/browser-db/db-worker.ts`; replace JS `turndown`/`marked`/`linkedom`, JS importers/exporters, and missing browser PDF full-text extraction (`extract_pdf_text_json` via `hayro`) + Hayagriva CSL. Zero UI changes needed first. | Existing `browser-library-check.ts`, `browser-sync-check.ts`, `browser-welcome-check.ts` pass + PDF full-text search works in browser library. |
| **W2 (2–3 weeks)** | Extract Seams 1–3 across `gpui-rs` | Deduplicate `Command::new` into `zn_ui_theme::platform`; abstract `AppState` over `SqlBackend` + `FsBackend`/`KvStore`; gate `rquickjs`, `ureq`, `tiny_http`, `wasmtime`, `wry` behind `#[cfg(not(target_arch = "wasm32"))]`. Desktop behavior stays 100% identical. | Desktop `cargo test --workspace` green; non-GPUI logic crates (`zn-cite-runtime`, `zn-services` core, `zn-ui-theme/bidi`) pass `cargo check --target wasm32-unknown-unknown`. |
| **W3 (2–3 weeks)** | Upgrade `gpui` to `gpui_web` + `gpui_wgpu` & wire `hayro` PDF worker | Pin Zed's `gpui` + `gpui_wgpu` + `gpui_web`; add `zn-gpui-web` (`cdylib`) + `zn-pdf-worker` (`hayro 0.8`); embed/fetch Lucide SVGs & variable TTFs; wire `zinc-db` port + native-host bridge + OPFS `opfs-sahpool`. | `cargo build --release -p zn-gpui-web --target wasm32-unknown-unknown` succeeds; `ZincApp` renders on `<canvas>` with Inter/Literata fonts and opens a 10 MB PDF at 0 main-thread long tasks. |
| **W4 (1–2 weeks)** | Extension & Website Demo Cutover | Switch `.github/workflows/extension.yml` and `.github/workflows/web.yml` to build `zn-gpui-web` + `zn-core-wasm` + `zn-pdf-worker`; verify MV3 CSP (`script-src 'self' 'wasm-unsafe-eval'; object-src 'self'`, zero `eval`/blob workers); run headless CDP E2E suite; retire `gpui-ui/web` SolidJS/GPUIX/PDFium build. | All CDP extension & demo checks pass; unpacked size ≤ 20 MB (down from 37 MB) and zipped size ≤ 8 MB (down from 11 MB) without `pdfium.wasm` or `gpuix-web_bg.wasm`. |

---

## 8. Running Offline Verification

```powershell
# Fast offline check of all 17 wasm32-clean core/native crates, hayro 0.8, and zn-core-wasm unit tests:
pwsh -NoProfile -File gpui-rs/scripts/check-wasm.ps1

# Also build release zn_core_wasm.wasm and report exact binary size:
pwsh -NoProfile -File gpui-rs/scripts/check-wasm.ps1 -BuildWasm
```

> **Safety note:** `check-wasm.ps1` runs exclusively `--offline` Cargo checks and in-memory unit tests; it never accesses the network or touches `data/library.sqlite`.
