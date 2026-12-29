# Testing

Zinc's CI runs the primary pure-Rust workspaces (`gpui-rs/` and `core/native/`) with cargo-nextest and runs doctests separately with `cargo test --doc`. The TypeScript core compatibility suite, Word sidebar/Office.js suites, and legacy `gpui-ui` frontend run under Bun's test runner (never Node). Typecheck TypeScript packages with `bun check`, not `tsc`.

The Rust commands run in CI (`.github/workflows/gpui-rs.yml`, `.github/workflows/ci.yml`, and `.github/workflows/fuzz-nightly.yml`). For the Bun suites, set up first as described in [Building](building.md): `bun install --frozen-lockfile` in `core`, `word/sidebar` and `gpui-ui`, `cargo run --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --bin zinc-vendor -- fetch`, and the fulltext placeholder file.

## The checks

### Pure-Rust GPUI & shared core (primary)

| Project | Command | Notes |
| --- | --- | --- |
| `gpui-rs` workspace | `cargo test --offline --manifest-path gpui-rs/Cargo.toml --workspace` | All 36 crates: UI crates, `zn-chat-*`, `zn-services`, `zn-http-server`, PDF reader, Wasmtime plugins, E2E workflows (`zn-ui-tests`), Word/connector checks |
| `gpui-rs` UI tests | `cargo test --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test ui` | One test program for every UI test (`tests/ui.rs` declares each file as a module). Each test program links the whole app, so one program per file took over an hour in release. Run one file's tests by its module name: `... --test ui table_columns::` |
| `gpui-rs` fuzz suite | `cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test fuzz_rust` | 8 deterministic pure-Rust fuzz targets (`ZN_FUZZ_RUNS`, `ZN_FUZZ_SEED`); the only other test program in `zn-ui-tests`. Import/export and Word field fuzz targets are the `fuzz_parity` modules of `zn-wasm-runtime` and `zn-services` |
| Citation engine parity | `cargo test --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-cite-runtime --test citeproc_parity -- --nocapture` | Formats the same documents with citeproc-js and citeproc-rs through the session API and fails on a difference not listed as known (`citeproc_parity.rs`). Needs `citeproc_commonjs.js`; with `CI` set it fails instead of skipping |
| `zn-gpui-web` (WASM) | `cargo check --offline --manifest-path gpui-rs/Cargo.toml -p zn-gpui-web --target wasm32-unknown-unknown` | Verifies the browser & MV3 extension build on stable Rust (or `./gpui-rs/scripts/check-wasm.ps1`) |
| `zn-bench` | `cargo run --release --manifest-path gpui-rs/Cargo.toml -p zn-bench --bin zinc-bench -- --db <db-copy>` | Reproducible startup, search, PDF rasterization, Reading View reflow & memory benchmarks. `--bin zinc-cite-bench` compares the citation engines (see [Building](building.md#running-benchmarks-zn-bench)) |
| `core/native` workspace | `cargo test --offline --manifest-path core/native/Cargo.toml --workspace --target-dir core/native/target` | All 25 shared Rust core crates (`zn-db`, `zn-search`, `zn-pdf`, `zn-cite`, `zn-sync`, `zn-mcp`, ...) |
| `zn-core-wasm` | `cargo check --offline --manifest-path core/native/Cargo.toml -p zn-core-wasm --target wasm32-unknown-unknown --target-dir core/native/target` | Ensures the shared core stays portable to `wasm32` |

### Bun, Word & legacy checks

| Project | Command | Notes |
| --- | --- | --- |
| `core` | `cd core && bun check && bun test --timeout 30000` | Includes the quick TypeScript fuzz suite |
| `gpui-ui` (legacy) | `cd gpui-ui && bun check && bun test --timeout 30000` | Legacy Bun/GPUIX logic and component tests; no app is started |
| `gpui-ui` UI harness (legacy) | `cd gpui-ui && bun run test:ui` | Legacy packaged app driven with real input (Windows and macOS). See [The legacy UI harness](#the-ui-harness) |
| `word/sidebar` | `cd word/sidebar && bun check && bun test` | Live Word COM tests (`word-e2e*.test.ts`, `word-track.test.ts`, `mcp-e2e.test.ts`) skip unless `ZN_WORD_E2E=1`; see [Word with real Word](#word-with-real-word) |
| `word/officejs` | `cd word/officejs && bun test` | Cross-platform Office.js host and citation formatting tests |
| `word/addin` | `dotnet build word/addin -c Release -nologo -v q -o "$TEMP/addin-out"` | `-o` keeps the build out of `word/dist` |
| `word/start-test` | `dotnet build word/start-test -c Release -nologo -v q -o "$TEMP/start-test"`, then `"$TEMP/start-test/ZincStartTest.exe"` | How the add-in starts Zinc, against a stand-in for `zinc-gpui.exe`. Windows only; needs neither Word nor Zinc |
| `connector-host` | `cd connector-host && bun run build && bun test` | Not in CI; the test needs the compiled exe |

The Rust and Bun commands work on Windows, Linux, and macOS, apart from `word/addin`, live Word COM tests, and `connector-host`, which are Windows only. The `--timeout 30000` matters on a cold Windows machine: a few translator tests copy about 750 files and exceed Bun's 5 s default.

`core/package.json` still has a `typecheck` script that calls `bunx tsc --noEmit`; use `bun check` instead, as CI does.

## Where tests live

| Location | What |
| --- | --- |
| `gpui-rs/crates/*/src/**` | Unit tests across all 36 pure-Rust GPUI workspace crates |
| `gpui-rs/crates/zn-ui-tests/tests/` | Every UI test as a module of `ui.rs` (for example `end_to_end_workflows.rs`, and `connectors_and_wasm.rs` for the browser connector against the running app), plus the 8-target pure-Rust fuzz suite (`fuzz_rust.rs`) as its own program. Tests that need no window live with the crate they test; the Word and connector HTTP contract is in `gpui-rs/crates/zn-services/tests/extension_sync_e2e/` |
| `gpui-rs/crates/zn-cite-runtime/tests/` | `citeproc_parity.rs` (citeproc-js against citeproc-rs, with the list of known differences), `rs_session_equivalence.rs`, `rs_session_timing.rs`, `session_equivalence.rs`, and the style fixtures under `fixtures/` |
| `core/native/crates/*/src/**` | Unit and integration tests for all 25 shared Rust core crates (`zn-db`, `zn-search`, `zn-ops`, `zn-pdf`, `zn-cite`, `zn-sync`, `zn-zport`, `zn-mcp`, ...) |
| `core/test/**/*.test.ts` | Core unit and integration tests, one folder per area (`sync/`, `websync/`, `translate/`, `cite/`, `connector/`, `mcp/`, `zport/`, `update/`, ...) and top-level files such as `migrations.test.ts`, `api.test.ts`, `server.test.ts` and `item-index.test.ts` |
| `core/test/fixture.ts` | Helpers that create a temporary library and insert items and attachments |
| `core/test/fuzz/` | TypeScript property-based tests (fast-check) |
| `gpui-ui/src/**/*.test.ts` | Legacy GPUIX pure-logic tests (`*.fuzz.test.ts` for fuzzed ones) |
| `word/sidebar/test/` | Sidebar, field-code, agent, and live Word COM end-to-end / Track Changes / tables / formatting-comparison tests (`word-e2e*.test.ts`, `word-track.test.ts`), the runner `run-word-e2e.ts`, and the 200-citation timing fixtures in `fixtures/` |
| `word/officejs/test/` | Office.js task-pane host and formatting tests |
| `connector-host/test/` | Native-messaging host tests |

`core/bunfig.toml` preloads `core/test/tmp-preload.ts`. It points `os.tmpdir()` at one per-run folder under `%TEMP%` (`zn-test-run-<pid>-<time>`) and removes it afterwards, plus the folders of earlier runs whose process has ended, because several tests make large library copies. Tests only use temporary folders and databases, never your library, and never the network. The HTTP tests start their own server on a free port.

## Skip rules

Tests that depend on something a fresh clone does not have skip themselves.

| Missing piece | Tests that skip |
| --- | --- |
| `core/vendor/fulltext-wasm/fulltext.wasm` (empty or smaller than 1 KiB counts as missing) | `core/test/fulltext/*`, the Find Full Text engine tests |
| `vendor/document-worker/build/worker.js` | `core/test/extract` and "retrieve metadata for PDFs" in `core/test/additems` |
| `ZN_TEST_ZOTERO_DIR` not set (opt-in; a Zotero data folder, used as a copy) | The zotero-db writer tests |
| `ZN_TEST_ZOTERO_DIR` or `ZN_TEST_LIBRARY` not set (opt-in; used as copies) | The real-copy sync test (`core/test/sync/integration.test.ts`) |
| `process.env.CI` set | The 30k-item performance tests (`core/test/perf.test.ts`, `api-perf.test.ts`) |
| `ZN_WORD_E2E=1` not set | `word/sidebar/test/word-e2e.test.ts` (starts a private invisible Word) |

The first two rules are in `core/test/needs.ts`. To see what a CI machine sees, run with `USERPROFILE` pointed at an empty folder.

## Fuzzing

Zinc has two complementary fuzz suites:

1. **Pure-Rust property fuzz suite** (`gpui-rs/crates/zn-ui-tests/tests/fuzz_rust.rs`): 8 deterministic, seed-replayable targets: importers and format detection, notes HTML/Markdown conversion and the XSS sanitizer, Better BibTeX formulas and citekeys, bidirectional text and UTF-8 truncation, the layout editor and responsive panes, plugin ZIP/manifest/permission handling, PDF parsing and annotations, and `hayagriva` CSL formatting with Word citation clusters.
   ```
   ZN_FUZZ_RUNS=1000 cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test fuzz_rust
   ```
2. **TypeScript fast-check fuzz suite** (`core/test/fuzz/*.fuzz.test.ts`, plus `gpui-ui/src/**/*.fuzz.test.ts`): feeds random and mutated input to importers, zip handling, Word field codes, the Better BibTeX formula parser, sync apply, the HTTP API, and the saved-search compiler. The full table is in `core/test/fuzz/README.md`. It runs inside `bun test` with about 150 cases per property and a random seed per run.

| Variable | Effect |
| --- | --- |
| `ZN_FUZZ_RUNS` | Cases per property / target (default ~150 in TS, 200 in Rust) |
| `ZN_FUZZ_SEED` | Fixed starting seed (TS: default random; Rust: a fixed seed locally, a fresh one when `CI` is set) |
| `ZN_FUZZ_PATH` | With a seed (TypeScript), replays one shrunk counterexample |
| `ZN_FUZZ_CASE` | With a seed (Rust), replays one case index |

```
cd core
bun test test/fuzz                       # normal
ZN_FUZZ_RUNS=5000 bun test test/fuzz     # long run
```

A failing TypeScript property prints `[fuzz] FAILED <name>`, the shrunk counterexample and a `replay:` line:

```
ZN_FUZZ_SEED=123 ZN_FUZZ_PATH="4:2:1" bun test core/test/fuzz/<file> -t "<property name>"
```

Run that line (with the real file and property name) to reproduce exactly the failing case. After fixing the bug, add the shrunk input as a plain `test()` in the same file so it stays covered without the fuzzer. A case that runs longer than its time box (3 s by default) fails; that is how hangs and quadratic blow-ups are caught.

## The UI harness

`cd gpui-ui && bun run test:ui` is how a change to the interface is tested. It drives the app as people get it and sends it real input: clicks go through hit testing, keys through focus and key dispatch. So it catches what component tests cannot, such as a row that is drawn but ignores clicks.

On Windows the default is the **packaged app**: the AOT build in `out/package-aot/zinc-gpui/`, with the renderer that ships. The harness builds the package first when anything it is made from (`src/`, `patches/`, `assets/`, the lock file, the renderer addon) is newer than it (`test/ui/appPackage.ts`), then starts it per scenario with automation on (`ZN_AUTOMATION=stdio`, `src/automation.ts`) and talks to it over its standard input and output. A scenario marked `inProcessOnly: "<reason>"` needs what only the in-process mode has (the test renderer's own calls, such as page geometry in the reader); in the default run it runs in-process instead, and the summary counts it apart.

```
bun run test:ui                     # everything, on the packaged app (built first if it is out of date)
bun run test:ui edit                # scenarios whose file or name contains a word
bun run test:ui --list              # what there is
bun run test:ui --jobs 4 --out dir  # parallel processes (default half the cores, 2 to 8), where the evidence goes
bun run test:ui --no-build          # the package as it is, even if it is older than its sources
bun run test:ui --app <exe>         # another package; inProcessOnly scenarios are skipped
bun run test:ui --in-process        # the app inside each scenario's process on GPUI's test renderer (CI, and the default on macOS)
```

The app opens a real window per scenario. On Windows the harness opens them on a hidden desktop of their own (`test/ui/background.ts`): the packaged app starts itself again on that desktop, with every thread and child process there, and ends when the harness does. So a run shows nothing and never takes the focus, and you can keep working meanwhile. A watchdog fails the run if a window of the test app ever appears on your screen. `--show` puts them on screen to watch. On macOS they are on screen.

A whole default run that passes (nothing failed or skipped) is recorded next to the package, in `out/package-aot/ui-pass.json` (its version and the exe's hash). `scripts/release.ts` refuses to sign or publish a Windows installer unless that record is of the installer's version and of the package beside it, unchanged since; `--skip-ui-gate` overrides it and says so.

Every scenario gets a process of its own, a made-up library (`test/ui/library.ts`), its own user folders and an in-memory clipboard. It fails when an assertion fails, when the app logs an error, or when anything tries to reach the network or start a program (`test/ui/fences.ts`). A failure leaves `result.json` (the steps and the error), `screen.txt` (the painted text) and `failure.png` in `out/ui-test/<file>/<scenario>/`.

Scenarios are in `gpui-ui/test/ui/scenarios/*.ui.ts`:

```ts
scenario("a field left for another item is saved to its own item", async (ui) => {
	await ui.click(T.authors, { area: "list" });
	await ui.clickField("Volume");
	await ui.replace("77");
	await ui.click(T.neighbour, { area: "list" });
	await ui.expect("the saved volume", async () => (await ui.saved(T.authors)).volume, "77");
});
```

Rules for writing one:

- Do the action under test as a user does (`click`, `press`, `type`, `drag`). The store and the API are for set-up and for reading results.
- Assert the effect (what was saved, selected or painted), and see the scenario fail without the fix it guards.
- In-process it runs on the `@gpuix/native` addon installed in `node_modules`; the default run uses the one built into the package. Keep a scenario working in both modes: read state through `ui.*` (async), the store's allowlisted calls (`ui.store.*`, `ZN_METHODS` in `src/automation.ts`) and the core's API (`ui.api`), not through `ui.renderer` or module imports, which exist in-process only.
- A bug that waits for a decision keeps its scenario, with `knownBug: "<why it waits>"`. The run reports it, and fails once it passes, so that the mark comes off.

The harness needs `zn_pdf` (see [Building](building.md)) and, for reading mode, `vendor/document-worker`. It does not exist for Linux, and it does not test what only a real window has: the title bar, dragging out to other programs, web views, printing and the system's dialogs. The browser build has its own checks (`gpui-ui/web/*-check.ts`).

GPUIX is patched (`gpui-ui/patches`): as published, rows that a list reorders can stop taking clicks. `src/ui/reconcile.test.tsx` fails if the patch is lost when GPUIX is upgraded.

## Headless screenshot scripts

The GPUI app can be rendered without starting the app. GPUIX's test renderer opens a window while it runs (these scripts do not hide it; the UI harness does). That renderer (`createTestRoot()` from `@gpuix/solid/testing`) draws, and `renderer.captureScreenshot(path)` writes a PNG, about 1440 by 881 pixels whatever size you ask for. The scripts are `gpui-ui/scripts/shot-*.tsx`; run them from `gpui-ui/`:

```
bun scripts/shot-hello.tsx out.png        # smoke test
bun scripts/shot-app.tsx out.png          # the whole app
bun scripts/shot-settings.tsx             # Settings
bun scripts/shot-update.tsx [light]       # the auto-update UI against a fake feed
ZN_URL=<core on a library COPY> bun scripts/shot-reveal.tsx [table|cards] [stay] [direct]   # "Open in Zinc"
```

`shot-reveal.tsx` checks `store.revealItem` (see [Architecture](architecture.md#open-in-zinc-showing-an-item-from-outside-the-app)) on an item with no file. It picks the item 600 rows down My Library, so it is far off screen. By default it starts in a collection with a search typed and expects the app to switch to My Library, clear the search, select the item and scroll its row into view. It prints the checks (`found`, `view`, `filter`, `selected`, `focusIndex`, `rowShown`), the list's scroll anchor and the scroll request, and saves a screenshot. `table` (default) or `cards` picks the list; `stay` starts in My Library instead, so the item is only far down; `direct` also makes a direct `scrollToItem` call afterwards and prints where the list ends up. Preferences go to a throw-away file.

The shell scripts share `gpui-ui/scripts/shell-shot-lib.tsx` (boot the app in the test renderer, settle, click, capture) and `_shell-env.ts`. `ZN_SHOTS=<dir>` sets the output folder (without it the scripts fall back to a fixed default folder, so set it). Each run points `ZN_UI_STATE` at a throw-away file so your real preferences are not touched. Scripts that need data talk to a core at `ZN_URL` serving a copy of a library; some scripts (for example `shot-item-actions.tsx`) write to that library, so always use a `VACUUM INTO` copy. These scripts need a GPU and are not run in CI. They are the way to check a layout change; a screenshot is not a test.

Other scripts in `gpui-ui/scripts/`: `scroll-test.tsx` and `scroll-bench.ts` (scroll timing), `memory.ts` and `startup.ts` (memory and start-up of the real window), `aot-bench.ts` (start-up of source versus compiled builds). These open a visible window; do not click in it.

## Other test groups

### Word

`word/sidebar/test/` has fast tests that run by default (`bun test`: for example `agent.test.ts`, `app.test.ts`, `fields.test.ts`, `popup.test.ts`), and `word/officejs/test/` covers the cross-platform Office.js task-pane host and formatting logic.

### Word with real Word

The real-Word tests drive the real add-in in a private invisible Word (Windows only, Word installed). They are off by default and start `WINWORD.EXE`, so they are not in CI. Formatting happens in Zinc, so they also need a test Zinc: an empty in-memory library, never yours.

1. Build the harness: `pwsh word/build.ps1 -Harness`. Rebuild it when harness methods change.
2. Build the test Zinc: `cargo build --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --features zn-cite-runtime/v8 --bin zinc-cite-api`.
3. Build the library maker: `cargo build --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --bin zinc-test-library` (debug is enough). The suites that need a library file (`word-track`, `word-e2e-coverage`, `word-e2e-identical`, `word-e2e-timing`, `libreoffice-pane` and the default `library-search.test.ts`) make a small one with it, written through Zinc's own migrations and item code. It is found like `zinc-cite-api`, or at `ZN_TEST_LIBRARY_EXE`. `library-search.test.ts` skips, with a warning, until it is built.
4. For the comparison with Zotero's formatter, point `ZN_CITEPROC_JS` at `citeproc_commonjs.js` from the npm package `citeproc` 2.4.63. Zinc does not ship that file, and the `word-e2e-identical` suite fails without it.
5. Run every suite: `cd word/sidebar && bun test/run-word-e2e.ts`. It takes about 4 minutes and starts one hidden Word for each suite.

The runner starts `zinc-cite-api` itself from `release/` under `$CARGO_TARGET_DIR` or `gpui-rs/target`, or uses the server at `ZN_CITE_API=<url>`. It runs one suite at a time (`ZN_WORD_PARALLEL=<n>` runs n at once, but suites on one machine slow each other down), keeps each suite's log in `ZN_WORD_LOG_DIR` (default a temp folder) and prints one summary. It stops while another Word is running unless `ZN_HARNESS_ALLOW_OTHER_WORD=1` is set, and each harness closes only the Word it started. The header of `run-word-e2e.ts` lists the options.

| Suite (file in `word/sidebar/test/`) | What it checks |
| --- | --- |
| `word-e2e.test.ts` | Core flow: insert, edit, delete, refresh, bibliography. Needs `ZN_TEST_DB=<copy of a library>` and skips without it |
| `word-track.test.ts` | Track Changes and the cursor watcher, with cursor-inside-a-citation inserts in the body, footnotes and endnotes. With Track Changes locked (Lock Tracking) it checks that inserts and refreshes are refused with the reason |
| `word-e2e-coverage.test.ts` | The user's tracked revisions survive a refresh, ibid. and subsequent notes in real footnotes and endnotes, documents written in Zotero's own field shape, author-year disambiguation, and citations inside tables (document-order discovery, numbering, Track Changes in a cell) |
| `mcp-e2e.test.ts` | The Word add-in's MCP server. Needs `ZN_TEST_DB` and skips without it |
| `word-e2e-identical.test.ts` | Is what the add-in writes exactly what Zotero's formatter produces? Six styles (APA, Vancouver, IEEE, Chicago notes, OSCOLA, Nature): the test builds a document in hidden Word, reads it back as Word stores it (every run of text with its italic, bold, small caps and superscript flags) and compares each citation and reference-list entry with a separate citeproc-js run set up the way Zotero sets it up. All 84 outputs matched with citeproc-rs and with citeproc-js. The runner runs it once per engine in `ZN_WORD_ENGINES` (default `citeproc-rs`); one engine alone is `ZN_CITE_ENGINE=<engine>`, and `ZN_WORD_IDENTICAL_REPORT=<path>` writes every comparison as Markdown |

Run one suite on its own from `word/sidebar` with its variables set, for example:

```
ZN_WORD_E2E=1 ZN_CITE_API=http://127.0.0.1:<port> bun test test/word-track.test.ts
ZN_WORD_E2E=1 ZN_CITE_API=http://127.0.0.1:<port> ZN_CITE_ENGINE=citeproc-rs bun test test/word-e2e-identical.test.ts
ZN_WORD_E2E=1 ZN_TEST_DB=<copy of a library> ZN_CITE_API=http://127.0.0.1:<port> bun test test/word-e2e.test.ts
```

`<port>` is the one `zinc-cite-api` prints (`listening on http://127.0.0.1:<port>`). Without `ZN_CITE_API` the harness points at a closed port, so every formatting test fails with a clear error.

**Timing test.** `word-e2e-timing.test.ts` is not part of the runner, because timings need a quiet machine: run it on its own and do not run `cargo` meanwhile. It times open + refresh, changing the style and back, and inserting one citation at the start, with citeproc-js and citeproc-rs, on 200-citation documents (120 items) in APA and Vancouver. It splits each time into Zinc's formatting and the rest (Word reading and writing fields). It opens the saved documents `word/sidebar/test/fixtures/timing-apa-200.docx` and `timing-vancouver-200.docx` from a scratch copy. `ZN_WORD_REBUILD_FIXTURES=1` rebuilds them and `ZN_WORD_TIMING_REPORT=<path>` writes the table as Markdown. Run it like the others with `ZN_WORD_E2E=1 ZN_CITE_API=<url> bun test test/word-e2e-timing.test.ts`.

**Engines without Word.** `gpui-rs/crates/zn-cite-runtime/tests/citeproc_parity.rs` compares citeproc-js and citeproc-rs on the same documents through the session API, so engine differences show up without starting Word.

The harness refuses to start while any `WINWORD.EXE` is running unless `ZN_HARNESS_ALLOW_OTHER_WORD=1` is set. `mcp-e2e.test.ts` tests the add-in's MCP server in two parts: set `ZN_MCP_E2E=1` for the HTTP layer and library tools (no Word), add `ZN_WORD_E2E=1` for the full citation flow. Build into a scratch folder and set `ZN_WORD_DIST=<dir>` so the tests never use the installed add-in in `word/dist`; the header of the test file lists the steps.

### Connector host

`connector-host/test/host.test.ts` replays a browser-extension save over native-messaging frames through the compiled host against a temporary library. Build first with `bun run build`. `ZNH_SOURCE_DB` makes it work on a copy of a given library; `ZNH_TEST_DIR` sets the working folder.

### Web sync and update end to end

- `core/test/websync/` tests zotero.org sync against a mock server (`mock.ts`, `rig.ts`), with no network.
- `core/test/update/e2e.test.ts` runs the real updater against a local `Bun.serve` feed with a signed manifest and a stub `.cmd` installer. `ZN_E2E_OUT=<dir>` keeps the evidence files; otherwise a temp folder is used. Run it with `cd core && bun test test/update`.

### Speed as a user feels it

`scripts/ui-bench.ts` (Windows) starts release builds of Zinc on a throwaway library, scrolls, clicks and types in them, and prints the waits and the processor time. Give it two builds to compare them:

```powershell
bun scripts/ui-bench.ts --make big.sqlite --items 12000
bun scripts/ui-bench.ts --db big.sqlite old\zinc-gpui.exe new\zinc-gpui.exe
```

The windows stay outside the screen, so you can keep using the mouse and keyboard, but other heavy programs change the numbers. The UI tests check what Zinc does, in unoptimised builds without a real window; they cannot show this.

## Continuous integration

- **`gpui-rs.yml`** runs on pushes, pull requests, and releases: runs `cargo nextest run --workspace --profile ci` and `cargo test --workspace --doc` across `windows-latest`, `ubuntu-latest`, and `macos-latest`. The CI test profile includes the slow citeproc-js checks. The workflow also checks `zn-gpui-web` and `zn-core-wasm` on `wasm32-unknown-unknown` and builds attested desktop release packages. Its `macos` job also runs the `core/native` tests: free Mac runners are scarce, so a push asks for only one.
- **`web.yml`** builds the pure-Rust `zn-gpui-web` WebAssembly app (`gpui-rs/scripts/build-wasm-app.sh`) and deploys the Astro documentation site and live web demo to GitHub Pages.
- **`ci.yml`** runs on every push and pull request (Bun pinned to 1.5.0) for the parts of the release that are not the app itself:

| Job | Runner | Steps |
| --- | --- | --- |
| `core` ("core/native") | `windows-latest` and `ubuntu-latest` (matrix, no fail-fast), 40 min timeout (a cold Windows build takes over 20) | install `core`; fetch the vendored Zotero code with `zinc-vendor` through `scripts/zinc-vendor.sh` (cached on the hash of its source, `gpui-rs/crates/zn-vendor/src/main.rs`); create the empty fulltext placeholder; run `cargo nextest run --workspace` and `cargo test --workspace --doc` in `core/native`, then `cargo check -p zn-core-wasm --target wasm32-unknown-unknown`. The browser connector's native host is the Rust `zn-connector-host`, tested in that workspace; the earlier TypeScript host in `connector-host/` runs on the deprecated TypeScript core and is no longer tested in CI |
| `word` | `windows-latest`, 20 min timeout | install `core` and `word/sidebar`; `word/sidebar` `bun check` and `bun test`; build the add-in with `dotnet build ... -o "$RUNNER_TEMP/addin-out"`; build and run `word/start-test` |
| `commit-messages` | `ubuntu-latest`, 5 min timeout | the commit-message rules and the workflows' own rules (`scripts/commit-lint.test.ts`, `scripts/workflows.test.ts`); on a pull request, its title and commits |

CI no longer runs the legacy TypeScript `core` and `gpui-ui` suites or the legacy UI harness; run them locally if you change that code.

### Native smoke test (legacy `gpui-ui`)

`bun gpui-ui/scripts/smoke-native.ts [outDir]` starts the legacy app window on the machine it runs on against a throw-away library with its own `APPDATA`. It opens a demo PDF in a reader tab and saves `library.png`, `reader.png` and `summary.json`. On Linux and macOS it also shows a test page in the web view, clips it, and prints pages 2 and 3 of the PDF to a file without a dialog (the file must have two pages). It exits 1 if the list did not load, the PDF library could not be used, the reader tab did not open, the web view did not come up or the print is wrong. It opens a visible window; do not click in it.

`fuzz-nightly.yml` runs at 03:17 UTC every day and on manual dispatch (inputs: cases per property, default 5000, and an optional fixed seed). It runs both the pure-Rust fuzz suite (`fuzz-rust`: `cargo test --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test fuzz_rust`) and the TypeScript fuzz suite (`fuzz`: `bun test --timeout 3600000 test/fuzz` in `core/`) with `ZN_FUZZ_RUNS` and `ZN_FUZZ_SEED` set. Whether or not it fails, it uploads any failure seeds and logs as artifacts for 30 days.
