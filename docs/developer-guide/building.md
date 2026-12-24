# Building from source

This page covers building, testing, benchmarking and packaging the pure-Rust **Zinc (`gpui-rs`)** desktop app and WebAssembly browser edition from a checkout. To run CI checks, see [Testing](testing.md); for publishing releases, see [Releasing](releasing.md).

## Requirements

### Pure-Rust desktop app (`gpui-rs/` + `core/native/`)

- **Rust toolchain** (`cargo`, Rust 2024 edition) — **no Bun, Node, or npm is required** to build, test, or run the desktop app.
- Supported platforms: Windows 10/11 (x64), Linux (x64), and macOS 13+ (Apple Silicon or Intel).
- **Linux system libraries** (for GPUI and web views): Vulkan / Mesa drivers, `libxkbcommon`, `libxcb` / Wayland client libraries, fontconfig, ALSA, OpenSSL 3, GTK 3 and WebKitGTK 4.1. The program links `libxkbcommon`, `libxcb`, ALSA, OpenSSL, GTK and WebKitGTK, so it does not start without them.
- **macOS**: Xcode Command Line Tools (`cargo`, `codesign`, `sips`, `iconutil`, `hdiutil`).

### Optional targets

- **Browser WebAssembly edition (`zn-gpui-web`)**: `rustup target add wasm32-unknown-unknown` and `wasm-bindgen-cli` (`cargo install wasm-bindgen-cli`).
- **Release packaging (Velopack on Windows, macOS, and Linux)**: .NET SDK (`dotnet`) and the Velopack CLI (`dotnet tool install -g vpk`). On Windows, packaging runs via PowerShell 7 (`pwsh`), and the Word add-in needs Bun (next line).
- **Windows Word add-in (`word/`)**: .NET SDK (`dotnet`) with .NET Framework 4.8 targeting assemblies (pulled automatically from NuGet) and Bun 1.5.0 for `word/sidebar`.
- **Linux AppImage (`package-linux.sh`)**: `appimagetool` (optional; skipped gracefully if absent, still produces the `.tar.gz` archive).
- **Vendored Zotero translators / legacy TypeScript suites**: Bun 1.5.0 (only needed for legacy `gpui-ui/`, `core/` TS tests, or the Astro `website/`; fetching the vendored Zotero code needs only Rust, see below).

## Building and testing the pure-Rust workspace

Run the full pure-Rust workspace tests (including the headless GPUI UI tests, Wasmtime plugin install/uninstall tests, `hayro` PDF tests, and the citation engine tests for `citeproc-rs`, the Static Hermes `citeproc-js` sidecar, and Hayagriva). The UI tests are one test program, so `cargo test` links the app once; [Testing](testing.md) shows how to run a single file's tests:

```bash
cd gpui-rs && cargo test
```

Run the shared core crate tests:

```bash
cd core/native && cargo test
```

Build the optimized release binary (`gpui-rs/target/release/zinc-gpui` or `zinc-gpui.exe`):

```bash
cd gpui-rs && cargo build --release -p zn-gpui-app --bin zinc-gpui
```

For final CI release builds with full fat LTO and single CGU (`[profile.dist]`):

```bash
cd gpui-rs && cargo build --profile dist -p zn-gpui-app --bin zinc-gpui
```

### Rebuild and restart on save (dx)

