<#
.SYNOPSIS
    Build the pure-Rust Zinc GPUI WebAssembly app (`zn-gpui-web`) using `gpui_web` + `gpui_wgpu` + `@sqlite.org/sqlite-wasm`.
.DESCRIPTION
    Compiles `gpui-rs/crates/zn-gpui-web` to `wasm32-unknown-unknown`, generates ES module bindings via
    `wasm-bindgen --target web`, copies `@sqlite.org/sqlite-wasm` assets and MV3-clean bootstrap scripts,
    and optionally packages a drop-in Chrome/Edge Connector extension `library/` bundle (`-Target extension`).
#>
[CmdletBinding()]
param(
    [ValidateSet("web", "extension")]
    [string]$Target = "web",
    [string]$OutDir = "",
    [switch]$Release,
    [switch]$Offline
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$GpuiRsRoot = Split-Path -Parent $ScriptDir
$RepoRoot = Split-Path -Parent $GpuiRsRoot
$WebCrateDir = Join-Path $GpuiRsRoot "crates\zn-gpui-web"

if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $GpuiRsRoot "dist\$Target"
}
$CiteprocJsDir = Join-Path $GpuiRsRoot "crates\zn-cite-runtime\js"

# citeproc-js is optional in the web build (citeproc-rs is compiled into WASM by default).
# Only bundle citeproc_commonjs.js when explicitly opted in via ZN_CITEPROC_JS or ZN_BUNDLE_CITEPROC_JS=1.
$CiteprocSrc = $null
if ($env:ZN_CITEPROC_JS -and (Test-Path -LiteralPath $env:ZN_CITEPROC_JS -PathType Leaf)) {
    $CiteprocSrc = $env:ZN_CITEPROC_JS
} elseif ($env:ZN_BUNDLE_CITEPROC_JS -eq "1") {
    $vendored = Join-Path $GpuiRsRoot "assets\vendor\citeproc\citeproc_commonjs.js"
    if (Test-Path -LiteralPath $vendored -PathType Leaf) {
        $CiteprocSrc = $vendored
    }
}
$PkgDir = Join-Path $OutDir "pkg"
$SqliteOutDir = Join-Path $OutDir "sqlite"

$cargoArgs = @(
    "build",
    "--manifest-path", (Join-Path $GpuiRsRoot "Cargo.toml"),
    "--target-dir", (Join-Path $GpuiRsRoot "target"),
    "-p", "zn-gpui-web",
    "--target", "wasm32-unknown-unknown"
)
if ($Release) { $cargoArgs += "--release" }
if ($Offline) { $cargoArgs += "--offline" }

Write-Host "[build-wasm-app] Running: cargo $($cargoArgs -join ' ')" -ForegroundColor Cyan
& cargo @cargoArgs
if ($LASTEXITCODE -ne 0) {
    throw "cargo build for zn-gpui-web failed with exit code $LASTEXITCODE"
}

$profileDir = if ($Release) { "release" } else { "debug" }
$wasmPath = Join-Path $GpuiRsRoot "target\wasm32-unknown-unknown\$profileDir\zn_gpui_web.wasm"
if (-not (Test-Path -LiteralPath $wasmPath -PathType Leaf)) {
    throw "Expected wasm binary not found at: $wasmPath"
}

New-Item -ItemType Directory -Path $PkgDir -Force | Out-Null
New-Item -ItemType Directory -Path $SqliteOutDir -Force | Out-Null

Write-Host "[build-wasm-app] Running wasm-bindgen -> $PkgDir" -ForegroundColor Cyan
& wasm-bindgen --target web --no-typescript --out-dir $PkgDir $wasmPath
if ($LASTEXITCODE -ne 0) {
    throw "wasm-bindgen failed with exit code $LASTEXITCODE"
}

$sqliteSrcDir = Join-Path $GpuiRsRoot "assets\sqlite-wasm"
if (-not (Test-Path -LiteralPath $sqliteSrcDir -PathType Container)) {
    throw "Could not find sqlite-wasm assets directory (expected gpui-rs/assets/sqlite-wasm)."
}
foreach ($file in @("index.mjs", "sqlite3.wasm", "sqlite3-opfs-async-proxy.js")) {
    $srcFile = Join-Path $sqliteSrcDir $file
    if (-not (Test-Path -LiteralPath $srcFile -PathType Leaf)) {
        throw "Expected @sqlite.org/sqlite-wasm asset not found at: $srcFile"
    }
    Copy-Item -LiteralPath $srcFile -Destination (Join-Path $SqliteOutDir $file) -Force
}

foreach ($asset in @("index.html", "bootstrap.js", "extension-bridge.js")) {
    $srcAsset = Join-Path $WebCrateDir $asset
    Copy-Item -LiteralPath $srcAsset -Destination (Join-Path $OutDir $asset) -Force
}

