# Testing

Zinc's primary pure-Rust workspaces (`gpui-rs/` and `core/native/`) run under `cargo test`. The TypeScript core compatibility suite, Word sidebar/Office.js suites, and legacy `gpui-ui` frontend run under Bun's test runner (never Node). Typecheck TypeScript packages with `bun check`, not `tsc`.

The same commands run in CI (`.github/workflows/gpui-rs.yml`, `.github/workflows/ci.yml`, and `.github/workflows/fuzz-nightly.yml`). For the Bun suites, set up first as described in [Building](building.md): `bun install --frozen-lockfile` in `core`, `word/sidebar` and `gpui-ui`, `bun core/scripts/fetch-zotero-vendor.ts`, and the fulltext placeholder file.

## The checks

### Pure-Rust GPUI & shared core (primary)

| Project | Command | Notes |
| --- | --- | --- |
| `gpui-rs` workspace | `cargo test --offline --manifest-path gpui-rs/Cargo.toml --workspace` | All 15 crates: UI state, PDF reader, Wasmtime plugins, E2E workflows (`zn-ui-tests`), Word/connector checks |
| `gpui-rs` fuzz suite | `cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test fuzz_rust` | 8 deterministic pure-Rust fuzz targets (`ZN_FUZZ_RUNS`, `ZN_FUZZ_SEED`) |
| `zn-gpui-web` (WASM) | `cargo check --offline --manifest-path gpui-rs/Cargo.toml -p zn-gpui-web --target wasm32-unknown-unknown` | Verifies the browser & MV3 extension build on stable Rust (or `./gpui-rs/scripts/check-wasm.ps1`) |
| `zn-bench` | `cargo run --release --manifest-path gpui-rs/Cargo.toml -p zn-bench -- <db-copy>` | Reproducible startup, search, PDF rasterization, Reading View reflow & memory benchmarks |
| `core/native` workspace | `cargo test --offline --manifest-path core/native/Cargo.toml --workspace --target-dir core/native/target` | All 20 shared Rust core crates (`zn-db`, `zn-search`, `zn-pdf`, `zn-cite`, `zn-sync`, `zn-mcp`, ...) |
| `zn-core-wasm` | `cargo check --offline --manifest-path core/native/Cargo.toml -p zn-core-wasm --target wasm32-unknown-unknown --target-dir core/native/target` | Ensures the shared core stays portable to `wasm32` |

### Bun, Word & legacy checks

