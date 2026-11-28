# Zinc Plugin API Parity: Bun AOT (`gpui-ui`) vs `gpui-rs`

> **Short answer to *"Is the plugin API the same for `gpui-rs` as it was for the Bun AOT version?"***:
> **Yes for the plugin contract on disk (`zinc:plugin@0.1.0` WIT, `manifest.json`, 37 `zn-plugin-sup` permissions & `net.hosts`, `ui-tree.schema.json`, per-plugin `prefs/<id>.json`, `.cwasm` AOT cache, and Component Model loading).**
> **Partial for full host-side app bindings**: the Bun AOT build (`gpui-ui` + `@gpuix/native` embedded GPUI + `plugin-host` + `zhw.exe`) wires all 25 imported WIT interfaces end-to-end into its TypeScript UI & core HTTP bridge, whereas `gpui-rs` (`zn-wasm-runtime`) now executes `zinc:plugin@0.1.0` components directly in-process via Wasmtime 50.0.2 (or out-of-process via `ZhwBridge` when `zhw.exe` is present) with full permission enforcement, pref persistence, 40-node UI tree validation/lowering, and MCP/reader dispatch, while deep host-side bindings for `library.*`, `annotations.*`, `note-editor.*`, `cite.*`, `translate.*`, `clipboard.*`, `shell.*`, and `ui` dialogs/windows/canvas/webview remain to be bridged from `zn-ui-state` / `zn-db`.

---

## Runtime Architectures Compared

| Build | UI Renderer | Plugin Runner | Host Import Layer |
|---|---|---|---|
| **Bun AOT** (`gpui-ui` compiled via `bun scripts/build.ts --aot`) | `@gpuix/native` (embedded GPUI via N-API) + SolidJS | Out-of-process `zhw.exe` (`plugin-host-wasmtime`, Wasmtime 50.0.2, NDJSON stdio) | 6 native Rust families in `zhw` (`log`, `prefs` read-cache, `timers`, `l10n`, `app`, `util`) + 27 TS handler modules (`plugin-host/src/imports/*.{host,zinc}.ts` + `gpui-ui/src/wasmplugins/*`) |
| **Embedded GPUI (`gpui-ui` dev/bytecode)** | Same `@gpuix/native` embedded GPUI inside Bun | Same `zhw.exe` (`plugin-host-wasmtime`) | Identical to Bun AOT (same `plugin-host` supervisor & `gpui-ui/src/wasmplugins/` handlers) |
| **`gpui-rs`** (`zinc-gpui` pure Rust binary) | Native Rust `gpui = 0.2.2` | In-process Wasmtime 50.0.2 (`WasmSandboxEngine` + `ComponentInstanceHandle`) **and** optional out-of-process `ZhwBridge` (`zhw.exe` via `zn-plugin-sup::rpc`) | `PluginHostRuntime` + `InProcessHostDispatcher` in `zn-wasm-runtime` (shared `zn-plugin-sup` permissions & NDJSON RPC) |

---

## Interface-by-Interface `zinc:plugin@0.1.0` Parity Table