`gpui-rs/scripts/dev-hot.ps1` runs the desktop app under `dx serve` (the Dioxus CLI, version 0.7.10 to match `subsecond` in `gpui-rs/Cargo.toml`; Windows build `dx-x86_64-pc-windows-msvc.zip` from the [v0.7.10 release](https://github.com/DioxusLabs/dioxus/releases/tag/v0.7.10), into `~/.cargo/bin`). Saving a Rust file rebuilds only what changed and restarts the app: about 25 s for a change in a UI crate. Press `r` in its window for a full rebuild. `-Library` and `-Data` point it at a test copy of a library and its own settings folder:

```powershell
./gpui-rs/scripts/dev-hot.ps1 -Library C:\path\to\copy\library.sqlite -Data C:\path\to\ZincTry
```

The first start compiles the whole app in dx's own `desktop-dev` profile; later starts reuse it.

#### Live code patching (experimental, not working on Windows yet)

`-HotPatch` asks dx to compile each change into a patch and swap it into the running app (Dioxus `subsecond`). The app is wired for it: the `hot-reload` feature of `zn-gpui-app` (on by default, debug builds only) turns on GPUI's patch transport, GPUI calls every view's `render` through `subsecond::HotFn`, and long-lived callbacks (subscriptions, observers, pollers) run through `zn_ui_theme::hot_call`. On Windows, stock dx 0.7.10 cannot patch Zinc; `gpui-rs/scripts/dx-0.7.10-windows-hotpatch.patch` fixes the three dx problems found:

- Cargo 1.100's per-unit build layout puts one `-L dependency=` per dependency on the rustc command line (about 68,000 characters for `zinc-gpui`), so cargo hands it to rustc in an `@argfile`; dx's rustc wrapper then finds no `--crate-name` and records nothing ("Missing rustc capture"). The patch expands argfiles when recording and writes one again when replaying.
- dx replays every workspace crate that depends on a changed crate, including ones the app does not contain (`zn-ui-tests`); the patch skips crates the app build never compiled.
- dx leaves the tip package out of the replay; when the binary has its own name (`zinc-gpui` in package `zn-gpui-app`), that drops the library half, which the binary then cannot load.

With the patched dx, a change to a UI crate becomes a patch in about 10 s, but applying it still crashes the app on Windows: a stack overflow while `render` is wrapped by both `HotFn` and `hot_call`, an access violation without the inner wrapper. A global `build.rustc-wrapper` (kache, sccache) must be off for patching; the script turns it off for `-HotPatch` runs.

### Faster debug builds with Cranelift (opt-in, nightly)

For faster edit-compile loops on the `gpui-rs` desktop workspace, use the opt-in Cranelift codegen backend via the helper script (requires a `nightly` toolchain; installs `rustc-codegen-cranelift-preview` automatically if missing). The script is PowerShell (`gpui-rs/scripts/dev-cranelift.ps1`); there is no shell version:

```powershell
# Build the desktop app (dev profile) with Cranelift
./gpui-rs/scripts/dev-cranelift.ps1 build -p zn-gpui-app

# Run unit tests for a workspace crate
./gpui-rs/scripts/dev-cranelift.ps1 test --lib -p zn-cite-runtime
```

The script passes `--config .cargo/cranelift.toml` and `--offline` to `cargo +nightly`, writes outputs to its own target dir (`ZN_CRANELIFT_TARGET_DIR`, `<CARGO_TARGET_DIR>-clif` if `CARGO_TARGET_DIR` is set, else `gpui-rs/target-clif`) and refuses to share the normal target dir, and disables machine-local `rustc-wrapper` (such as `kache`, which can deadlock on nightly `v8`; set `ZN_CRANELIFT_KEEP_WRAPPER=1` to keep it). Only `gpui-rs` workspace crates compile with Cranelift; third-party crates, `core/native` dependencies, and `zn-cite-runtime` stay on LLVM.

In PowerShell, quote `'--'` when forwarding flags to the binary or test runner (for example, `./gpui-rs/scripts/dev-cranelift.ps1 run -p zn-gpui-app '--' --demo`).

**When not to use it:**

- **Release or installer builds** (`--release`, `--profile dist`, `package-*.ps1`/`.sh`): always use stable LLVM.
- **WebAssembly (`zn-gpui-web`, `wasm32-unknown-unknown`)**: Cranelift does not target wasm32; keep using stable Cargo.
- **Benchmarks and timings (`zn-bench`, profiling)**: Cranelift emits unoptimized machine code; runtime performance is not representative of release or LLVM builds.

**Known limits:**

- Requires the `nightly` toolchain (`rustc-codegen-cranelift-preview` component); never add `codegen-backend` to any `Cargo.toml` (stable Cargo rejects it).
- On `x86_64-pc-windows-msvc`, Cranelift does not emit SEH unwind tables: panics crossing Cranelift frames abort the process (`0xE06D7363` / `0xC0000409`) instead of unwinding, so `std::panic::catch_unwind`, failing tests, and `#[should_panic]` tests abort instead of recovering. For that reason, `zn-cite-runtime` (whose worker crash recovery and tests rely on `catch_unwind`) is pinned to LLVM in `.cargo/cranelift.toml`.
- Debug info (`debug = 0` in `[profile.dev]`) and SIMD/inline-asm support are narrower than LLVM; any crate that hits a Cranelift limitation can be pinned back to LLVM in `.cargo/cranelift.toml`.

## Running from source

Zinc writes to its SQLite library database. Always point source runs at a **copy** of your library, or use the built-in `--demo` flag:

```bash
cd gpui-rs

# Launch with the built-in demo library
cargo run --release -p zn-gpui-app -- --demo

# Launch against a library COPY
cargo run --release -p zn-gpui-app -- --db /path/to/library-COPY.sqlite
```

Useful CLI flags for `zinc-gpui`:

| Flag | Effect |
| --- | --- |
| `--db <path>` | Open a specific SQLite library file |
| `--demo` | Launch with the built-in demo library |
| `--dark` / `--light` | Override initial theme mode |
| `--view cards` / `--view table` | Override initial list view |
| `--open-reader` / `--reading-view` | Open the demo PDF directly in the reader or Reading View |
| `--width <px> --height <px>` | Set initial window dimensions (wins over the remembered size, which is then left unchanged) |

Zinc remembers where its window was and how big, in `prefs.json` (key `window_frame`). Demo launches never read or change it. For scripted or automated runs against a real library, set `ZN_AUTOMATION=1` so they do not either; `zn-bench --exe` does this for you.

## Running benchmarks (`zn-bench`)

`gpui-rs/crates/zn-bench` benchmarks SQLite/FTS5 search, item loading and grouping, citation formatting (`zinc-bench` times citeproc-js and Hayagriva), `hayro 0.8` PDF open/2× HiDPI rasterize/search/document intelligence, pure-Rust Reading View reflow, and end-to-end startup time and RAM of a built `zinc-gpui` executable:

```bash
cd gpui-rs
cargo run --release -p zn-bench --bin zinc-bench -- \
  --db /path/to/library-COPY.sqlite \
  --exe target/release/zinc-gpui.exe
```

Use `--synthetic 5000` to benchmark against a generated synthetic library when you do not have a local library copy.

Two more binaries in the same crate (release builds only; debug timings mean nothing):

- **`zinc-cite-bench`** compares the citation engines (citeproc-js and citeproc-rs by default, Hayagriva with `--engines js,rs,hayagriva`) per style: cold start, opening a document of 1, 100 and 1,000 citations, bibliographies of 100 and 1,000 items, and a Word-style refresh of `--doc-clusters` citations (default 200). `--quick` runs fewer iterations and `--json <path>` saves the results.
- **`zinc-cite-api`** serves Zinc's HTTP API, including the document API the Word add-ins format through, on an empty in-memory library. The real-Word tests in `word/sidebar` use it (see [Testing](testing.md#word-with-real-word)). When testing optional `citeproc-js`, point `ZN_CITEPROC_WORKER` at `zinc-citeproc-worker[.exe]` (or run `bash gpui-rs/scripts/fetch-citeproc-worker.sh`).

```bash
cargo run --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --bin zinc-cite-bench -- --quick
cargo run --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --bin zinc-cite-api -- --port 0
```

## Packaging standalone desktop releases

All packaging scripts stage a 100% self-contained, Bun-free and Node-free bundle under `gpui-rs/dist/zinc/` (containing the `zinc-gpui` binary plus `vendor/` assets: bundled variable fonts and 266 Lucide SVG icons; `citeproc-rs`, 63 CSL locales, and native HTML metadata extraction are compiled in, while optional `zinc-citeproc-worker` and Zotero translators are downloaded on demand in Settings) and write release artifacts plus `.sha256` and `.version` files into `gpui-rs/dist/release/`.

### Windows

```powershell
# Velopack Setup installer (Zinc-win-Setup.exe), portable ZIP (Zinc-win-Portable.zip),
# .nupkg packages and release feeds — including the Word COM add-in and browser connector host
pwsh gpui-rs/scripts/package-velopack.ps1
```

CI packages all three platforms via **Velopack** (`vpk`). On tagged releases, pass `-DownloadPreviousRepo "https://github.com/ABorakati/zinc"` so Velopack also generates delta `.nupkg` updates against the previous GitHub release (skipped on untagged branch builds). Options: `-Version <ver>`, `-Offline`, `-SkipBuild`, `-SkipWord`, `-SkipConnector`, `-DownloadPreviousRepo <url>`, `-ReleaseNotes <path>`, `-OutDir <dir>`. Setting `$env:ZN_SIGN_CERT` enables optional Authenticode signing via `signtool.exe`. To stage only the standalone folder without packaging, run `pwsh gpui-rs/scripts/bundle-standalone.ps1 -Release`.

### Linux

```bash
# Velopack AppImage + update packages & feeds (pass --download-github on tagged releases for deltas)
bash gpui-rs/scripts/package-velopack-unix.sh

# Or standalone AppImage / .tar.gz without Velopack:
bash gpui-rs/scripts/package-linux.sh
```

Options for `package-velopack-unix.sh`: `--version <ver>`, `--arch <x64>`, `--offline`, `--skip-build`, `--download-github <repoUrl>`, `--release-notes <path>`, `--out <dir>`. For `package-linux.sh`, `appimagetool` runs with `--appimage-extract-and-run` (no FUSE required; set `ZN_APPIMAGETOOL` if not on `PATH`). To stage only the standalone folder, run `bash gpui-rs/scripts/bundle-standalone.sh --release`.

### macOS

```bash
# Velopack .pkg / .zip + update feeds (bundle ID org.zinc.app; pass --download-github on tagged releases for deltas)
bash gpui-rs/scripts/package-velopack-unix.sh --arch arm64

# Or standalone Zinc.app, .dmg, and .app.zip without Velopack:
bash gpui-rs/scripts/package-macos.sh
```

Options: `--version <ver>`, `--arch <arm64|x64>`, `--offline`, `--skip-build`, `--download-github <repoUrl>`, `--out <dir>`. Signs ad hoc (`codesign --sign -`) by default for Apple Silicon, or with a Developer ID identity and hardened runtime when `ZN_MAC_SIGN_IDENTITY` is set.

## Building the Browser WebAssembly edition (`zn-gpui-web`)

The same Rust UI compiles to WebAssembly (`wasm32-unknown-unknown`) using `gpui_web`, `gpui_wgpu`, and `@sqlite.org/sqlite-wasm`:

```powershell
# Standalone web bundle -> gpui-rs/dist/web/
pwsh gpui-rs/scripts/build-wasm-app.ps1 -Release

# Chrome/Edge Connector extension library bundle -> gpui-rs/dist/extension/
pwsh gpui-rs/scripts/build-wasm-app.ps1 -Target extension -Release
```

On Linux or macOS, use `gpui-rs/scripts/build-wasm-app.sh`:

```bash
# Standalone web bundle -> gpui-rs/dist/web/
bash gpui-rs/scripts/build-wasm-app.sh --release

# Chrome/Edge Connector extension library bundle -> gpui-rs/dist/extension/
bash gpui-rs/scripts/build-wasm-app.sh --target extension --release
```

Serve `gpui-rs/dist/web/` over HTTP (for example `python3 -m http.server 8080`) and open `http://localhost:8080` in Chrome, Edge, Firefox or Safari.

The extension bundle also builds `zn-core-wasm` from `core/native` (the browser library's database worker runs it) and copies the clean-room EPUB/snapshot reader from `extension/dist/reader` (building it automatically via `bun extension/build.ts --reader-only` when absent; `ZN_READER_DIST` picks another folder). Pack it into the MV3 extension with `bun extension/build.ts --library gpui-rs/dist/extension` ([Releasing the browser extension](extension-release.md)).

## Windows companion components

### Pure-Rust browser connector host (`zn-connector-host`)

```bash
cargo build --release --manifest-path core/native/Cargo.toml -p zn-connector-host --bin zinc-host
```

`package.ps1` builds and stages `zinc-host.exe` automatically alongside `connector-host/install.ps1` and `uninstall.ps1` (which register the HKCU native-messaging manifest for Chrome and Edge); pass `-SkipConnector` to leave it out. To bundle the unpacked MV3 extension too, clone `https://github.com/ABorakati/zinc-connector.git` into a sibling folder `zinc-connector` (or set `ZN_CONNECTOR_DIR`).

### Word add-in (`word/`)

```powershell
pwsh word/build.ps1                  # add-in and sidebar into word/dist/addin
pwsh word/build.ps1 -Harness         # also the test harness into word/dist/harness
pwsh word/build.ps1 -OutDir <dir>    # build into <dir>/addin instead (used by the installer)
```

`word/build.ps1` compiles the project in `word/addin/` (`net48`, Release) and bundles `word/sidebar` with Bun. `word/install.ps1` registers the COM add-in per user in HKCU (no admin rights); close Word before installing or uninstalling.

## Vendored Zotero translators and optional assets

`core/vendor/` is git-ignored. To refresh Zotero's pinned translators, schema and CSL assets for packaging or translator testing:

```bash
cargo run --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench --bin zinc-vendor -- fetch
```

Settings, state files and the default library live in per-OS directories:

| | Windows | macOS | Linux |
| --- | --- | --- | --- |
| Settings, logs | `%APPDATA%` | `~/Library/Application Support` | `$XDG_CONFIG_HOME` (`~/.config`) |
| Default library | `%APPDATA%` | `~/Library/Application Support` | `$XDG_DATA_HOME` (`~/.local/share`) |

An explicit `APPDATA` environment variable overrides the location on every OS (used by tests and isolated runs).

## Legacy Bun/SolidJS frontend (`gpui-ui/`)

If you need to run or test the older Bun/SolidJS/GPUIX frontend or the TypeScript `core/` test suites:

```bash
cd core         && bun install --frozen-lockfile && bun check && bun test --timeout 30000
cd word/sidebar && bun install --frozen-lockfile
cd gpui-ui      && bun install --frozen-lockfile && bun check && bun test --timeout 30000
```

For `core/` unit tests without the private fulltext WASM module, create an empty placeholder at `core/vendor/fulltext-wasm/fulltext.wasm` so unrelated tests load cleanly while fulltext tests skip. Legacy packaging scripts live in `gpui-ui/scripts/` (`build.ts`, `package.ts`, `installer.ts`, `appimage.ts`, `dmg.ts`).
