# Browser edition: real-render screenshots and headless smoke test

`drive-web.ts` drives the real Zinc UI (the `zn-gpui-web` WebAssembly build, drawn by GPUI on a canvas)
with Playwright from Bun, and writes review screenshots. It also exports the shared Playwright, static-server,
and SQLite-query helpers reused by `web-smoke.ts`.

`web-smoke.ts` runs the real browser-edition JavaScript (`bootstrap.js`, `extension-bridge.js`, `offscreen.js`,
`db-worker.js`, and `extension/src/options/options.ts` + `move_library.ts`) in headless Chromium:
- `--web-dir <dir>` (used by `.github/workflows/web.yml`): loads `gpui-rs/dist/web`, trashes the selected item
  via `Shift+Delete`, reloads and verifies the edit survived in IndexedDB, opens a second tab in the same
  browser context and verifies it is read-only and refuses edits, then closes tab 1 and verifies lock hand-off.
- `--extension-dir <dir>` (used by `.github/workflows/extension.yml`): loads unpacked `extension/dist` in
  headless Chromium, exercises real `offscreen.js` + `db-worker.js` + OPFS + `zn-core-wasm`, verifies the
  extension's `library/library.html` hydrates and refuses edits, and exercises "Move your browser library into
  Zinc" and "Delete the browser copy" on `options/options.html`.

Coordinates in `drive-web.ts` are for a 1600x1100 window and the demo library (`?reset=1`).

## Run

```bash
# 1. wasm-bindgen CLI pinned to the workspace version (once)
cargo install wasm-bindgen-cli --version 0.2.127 --locked

# 2. debug wasm build + bundle (the script's --target-dir is fixed, so do the steps by hand to
#    keep your own CARGO_TARGET_DIR)
export CARGO_TARGET_DIR=/path/to/target
cargo build --manifest-path gpui-rs/Cargo.toml -p zn-gpui-web --target wasm32-unknown-unknown
OUT=/tmp/zinc-web; mkdir -p $OUT/pkg $OUT/sqlite
wasm-bindgen --target web --no-typescript --out-dir $OUT/pkg $CARGO_TARGET_DIR/wasm32-unknown-unknown/debug/zn_gpui_web.wasm
cp gpui-rs/assets/sqlite-wasm/{index.mjs,sqlite3.wasm,sqlite3-opfs-async-proxy.js} $OUT/sqlite/
cp gpui-rs/crates/zn-gpui-web/{index.html,bootstrap.js,extension-bridge.js} $OUT/
# (or: gpui-rs/scripts/build-wasm-app.sh, which uses gpui-rs/target)

# 3. serve and drive (Chromium comes preinstalled; never run `playwright install`)
(cd $OUT && python3 -m http.server 8765 &)
cd gpui-rs/crates/zn-ui-tests/e2e-render
bun drive-web.ts http://localhost:8765 /tmp/zinc-ui-shots
```

Takes about a minute. Prints any browser console errors at the end (none seen).

## Notes

- Playwright's default Chromium has no WebGPU headless, so GPUI falls back to WebGL2 (SwiftShader). Fine.
- Use device scale factor 1. At DPR 2 the app lays out at half size and mouse clicks stop landing.
- Mouse moves before each click (the helper does this); clicks without a prior move were unreliable.
- Words are selected with the keyboard (Ctrl+Home, Ctrl+Right, Ctrl+Left, Ctrl+Shift+Right), not by position.
- Clicking blank space below the first line of an empty editor does not focus it; the script clicks the first line.
- The script edits only the throwaway demo library in the browser (`?reset=1`); it never touches a real library.
- Always read each screenshot: the step names in the script assume the layout at 1600x1100.
