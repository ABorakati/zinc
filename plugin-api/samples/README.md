# Sample plugins

| Sample | Language | Shows |
|---|---|---|
| [`word-count`](word-count/) | Rust | an item list column, an item pane section (`ui-events`), and a preference (`plugin-ui`) |
| [`quick-tags`](quick-tags/) | JS (QuickJS) | an item context menu entry, a non-blocking dialog (`ui.dialog`), `library.apply`, a toast |
| [`attachment-order`](attachment-order/) | JS (QuickJS) | an item pane section with buttons, and `library.apply` with a new `dateAdded` |
| [`chinese-title`](chinese-title/) | JS (QuickJS) | a local translation request, editable preview and conflict-checked Extra update |
| [`reading-prompts`](reading-prompts/) | JS (QuickJS) | ready-made prompts in AI Chat (`chat.set-prompts`), without any permission |
| [`highlight-export`](highlight-export/) | Rust | a reader toolbar button and an annotation context menu entry that export annotations to a note and show a toast |

Build one (output goes to `<dir>/dist`, or `--out`):

```bash
bun tools/plugin-kit/scripts/build-plugin.ts plugin-api/samples/word-count --out "$TEMP/zn-wasm-samples/word-count"
bun plugin-api/sdk/js/scripts/build.ts   plugin-api/samples/quick-tags --out "$TEMP/zn-wasm-samples/quick-tags"
```

Test the seven samples in `test.ts` (builds them, loads them into Zinc's own plugin runtime, the Rust crate `zn-wasm-runtime`, with stub imports, checks what they register and do). Build the runner once first (debug profile; without it the first run does a slower `cargo run`):

```bash
cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime --example plugin_run
bun plugin-api/samples/test.ts [--only word-count] [--keep]
```

For an external example of a `document-format` (`plugin-format`) reader plugin, see the community [DjVu Reader plugin](https://github.com/ashutoshjangle/zinc-djvu-reader).

It needs more than 9 GiB free on the drive of `%TEMP%` for the Rust builds. The guide is
[`writing-a-plugin.md`](../../docs/developer-guide/wasm-plugins/writing-a-plugin.md).
