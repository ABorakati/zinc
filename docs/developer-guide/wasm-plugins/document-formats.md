# Plugins that open a file format in the reader

A document-format plugin teaches Zinc to read a file type it does not read itself. Once it is installed and on, attachments of that type open in a reader tab like a PDF, with the PDF reader's tools: zoom, rotation, page colours, thumbnails, find, the outline, links, text selection and copy, highlights, underlines, notes, image and ink annotations, Reading View and Read Aloud. Annotations are stored in the library like those on a PDF. Actions that change the file itself (adding, deleting, rotating or extracting pages, saving annotations into the file) are for PDFs only; the reader says so instead of failing.

The sample is [`plugin-api/samples/djvu-reader`](https://github.com/ABorakati/zinc/tree/main/plugin-api/samples/djvu-reader): DjVu, in pure Rust on the [`djvu-rs`](https://crates.io/crates/djvu-rs) decoder.

## The world and the interface

The component targets the world `plugin-format` (`plugin-api/wit/world.wit`): `plugin-core` plus the exported interface `document-format` (`plugin-api/wit/format.wit`). It is a world of its own, not part of `plugin`, because Zinc never calls it on the plugin's main instance: it makes a fresh instance of the component for each open document. A `plugin-format` plugin has no `lifecycle` exports and no `startup`; Zinc lists it in Settings › Plugins but does not start it.

| Function | Called | Returns |
|---|---|---|
| `open(bytes)` | once per document, first, with the whole file (60 s limit) | page sizes in points and the file's title |
| `render-page(page, width, height)` | for each page drawn, at the size it is drawn (20 s limit) | RGBA pixels of exactly that size |
| `page-words(pages)` | a few pages at a time, all pages for find (20 s limit) | words with boxes and line numbers |
| `outline()` | once (20 s limit) | the table of contents, or nothing (Zinc then lists the pages) |
| `page-links(pages)` | for pages on screen (20 s limit) | link areas to a page or a web address |

Coordinates: page sizes are in points (1/72 inch) as the page is shown; a scan of W × H pixels at D dpi is W·72/D × H·72/D points. Boxes and `y` positions are fractions (0 to 1) of the page width and height, from the top-left corner. Pages count from 0. Render the page unrotated: Zinc rotates the pixels when the user turns the page.

Errors: return `invalid-argument` from `open` for a file the plugin cannot read and `unavailable` for a variant of the format it does not support. The reader shows *This file could not be opened* with a plain explanation.

## Manifest

```json
{
  "id": "djvu-reader@zinc.example",
  "main": { "wasm": "plugin.wasm", "world": "plugin-format", "language": "rust" },
  "activation_events": ["onDocumentOpen"],
  "permissions": { "capabilities": [] },
  "document_format": {
    "label": "DjVu",
    "extensions": ["djvu", "djv"],
    "mime_types": ["image/vnd.djvu", "image/x-djvu"],
    "signatures": [{ "offset": 0, "hex": "41 54 26 54 46 4F 52 4D" }],
    "max_file_mb": 1024
  }
}
```

| Field | Rules |
|---|---|
| `label` | The file type's name for people, shown in the item pane and the reader (up to 40 characters). Required. |
| `extensions` | Up to 16, lowercase, without the dot. |
| `mime_types` | Up to 16. |
| `signatures` | Up to 8 byte patterns: `hex` (1 to 32 bytes, spaces allowed) found at `offset` (0 to 1024) from the file's start. |
| `max_file_mb` | Larger files are refused with a message saying so. Default 512, at most 2048. |

At least one extension, MIME type or signature is required. Zinc decides from this block alone, without running the plugin: an attachment is the plugin's when its MIME type, its file name's extension, or its first bytes match. Types Zinc reads itself are never handed to a plugin and are ignored if listed: PDF, HTML, EPUB and the common image types (PNG, JPEG, GIF, WebP, BMP, SVG). A file that starts with `%PDF` always opens as a PDF. If two plugins claim the same file, the one whose id sorts first opens it.

Calls are data only: the plugin needs no permission, and it can call only `log`.

## Writing one in Rust

Use the SDK feature `format` (it selects the `plugin-format` world and cannot be combined with other features) and implement the five methods of `Plugin`:

```toml
[dependencies]
zinc-plugin = { path = "../../sdk/rust", features = ["format"] }
```

```rust
use zinc_plugin::callbacks::document_format as df;
use zinc_plugin::prelude::*;

struct MyFormat;

impl Plugin for MyFormat {
    fn open_document(bytes: Vec<u8>) -> Result<df::DocumentInfo, Error> { /* parse, keep in a thread_local */ }
    fn render_page(page: u32, width: u32, height: u32) -> Result<df::PageImage, Error> { /* ... */ }
    fn page_words(pages: Vec<u32>) -> Result<Vec<df::PageText>, Error> { /* ... */ }
    fn outline() -> Result<Vec<df::OutlineEntry>, Error> { /* ... */ }
    fn page_links(pages: Vec<u32>) -> Result<Vec<df::Link>, Error> { /* ... */ }
}

zinc_plugin::export_plugin!(MyFormat);
```

An instance holds one document, so keep it in a `thread_local!`. `zinc_plugin::format` has helpers for points from pixels and boxes from top-left or bottom-left coordinates. Build with `cargo build --release --target wasm32-wasip2` (or `bun tools/plugin-kit/scripts/build-plugin.ts <dir>`). Image decoders gain a lot from WebAssembly SIMD: the sample turns it on in `.cargo/config.toml` (`-C target-feature=+simd128`), and Zinc runs it on every platform.

## How Zinc runs it

- **Its own engine.** Document instances run in a second Wasmtime engine without fuel metering, so decoding runs at full speed, with a time limit per call (60 s for `open`, 20 s for the others) enforced by an epoch clock that sleeps while nothing runs. A call over its limit, or a trap, throws that instance away; the next call gets a new one (up to 8 times per document).
- **Instances per document.** Up to two, so two pages can render at once (one for files over 128 MiB, to save memory), each with up to 3 GiB of memory. They are dropped when the document closes.
- **Compiled once.** The component is compiled on first use and cached as `<id>.format.cwasm` next to the plugin's other compiled code; installing, updating or removing the plugin clears it.
- **Checked answers.** Zinc does not trust the answers: page counts, sizes, boxes, titles, words, outline levels and link addresses are bounded and cleaned, a rendered image's pixels must match its stated size (an image of another size is scaled to the size asked for), and pages are asked for at most 8192 pixels on a side and about 16 megapixels.
- **Text features.** Find, selection, Reading View and Read Aloud use the words from `page-words`, so they work on pages that have a text layer (for a scan, its OCR layer). Without one, a page can still be viewed and marked with image and ink annotations.

The host code is `gpui-rs/crates/zn-wasm-runtime/src/document_format.rs` (manifest block, registry) and `document_format/session.rs` (engine, instances, calls); the reader side is `gpui-rs/crates/zn-ui-reader/src/plugin_pages.rs`. Tests: `document_format` in `zn-wasm-runtime` (runs the built DjVu sample when present), `plugin_pages` in `zn-ui-reader`, and `djvu_reader` in the UI tests, which installs the sample into a throwaway library and opens a DjVu attachment.

## Platforms

A plugin is one `.wasm` file that runs unchanged on Windows, macOS and Linux. The desktop app opens plugin formats; the web edition does not run plugins, so it does not open these files in its reader.
