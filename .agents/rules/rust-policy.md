# Rust Policy for Zinc

Follow these rules for all Rust development in this repository (`gpui-rs/`, `core/native/`, `plugin-host-wasmtime/`, and legacy `gpui-ui/native/pdf/`).

## 1. Modular Crate Architecture (Never Grow a Monolith)

Zinc has two primary Rust workspaces that share a single pure-Rust desktop/web binary (`zinc-gpui` / `zn-gpui-web`) with **zero Bun or Node runtime** required at runtime:

### Shared Core Workspace (`core/native/`, 20 crates)
Keep `core/native/crates/` split along an acyclic layered DAG so edits recompile and relink only the touched crate (~1–3 s loops):
- **Layer 0 (`zn-base`)**: `error`, `types`, `traits`, `schema`, `util`, `html`, and pure `http` helpers. Zero heavy dependencies (no `rusqlite`, `hayro`, or `flate2`).
- **Layer 1 (pure leaf)**: `zn-io`, `zn-bbt`, `zn-cite` (`hayagriva` CSL), `zn-pdf` (`hayro-interpret`/`hayro-syntax`/`kurbo` isolated here), `zn-pdf-annot`, `zn-notes`, `zn-plugin-sup`, `zn-onnx`.
- **Layer 2 (storage, search, ops)**: `zn-db`, `zn-search`, `zn-ops`.
- **Layer 3 (independent features)**: `zn-sync`, `zn-zport`, `zn-connector`, `zn-mcp`.
- **Layer 4 (facade & targets)**: `zn-core` (thin re-export facade + `route_core_api`), `zn-core-napi` (legacy `zn_core.node`), `zn-core-wasm` (`wasm32-unknown-unknown`), `zn-connector-host` (`zotero-next-host.exe`).

Place new core logic in the matching focused crate (or a new leaf crate re-exported by `zn-core`). Do not add new feature modules directly inside `zn-core`.

