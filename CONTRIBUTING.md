# Contributing

## Please read this first

Zinc is a fun side project that solved some of my own pain points. It is not run like a traditional open-source project:

- **I probably won't have time to maintain it in the usual way.** I may not be able to review every issue or pull request, or reply to them quickly, or at all.
- **There is no warranty.** I can't guarantee anyone's library, attachments or citations, and I can't offer support. Zinc writes to your Zotero data, so keep backups and test on a copy first. The licences ([MIT](LICENSE-MIT) and [Apache-2.0](LICENSE-APACHE)) say the same in legal terms: the software is provided "as is", without warranty of any kind.
- **Want to take it further?** If you are interested in taking Zinc forward and maintaining it properly as a true open-source project, please contact me through my GitHub profile, [@ABorakati](https://github.com/ABorakati).

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Zinc is dual-licensed under the MIT License ([`LICENSE-MIT`](LICENSE-MIT)) and the Apache License, Version 2.0 ([`LICENSE-APACHE`](LICENSE-APACHE)), as defined in the Apache-2.0 licence, without any additional terms or conditions.

## Changelog entries

For user-visible changes, add a bullet under `## [Unreleased]` in [`CHANGELOG.md`](CHANGELOG.md) under the appropriate [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/) heading (`Added`, `Changed`, `Deprecated`, `Removed`, `Fixed`, or `Security`). Start each bullet with a short bold label followed by a plain-language summary of the impact.

## Commit messages

Commits and pull request titles use [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/) (a convention originally introduced to Zinc by Andrea Alberti):

```text
type(scope): concise summary

Optional body paragraph after a blank line.
```

The scope is optional (`type: summary` is valid). Examples:

```text
feat(gpui-rs): add keyboard navigation for collection tree
fix(word): avoid freezing Word on circular tracked-changes ranges
docs: update macOS and Linux installation steps
```

Enforced rules (checked by [`scripts/commit-lint.ts`](scripts/commit-lint.ts) in CI for every PR title and commit):

- **Type**: lowercase, one of `build`, `chore`, `ci`, `docs`, `feat`, `fix`, `perf`, `refactor`, `revert`, `style`, `test`. Append `!` before `:` to mark a breaking change (or include a `BREAKING CHANGE: <description>` footer).
- **Scope** (optional): lowercase letters, digits, `.`, `_`, `/`, or `-`.
- **Subject**: single space after `:`, non-empty, no trailing period (ellipses `...` are allowed).
- **Line lengths**: header ≤ 80 characters; body lines ≤ 100 characters (URLs, fenced code blocks, markdown reference links, and git trailers are exempt).
- **Spacing**: separate the header from any body/footer with a blank line.
- **Exemptions**: git-generated `Merge …`, `Revert "…"`, `fixup!`, `squash!`, and `amend!` commits skip validation.

### Optional local `commit-msg` hook

To run the validator locally before commits reach CI, point Git at [`.githooks`](.githooks) once per clone:

```
git config core.hooksPath .githooks
```

Disable it anytime with `git config --unset core.hooksPath`. When enabled, invalid messages are rejected (Git leaves your draft in `.git/COMMIT_EDITMSG`), `git commit --no-verify` bypasses the hook for a single commit, and if `bun` is not on `PATH` the hook prints a notice and allows the commit. Setting `core.hooksPath` overrides `.git/hooks`, so move any personal hooks you still want into `.githooks`.

## Running the CI checks locally

CI runs two primary workflows on pushes and pull requests: `.github/workflows/gpui-rs.yml` (pure-Rust GPUI desktop and WebAssembly) and `.github/workflows/ci.yml` (shared Rust core, Word add-in, and commit-message checks). Everything they run works locally too. Use **Cargo** and **Bun 1.4.5** only (no Node/npm). Run from the repo root.

This is the short version. The full developer guide (architecture, building, testing, database migrations, releasing) is in
[`docs/developer-guide/`](docs/developer-guide/README.md), and the user documentation in [`docs/`](docs/README.md). To read the docs with search
on this machine, run `bun run docs:dev` (or `bun run docs:preview`) from the repo root.

## Pure-Rust GPUI & core checks (primary)

```
# Pure-Rust GPUI workspace (15 crates, includes headless E2E and Word/connector tests)
cargo test --offline --manifest-path gpui-rs/Cargo.toml --workspace

# The UI tests are one test program (run one file's tests with `ui <module>::`, e.g. `ui table_columns::`)
cargo test --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test ui

# Pure-Rust property fuzz suite (8 targets)
cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test fuzz_rust

# Browser WebAssembly build check (stable Rust, wasm32-unknown-unknown)
cargo check --offline --manifest-path gpui-rs/Cargo.toml -p zn-gpui-web --target wasm32-unknown-unknown

# Shared 20-crate Rust core and WASM core check
cargo test --offline --manifest-path core/native/Cargo.toml --workspace --target-dir core/native/target
cargo check --offline --manifest-path core/native/Cargo.toml -p zn-core-wasm --target wasm32-unknown-unknown --target-dir core/native/target

# Optional, nightly: faster debug builds with Cranelift (not for release, wasm or timings; see docs/developer-guide/building.md)
./gpui-rs/scripts/dev-cranelift.ps1 build -p zn-gpui-app
```

## One-time setup (Bun / Word checks)

```
cd word/shared  && bun install --frozen-lockfile     # citeproc for the code both Word add-ins share
cd word/sidebar && bun install --frozen-lockfile
```

`core/vendor/` and the root `vendor/` are git-ignored. A fresh checkout needs:

```
bash scripts/zinc-vendor.sh fetch    # Zotero translators etc., pinned commits (skips if already there)
```

## The Bun & Word checks

```
# Word sidebar: typecheck, tests (the live Word COM tests skip unless ZN_WORD_E2E=1)
cd word/sidebar && bun check && bun test

# Word Office.js add-in tests
cd word/officejs && bun test

# Word, in a real invisible Word (Windows; needs a built harness and test Zinc; about 4 minutes; see docs/developer-guide/testing.md)
cd word/sidebar && bun test/run-word-e2e.ts

# Word add-in (.NET Framework 4.8). -o keeps it out of word/dist.
dotnet build word/addin/ZoteroNextWord.csproj -c Release -nologo -v q -o "$TEMP/addin-out"
```

Typecheck with `bun check`, not `tsc`.

## Fuzzing

Zinc runs a **pure-Rust property fuzz suite** (`gpui-rs/crates/zn-ui-tests/tests/fuzz_rust.rs`, 8 targets covering importers, notes HTML/Markdown and its XSS sanitizer, BBT citekeys, bidirectional text and UTF-8 truncation, the layout editor, plugin ZIP/manifest installation, PDF parsing and annotations, and CSL formatting with Word citation clusters).

```
# Pure-Rust fuzz suite (set ZN_FUZZ_RUNS and ZN_FUZZ_SEED to reproduce)
ZN_FUZZ_RUNS=1000 cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test fuzz_rust
```

The nightly workflow (`.github/workflows/fuzz-nightly.yml`) runs `fuzz-rust` with 5000 cases per property and uploads any failure seeds as an
artifact. The workflow also has a manual trigger (Actions tab, "Run workflow") with a runs and a seed field.