| Area / WIT Interface (`plugin-api/wit/`) | Bun AOT (`gpui-ui` + `zhw.exe`) | `gpui-rs` (`zn-wasm-runtime`) | Notes |
|---|---|---|---|
| **Manifest (`manifest.schema.json` v1)** | Full (`plugin-host/src/manifest.ts`) | **Parity** (`zn-plugin-sup::PluginManifest` + `PluginHostRuntime`) | Loads all 4 sample plugins (`word-count`, `quick-tags`, `highlight-export`, `mcp-tools`) and both flat and `installed/<id>` layouts. |
| **Permissions & `net.hosts` (`zn-plugin-sup`)** | Full 37 capabilities, 3 risk tiers, `grants.json`, install/upgrade diff | **Parity** (`grants.json`, `evaluate_permission_check`, `permission_state`, `match_net_host`, `diff_install_permissions`, ports `23119`/`23120` blocked) | Both stacks share the exact `zn-plugin-sup` evaluator derived from `manifest.schema.json`. |
| **`.cwasm` AOT Cache** | Per-machine cache under `<root>/cache/<cacheKey>/` | **Parity** (atomic `.cwasm` precompile + mtime freshness + safe host-only deserialization) | Lazily initializes Wasmtime 50.0.2 on first `.wasm` inspect/precompile/run. |
| **Component Model Execution (all 9 worlds)** | Full dynamic `Linker` + `Val <-> JSON` (`zhw.exe`, async tokio, epoch timeout) | **Parity (in-process sync + `ZhwBridge`)** (`WasmSandboxEngine::instantiate_component`, `ComponentInstanceHandle`, `ZhwBridge`) | Supports `plugin`, `plugin-minimal`, `plugin-core`, `plugin-library`, `plugin-extend`, `plugin-ui`, `plugin-reader`, `plugin-dialogs`, `plugin-mcp` + minimal WASI P2 stubs; fuel + `StoreLimitsBuilder` + import-call limits. |
| **`lifecycle` & `events`** | Full (`install`, `startup`, `shutdown`, `uninstall`, `main-window-load/unload`, `on-pref-changed`, `on-timer`, `on-locale-changed`, `on-permission-changed`) | **Core lifecycle parity** (`start_plugin` -> `startup`, `stop_plugin` -> `shutdown`, generic `call_component_export`) | `install`/`uninstall`/per-window hooks can be invoked via `call_component_export`. |
| **`prefs` (`prefs/<id>.json`)** | Full (`PrefStore`: user-only persistence, defaults never written, type-locked, 1000 keys / 64 KiB cap, `set-many` atomic, `get-app` allowlist) | **Parity** (`get_pref`, `has_user_pref`, `get_all_prefs`, `set_pref`, `set_many_prefs`, `clear_pref`, `reset_prefs`, `prefs/<id>.json`) | Enforces key regex, `bool`/`i32`/`text` types, default type-locking, 1000 keys / 64 KiB caps, and atomic writes. `prefs.get-app` requires `prefs.app-read`. |
| **`ui` & `ui-events` (`ui-tree.schema.json`)** | Full 40 node kinds, 30 events, 12 surfaces, `patchSet` + `resync`, dialogs/windows/toasts/popovers/canvas/webview/embed | **Schema & lowering parity** (`WitUiTree`, all 40 node kinds, 30 event kinds, 12 surfaces, `WitPatchSet` + `resync`, lowered to 9-node GPUI `PluginUiNode`) | Native GPUI renderer (`zn-ui-itempane`) renders the lowered `PluginUiNode` subset; rich widgets (`table`, `canvas`, `web-view`, `embed`, modal `open-dialog`, `open-window`) need GPUI view wiring. |
| **`extend` & `extend-handlers`** | Full (menus, sections, info rows, columns, row styles, virtual collections, toolbar, side panels, shortcuts, pref panes, tabs, banners, selection/nav, drag & drop) | **Partial** (manifest + runtime registration for menus, commands, sections, columns, pref panes, reader buttons; `ui-events` mounted for sections) | `on-column-values`, `on-menu-command`, `on-info-row-get/set`, virtual collections, banners, and drag/drop need `zn-ui-state` hooks. |
| **`reader`, `annotations`, `note-editor`, `reader-events`** | Full (`annotations.*`, `reader.*`, `note-editor.*`, 9 reader events, slots/menus/panels/overlays/link interceptors) | **Event & registration parity; API stubs** (`dispatch_reader_event` with all 9 `WIT_READER_EVENT_KINDS`, camelCase/kebab-case normalization, permission-gated `reader.register-listener` / `subscribe`) | Live `annotations.*` / `reader.get-state` / `note-editor.*` host handlers are permission-gated and return `unavailable` until wired to `zn-pdf-annot` / `zn-ui-reader`. |
| **`mcp` & `mcp-handler`** | Full (static `mcp.tools` + runtime `register-tool`/`unregister-tool`/`list-tools`, 64-tool cap, `mcp.expose` + user switch, `<short>__<name>`, HTTP `/mcp` bridge) | **Parity in runtime** (`register_mcp_tool`, `unregister_mcp_tool`, `set_mcp_exposed`, `list_exposed_mcp_tools`, `invoke_mcp_tool` -> `mcp-handler.on-mcp-call`) | Needs wiring into `zn-mcp` HTTP server to expose plugin tools to external MCP clients. |
| **`library`, `attachments`, `fulltext`, `schema`, `cite`, `translate`, `sync-control`, `data-utils`, `notifier`** | Full (`plugin-host/src/imports/*.host.ts` over HTTP to core) | **Capability-gated stubs** (`library.read`/`write` checked; returns `unavailable` until wired to in-process `zn-db`/`zn-search`/`zn-cite`/`zn-io`) | In `gpui-rs`, these can be bound zero-copy in-process directly to `zn-db` / `zn-ops` without HTTP hops. |
| **`net`, `fs`, `clipboard`, `shell`, `secrets`, `l10n`, `log`, `timers`, `app`, `util`** | Full (6 native Rust in `zhw` + TS host/zinc handlers) | **Core subset active** (`log`, `app`, `timers`, `prefs`, `permissions`, sandboxed `fs` `data`/`bundled`/`temp`, `net.hosts` guard); `net.send` HTTP, `clipboard`, `shell`, `secrets`, `l10n` Fluent formatting are stubbed/gated | `fs` enforces relative-path sandboxing and read-only `bundled` root; `net` enforces `zn-plugin-sup::match_net_host` and blocks local ports `23119`/`23120`. |

---

## Summary of Remaining Work for 100% Runtime Feature Parity in `gpui-rs`

1. **Wire `zn-db` / `zn-search` / `zn-ops` / `zn-pdf-annot` into `InProcessHostDispatcher`** so `library.*`, `fulltext.*`, `attachments.*`, `annotations.*`, `schema`, and `cite` answer live data zero-copy in-process.
2. **Wire `PluginHostRuntime::list_exposed_mcp_tools` & `invoke_mcp_tool` into `zn-mcp`** so AI agents connected to `gpui-rs` can call plugin MCP tools.
3. **Wire `PluginHostRuntime::start_plugin` & `call_component_export` in `zn-ui-state`** so enabled `.wasm` plugins auto-start on boot and respond to `extend-handlers` (columns, menus) and `reader-events`.
4. **Expand `zn-ui-itempane/src/plugin_view.rs`** to natively render additional `ui-tree.schema.json` node kinds (e.g. `callout`, `progress`, `select`, `tabs`, `table`, `code`).