# citeproc-web.js: when citeproc-js is explicitly opted in, concatenate the wrapper + citeproc_commonjs.js + glue.
# Otherwise emit a tiny no-op stub so index.html loads cleanly without 404s and Zinc uses built-in citeproc-rs.
$utf8 = New-Object System.Text.UTF8Encoding($false)
$citeprocWebPath = Join-Path $OutDir "citeproc-web.js"
if ($CiteprocSrc) {
    $citeprocWeb = (
        [System.IO.File]::ReadAllText((Join-Path $CiteprocJsDir "citeproc_wrap_head.js")) +
        [System.IO.File]::ReadAllText($CiteprocSrc) +
        [System.IO.File]::ReadAllText((Join-Path $CiteprocJsDir "citeproc_wrap_tail.js")) +
        [System.IO.File]::ReadAllText((Join-Path $CiteprocJsDir "citeproc_helpers.js")) +
        [System.IO.File]::ReadAllText((Join-Path $CiteprocJsDir "citeproc_session.js"))
    )
    [System.IO.File]::WriteAllText($citeprocWebPath, $citeprocWeb, $utf8)
    Write-Host "[build-wasm-app] Staged optional citeproc-web.js ($((Get-Item -LiteralPath $citeprocWebPath).Length) bytes)"
} else {
    [System.IO.File]::WriteAllText($citeprocWebPath, "// Optional citeproc-js is not bundled in this build; Zinc uses built-in citeproc-rs.`n", $utf8)
    Write-Host "[build-wasm-app] Skipping optional citeproc-js (built-in citeproc-rs is active; set ZN_CITEPROC_JS to bundle citeproc-web.js)"
}

if ($Target -eq "extension") {
    # The Zinc browser extension's library page. Everything comes from gpui-rs (crates/zn-gpui-web/extension, assets/sqlite-wasm),
    # core/native (zn-core-wasm), and the in-repo clean-room reader (extension/dist/reader). Pack this folder into the
    # extension with `bun extension/build.ts --library <OutDir>`.
    $ExtSrcDir = Join-Path $WebCrateDir "extension"

    # MV3: the page of the full-tab library has no inline script, and index.html is the same page under the name the connector uses.
    Move-Item -LiteralPath (Join-Path $OutDir "index.html") -Destination (Join-Path $OutDir "library.html") -Force

    # the browser library's database owner: the offscreen document and the module worker it starts
    foreach ($extFile in @("offscreen.html", "offscreen.js", "db-worker.js")) {
        Copy-Item -LiteralPath (Join-Path $ExtSrcDir $extFile) -Destination (Join-Path $OutDir $extFile) -Force
    }

    # the Rust core the worker runs (migrations and the library's /api routes): zn-core-wasm from core/native
    $CoreRoot = Join-Path $RepoRoot "core\native"
    $coreArgs = @(
        "build",
        "--manifest-path", (Join-Path $CoreRoot "Cargo.toml"),
        "--target-dir", (Join-Path $CoreRoot "target"),
        "-p", "zn-core-wasm",
        "--target", "wasm32-unknown-unknown"
    )
    if ($Release) { $coreArgs += "--release" }
    if ($Offline) { $coreArgs += "--offline" }
    Write-Host "[build-wasm-app] Running: cargo $($coreArgs -join ' ')" -ForegroundColor Cyan
    & cargo @coreArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build for zn-core-wasm failed with exit code $LASTEXITCODE"
    }
    $coreWasm = Join-Path $CoreRoot "target\wasm32-unknown-unknown\$profileDir\zn_core_wasm.wasm"
    if (-not (Test-Path -LiteralPath $coreWasm -PathType Leaf)) {
        throw "Expected wasm binary not found at: $coreWasm"
    }
    $CoreOutDir = Join-Path $OutDir "core-wasm"
    New-Item -ItemType Directory -Path $CoreOutDir -Force | Out-Null
    & wasm-bindgen --target web --no-typescript --out-dir $CoreOutDir $coreWasm
    if ($LASTEXITCODE -ne 0) {
        throw "wasm-bindgen for zn-core-wasm failed with exit code $LASTEXITCODE"
    }

    # Clean-room reader for EPUBs and web snapshots (extension/reader), a page of its own: library/reader/index.html?attachment=<key>&host=<name>
    # opens in a new tab. Built via `bun extension/build.ts --reader-only` when extension/dist/reader is absent (ZN_READER_DIST picks another
    # build). zn-bridge.js is loaded before reader.js: it sends /api requests over the extension's native-host or browser-library bridge.
    $ReaderDist = if ($env:ZN_READER_DIST) { $env:ZN_READER_DIST } else { Join-Path $RepoRoot "extension\dist\reader" }
    $readerOut = Join-Path $OutDir "reader"
    if (Test-Path -LiteralPath $readerOut) { Remove-Item -LiteralPath $readerOut -Recurse -Force }
    if (-not $env:ZN_READER_DIST -and -not (Test-Path -LiteralPath (Join-Path $ReaderDist "reader.js") -PathType Leaf) -and (Test-Path -LiteralPath (Join-Path $RepoRoot "extension\reader\reader.ts") -PathType Leaf)) {
        if (Get-Command bun -ErrorAction SilentlyContinue) {
            Write-Host "[build-wasm-app] Building clean-room reader via bun extension/build.ts --reader-only" -ForegroundColor Cyan
            & bun (Join-Path $RepoRoot "extension\build.ts") --reader-only
            if ($LASTEXITCODE -ne 0) {
                throw "bun extension/build.ts --reader-only failed with exit code $LASTEXITCODE"
            }
        } else {
            Write-Warning "[build-wasm-app] bun not found; cannot build extension/dist/reader automatically."
        }
    }
    if (Test-Path -LiteralPath (Join-Path $ReaderDist "reader.js") -PathType Leaf) {
        New-Item -ItemType Directory -Path $readerOut -Force | Out-Null
        Get-ChildItem -LiteralPath $ReaderDist -Force |
            Copy-Item -Destination $readerOut -Recurse -Force

        Copy-Item -LiteralPath (Join-Path $ExtSrcDir "zn-bridge.js") -Destination (Join-Path $readerOut "zn-bridge.js") -Force
        $readerIndexPath = Join-Path $readerOut "index.html"
        if (-not (Test-Path -LiteralPath $readerIndexPath -PathType Leaf)) {
            throw "Expected reader index.html not found at: $readerIndexPath"
        }
        $readerPage = [System.IO.File]::ReadAllText($readerIndexPath)
        if (-not $readerPage.Contains("zn-bridge.js")) {
            $scriptRegex = [regex]'(<script\b[^>]*\bsrc=["''](?:\./)?reader\.js["''][^>]*>)'
            if (-not $scriptRegex.IsMatch($readerPage)) {
                throw "extension/dist/reader/index.html does not reference reader.js: cannot inject zn-bridge.js before it"
            }
            $readerPage = $scriptRegex.Replace($readerPage, "<script src=`"zn-bridge.js`"></script>`n`t`$1", 1)
            [System.IO.File]::WriteAllText($readerIndexPath, $readerPage, $utf8)
        }
    } else {
        Write-Warning "[build-wasm-app] extension/dist/reader not found (build it with bun extension/build.ts --reader-only, or set ZN_READER_DIST): EPUBs and snapshots will not open in a tab."
    }
}

