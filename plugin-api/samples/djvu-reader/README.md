# djvu-reader (Rust)

Opens DjVu files (`.djvu`, `.djv`) in Zinc's reader, like PDFs. With the plugin on, a DjVu attachment opens in a reader tab with zoom, rotation, page colours, thumbnails, find, text selection and copy, highlights, underlines, notes, image and ink annotations, the outline (bookmarks), links inside the book and to the web, Reading View and Read Aloud. Text features use the file's text layer (for a scan, its OCR layer). Annotations are kept in the library, as for a PDF; the file itself is never changed.

Decoding is done by [`djvu-rs`](https://crates.io/crates/djvu-rs) (MIT), a pure-Rust DjVu decoder written from the public DjVu v3 specification: IW44 wavelet images, JB2 text masks, colour layers, text layers, bookmarks, links and metadata. Single pages and bundled documents open; an indirect document (one book split over many files) does not, because Zinc hands the plugin one file, and the reader says so.

| Part | Where in the code |
|---|---|
| `document-format.open`: page sizes in points, title | `lib.rs` `open_document`, `engine.rs` `Doc::open` |
| `render-page`: a page at the size Zinc draws it | `engine.rs` `Doc::render` |
| `page-words`: words with boxes and lines from the text layer | `engine.rs` `Doc::words` |
| `outline`, `page-links`: bookmarks and hyperlink areas | `engine.rs` `Doc::outline`, `Doc::links` |

World: `plugin-format` (cargo feature `format`). Permissions: none. The manifest's `document_format` block says which files it opens. How this kind of plugin works: [Plugins that open a file format in the reader](../../../docs/developer-guide/wasm-plugins/document-formats.md).

## Build and package

```bash
rustup target add wasm32-wasip2
cd plugin-api/samples/djvu-reader
cargo build --release --target wasm32-wasip2
```

That writes `target/wasm32-wasip2/release/zinc_djvu_reader.wasm`. Or build the loadable folder (`manifest.json` + `plugin.wasm`) with `bun tools/plugin-kit/scripts/build-plugin.ts plugin-api/samples/djvu-reader`, and pack it for users with `bun .claude/skills/zinc-plugin-create/scripts/pack.ts <out>` (a `.zplugin`). The same file runs on Windows, macOS and Linux. Install it from Settings › Plugins › **Install from file...**

## Test

```bash
cargo test                                                     # the decoder glue, on the sample document
cargo run --example inspect -- tests/fixtures/sample.djvu 0    # page sizes, words, outline, links of page 0
cargo run --example make_sample                                # rewrites tests/fixtures/sample.djvu
```

`tests/fixtures/sample.djvu` (1.3 KB) is made by `make_sample`: three US Letter pages at 150 dpi with a text layer, an outline, a title and two links. With the plugin built, Zinc's own tests use it too: `document_format` in `zn-wasm-runtime` runs it in the plugin host, and `djvu_reader` in the UI tests installs it into a throwaway library and opens a DjVu attachment in the reader. `ZINC_DJVU_PLUGIN_WASM` points those tests at a `.wasm` elsewhere.
