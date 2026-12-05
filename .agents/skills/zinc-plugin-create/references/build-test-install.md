# Build, test, package, install

Contents: build; testing in the Rust runtime; what a test must never touch; packaging; installing and dev loading; the runner.

## Build

```bash
bun plugin-api/sdk/js/scripts/build.ts   <plugin dir> [--out <dir>]      # JS: bundle the SDK in, componentize-qjs   (~6 s)
bun tools/plugin-kit/scripts/build-plugin.ts  <plugin dir> [--out <dir>]      # Rust: cargo build --release --target wasm32-wasip2 (~40 s cold, ~15 s warm)
```

(Run from the Zinc checkout, or use absolute paths.) Output, default `<dir>/dist`, or `--out`: `manifest.json` (copy of yours with `main.wasm`, `main.language` and `main.sha256` set), `plugin.wasm`, and copies of `locale/`, `icons/`, `assets/`. Build to a scratch `--out` outside the plugin source tree when testing.

Needs: Bun; `tools/plugin-kit/node_modules` (run `bun install` once in `tools/plugin-kit`: componentize-qjs for the build, jco for the SDK type generator; a checkout that still has `plugin-host/node_modules` works too; if both are missing, tell the user and do not install into `gpui-ui/` or `core/`); for Rust, the `wasm32-wasip2` target (`rustup target add wasm32-wasip2`) and plenty of free disk (the sample test refuses below 9216 MiB free on the `%TEMP%` drive). Cargo uses the shared target dir from the environment (`CARGO_TARGET_DIR`): do not set another one or per-plugin profile flags. The build script finds `cargo` itself if it is not on PATH.

Typecheck JS: the scaffold's `tsconfig.json` includes the SDK types (`bun plugin-api/sdk/js/scripts/gen-types.ts` writes them from the WIT once); then `bun check` in the plugin dir. Types are advisory: componentize does not read them.

A build error from `componentize-qjs` about a missing export means the world exports an interface your `export const { ... } = plugin;` line does not name (add its camelCase name). A Rust error naming `Guest is not implemented for Glue<...>` means the SDK lags the WIT: that is an SDK bug, not yours.

## Test in the Rust runtime (stub imports, throwaway)

Plugins run in `zn-wasm-runtime`, the Wasmtime host the app itself uses. `tools/plugin-kit/src/runner.ts` starts its `plugin_run` example (`gpui-rs/crates/zn-wasm-runtime/examples/plugin_run.rs`), installs the built plugin into a temp folder, grants what the manifest requires, runs `startup`, and talks to it with one JSON object per line. `plugin-api/samples/test.ts` shows the method: build, `openPluginRun(out, stubs)`, `p.call(iface, fn, args)`, assert on the recorded calls. This skill packages it:

```bash
bun .agents/skills/zinc-plugin-create/scripts/smoke.ts <built dir>                       # load, run startup, list what the plugin registered
bun .../smoke.ts <built dir> --call extend-handlers.on-menu-command '["my-menu","my.hello",null,{"window":1,"tab":{"id":"library","kind":"library"},"rows":[],"items":["AAAA1111"],"itemCount":1,"itemsTruncated":false,"editable":true}]'
bun .../smoke.ts <built dir> --call ui-events.mount '[1,{"view":"my-section","surface":"item-pane-section","params":"{\"itemKey\":\"AAAA1111\"}","theme":"light","locale":"en-US"}]'
```

It prints each call's result and every import the call made, and checks returned UI trees with the rules the app applies (unknown node kinds and props are errors); exit code 1 on failure. In `--call` JSON, `null` becomes `undefined` (an absent option) and `"123n"` a number.

For real assertions copy `assets/plugin.test.ts`, edit the ids, and run `BUILT=<out> bun test plugin.test.ts`. It imports from `scripts/smoke.ts`: `openPlugin(dir, answers)` returns `{ call, calledWith, calls, info, contributions, importHost, shutdown }`, and there are builders `menuContext`, `viewContext`, `uiEvent`, `closeDialog` (delivers the two `close` events a dialog sends), `itemSummary`, `checkRender`. Answer the imports your plugin uses in the `answers` map (`"library.query-items": () => ({ total: 0, items: [] })`); `DEFAULT_ANSWERS` already covers registrations, prefs, timers and toasts. An import without an answer is not stubbed: it runs Zinc's real handler against a throwaway in-memory library (`p.importHost("library", "create-item", [{ data: { itemType: "book", title: "X" } }], { elevate: true })` puts an item there first), so the plugin sees what it would see in the app, including a `permission-denied` for a permission it did not ask for.

Values are JSON: camelCase fields, enums as strings, variants `{ tag, val }`, options as the value or `undefined`, `u64` as a number (a `bigint` you pass is sent as a number; instance ids too: pass `1n` or `1`). Every required record field must be present in arguments you hand in. A call that returns a typed error rejects with `error.payload` = `{ tag, val }`.

