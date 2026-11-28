# Zinc — Repository Guide for Coding Agents

Zinc is a pure-Rust, Zotero-compatible reference manager built on Zed's GPUI (`gpui-rs/` + `core/native/`), targeting Windows, Linux, macOS, and WebAssembly (`zn-gpui-web`) from a single UI codebase.

Detailed Rust workspace rules live in [`.agents/rules/rust-policy.md`](.agents/rules/rust-policy.md) and [`core/native/AGENTS.md`](core/native/AGENTS.md).

## Repository Layout
- `gpui-rs/` — Primary pure-Rust GPUI desktop & browser WebAssembly workspace (15 crates, self-contained assets in `gpui-rs/assets/`).
  - `crates/zn-gpui-app` — Native desktop executable (`zinc-gpui`, single OS process, zero Bun/Node runtime).
  - `crates/zn-gpui-web` — Browser & MV3 extension WASM edition (`gpui_web` + `gpui_wgpu` + `@sqlite.org/sqlite-wasm` + IndexedDB persistence).
  - `crates/zn-ui-{theme,state,chrome,list,itempane,reader,webview,settings}` — Modular UI crates (portable over `Box<dyn SqlBackend>`).
  - `crates/zn-cite-runtime`, `zn-wasm-runtime`, `zn-services` — In-process `hayagriva` + `rquickjs` CSL/translators, Wasmtime `zinc:plugin@0.1.0` host with Install/Uninstall, local HTTP/MCP/Connector/Sync services.
  - `crates/zn-ui-tests`, `zn-bench` — Headless E2E tests, Word/connector tests, pure-Rust property fuzz suite (`fuzz_rust`), and `--release` benchmarks.
- `core/native/` — Shared 20-crate pure-Rust core (`zn-base`, `zn-db`, `zn-search`, `zn-ops`, `zn-pdf` on `hayro 0.8`, `zn-pdf-annot`, `zn-cite`, `zn-notes`, `zn-io`, `zn-bbt`, `zn-zport`, `zn-sync`, `zn-connector`, `zn-mcp`, `zn-plugin-sup`, `zn-onnx`, `zn-core`, `zn-core-napi`, `zn-core-wasm`, `zn-connector-host`).
- `word/` — Microsoft Word COM add-in (`word/addin`, `word/sidebar`, `word/harness`) and Office.js task-pane add-in (`word/officejs`).
- `connector/` & `connector-host/` — Chrome/Edge MV3 browser connector and pure-Rust native-messaging host.
- `website/` & `docs/` — Astro documentation site (GitHub Pages at `https://aborakati.github.io/zinc/`) and user/developer guides.
- `core/` & `gpui-ui/` — Earlier TypeScript/Bun reference implementation, fuzz/compatibility tests, and legacy GPUIX frontend (kept alongside `gpui-rs/`).

## Common Commands
Use **Cargo** and **Bun** only (never Node, npm, or npx). Typecheck TypeScript packages with `bun check` (never `tsc`).

```powershell
# Pure-Rust GPUI desktop & WASM checks
cargo test --offline --manifest-path gpui-rs/Cargo.toml --workspace
cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test fuzz_rust
cargo check --offline --manifest-path gpui-rs/Cargo.toml -p zn-gpui-web --target wasm32-unknown-unknown

# Build browser & MV3 extension WASM bundles
./gpui-rs/scripts/build-wasm-app.ps1 -Release -Target web
./gpui-rs/scripts/build-wasm-app.ps1 -Release -Target extension

# Shared Rust core checks
cargo test --offline --manifest-path core/native/Cargo.toml --workspace --target-dir core/native/target
cargo check --offline --manifest-path core/native/Cargo.toml -p zn-core-wasm --target wasm32-unknown-unknown --target-dir core/native/target

# Website build (Astro + Pagefind)
cd website && ASTRO_TELEMETRY_DISABLED=1 bun --bun astro build

# Word add-in & Office.js tests
cd word/sidebar && bun check && bun test
cd word/officejs && bun test
```

## Non-Negotiable Invariants
- **Never open or modify `data/library.sqlite`** in tests, scripts, or benchmarks; always use `:memory:` or throwaway temp directories.
- **Keep `gpui-rs/` decoupled from `gpui-ui/`** — shared fonts, SVGs, demo PDF, and `sqlite-wasm` live in `gpui-rs/assets/`.
- **Preserve single-threaded stable `wasm32-unknown-unknown`** — do not introduce nightly `wasm_thread` or require COOP/COEP headers; keep `wasm-bindgen = "=0.2.127"`.
- **Plain-language user-facing copy** — avoid internal crate or architecture jargon in UI strings and user docs.
- **Conventional Commits** — `type(scope): subject`, <= 80 characters on the first line, no trailing period (see `CONTRIBUTING.md`).
- **Parallel subagents** — never run concurrent `cargo` commands against the same `--target-dir`; assign disjoint crates and run one unified `cargo test --workspace` at the end.
