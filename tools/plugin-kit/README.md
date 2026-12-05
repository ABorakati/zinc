# Zinc plugin kit

What a plugin author needs to build, check, pack and run a Zinc plugin. It depends only on `plugin-api/` (the manifest schema and the WIT files): no app code, no old core, no plugin host.

| File | What it does |
| --- | --- |
| `scripts/build-plugin.ts` | `bun tools/plugin-kit/scripts/build-plugin.ts <plugin dir> [--out <dir>]` builds a Rust (`wasm32-wasip2`) or JavaScript (QuickJS) plugin into `manifest.json` + `plugin.wasm`. The JS build needs `bun install` once in this folder (`componentize-qjs`; `jco` for the SDK type generator). |
| `src/validate.ts`, `src/ids.ts`, `src/json-schema.ts` | `validateManifest(json)`: the manifest schema plus the rules a schema cannot say (unknown permission ids, required and optional at once, integer prefs, locales). |
| `src/risk.ts`, `src/nethosts.ts` | `describePermissions(manifest)`: the install prompt's permission groups by risk tier; net host parsing and matching. |
| `src/zip.ts`, `src/wasm-package.ts` | `.zplugin` zips and single-file `.wasm` packages (the `zinc:package` section), with the installer's limits. The website zips the agent skills with `writeZip`. |
| `src/runner.ts` | `openPluginRun(builtDir, stubs)`: runs a built plugin in Zinc's own runtime (below). |
| `src/ui-validate.ts` | Checks a UI tree or patch against `plugin-api/ui-schema/ui-tree.schema.json`, props included. The runner applies it to every render result a call returns (`uiProblem(result)`); the runtime itself checks node kinds and limits only. |

Used by `.agents/skills/zinc-plugin-create` (`scaffold.ts`, `smoke.ts`, `pack.ts`), `.agents/skills/zinc-plugin-port` (`verify-port.ts`), `plugin-api/sdk/js/scripts/build.ts`, `plugin-api/samples/test.ts` and `website/src/lib/skills.ts`. The old `plugin-host/` files that held this code re-export it from here.

## Running a plugin in tests

Plugins run in the Rust crate `zn-wasm-runtime`: the same Wasmtime host the app uses. The `plugin_run` example of that crate installs a built plugin into a temp folder (`%TEMP%\zn-plugin-run-*`, deleted at the end), grants what the manifest requires, runs `startup`, and answers one JSON command per line on stdin/stdout (`gpui-rs/crates/zn-wasm-runtime/examples/plugin_run.rs` lists the commands). `src/runner.ts` is the TypeScript client. Imports you name are stubbed from TypeScript and every import call is recorded; every other import runs Zinc's real handler against an in-memory library. Nothing outside `%TEMP%` is read or written.

```bash
# once, debug profile (the shared target dir applies through CARGO_TARGET_DIR)
cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime --example plugin_run
# or point at a built binary:  ZN_PLUGIN_RUN=<path to plugin_run>; with neither, the first run does a `cargo run`

bun .agents/skills/zinc-plugin-create/scripts/smoke.ts <built dir>          # what startup registered; --call iface.fn '<json args>'
bun plugin-api/samples/test.ts [--only word-count]                          # the four sample plugins, with assertions
bun .agents/skills/zinc-plugin-port/scripts/verify-port.ts <plugin dir> --scenario <file.ts>
bun test tools/plugin-kit                                                   # the kit's own checks (no runner needed)
```

Runtime tests of the host itself: `cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime`.
