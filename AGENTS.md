# Zinc — Repository Guide for Coding Agents

Zinc is a pure-Rust, Zotero-compatible reference manager built on Zed's GPUI (`gpui-rs/` + `core/native/`), targeting Windows, Linux, macOS, and WebAssembly (`zn-gpui-web`) from a single UI codebase.

Detailed Rust workspace rules live in [`.agents/rules/rust-policy.md`](.agents/rules/rust-policy.md) and [`core/native/AGENTS.md`](core/native/AGENTS.md).

## Repository Layout
- `gpui-rs/` — Primary pure-Rust GPUI desktop & browser WebAssembly workspace (self-contained assets in `gpui-rs/assets/`).
  - `crates/zn-gpui-app` — Native desktop executable (`zinc-gpui`, single OS process, zero Bun/Node runtime).
  - `crates/zn-gpui-web` — Browser & MV3 extension WASM edition (`gpui_web` + `gpui_wgpu` + `@sqlite.org/sqlite-wasm` + IndexedDB persistence).
  - `crates/zn-ui-{theme,state,chrome,list,itempane,reader,webview,settings}` — Modular UI crates (portable over `Box<dyn SqlBackend>`).
  - `crates/zn-cite-runtime`, `zn-wasm-runtime`, `zn-services` — In-process `hayagriva` + `rquickjs` CSL/translators, Wasmtime `zinc:plugin@0.1.0` host with Install/Uninstall, local HTTP/MCP/Connector/Sync services.
  - `crates/zn-cli` — `zinc`, the command line. It builds its commands from the MCP tool list at run time: never add a tool name to it.
  - `crates/zn-starter`, `zn-gpui-dll` — Windows packages only: the tiny `zinc-gpui.exe` that shows a window while Windows checks Zinc, and Zinc itself as `zinc_app.dll`, which it loads. `cargo run -p zn-gpui-app` stays one program; both run `zn_gpui_app::desktop::run`.
  - `crates/zn-ui-tests`, `zn-bench` — Headless E2E tests, Word/connector tests, pure-Rust property fuzz suite (`fuzz_rust`), and `--release` benchmarks.
- `core/native/` — Shared 23-crate pure-Rust core (`zn-base`, `zn-db`, `zn-search`, `zn-ops`, `zn-pdf` on `hayro 0.10`, `zn-pdf-annot`, `zn-ocr`, `zn-cite`, `zn-notes`, `zn-io`, `zn-bbt`, `zn-zport`, `zn-sync`, `zn-connector`, `zn-mcp`, `zn-plugin-sup`, `zn-epub`, `zn-richtext`, `zn-speech`, `zn-core`, `zn-core-wasm`, `zn-connector-host`, `zn-core-workspace-hack`).
- `word/` — Microsoft Word COM add-in (`word/addin`, `word/sidebar`, `word/harness`) and Office.js task-pane add-in (`word/officejs`).
- `connector-host/` — Windows native-messaging host registration scripts (`install.ps1`, `uninstall.ps1`) for the pure-Rust `zn-connector-host` binary.
- `website/` & `docs/` — Astro documentation site (GitHub Pages at `https://aborakati.github.io/zinc/`) and user/developer guides.
- `tools/plugin-kit/` — Plugin author tooling (build, manifest validation, permission prompt text, `.zplugin` packing, and a client for the `plugin_run` example of `zn-wasm-runtime` that runs built plugins in the real runtime). Used by the plugin skills, `plugin-api/`, and the website; depends only on `plugin-api/`.

## Common Commands
Use **Cargo** and **Bun** only (never Node, npm, or npx). Typecheck TypeScript packages with `bun check` (never `tsc`).

```powershell
# Pure-Rust GPUI desktop & WASM checks. Local test runs use cargo-nextest (parallel, one process per test;
# install the prebuilt binary from https://get.nexte.st into ~/.cargo/bin). gpui-rs/.config/nextest.toml leaves
# out the slow citeproc-js checks; NEXTEST_PROFILE=full runs them (do that after changing citation code).
# CI runs `cargo test`, which runs everything.
cargo nextest run --offline --manifest-path gpui-rs/Cargo.toml --workspace
cargo nextest run --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests -E 'binary(ui) & test(/^table_columns::/)'  # one UI test file
$env:NEXTEST_PROFILE='full'; cargo nextest run --offline --manifest-path gpui-rs/Cargo.toml -p zn-cite-runtime
cargo check --offline --manifest-path gpui-rs/Cargo.toml -p zn-gpui-web --target wasm32-unknown-unknown
./gpui-rs/scripts/dev-cranelift.ps1 build -p zn-gpui-app  # Opt-in nightly Cranelift dev build (isolated target dir; not for release, wasm, or timings)

# Build browser & MV3 extension WASM bundles
./gpui-rs/scripts/build-wasm-app.ps1 -Release -Target web
./gpui-rs/scripts/build-wasm-app.ps1 -Release -Target extension

# Shared Rust core checks
cargo nextest run --offline --manifest-path core/native/Cargo.toml --workspace --target-dir core/native/target
cargo test --offline --manifest-path core/native/Cargo.toml --workspace --doc --target-dir core/native/target  # doc tests (nextest skips them)
cargo check --offline --manifest-path core/native/Cargo.toml -p zn-core-wasm --target wasm32-unknown-unknown --target-dir core/native/target

# Website build (Astro + Pagefind)
cd website && ASTRO_TELEMETRY_DISABLED=1 bun --bun astro build

# Word add-in & Office.js tests
cd word/sidebar && bun check && bun test
cd word/officejs && bun test
cd word/sidebar && bun test/run-word-e2e.ts   # every real-Word suite, one hidden Word each (~4 min); see the file header
```

