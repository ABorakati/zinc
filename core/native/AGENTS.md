# Rust Workspace Policy (`core/native`)

This workspace follows the repository Rust policy in [`.agents/rules/rust-policy.md`](../../.agents/rules/rust-policy.md). Key rules for working inside `core/native/`:

- **Crate layering (strict DAG)**:
  - Layer 0: `zn-base` (`error`, `types`, `traits`, `schema`, `util`, `html`, pure `http` helpers — zero heavy deps)
  - Layer 1: `zn-io`, `zn-bbt`, `zn-cite` (`hayagriva`), `zn-pdf` (`hayro` isolated here), `zn-pdf-annot`, `zn-notes`, `zn-plugin-sup`, `zn-epub`, `zn-richtext`, `zn-speech`
  - Layer 2: `zn-db`, `zn-search`, `zn-ops`
  - Layer 3: `zn-sync`, `zn-zport`, `zn-connector`, `zn-mcp`
  - Layer 4: `zn-core` (thin re-export facade + `route_core_api`), `zn-core-wasm`, `zn-connector-host`
- **Dev profile & linker**: Keep `[profile.dev]` at `debug = 0`, `incremental = true`, `[profile.dev.package."*"]` at `opt-level = 2, debug = 0`, and `.cargo/config.toml` using `rust-lld` (`linker-flavor=lld-link`) on Windows MSVC. Do **not** commit `rustc-wrapper = "kache"` (breaks CI) and do **not** pass ad-hoc `RUSTFLAGS` or `CARGO_INCREMENTAL=0` during dev loops.
- **Fast iteration**: Test only the edited crate with `--lib`:
  ```powershell
  cargo test --offline --manifest-path core/native/Cargo.toml -p <crate> --lib --target-dir core/native/target
  ```
- **Integration gate**: Before finishing a change across crates, run both:
  ```powershell
  cargo test --offline --manifest-path core/native/Cargo.toml --workspace --target-dir core/native/target
  cargo check --offline --manifest-path core/native/Cargo.toml -p zn-core-wasm --target wasm32-unknown-unknown --target-dir core/native/target
  ```
- **Parallel agents**: Split work across disjoint crates without concurrent `cargo` invocations against `core/native/target`; run one unified workspace test pass after edits complete.
- **Invariants**: Keep `wasm32-unknown-unknown` clean, avoid raw byte slicing on `&str`, keep `PRAGMA busy_timeout = 10000` before migrations (`open_library`) and use `open_existing` for background connections, and never touch `data/library.sqlite`.
