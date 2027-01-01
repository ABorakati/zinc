# Contributing

## Please read this first

Zinc is a fun side project that solved some of my own pain points. It is not run like a traditional open-source project:

- **I probably won't have time to maintain it in the usual way.** I may not be able to review every issue or pull request, or reply to them quickly, or at all.
- **There is no warranty.** I can't guarantee anyone's library, attachments or citations, and I can't offer support. Zinc writes to your Zotero data, so keep backups and test on a copy first. The licence ([Apache-2.0](LICENSE-APACHE)) says the same in legal terms: the software is provided "as is", without warranty of any kind.
- **Want to take it further?** If you are interested in taking Zinc forward and maintaining it properly as a true open-source project, please contact me through my GitHub profile, [@ABorakati](https://github.com/ABorakati).

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Zinc is licensed under the Apache License, Version 2.0 ([`LICENSE-APACHE`](LICENSE-APACHE)), as defined in the Apache-2.0 licence, without any additional terms or conditions.

## What a pull request needs

Reviews here happen in spare time, so a pull request has to arrive with its own evidence. Scale it to the change: a typo needs none of this, a new feature needs all of it. The [pull request template](.github/pull_request_template.md) has the same list to tick off.

1. **One change per pull request, and small changes with one goal together.** Several small steps towards the same thing, such as less work while Zinc is idle, are easier to review and test together than one by one. Say what a user notices, how you tested it, and what you did not test (for example "Linux only").
2. **An AI review by you, before you open it.** Have a current frontier model (the strongest Claude, GPT or Gemini model you can use) review the whole diff with the repository open, not only the changed lines. Ask it for wrong results, lost data, slow paths with a large library, other platforms, and missing tests. Fix what it finds or say why it is not a problem, and name the model in the pull request. You are responsible for the code, whoever or whatever wrote it.
3. **Zinc's own style and crates.** Look for an existing helper, component, theme colour or test fixture first, and match the file you are in. A second way to do something that already exists will be sent back. [`rust-policy.md`](.agents/rules/rust-policy.md) says which crate new code belongs in.
4. **No new dependency without a reason.** Use what the workspace already has. If you need a new crate, say what it does, why the standard library or an existing crate is not enough, its licence, how many crates it pulls in, what it adds to the program's size, and whether it works on `wasm32`. The same goes for a new feature flag of a large crate.
5. **Tests that fail without your change, and proof that the rest still passes.** Give the results of the whole test suite, and of the [proofs](#proofs) if you touch a rule or `unsafe` code that has one. See [Tests](#tests).
6. **Benchmarks for anything that could affect speed, memory or size,** also when that is not the goal of the change. See [Benchmarks](#benchmarks).
7. **Pictures for anything you can see.** See [Screenshots and recordings](#screenshots-and-recordings).
8. **All three systems and the browser edition.** Zinc runs on Windows, macOS, Linux and `wasm32`. Say which ones you ran it on. If you change a file in `gpui-rs/third_party/`, update its [README](gpui-rs/third_party/README.md).

### Tests

- Fixing a bug: add a test that fails before the fix and passes after it. Check both, and say so.
- Test what a user would notice, not how the code is wired. Cover the edges: empty, one, very many, right-to-left text, a read-only library, a cancelled dialog.
- **A change to a screen needs a UI test.** The tests in `gpui-rs/crates/zn-ui-tests/tests/` open the real app without a window and use real clicks, keys and scrolling. Add your file to `tests/ui.rs`, or it never runs. To run one file's tests:

  ```
  cargo nextest run --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests -E 'binary(ui) & test(/^table_columns::/)'
  ```

- **A parser, or anything that reads files, web pages or messages from outside, needs a fuzz target.** See [Fuzzing](#fuzzing).
- Citations: run the parity tests against `citeproc-js`. The Word add-in: run the real-Word tests (see [Testing](docs/developer-guide/testing.md)).
- Tests use `:memory:` or temporary folders. Never your own library, and never the network.

### Proofs

Tests show that some cases work. Where a mistake would lose data or corrupt memory, and the rule is small enough to state exactly, prove it for all cases:

- **`unsafe` code and SIMD (AVX2, NEON):** write a `// SAFETY:` comment with the reason, keep a plain version that every processor can run, choose the fast one at run time, test that both give identical results, and make the code run under [Miri](https://github.com/rust-lang/miri). If the bit arithmetic is not obvious, add a Z3 proof next to the others in `gpui-rs/scripts/verify_codebase_proofs.py`.
- **Rules with states, such as sync, merging, undo and the citation session:** state what must always hold ("a hand-edited citation is never overwritten"). There are Z3 proofs in the same script and [Verus](https://github.com/verus-lang/verus) models in `docs/spikes/`. If you change a rule that has a proof, change the proof too.
- Otherwise use a property test. A proof of code that is simple or changes often costs more than it gives.

```
uv run --with z3-solver python gpui-rs/scripts/verify_codebase_proofs.py
RUSTFLAGS="-C target-feature=+avx2" MIRIFLAGS="-Zmiri-disable-isolation -Zmiri-tree-borrows" cargo +nightly miri test --manifest-path core/native/Cargo.toml -p zn-search --lib semantic::simd
```

CI runs the proofs and Miri when the code they cover changes, and mutation tests on your diff: small deliberate mistakes that your tests should catch.

### Benchmarks

A change needs benchmarks when it touches code that runs in one of these places. If you think it makes no difference, a run that shows so is enough:

| What a user waits for | How to measure it |
|---|---|
| Opening Zinc, scrolling, selecting papers, typing in the search box | Windows: `bun scripts/ui-bench.ts --db big.sqlite old\zinc-gpui.exe new\zinc-gpui.exe --runs 5` ([more](docs/developer-guide/testing.md)). Linux: `gpui-rs/scripts/ui_perf_bench.py --compare` |
| Loading the library, search, duplicates, opening and searching a PDF, Reading View | `zinc-bench --synthetic 12000` |
| Start-up time, and memory right after the start | `zinc-bench --exe <zinc-gpui> --runs 5` |
| Memory while you work | `zinc-bench --memory <old> <new>`, see [Memory](#memory) |
| Citations and bibliographies, also in Word | `zinc-cite-bench` |
| Upgrading a library | `zinc-upgrade-bench` |
| Work while Zinc is idle | Wake-ups and processor time per second, with the window open and untouched |
| Anything else, such as sync or import | Time the action itself, and say how |

- Measure before and after on the same computer, with nothing else running, in an optimised build. Give the middle of at least five runs and the range, and the command you used.
- **Use a large library.** Much of what is instant with 50 items is slow with 12,000: `zinc-bench --synthetic 12000` makes one up. See [Running benchmarks](docs/developer-guide/building.md#running-benchmarks-zn-bench).
- Look for what got worse, not only for what got better. A change that makes something slower or bigger can still be right. Say so and give the numbers.
- A change that is only about speed needs a difference that a user could notice, or a clearly smaller load on the processor or the disk. Otherwise the simpler code stays.

#### Memory

Measure memory when a change keeps something for later (a cache, previews, images, open documents), starts a thread, a process or a connection, uses the graphics card, adds a dependency, or loads more of the library. The start alone does not show it: most memory is taken later, by PDFs.

One command measures the old and the new version, in optimised builds, and prints a table for the pull request:

```
cargo run --release --manifest-path gpui-rs/Cargo.toml -p zn-bench --bin zinc-bench -- --memory <old zinc-gpui> <new zinc-gpui> --runs 5
```

It makes up a library of 300 papers with PDFs of text and scanned PDFs, in a temporary folder. Zinc then presses its own keys, and the memory of all its processes is read at these points:

1. 10 seconds after the start.
2. After moving through 100 papers with the item pane open, and 10 seconds.
3. With a PDF open, after scrolling through it.
4. After opening and closing 10 PDFs, and 10 seconds. Then steps 2 to 4 again: the table says so if the numbers keep growing.

A run takes 2 to 3 minutes, so 5 runs of two versions take about half an hour. Keep the window of Zinc visible and leave the computer alone meanwhile. If a dialog opens, a paper is not selected, a PDF does not open or Zinc crashes, the command says so and prints no numbers. `--pdfs scanned` uses only scanned PDFs, and `--json <file>` saves the numbers of every run.

Zinc 0.9.7 and earlier cannot press their own keys, so the command refuses them. For those, or for something the command does not do, read the memory by hand: `Pss` and `Anonymous` in `/proc/<pid>/smaps_rollup` on Linux, `(Get-Process zinc-gpui).PrivateMemorySize64 / 1MB` on Windows, `footprint <pid>` on macOS.

- **Add up all processes** that your change starts, not only `zinc-gpui`, when you measure by hand.
- **Measure scanned PDFs alone too** (`--pdfs scanned`) if you touch pages or previews. Their pages take several times the memory of pages of text.
- **Name the graphics card.** The table has it. Its driver is part of the number and differs a lot between computers. A virtual machine or a remote screen often draws without the card, so its numbers cannot be compared with others.
- **Look at the window while you measure by hand.** A dialog such as **What's New** takes the key presses, and then nothing was tested.
- **Every cache needs a limit in bytes,** not only in the number of entries. Say what the limit is, and test that it holds.
- Memory that makes something faster can be worth it. Say what a user gains and what it costs, for example "previews appear at once, for 60 MB more".

### Screenshots and recordings

A change to the interface needs a picture before and after, in the light and the dark theme. Movement (scrolling, dragging, animation) needs a short GIF or video. Use demo papers (`zinc-gpui --demo`), never your own library. Any of these is fine:

- **You:** any screenshot or screen recorder.
- **Without a window:** the app can draw itself into image files. Copy the pattern of `headless_visual_showcase.rs`, or run it:

  ```
  ZN_SHOT_DIR=/tmp/zinc-shots cargo test --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test ui headless_visual_showcase -- --ignored
  ```

- **An agent:** let it use the running app with a tool such as [DeskDive](https://github.com/lymvista/DeskDive) or [agent-desktop](https://github.com/vercel-labs/agent-desktop). Such tools see your whole screen, so close anything private.

Put the pictures in the pull request, not in the repository.

## Changelog entries

For user-visible changes, add a bullet under `## [Unreleased]` in [`CHANGELOG.md`](CHANGELOG.md) under the appropriate [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/) heading (`Added`, `Changed`, `Deprecated`, `Removed`, `Fixed`, or `Security`). Start each bullet with a short bold label followed by a plain-language summary of the impact. Maintainers tag external contributors with their GitHub `@handle` and PR numbers inline and under `### Contributors` in both `CHANGELOG.md` and the GitHub release notes.

## Commit messages

Commits and pull request titles use [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/) (a convention originally introduced to Zinc by Andrea Alberti, @alberti42):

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

CI runs two primary workflows on pushes and pull requests: `.github/workflows/gpui-rs.yml` (pure-Rust GPUI desktop and WebAssembly) and `.github/workflows/ci.yml` (shared Rust core, Word add-in, and commit-message checks). Everything they run works locally too. Use **Cargo** and **Bun 1.5.0** only (no Node/npm). Run from the repo root.

This is the short version. The full developer guide (architecture, building, testing, database migrations, releasing) is in
[`docs/developer-guide/`](docs/developer-guide/README.md), and the user documentation in [`docs/`](docs/README.md). To read the docs with search
on this machine, run `bun run docs:dev` (or `bun run docs:preview`) from the repo root.

## Pure-Rust GPUI & core checks (primary)

```
# Pure-Rust GPUI workspace, with the UI tests. cargo-nextest (https://nexte.st) runs the tests in parallel: minutes instead of
# a quarter of an hour. It leaves out the slowest citation checks; NEXTEST_PROFILE=full runs them, and so does CI.
cargo nextest run --offline --manifest-path gpui-rs/Cargo.toml --workspace

# Pure-Rust property fuzz suite
cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test fuzz_rust

# Browser WebAssembly build check (stable Rust, wasm32-unknown-unknown)
cargo check --offline --manifest-path gpui-rs/Cargo.toml -p zn-gpui-web --target wasm32-unknown-unknown

# Shared Rust core and WASM core check
cargo nextest run --offline --manifest-path core/native/Cargo.toml --workspace --target-dir core/native/target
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

A fuzz test feeds random and broken input to the code and checks that a rule still holds. Zinc has two kinds:

- **Input fuzzing** (`gpui-rs/crates/zn-ui-tests/tests/fuzz_rust.rs`): importers, notes HTML/Markdown and its XSS sanitizer, BBT citekeys, bidirectional text and UTF-8 truncation, the layout editor, plugin ZIP/manifest installation, PDF parsing and annotations, file paths, and CSL formatting with Word citation clusters.
- **Interface fuzzing** (`gpui-rs/crates/zn-ui-tests/tests/stateful_ui_fuzz.rs`): random clicks, keys and commands in the whole app. It shortens a failing sequence to the few steps that matter.

When to add to them:

- **New parser, importer, file format or network message:** add a target next to the closest one in `fuzz_rust.rs`. Not crashing is the minimum. Also check a rule, such as "writing it out and reading it back gives the same thing", "the fast version gives the same answer as the plain one", or "the result never leaves the library folder".
- **New screen, dialog or command:** add its actions to `stateful_ui_fuzz.rs`.
- **A failure you found by fuzzing:** a failing run prints a `replay:` line with its seed. Put that line in the pull request, and add the input as an ordinary test.
- Before you open the pull request, run the targets your change touches with at least 5,000 cases, and say so.

```
# Pure-Rust fuzz suite (set ZN_FUZZ_RUNS and ZN_FUZZ_SEED to reproduce)
ZN_FUZZ_RUNS=5000 cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test fuzz_rust

# Random use of the whole app
ZN_UI_FUZZ_RUNS=60 ZN_UI_FUZZ_STEPS=40 ZN_UI_FUZZ_SEED=random cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test ui stateful_ui_fuzz::
```

The nightly workflow (`.github/workflows/fuzz-nightly.yml`) runs `fuzz-rust` with 5000 cases per property and uploads any failure seeds as an
artifact. The workflow also has a manual trigger (Actions tab, "Run workflow") with a runs and a seed field.
