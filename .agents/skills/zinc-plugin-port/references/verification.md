# Verifying a port

Three levels, cheapest first. Do all three for a port you hand over; say which ones you could not run and why.

## 1. Build

```bash
bun plugin-api/sdk/js/scripts/build.ts   <plugin dir> --out "$TEMP/zn-port/<name>"        # JS (QuickJS)
bun tools/plugin-kit/scripts/build-plugin.ts  <plugin dir> --out "$TEMP/zn-port/<name>"        # Rust (wasm32-wasip2)
```

Output: `manifest.json` (with the sha256 added), `plugin.wasm`, `locale/`. Needs `tools/plugin-kit/node_modules` for JS (`bun install` once there). Never `bun install` in `gpui-ui/` or `core/`. JS plugin source may
live outside the repo (scratch): import the SDK by absolute path (`import { definePlugin, ext } from "C:/.../plugin-api/sdk/js/src/index.ts"`); `build.ts` bundles it in.
A syntax error or a missing field shows up here only partly: a record with a required field missing builds fine and **traps at the call** (see `patterns.md`, Traps).

## 2. Run in Zinc's plugin runtime, on a throwaway library

`scripts/verify-port.ts` (in this skill) builds the plugin, installs it into a temp folder, and runs it in `zn-wasm-runtime` (the Wasmtime host the app uses) through the `plugin_run` example. The library is **in memory**
and starts with three small items (`t.items`). The script answers the Zinc-app-side interfaces (`extend`, `ui`, `reader`, `prefs`, `l10n`, ...) with recording stubs, and runs a scenario you write.

```bash
cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime --example plugin_run   # once, debug profile
bun .agents/skills/zinc-plugin-port/scripts/verify-port.ts <plugin dir> --scenario <scenario.ts>
```

- It never opens `data/library.sqlite`, the Zotero data folder, the user's installed plugins, or ports 23119 / 23120. It deletes its scratch (`%TEMP%\zn-verify-port-*` and the runtime's `%TEMP%\zn-plugin-run-*`) at the end. **Do not** point it at a copy of
  the user's real library unless the user asks; the seeded items are enough for behaviour checks. If you need the user's data shape, create items of that shape with `t.library.create(...)`; never run the app against the original.
- A scenario is `export default async (t) => {...}`; see `scripts/scenario.example.ts`. Typical steps: assert what `startup` registered (`t.calledWith("extend.register-menu")`), call a callback the way the host would
  (`t.call("extend-handlers", "on-menu-command", [menuId, entryId, undefined, ctx])`), then read the result back from the library (`t.library.get(key)`), and for notifier logic write through the
  library (`t.library.create(...)`) and poll with `t.until`.
- Callback argument shapes are JSON in the jco form (camelCase fields, variants `{tag, val}`, u64 as a number): copy the `emptyCtx`, `viewContext`, `uiEvent` helpers from `plugin-api/samples/test.ts`.
- What is real: the wasm, the runtime, the host-side handlers (`library`, `attachments`, `fulltext`, `net`, `notifier`, `fs` reads and writes, ...). What is stubbed: everything drawn by the app (menus,
  columns, panes, dialogs, toasts). So this proves the logic and data effects, not the pixels. The in-memory library has no attachment files or full text: to test `fulltext` or `attachments` logic, stub those imports with `answers`-style functions in a copy of the script, as `plugin-api/samples/test.ts` does.
- If a stub needs a real answer (a pref, a selection), set it in the `answers` table at the top of the script or in `t.prefs`. `t.host(iface, fn, args)` calls any host import (as the plugin would, with library access for that call) when a scenario needs data in a shape `t.library` does not cover.
- For the **drawn result** (does the column show, does the menu appear) run the app headless against a throwaway profile (`ZN_PLUGINS_DIR` in a scratch folder, other ports) if the user asks; never against a live app instance. If you can't run it, say the UI was not seen.
- Runner caveat: `zn-wasm-runtime` and the host handlers change often. If the harness fails for a reason outside your plugin (the runner does not build, a host import is missing), say that plainly, show the error, and fall back to the stub pattern of `plugin-api/samples/test.ts` (it needs only the build and the runner).
- A `wasm unreachable` trap with no message: a required record field missing, or the clock (`new Date()`); bisect with `log.write`.
- Disk: a Rust build needs several GiB free on the `%TEMP%` drive.

## 3. Check behaviour against the original

The port is correct when it does what the original did for the same inputs, minus the documented cuts. Build the comparison from the report:

1. **Pure logic first.** Functions you kept (parsers, formatters, rules) get the same test vectors as the original (copy its tests if it has them; otherwise write 5-10 inputs from reading the code). Run them with `bun test`.
2. **Data effects.** For each feature: starting library state -> action -> expected library state. In the original that action is a menu click or an observer firing: read the code to know exactly which fields and tags it writes
   (e.g. `Extra` lines, automatic vs manual tags, `dateModified`), then assert the same in the scenario (`t.library.get("<key>")`). Check the edge cases the original handled: non-regular items skipped, no-op writes skipped, existing
   lines replaced not duplicated, empty selection.
3. **Settings.** Every pref in the original appears in the port (manifest `default_prefs` + a setting row) or is listed as dropped in the report, with the same default.
4. **Strings.** Every Fluent id the original used exists in the port's `.ftl` (the scan prints the count; diff the ids).
5. **Permissions.** The port requests only what the features use; exercise a call without the permission once (expect `permission-denied`) to prove the gate is real.
6. **Report the diff.** End with a table: feature | original behaviour | port behaviour | verified how (test / scenario / not verified). Anything not verified is named as such.

If the original can be run (the user has Zotero), ask the user for before/after screenshots or an exported item JSON for one representative case rather than driving their Zotero yourself.
