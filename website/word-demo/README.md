# Live Word sidebar demo: style, locale, and citeproc-rs WASM assets

The citation styles and locales the demo page (`src/pages/demo.astro`) formats with: Vancouver, APA and Nature (the three
the sidebar's preview host offers) and the en-US and en-GB locales. They are the Citation Style Language project's files,
licensed CC BY-SA 3.0 (see the `<rights>` element in each file).

Formatting in the Word demo runs entirely in Rust via `citeproc-rs` compiled to WebAssembly (`zn_cite_runtime.wasm`), with
zero `citeproc` (`citeproc-js`) npm dependency. `scripts/sync-assets.ts` bundles the sidebar (`word/sidebar/src/demo.ts`)
and copies the styles, locales, and `citeproc-rs/zn_cite_runtime.wasm` into `public/word-demo/` (generated, git-ignored).