What a test cannot show: how the tree looks, real library data, real permission prompts. For those, run Zinc itself (below), against a throwaway profile. Build the runner once in the debug profile (`cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime --example plugin_run`), or set `ZN_PLUGIN_RUN` to a built binary; with neither, the first run does a `cargo run`. The runtime's own tests (`cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime`) cover install, permissions, prefs and MCP exposure.

## What tests must never touch

The user's real library and the real core: ports 23119 and 23120, the user's profile, `%APPDATA%\zotero-next-gpui`. The runtime-with-stubs method touches none of them (the plugin is installed under `%TEMP%\zn-plugin-run-*`, deleted at the end). If you run the app to look at the plugin, use a throwaway profile and core on other ports and a scratch `ZN_PLUGINS_DIR`, and do not drive the user's screen. If you cannot do that, stop at the runtime test and say so.

## Package

```bash
bun .agents/skills/zinc-plugin-create/scripts/pack.ts <built dir> [--out <file or dir>]          # -> <id>-<version>.zplugin
bun .agents/skills/zinc-plugin-create/scripts/pack.ts <built dir> --wasm [--out <file or dir>]   # -> <id>-<version>.wasm (one file)
```

A `.zplugin` is a zip with `manifest.json`, `plugin.wasm`, `locale/`, `icons/`, `assets/`. With `--wasm` the same files minus `plugin.wasm` go, zipped, into a `zinc:package` custom section appended to `plugin.wasm` (`tools/plugin-kit/src/wasm-package.ts`); the installer cuts it out again and checks `main.sha256`, so both install the same code. The `.wasm` is bigger (no compression of the code); Zinc 0.2.3+ installs either, a bare `plugin.wasm` without the section is refused. Ship the `.zplugin` unless the user asks for one `.wasm`. The script validates the manifest against the schema and the permission rules (`tools/plugin-kit/src/validate.ts`), checks the hash, leaves out `transpiled/` and `target/` (the installer ignores a shipped `transpiled/` on purpose and prepares its own), and reads the zip back with the kit's reader (the same limits as the installer). Zip limits: 5000 entries, 128 MiB per entry, 256 MiB total.

## Install and dev loading

- **Installer** (Rust: `PluginHostRuntime::plan_plugin_install` / `install_plugin_with_approval` in `gpui-rs/crates/zn-wasm-runtime/src/plugins/plugin_install.rs`; tests and scripts reach it through `plugin_run`): checks the zip, the manifest, `zinc.api_version` compatibility, the hash, asks for permission approval (`groups` of low, medium, high ids; optional permissions are never granted at install), precompiles into a per-machine `.cwasm` cache, writes `installed/<id>/` under the plugins root (`%APPDATA%\zotero-next-gpui\plugins`, or `ZN_PLUGINS_DIR`), then runs `install` and `startup`. An update that adds permissions stays disabled until approved. From Zinc 0.2.3 the user installs it with Settings > Plugins > **Install from file...** (plugins switched on and Zinc restarted first), which shows the install prompt; each plugin row then has an on/off switch and **Remove**. Hand the user the `.zplugin` and those steps; do not install into their real plugins folder yourself. For tests, use `plugin_run` (it installs into a scratch folder) or call the runtime from a Rust test with a scratch plugins folder (see the tests in `plugin_install.rs`).
- **Dev loading** into a running app: `ZN_WASM_PLUGINS=1 ZN_WASM_PLUGIN_DIRS=<built dir>[;<more>]` (path-list separator of the OS). The folders load as they are, with the permissions their manifests declare, and no package manager. Restart the app after a rebuild. Never aim this at the user's live app without asking.
- **Uninstall** removes `data/<id>`, prefs and secrets unless the plugin says otherwise; the `uninstall` hook runs first.
- **MCP tools** need two things after install: the `mcp.expose` grant, and the user's switch "Offer <plugin>'s tools to AI agents" in Settings > Plugins (stored as `shell.wasmPluginMcp` in `ui-state.json`; off by default). The row appears only for a plugin whose manifest asks for `mcp.expose`. Agents then see the tools on the running app's HTTP endpoint (`http://127.0.0.1:23120/mcp`), never on stdio. Tell the user this when you hand the plugin over; do not flip the switch in their profile yourself.

## Runner

Plugins run in Wasmtime inside the app process (`zn-wasm-runtime`); the component is precompiled to `.cwasm` (a per-machine cache keyed by wasm hash and engine settings; if missing, the runtime compiles at load, 0.2 to 2 s). Cold start is tens of milliseconds and a plugin that traps or runs past its time budget is switched off alone. `smoke.ts`, `verify-port.ts` and `samples/test.ts` use the `plugin_run` example of that crate (see above for how it is found and built). If `plugin_run` fails for reasons outside your plugin (the runtime is under active change), report it and test with stubs in `plugin-api/samples/test.ts` style.