## Non-Negotiable Invariants
- **Never open or modify `data/library.sqlite`** in tests, scripts, or benchmarks; always use `:memory:` or throwaway temp directories.
- **Keep `gpui-rs/` self-contained** — shared fonts, SVGs, demo PDF, and `sqlite-wasm` live in `gpui-rs/assets/`.
- **Preserve single-threaded stable `wasm32-unknown-unknown`** — do not introduce nightly `wasm_thread` or require COOP/COEP headers; keep `wasm-bindgen = "=0.2.127"`.
- **Plain-language user-facing copy** — avoid internal crate or architecture jargon in UI strings and user docs.
- **Conventional Commits** — `type(scope): subject`, <= 80 characters on the first line, no trailing period (see `CONTRIBUTING.md`).
- **Parallel subagents (Paseo only)** — always spawn subagents through Paseo (`mcp_paseo_create_agent`) for visibility in the Paseo UI, never hidden harness-internal subagent tools (like `invoke_subagent`). Never run concurrent `cargo` commands against the same `--target-dir`; assign disjoint crates and run one unified `cargo nextest run --workspace` at the end.

## Where the rules live (one copy for every agent)
This file is the single source for Claude Code, Codex, Gemini / Antigravity (`agy`, Neon), oh-my-pi and any agent that reads `AGENTS.md`. Tool-specific names point here: `CLAUDE.md` and `GEMINI.md` only import this file (`@AGENTS.md`), and `.claude/rules`, `.claude/skills`, `.agent/`, `.omp/rules` and `.omp/skills` are local folder links into `.agents/` (not in git; make them after a clone with `pwsh -NoProfile -File scripts/link-agent-rules.ps1`). Edit only the files under `.agents/` and this file.
- `.agents/rules/` — detailed policies (Rust workspace: `rust-policy.md`).
- `.agents/skills/` — task skills (`zinc-plugin-create`, `zinc-plugin-port`); each `SKILL.md` says when to use it.
- `.agents/memory/` — learnings and decisions from past sessions, one fact per file, indexed in `MEMORY.md`. Read the index at the start of a task; add a file (and an index line) when you learn something non-obvious that the code and git history do not record.

## Learnings (short form; details in `.agents/memory/`)
- Commit straight to `main`; no feature branches unless the user says so.
- Before any release, install and look at the real packaged app; a difference between the test harness and the app is a bug.
- **Spawn subagents via Paseo only** (stated 2026-12-10; `.agents/memory/spawn-subagents-via-paseo.md`): always delegate via `mcp_paseo_create_agent` so every subagent is visible in Paseo, never internal `invoke_subagent`. Delegated work uses Paseo's `antigravity/gemini-4-neon` (unmodified `agy` CLI on the host, mode `full-access`; `.agents/memory/use-gemini-neon-subagents.md`) or `omp/anthropic/claude-sonnet-5-6` (mode `full`). Speed comes first: give each agent a small, disjoint slice (its own git worktree for the citeproc-rs fork) and a check that runs in seconds on its own build folder, so it can test its own fixes; agents never run git or jj, never build Zinc, never push. The main session merges and runs the full checks once per batch, with debug (dev-profile) builds only: never `--release` on this machine, because every change re-links each test program with link-time optimisation and one workspace test run took over an hour. CI runs the same tests in debug on Windows, macOS and Linux, and CI builds the release packages: run the `GPUI Native Rust` workflow by hand for installer artifacts, then install the CI-built installer and look at it before tagging. The real-Word suites run against a local debug build before pushing. Never choose an Antigravity model inside another harness (omp `antigravity-cli/*` or `google-antigravity/*`, Paseo `omp/antigravity-cli/...`), and never reword prompts to get past an Antigravity 429: Google's Terms ban that, and it got the user's Antigravity access disabled on 2026-12-02.
- The disk fills up: the shared Cargo target dir `C:\dev\cache\cargo-target` grows past 20 GB. Old `release/build/zn-*` folders can be deleted; Cargo rebuilds them.
- The UI tests are one test program (`binary(ui)`; run one file's tests with `-E 'binary(ui) & test(/^<module>::/)'`) plus `fuzz_rust`: each test program links the whole app, so one per file took over an hour in release. A new test file runs only once it is listed as `mod <file>;` in `tests/ui.rs`.
- Run local tests with cargo-nextest, not `cargo test` (measured 2026-12-05, debug, already built): `cargo test` runs the ~65 test programs one after another (about 17 minutes of tests in gpui-rs, 3 in core). nextest runs every test in parallel in its own process: gpui-rs 2.5 minutes (1,157 tests), core 2.2 minutes (1,210 tests). The default profile in `gpui-rs/.config/nextest.toml` leaves out the citeproc-js checks that take 20 s to 6 minutes each; `NEXTEST_PROFILE=full` runs them, and CI's `cargo test` always does.
- Use the code index (`codedb` / devnav) to find code; a recursive `grep` over this repo can take minutes.