### Pure-Rust GPUI App & WebAssembly Workspace (`gpui-rs/`, 15 crates)
Keep `gpui-rs/crates/` strictly layered on top of `core/native/crates/*` (direct zero-copy in-process Rust calls) and self-contained assets in `gpui-rs/assets/` (never depend on `gpui-ui/`):
- **Foundation & runtimes**: `zn-ui-theme` (Quiet Paper tokens, Lucide SVGs, bundled fonts), `zn-cite-runtime` (`citeproc-js` on embedded `rquickjs` by default, also running Zotero translators; on wasm32 citeproc-js runs on the page's JS engine via wasm-bindgen; pure-Rust `hayagriva` is the fallback), `zn-wasm-runtime` (embedded `wasmtime` `zinc:plugin@0.1.0` host + pure-Rust `.znplugin`/`.zip` installer/uninstaller), `zn-services` (local HTTP API, MCP server, Zotero Connector port, sync worker).
- **UI state & panes**: `zn-ui-state` (portable over `Box<dyn SqlBackend>`), `zn-ui-chrome`, `zn-ui-list`, `zn-ui-itempane`, `zn-ui-reader` (pure-Rust `hayro 0.8` renderer + Reading View), `zn-ui-webview` (`wry`), `zn-ui-settings`.
- **Targets & verification**: `zn-gpui-app` (`zinc-gpui` desktop executable), `zn-gpui-web` (`wasm32-unknown-unknown` browser & MV3 extension build mounting the exact `ZincApp`), `zn-ui-tests` (headless E2E, Word/connector, and pure-Rust property fuzz suite `fuzz_rust`), `zn-bench` (startup, search, PDF & memory benchmarks).

Keep desktop Zinc strictly **1 OS process** (`zinc-gpui`). For JS/TS legacy suites, Word sidebar, website, and scripts, use **Bun + Cargo only** (never Node, npm, or npx).

## 2. Build Profiles, Linker & Fingerprint Stability
- Keep `[profile.dev]` lean and fast in both `core/native/Cargo.toml` and `gpui-rs/Cargo.toml`:
  ```toml
  [profile.dev]
  debug = 0
  incremental = true

  [profile.dev.package."*"]
  opt-level = 2
  debug = 0
  ```
  Never revert to `debug = 2` (generates ~900 MB+ of PDBs and slows linking).
- Linker setup on Windows MSVC:
  - `core/native/.cargo/config.toml` uses `rust-lld` (`linker-flavor=lld-link`).
  - `gpui-rs/.cargo/config.toml` uses `scripts/win-link.cmd` (fast Windows MSVC linker wrapper for GPUI binaries).
  Both work on stable Rust without `-Z` flags and stay CI-safe.
- **Never commit `rustc-wrapper = "kache"`** to repo `.cargo/config.toml` (CI runners do not have `kache`). Keep `kache` machine-local (`~/.cargo/config.toml` or `RUSTC_WRAPPER`), and keep **one `RUSTC_WRAPPER` only** — never stack `kache`, `sccache`, and `cargo-steward` in the same environment (`bun run rust:doctor` checks for conflicts).
- **Do not flip ad-hoc `RUSTFLAGS`, `CARGO_INCREMENTAL=0`, or extra profiles during dev loops.** Changing flags busts Cargo fingerprints and duplicates artifacts across `target/`.

## 3. WebAssembly (`wasm32-unknown-unknown`) Rules
- `zn-gpui-web` and every shared crate in `core/native` + `gpui-rs` (`zn-ui-state` through `zn-gpui-app`) must continue compiling cleanly on **stable Rust** for `wasm32-unknown-unknown`.
- Keep `gpui_web = { package = "gpui_platform_web", version = "0.3.0", default-features = false }` (single-threaded `WebPlatform::new(false)`) so no nightly `wasm_thread` or COOP/COEP `SharedArrayBuffer` headers are required.
- Keep `wasm-bindgen`, `web-sys`, and `js-sys` pinned to match the installed `wasm-bindgen-cli` version (`=0.2.127` / `=0.3.104`).
- Gate native-only dependencies (`rusqlite`, `wasmtime`, `ureq`, `wry`, `rquickjs`, OS filesystem/process hooks) behind `#[cfg(not(target_arch = "wasm32"))]`.
- Embed all fonts and icons on `wasm32` in `zn-ui-theme/src/assets.rs` and avoid unbundled OS system font fallbacks.

## 4. Fast Feedback Loops & Parallel Agent Rules
- **Fast iteration & feature unification**:
  - `bacon.toml` provides background watch jobs (`bacon`, `bacon clippy`, `bacon nextest`, `bacon wasm`, `bacon core`, etc.).
  - Both workspaces use `cargo-hakari` (`zn-core-workspace-hack` and `zn-gpui-workspace-hack`, with `wasm32-unknown-unknown` in `.config/hakari.toml`) to unify dependency features across crates; after changing `Cargo.toml` dependencies, run `cargo hakari generate && cargo hakari manage-deps` in the edited workspace.
- Iterate on the single crate you edited with `--lib`:
  ```powershell
  cargo test --offline --manifest-path gpui-rs/Cargo.toml -p <crate> --lib
  cargo test --offline --manifest-path core/native/Cargo.toml -p <crate> --lib --target-dir core/native/target
  ```
- Run workspace, E2E/fuzz, and `wasm32` checks at integration/completion gates (not after every edit):
  ```powershell
  cargo test --offline --manifest-path gpui-rs/Cargo.toml --workspace
  cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test fuzz_rust
  cargo check --offline --manifest-path gpui-rs/Cargo.toml -p zn-gpui-web --target wasm32-unknown-unknown
  cargo test --offline --manifest-path core/native/Cargo.toml --workspace --target-dir core/native/target
  cargo check --offline --manifest-path core/native/Cargo.toml -p zn-core-wasm --target wasm32-unknown-unknown --target-dir core/native/target
  ```
- **Parallel subagents**: Never run concurrent `cargo` commands against the same `--target-dir` (they block on the Cargo build-dir lock). Assign strictly disjoint crates to parallel workers, have workers skip `cargo`, and run one unified `cargo test --workspace` once edits finish.

## 5. Disk Hygiene
- Prefer targeted cleans (`cargo clean --manifest-path gpui-rs/Cargo.toml -p <crate>`) over full cleans during active development.
- Run `bun run rust:clean` to inspect target directory sizes (`CARGO_TARGET_DIR`, `gpui-rs/target`, `core/native/target`) and pass `--apply` to prune stale `release/build/zn-*` folders or invoke `cargo-gc` / `cargo-steward` when installed (`cargo-gc` composes cleanly with `kache`).
- Once release artifacts are copied (`gpui-rs/dist/`, `core/native/zn_core.node`, `connector-host/dist/zotero-next-host.exe`), `target/` directories are disposable if disk space gets tight.
- Periodically check and prune unused `rustup` toolchains (`rustup toolchain list`).

## 6. Runtime, SQLite, Lints & Safety Invariants
- **Workspace lints & `clippy.toml`**: Both `gpui-rs/` and `core/native/` enforce `[workspace.lints.clippy]` (`undocumented_unsafe_blocks = "deny"`, `await_holding_lock = "deny"`, `dbg_macro = "deny"`, `todo = "warn"`), with `clippy.toml` exempting `.unwrap()`/`.expect()`/`println!` inside `#[cfg(test)]`.
- **Explicit `unsafe` & lint suppressions**: Every `unsafe` block requires a preceding `// SAFETY:` comment explaining the upheld invariant. New `#[allow(...)]` attributes should include `reason = "..."` (or prefer `#[expect(..., reason = "...")]`).
- **No new production panics or silent I/O drops**: Avoid `.unwrap()`, `.expect()`, `panic!()`, `dbg!()`, `todo!()`, and `let _ = <fallible_io>` in new production code; propagate errors with `?` (`thiserror` in core library crates, `anyhow` in app/service crates). Prefer borrowing (`&str`, `&[T]`) before reaching for `.clone()` or `Arc<Mutex<T>>`.
- **Hygiene & supply-chain checks**: Run `bun run rust:doctor` (toolchain & wrapper conflicts), `bun run rust:audit` (fast zero-compile scan of changed Rust files), and `cargo deny check` (configured in root `deny.toml` when `cargo-deny` is installed). Report missing optional tools honestly as degraded/skipped — never claim a skipped gate passed.
- **SQLite concurrency**: Always set `PRAGMA busy_timeout = 10000` *before* running migrations in `RusqliteBackend::open_library`. Background workers on an already-migrated library must use `RusqliteBackend::open_existing` and serialize concurrent DB writes rather than spawning unbounded connections.
- **UTF-8 safety**: Never byte-slice `&str` on untrusted text (XML, BibTeX, RIS, NBIB, HTML). Operate on `&[u8]` or verify `is_char_boundary` / `char_indices`.
- **Library safety**: Never open or modify `data/library.sqlite` in tests, benchmarks, or verification scripts; use `:memory:` or throwaway temp directories. A test program that sets no `ZN_CONFIG_DIR` / `ZN_DATA_DIR` gets a throwaway settings folder by itself (`zn_base::util::platform_dirs`); resolve every settings path through it.