$outWasm = Join-Path $PkgDir "zn_gpui_web_bg.wasm"

# Binaryen's wasm-opt -O3 shrinks and speeds up the bundles (the Rust code is compiled with +simd128, see
# gpui-rs/.cargo/config.toml, so --all-features is required). It is optional: skipped when wasm-opt is not on PATH,
# or when ZN_SKIP_WASM_OPT=1 (quick debug iterations). A failed wasm-opt keeps the unoptimized file.
function Optimize-Wasm([string]$WasmFile) {
    if (-not (Test-Path -LiteralPath $WasmFile -PathType Leaf)) { return }
    $before = (Get-Item -LiteralPath $WasmFile).Length
    $tmp = "$WasmFile.opt"
    & wasm-opt -O3 --all-features $WasmFile -o $tmp
    if ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $tmp -PathType Leaf)) {
        Move-Item -LiteralPath $tmp -Destination $WasmFile -Force
        $after = (Get-Item -LiteralPath $WasmFile).Length
        Write-Host "[build-wasm-app] wasm-opt -O3: $(Split-Path -Leaf $WasmFile) $before -> $after bytes"
    } else {
        Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
        Write-Warning "[build-wasm-app] wasm-opt failed on $WasmFile; keeping the unoptimized binary."
    }
}

if ($env:ZN_SKIP_WASM_OPT -eq "1") {
    Write-Host "[build-wasm-app] Skipping wasm-opt (ZN_SKIP_WASM_OPT=1)"
} elseif (Get-Command wasm-opt -ErrorAction SilentlyContinue) {
    Optimize-Wasm $outWasm
    Optimize-Wasm (Join-Path $OutDir "core-wasm\zn_core_wasm_bg.wasm")
} else {
    Write-Host "[build-wasm-app] Skipping wasm-opt (not installed; install binaryen to shrink and speed up the wasm bundles)"
}

$rawMb = [math]::Round((Get-Item -LiteralPath $outWasm).Length / 1MB, 2)
Write-Host "[build-wasm-app] Built pure-Rust GPUI WebAssembly bundle ($Target) in $OutDir ($rawMb MB raw)" -ForegroundColor Green
