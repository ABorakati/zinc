# Sample plugins

| Sample | Language | Shows |
|---|---|---|
| [`word-count`](word-count/) | Rust | an item list column, an item pane section (`ui-events`), and a preference (`plugin-ui`) |
| [`quick-tags`](quick-tags/) | JS (QuickJS) | an item context menu entry, a non-blocking dialog (`ui.dialog`), `library.apply`, a toast |
| [`highlight-export`](highlight-export/) | Rust | a reader toolbar button and an annotation context menu entry that export annotations to a note and show a toast |
| [`djvu-reader`](djvu-reader/) | Rust | a new file type in the reader (`document-format`, world `plugin-format`): DjVu files open like PDFs, with find, outline, links, highlights and notes |

Build one (output goes to `<dir>/dist`, or `--out`):

```bash
bun tools/plugin-kit/scripts/build-plugin.ts plugin-api/samples/word-count --out "$TEMP/zn-wasm-samples/word-count"
bun plugin-api/sdk/js/scripts/build.ts   plugin-api/samples/quick-tags --out "$TEMP/zn-wasm-samples/quick-tags"
```

Test all four (builds them, loads them into Zinc's own plugin runtime, the Rust crate `zn-wasm-runtime`, with stub imports, checks what they register and do). Build the runner once first (debug profile; without it the first run does a slower `cargo run`):

```bash
cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime --example plugin_run
bun plugin-api/samples/test.ts [--only word-count] [--keep]
```

`djvu-reader` is not in `test.ts`: it has no lifecycle to drive. Its own `cargo test` and Zinc's Rust tests cover it (see [its README](djvu-reader/README.md)).

It needs more than 9 GiB free on the drive of `%TEMP%` for the Rust builds. The guide is
[`writing-a-plugin.md`](../../docs/developer-guide/wasm-plugins/writing-a-plugin.md).
