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

# citeproc-js ships with the web build (found the same way as the desktop bundle). Fail early.
$CiteprocCandidates = @(
    $env:ZN_CITEPROC_JS,
    (Join-Path $GpuiRsRoot "assets\vendor\citeproc\citeproc_commonjs.js")
) | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) }
$CiteprocSrc = $CiteprocCandidates | Select-Object -First 1
if (-not $CiteprocSrc) {
    throw "Could not find citeproc_commonjs.js (set ZN_CITEPROC_JS, or restore gpui-rs/assets/vendor/citeproc/)."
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

# citeproc-web.js = CommonJS wrapper + citeproc_commonjs.js + shared glue (defines CSL without
# module/require and installs __znFormatItems / __znFormatDocument, plus __znSession for
# per-document sessions). Same text as the desktop.
$utf8 = New-Object System.Text.UTF8Encoding($false)
$citeprocWeb = (
    [System.IO.File]::ReadAllText((Join-Path $CiteprocJsDir "citeproc_wrap_head.js")) +
    [System.IO.File]::ReadAllText($CiteprocSrc) +
    [System.IO.File]::ReadAllText((Join-Path $CiteprocJsDir "citeproc_wrap_tail.js")) +
    [System.IO.File]::ReadAllText((Join-Path $CiteprocJsDir "citeproc_helpers.js")) +
    [System.IO.File]::ReadAllText((Join-Path $CiteprocJsDir "citeproc_session.js"))
)
$citeprocWebPath = Join-Path $OutDir "citeproc-web.js"
[System.IO.File]::WriteAllText($citeprocWebPath, $citeprocWeb, $utf8)
Write-Host "[build-wasm-app] Staged citeproc-web.js ($((Get-Item -LiteralPath $citeprocWebPath).Length) bytes)"

if ($Target -eq "extension") {
    # The Zinc Connector's library page. Everything comes from gpui-rs (crates/zn-gpui-web/extension, assets/sqlite-wasm) and
    # core/native (zn-core-wasm), plus the Zotero reader from reader-host/dist when it has been built. The connector (a separate
    # repository) packs this folder with `scripts/package.ts --library <OutDir>`.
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

    # Zotero's reader for EPUBs and web snapshots (reader-host), a page of its own: library/reader/index.html?attachment=<key>&host=<name>
    # opens in a new tab. Copied from reader-host/dist (ZN_READER_DIST picks another build), minus the document worker (30 MB, layout
    # analysis of PDFs), pdf/ (PDF.js, only for PDFs, which open in the app's own reader) and host.js, which is rebuilt as one
    # classic script. zn-bridge.js is loaded first: it sends host.js's /api requests over the connector's native messaging.
    $ReaderDist = if ($env:ZN_READER_DIST) { $env:ZN_READER_DIST } else { Join-Path $RepoRoot "reader-host\dist" }
    $readerOut = Join-Path $OutDir "reader"
    if (Test-Path -LiteralPath $readerOut) { Remove-Item -LiteralPath $readerOut -Recurse -Force }
    if (Test-Path -LiteralPath (Join-Path $ReaderDist "reader.js") -PathType Leaf) {
        New-Item -ItemType Directory -Path $readerOut -Force | Out-Null
        $readerSkip = @("document-worker", "pdf", "reader.html", "index.html", "host.js")
        Get-ChildItem -LiteralPath $ReaderDist -Force |
            Where-Object { $readerSkip -notcontains $_.Name } |
            Copy-Item -Destination $readerOut -Recurse -Force

        $hostSrc = Join-Path $RepoRoot "reader-host\src\host.js"
        if (Get-Command bun -ErrorAction SilentlyContinue) {
            & bun build $hostSrc --outfile (Join-Path $readerOut "host.js") --minify --target browser --format iife
            if ($LASTEXITCODE -ne 0) {
                throw "bun build of reader-host/src/host.js failed with exit code $LASTEXITCODE"
            }
        } else {
            Copy-Item -LiteralPath (Join-Path $ReaderDist "host.js") -Destination (Join-Path $readerOut "host.js") -Force
        }

        Copy-Item -LiteralPath (Join-Path $ExtSrcDir "zn-bridge.js") -Destination (Join-Path $readerOut "zn-bridge.js") -Force
        $readerPage = [System.IO.File]::ReadAllText((Join-Path $RepoRoot "reader-host\src\index.html"))
        $readerScript = '<script src="reader.js"></script>'
        if (-not $readerPage.Contains($readerScript)) {
            throw "reader-host/src/index.html changed: put zn-bridge.js before reader.js"
        }
        $readerPage = $readerPage.Replace($readerScript, "<script src=`"zn-bridge.js`"></script>`n`t$readerScript")
        [System.IO.File]::WriteAllText((Join-Path $readerOut "index.html"), $readerPage, $utf8)
    } else {
        Write-Warning "[build-wasm-app] reader-host/dist not found (build it with reader-host/build.sh, or set ZN_READER_DIST): EPUBs and snapshots will not open in a tab."
    }
}

$outWasm = Join-Path $PkgDir "zn_gpui_web_bg.wasm"
$rawMb = [math]::Round((Get-Item -LiteralPath $outWasm).Length / 1MB, 2)
Write-Host "[build-wasm-app] Built pure-Rust GPUI WebAssembly bundle ($Target) in $OutDir ($rawMb MB raw)" -ForegroundColor Green
