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
    (Join-Path $RepoRoot "core\node_modules\citeproc\citeproc_commonjs.js")
) | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) }
$CiteprocSrc = $CiteprocCandidates | Select-Object -First 1
if (-not $CiteprocSrc) {
    throw "Could not find citeproc_commonjs.js (set ZN_CITEPROC_JS or run 'bun install' in core/)."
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

$sqliteSrcDir = @(
    (Join-Path $GpuiRsRoot "assets\sqlite-wasm"),
    (Join-Path $RepoRoot "gpui-ui\node_modules\@sqlite.org\sqlite-wasm\dist")
) | Where-Object { Test-Path -LiteralPath $_ -PathType Container } | Select-Object -First 1
if (-not $sqliteSrcDir) {
    throw "Could not find sqlite-wasm assets directory (checked gpui-rs/assets/sqlite-wasm and gpui-ui/node_modules/@sqlite.org/sqlite-wasm/dist)."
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
    Copy-Item -LiteralPath (Join-Path $WebCrateDir "index.html") -Destination (Join-Path $OutDir "library.html") -Force

    $extDistSrc = Join-Path $RepoRoot "gpui-ui\dist-extension"
    if (Test-Path -LiteralPath $extDistSrc -PathType Container) {
        foreach ($extFile in @("offscreen.html", "offscreen.js", "db-worker.js", "sqlite3.wasm")) {
            $candidate = Join-Path $extDistSrc $extFile
            if (Test-Path -LiteralPath $candidate -PathType Leaf) {
                Copy-Item -LiteralPath $candidate -Destination (Join-Path $OutDir $extFile) -Force
            }
        }
        $readerSrc = Join-Path $extDistSrc "reader"
        if (Test-Path -LiteralPath $readerSrc -PathType Container) {
            Copy-Item -LiteralPath $readerSrc -Destination (Join-Path $OutDir "reader") -Recurse -Force
        }
    }
}

$outWasm = Join-Path $PkgDir "zn_gpui_web_bg.wasm"
$rawMb = [math]::Round((Get-Item -LiteralPath $outWasm).Length / 1MB, 2)
Write-Host "[build-wasm-app] Built pure-Rust GPUI WebAssembly bundle ($Target) in $OutDir ($rawMb MB raw)" -ForegroundColor Green
