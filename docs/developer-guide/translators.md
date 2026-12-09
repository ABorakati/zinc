# Web Extractors & Optional Zotero Translators

Zinc resolves web pages and bibliographic formats through a clean-room, pure-Rust extraction pipeline (`MIT OR Apache-2.0`), with first-class support for sandboxed WebAssembly site-extractor plugins (`zinc:plugin/web-extractor@0.1.0`) and **optional, unbundled** Zotero JavaScript translators executed in an embedded QuickJS-NG sandbox (`zn-wasm-runtime`).

## Unified URL capture pipeline

When a user adds a URL (via **Add from URL…**, pasting a URL into the item list, or `POST /api/add/url`), `gpui-rs/crates/zn-ui-state/src/backend/add_identifier.rs` dispatches through one priority-sorted, error-isolated [`WebExtractorRegistry`](https://github.com/ABorakati/zinc/blob/main/gpui-rs/crates/zn-wasm-runtime/src/web_extractor.rs):

1. **Installed `.znplugin` WASM web-extractor plugins** (default priority `< 500`, e.g. `50` or `100`): data-only components implementing `zinc:plugin/web-extractor@0.1.0` (`plugin-extractor` world in `plugin-api/wit/extract.wit`). Traps, timeouts, and empty results are isolated per plugin.
2. **Built-in pure-Rust HTML metadata extractor + identifier enrichment** (priority `500` when structured/scholarly, `1500` as generic `webpage` fallback): `zn-connector::additems::{html_meta, sources}` extracts Highwire (`citation_*`), PRISM, Schema.org JSON-LD & microdata (`ScholarlyArticle`, `NewsArticle`, `BlogPosting`, `Periodical`, `Preprint`, `Book`, `Report`, `VisualArtwork`, `VideoObject`, `DefinedTerm`, `Encyclopedia`), COinS, Dublin Core, OpenGraph, and `<link rel=alternate>` feeds in ~0.2–2 ms with zero JavaScript, then enriches discovered DOI/PMID/PMCID/arXiv/ISBN identifiers via Crossref, PubMed, Europe PMC, arXiv, and Open Library.
3. **Optional user-installed Zotero `.js` site translators** (`CatalogWebExtractorAdapter`, priority `1000..=1499` by default, or `0..=499` when **Prefer installed Zotero site translators** is enabled in **Settings > Plugins**): runs matching site-specific translators (skipping generic `Embedded Metadata`, `DOI`, and `COinS`) inside Zinc's embedded QuickJS-NG runtime (`zn-wasm-runtime/src/translator_js.rs`), including a clean-room `Zotero.RDF` triple-store shim so `Embedded Metadata -> RDF.js` chains work with zero vendored AGPL RDF code.

When zero WASM web-extractors and zero optional Zotero site translators match a URL, Zinc takes the direct pure-Rust fast path with zero WASM or JavaScript execution.

## Code layout

| Path | What |
| --- | --- |
| `core/native/crates/zn-connector/src/additems/html_meta.rs` | Built-in pure-Rust HTML metadata extractor (Highwire, PRISM, Schema.org JSON-LD & microdata, COinS, Dublin Core, OpenGraph, `<link rel=alternate>`) |
| `core/native/crates/zn-connector/src/additems/sources.rs` | `fetch_url_metadata`, `extract_and_enrich_html`, `POST /api/add/url`, and Crossref/PubMed/Europe PMC/arXiv/ISBN resolvers |
| `plugin-api/wit/extract.wit` & `plugin-api/samples/youtube-extractor/` | Sandboxed `zinc:plugin/web-extractor@0.1.0` WIT interface (`plugin-extractor` world) and clean-room MIT/Apache YouTube extractor sample |
| `gpui-rs/crates/zn-wasm-runtime/src/web_extractor.rs` | `WebExtractorRegistry`, `WebExtractorHandler`, `register_plugin_host_extractors`, and `CatalogWebExtractorAdapter` |
| `gpui-rs/crates/zn-wasm-runtime/src/translators.rs` | `TranslatorCatalog`: pure-Rust JSON header indexer, regex URL matcher, and directory discovery |
| `gpui-rs/crates/zn-wasm-runtime/src/translator_js.rs` | Embedded QuickJS-NG sandbox with SSRF-guarded HTTP, DOM/CSS/XPath shims, clean-room `Zotero.RDF` triple store, and sub-translator chaining |
| `gpui-rs/crates/zn-wasm-runtime/src/translator_sync.rs` | On-demand GitHub tarball downloader, validator, and atomic updater writing `<data_dir>/translators/.source.json` |
| `gpui-rs/crates/zn-ui-state/src/backend/add_identifier.rs` | SSRF-guarded URL fetch and unified `WebExtractorRegistry` dispatch |
| `gpui-rs/crates/zn-ui-settings/src/extractors_section.rs` | **Settings > Plugins > Web Extractors & Site Translators** UI panel |
| `gpui-rs/crates/zn-vendor/src/main.rs` | Optional CLI tool (`zinc-vendor fetch` / `zinc-vendor update-translators`) for developers and opt-in builds |

## Installing and updating optional Zotero translators

Zinc does **not** bundle Zotero's AGPL-3.0 translators in its source tree or default release packages. Users can add or update them in two ways:

1. **In the app (recommended):** Open **Settings > Plugins > Web Extractors & Site Translators** and click **Download Zotero Translators** (or **Update Translators**). Zinc downloads the latest upstream `zotero/translators` archive over HTTPS, validates each `.js` header, swaps it atomically into `<data_dir>/translators`, records `.source.json` (source URL, commit SHA, timestamp, count), and hot-reloads `TranslatorCatalog` immediately without restarting. Click **Remove** at any time to delete the synced folder.
2. **From the CLI or environment:** Run `zinc-vendor update-translators [--data <dir>] [--from <folder | tarball URL>]`, or point `ZN_TRANSLATORS_DIR` at any existing folder of `.js` translators (such as a local Zotero profile's `translators/` directory).

`TranslatorCatalog` checks translator folders in this order:

1. `ZN_TRANSLATORS_DIR`, if set and non-empty;
2. `<ZN_DATA_DIR>/translators` (if `ZN_DATA_DIR` is set), else `<platform data dir>/zotero-next/translators`;
3. An opt-in `vendor/translators` folder next to the executable (only staged when packaging with `ZN_BUNDLE_ZOTERO_TRANSLATORS=1`, off by default);
4. `core/vendor/zotero/translators` in debug builds or when `ZN_TRANSLATORS_SEARCH_CWD=1`.

## Sandbox and limits

- **WASM web extractors (`Wasmtime`):** Data-only `plugin-extractor` world with no host I/O imports, fuel + memory limits, `3 s` `detect` / `10 s` `extract` wall-clock deadlines, 8 MiB HTML cap, 500-item cap, and 32 PDF URLs/item cap.
- **Optional Zotero translators (`QuickJS-NG`):** 64 MiB heap limit, 4 MiB stack limit, 15 s execution timeout, max 25 SSRF-guarded HTTP requests (blocking private/loopback IPs, HTTPS→HTTP downgrades, and cross-origin credential leaks), 4 MiB HTTP response cap, max 5 redirects, and max sub-translator chaining depth of 4.

## Environment variables

| Variable | Effect |
| --- | --- |
| `ZN_TRANSLATORS_DIR` | Override the translators folder path |
| `ZN_DATA_DIR` | Override the base data directory (translators live in `<ZN_DATA_DIR>/translators`) |
| `ZN_BUNDLE_ZOTERO_TRANSLATORS=1` | Opt-in packaging flag in `bundle-standalone.{sh,ps1}` (default: off) |
| `ZN_TRANSLATORS_SEARCH_CWD=1` | Opt in to discovering `core/vendor/zotero/translators` under the current working directory |

## Licence notice

Zinc itself is dual-licensed under **MIT OR Apache-2.0** (`LICENSE-MIT` / `LICENSE-APACHE`) and does not bundle Zotero's translators or translation framework in its source or releases.

Zotero's translators (synced optionally by the user into `<data_dir>/translators` via Settings > Plugins, fetched via `zinc-vendor`, or supplied via `ZN_TRANSLATORS_DIR`) are part of Zotero and are licensed under the GNU Affero General Public License v3 (`https://www.gnu.org/licenses/agpl-3.0.html`). Zotero is Copyright (c) Corporation for Digital Scholarship, Vienna, Virginia, USA, and the Center for History and New Media, George Mason University.

If you choose to redistribute Zinc bundled together with Zotero's AGPL-3.0 translators (for example via `ZN_BUNDLE_ZOTERO_TRANSLATORS=1`), you must comply with the AGPL-3.0 for those files and the resulting combined distribution.
