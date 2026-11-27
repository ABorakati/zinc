# Rust Policy for Zinc

Follow these rules for all Rust development in this repository (`core/native/`, `gpui-ui/native/pdf/`, `plugin-host-wasmtime/`).

## 1. Modular Crate Architecture (Never Grow a Monolith)
- Keep `core/native/crates/` split along an acyclic layered DAG so edits recompile and relink only the touched crate (~1–3 s loops):
  - **Layer 0 (`zn-base`)**: `error`, `types`, `traits`, `schema`, `util`, `html`, and pure `http` helpers. Zero heavy dependencies (no `rusqlite`, `hayro`, or `flate2`).
  - **Layer 1 (pure leaf)**: `zn-io`, `zn-bbt`, `zn-pdf` (isolates `hayro-interpret`/`hayro-syntax`/`kurbo` so unrelated crates never compile or link `hayro`).
  - **Layer 2 (storage, search, ops)**: `zn-db`, `zn-search`, `zn-ops`.
  - **Layer 3 (independent features)**: `zn-sync`, `zn-zport`, `zn-connector`, `zn-mcp`.
  - **Layer 4 (facade & targets)**: `zn-core` (thin re-export facade + `route_core_api`), `zn-core-napi` (`zn_core.node`), `zn-core-wasm` (`wasm32-unknown-unknown`), `zn-connector-host` (`zotero-next-host.exe`).
- Place new code in the matching focused crate (or a new leaf crate re-exported by `zn-core`). Do not add new feature modules directly inside `zn-core`.
- Keep `core/src/translate/` and `core/src/cite/` in JS/Bun for upstream Zotero compatibility.
- Keep desktop Zinc strictly **1 OS process**: `zn-core-napi` loads in-process in Bun and is embedded into the single desktop executable by `gpui-ui/scripts/build.ts`.
- Toolchain rule: **Bun + Cargo only** (never Node, npm, or npx).

## 2. Build Profiles, Linker & Fingerprint Stability
- Keep `[profile.dev]` in `core/native/Cargo.toml` lean and fast:
  ```toml
  [profile.dev]
  debug = 0              # or "line-tables-only" when debugging stack traces
  incremental = true

  [profile.dev.package."*"]
  opt-level = 2
  debug = 0
  ```
  Never revert to `debug = 2` (generates ~900 MB+ of PDBs and slows linking).
- Keep `rust-lld` enabled on Windows MSVC in `core/native/.cargo/config.toml`:
  ```toml
  [target.x86_64-pc-windows-msvc]
  linker = "rust-lld"
  rustflags = ["-C", "linker-flavor=lld-link"]
  ```
  This works on stable Rust without `-Z` flags and stays CI-safe.
- **Never commit `rustc-wrapper = "kache"`** to repo `.cargo/config.toml` (CI runners do not have `kache`). Keep `kache` machine-local (`~/.cargo/config.toml` or `RUSTC_WRAPPER`; `core/scripts/build-native.ts` detects it dynamically).
- **Do not flip ad-hoc `RUSTFLAGS`, `CARGO_INCREMENTAL=0`, or extra profiles during dev loops.** Changing flags busts Cargo fingerprints and duplicates `.rlib`/`.rmeta`/test binaries across `target/`.

## 3. Fast Feedback Loops & Parallel Agent Rules
- Iterate on the single crate you edited with `--lib` (skips doc-tests and unrelated crates):
  ```powershell
  cargo test --offline --manifest-path core/native/Cargo.toml -p <crate> --lib --target-dir core/native/target
  ```
- Run the full workspace and `wasm32` checks at integration/completion gates (not after every edit):
  ```powershell
  cargo test --offline --manifest-path core/native/Cargo.toml --workspace --target-dir core/native/target
  cargo check --offline --manifest-path core/native/Cargo.toml -p zn-core-wasm --target wasm32-unknown-unknown --target-dir core/native/target
  ```
- **Parallel subagents**: Never run concurrent `cargo` commands against the same `--target-dir` (they pile up behind the Cargo build-dir lock). Assign strictly disjoint crates to parallel workers, have workers skip `cargo`, and run one unified `cargo test --workspace` once edits finish.

## 4. Disk Hygiene
- Prefer targeted cleans (`cargo clean --manifest-path core/native/Cargo.toml -p <crate>`) over full cleans during active development.
- Once release artifacts are copied (`core/native/zn_core.node`, `connector-host/dist/zotero-next-host.exe`), `core/native/target` is disposable if disk space gets tight.
- Periodically check and prune unused `rustup` toolchains (`rustup toolchain list`).

## 5. Runtime, SQLite & Safety Invariants
- **SQLite concurrency**: Always set `PRAGMA busy_timeout = 10000` *before* running migrations in `RusqliteBackend::open_library`. Background workers on an already-migrated library must use `RusqliteBackend::open_existing` and serialize concurrent DB writes rather than spawning unbounded connections.
- **UTF-8 safety**: Never byte-slice `&str` on untrusted text (XML, BibTeX, RIS, NBIB, HTML). Operate on `&[u8]` or verify `is_char_boundary` / `char_indices`.
- **Portable core**: Every crate in `zn-core` must continue compiling cleanly for `wasm32-unknown-unknown` (`rusqlite` and OS filesystem/process hooks belong behind `#[cfg(not(target_arch = "wasm32"))]`).
- **Library safety**: Never open or modify `data/library.sqlite` in tests or verification scripts; use `:memory:` or throwaway temp directories.