| Project | Command | Notes |
| --- | --- | --- |
| `core` | `cd core && bun check && bun test --timeout 30000` | Includes the quick TypeScript fuzz suite |
| `gpui-ui` (legacy) | `cd gpui-ui && bun check && bun test --timeout 30000` | Legacy Bun/GPUIX logic and component tests; no app is started |
| `gpui-ui` UI harness (legacy) | `cd gpui-ui && bun run test:ui` | Legacy packaged app driven with real input (Windows and macOS). See [The legacy UI harness](#the-ui-harness) |
| `word/sidebar` | `cd word/sidebar && bun check && bun test` | Live Word COM tests (`word-e2e.test.ts`, `word-track.test.ts`) skip unless `ZN_WORD_E2E=1` |
| `word/officejs` | `cd word/officejs && bun test` | Cross-platform Office.js host and citation formatting tests |
| `word/addin` | `dotnet build word/addin/ZoteroNextWord.csproj -c Release -nologo -v q -o "$TEMP/addin-out"` | `-o` keeps the build out of `word/dist` |
| `connector-host` | `cd connector-host && bun run build && bun test` | Not in CI; the test needs the compiled exe |

The Rust and Bun commands work on Windows, Linux, and macOS, apart from `word/addin`, live Word COM tests, and `connector-host`, which are Windows only. The `--timeout 30000` matters on a cold Windows machine: a few translator tests copy about 750 files and exceed Bun's 5 s default.

`core/package.json` still has a `typecheck` script that calls `bunx tsc --noEmit`; use `bun check` instead, as CI does.

## Where tests live

| Location | What |
| --- | --- |
| `gpui-rs/crates/*/src/**` | Unit tests across all 15 pure-Rust GPUI crates |
| `gpui-rs/crates/zn-ui-tests/tests/` | Headless E2E workflows (`end_to_end_workflows.rs`), Word/connector/tracked-changes & WASM integration tests (`connectors_and_wasm.rs`), and the 8-target pure-Rust fuzz suite (`fuzz_rust.rs`) |
| `core/native/crates/*/src/**` | Unit and integration tests for all 20 shared Rust core crates (`zn-db`, `zn-search`, `zn-ops`, `zn-pdf`, `zn-cite`, `zn-sync`, `zn-zport`, `zn-mcp`, ...) |
| `core/test/**/*.test.ts` | Core unit and integration tests, one folder per area (`sync/`, `websync/`, `translate/`, `cite/`, `connector/`, `mcp/`, `zport/`, `update/`, ...) and top-level files such as `migrations.test.ts`, `api.test.ts`, `server.test.ts` and `item-index.test.ts` |
| `core/test/fixture.ts` | Helpers that create a temporary library and insert items and attachments |
| `core/test/fuzz/` | TypeScript property-based tests (fast-check) |
| `gpui-ui/src/**/*.test.ts` | Legacy GPUIX pure-logic tests (`*.fuzz.test.ts` for fuzzed ones) |
| `word/sidebar/test/` | Sidebar, field-code, agent, and live Word COM end-to-end / Track Changes tests |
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

1. **Pure-Rust property fuzz suite** (`gpui-rs/crates/zn-ui-tests/tests/fuzz_rust.rs`): 8 deterministic, seed-replayable targets exercising BibTeX/RIS/NBIB/CSL/EndNote/MODS/RDF importers, SQLite FTS5 query parsing, plugin `.znplugin`/`.zip` & `manifest.json` installation, pure-Rust `hayro` PDF & Reading View extraction, `hayagriva` CSL formatting, Better BibTeX citekey generation, and Word tracked-changes payloads.
   ```
   ZN_FUZZ_RUNS=1000 cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test fuzz_rust
   ```
2. **TypeScript fast-check fuzz suite** (`core/test/fuzz/*.fuzz.test.ts`, plus `gpui-ui/src/**/*.fuzz.test.ts`): feeds random and mutated input to importers, zip handling, Word field codes, the Better BibTeX formula parser, sync apply, the HTTP API, and the saved-search compiler. The full table is in `core/test/fuzz/README.md`. It runs inside `bun test` with about 150 cases per property and a random seed per run.

| Variable | Effect |
| --- | --- |
| `ZN_FUZZ_RUNS` | Cases per property / target (default ~150 in TS, 250 in Rust) |
| `ZN_FUZZ_SEED` | Fixed starting seed (default random) |
| `ZN_FUZZ_PATH` | With a seed (TypeScript), replays one shrunk counterexample |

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

On Windows the default is the **packaged app**: the AOT build in `out/package-aot/zotero-next-gpui/`, with the renderer that ships. The harness builds the package first when anything it is made from (`src/`, `patches/`, `assets/`, the lock file, the renderer addon) is newer than it (`test/ui/appPackage.ts`), then starts it per scenario with automation on (`ZN_AUTOMATION=stdio`, `src/automation.ts`) and talks to it over its standard input and output. A scenario marked `inProcessOnly: "<reason>"` needs what only the in-process mode has (the test renderer's own calls, such as page geometry in the reader); in the default run it runs in-process instead, and the summary counts it apart.

```
bun run test:ui                     # everything, on the packaged app (built first if it is out of date)
bun run test:ui edit                # scenarios whose file or name contains a word
ZN_UI_SCENARIOS="mouse wheel, link to file" bun run test:ui   # the same filter, comma-separated, so a word can hold spaces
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

`word/sidebar/test/` has fast tests (`agent.test.ts`, `app.test.ts`, `fields.test.ts`, `popup.test.ts`) that run by default, and `word/officejs/test/` covers the cross-platform Office.js task-pane host and formatting logic. The live COM end-to-end tests drive the real add-in in a private invisible Word and are off by default:

```
ZN_WORD_E2E=1 ZN_TEST_DB=<copy of a library> bun test test/word-e2e.test.ts
ZN_WORD_E2E=1 bun test test/word-track.test.ts    # Track Changes / revisions suite
```

The harness refuses to start while any `WINWORD.EXE` is running (rebuild `word/harness/ZoteroNextWord.Harness.csproj` in Release if harness methods change). `mcp-e2e.test.ts` tests the add-in's MCP server in two parts: set `ZN_MCP_E2E=1` for the HTTP layer and library tools (no Word), add `ZN_WORD_E2E=1` for the full citation flow. Build into a scratch folder and set `ZN_WORD_DIST=<dir>` so the tests never use the installed add-in in `word/dist`; the header of the test file lists the steps.

### Connector host

`connector-host/test/host.test.ts` replays a browser-extension save over native-messaging frames through the compiled host against a temporary library. Build first with `bun run build`. `ZNH_SOURCE_DB` makes it work on a copy of a given library; `ZNH_TEST_DIR` sets the working folder.

### Web sync and update end to end

- `core/test/websync/` tests zotero.org sync against a mock server (`mock.ts`, `rig.ts`), with no network.
- `core/test/update/e2e.test.ts` runs the real updater against a local `Bun.serve` feed with a signed manifest and a stub `.cmd` installer. `ZN_E2E_OUT=<dir>` keeps the evidence files; otherwise a temp folder is used. Run it with `cd core && bun test test/update`.

## Continuous integration

- **`gpui-rs.yml`** runs on pushes, pull requests, and releases: builds and tests the 15-crate pure-Rust GPUI workspace across `windows-latest`, `ubuntu-latest`, and `macos-15`, runs `cargo check -p zn-gpui-web --target wasm32-unknown-unknown`, and publishes attested desktop binaries on tags.
- **`web.yml`** builds the pure-Rust `zn-gpui-web` WebAssembly app (`gpui-rs/scripts/build-wasm-app.sh`) and deploys the Astro documentation site and live web demo to GitHub Pages.
- **`ci.yml`** runs on every push and pull request (Bun pinned to 1.4.5) for the TypeScript `core`, legacy `gpui-ui`, `word/sidebar`, and `word/addin` checks:

A manual run with `ui_scenarios` set (Actions > CI > Run workflow, or `gh workflow run ci.yml --ref <branch> -f ui_scenarios="reader, link to file"`) runs only the UI harness job, with only those scenarios (`ZN_UI_SCENARIOS`).

| Job | Runner | Steps |
| --- | --- | --- |
| `core` | `windows-latest` and `ubuntu-latest` (matrix, no fail-fast), 20 min timeout | install `core` and `word/sidebar`; fetch the vendored Zotero code (cached on the hash of `fetch-zotero-vendor.ts`); create the empty fulltext placeholder; `bun check`; `bun test --timeout 30000` |
| `windows-rest` ("gpui-ui, word") | `windows-latest`, 20 min timeout | install `gpui-ui`, `core`, `word/sidebar`; `gpui-ui` `bun check` and `bun test --timeout 30000`; `word/sidebar` `bun check` and `bun test`; build the add-in with `dotnet build ... -o "$RUNNER_TEMP/addin-out"` |

`ci.yml` never runs the screenshot scripts. The `core` job runs on Linux as well as Windows, so path and platform code in `core` must work on both (`core/src/platform-dirs.ts` takes the platform and environment as arguments so tests can resolve Linux and macOS paths from Windows).

`macos.yml` and `desktop-packages.yml` remain for legacy `gpui-ui` smoke checks and packaging; see [Releasing](releasing.md#linux-and-macos-packages).

### Native smoke test (legacy `gpui-ui`)

`bun gpui-ui/scripts/smoke-native.ts [outDir]` starts the legacy app window on the machine it runs on against a throw-away library with its own `APPDATA`. It opens a demo PDF in a reader tab and saves `library.png`, `reader.png` and `summary.json`. On Linux and macOS it also shows a test page in the web view, clips it, and prints pages 2 and 3 of the PDF to a file without a dialog (the file must have two pages). It exits 1 if the list did not load, the PDF library could not be used, the reader tab did not open, the web view did not come up or the print is wrong. It opens a visible window; do not click in it.

`fuzz-nightly.yml` runs at 03:17 UTC every day and on manual dispatch (inputs: cases per property, default 5000, and an optional fixed seed). It runs both the pure-Rust fuzz suite (`fuzz-rust`: `cargo test --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test fuzz_rust`) and the TypeScript fuzz suite (`fuzz`: `bun test --timeout 3600000 test/fuzz` in `core/`) with `ZN_FUZZ_RUNS` and `ZN_FUZZ_SEED` set. Whether or not it fails, it uploads any failure seeds and logs as artifacts for 30 days.
