<#
.SYNOPSIS
    Build the pure-Rust Zinc GPUI WebAssembly app (`zn-gpui-web`) using `gpui_web` + `gpui_wgpu`.
.DESCRIPTION
    Compiles `gpui-rs/crates/zn-gpui-web` to `wasm32-unknown-unknown` and generates ES module
    bindings via `wasm-bindgen --target web` into `gpui-rs/dist/web/`.
#>
[CmdletBinding()]
param(
    [switch]$Release,
    [switch]$Offline
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$GpuiRsRoot = Split-Path -Parent $ScriptDir
$OutDir = Join-Path $GpuiRsRoot "dist\web"
$PkgDir = Join-Path $OutDir "pkg"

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
Write-Host "[build-wasm-app] Running wasm-bindgen -> $PkgDir" -ForegroundColor Cyan
& wasm-bindgen --target web --no-typescript --out-dir $PkgDir $wasmPath
if ($LASTEXITCODE -ne 0) {
    throw "wasm-bindgen failed with exit code $LASTEXITCODE"
}

Copy-Item -LiteralPath (Join-Path $GpuiRsRoot "crates\zn-gpui-web\index.html") -Destination (Join-Path $OutDir "index.html") -Force

$outWasm = Join-Path $PkgDir "zn_gpui_web_bg.wasm"
$rawMb = [math]::Round((Get-Item -LiteralPath $outWasm).Length / 1MB, 2)
Write-Host "[build-wasm-app] Built pure-Rust GPUI WebAssembly bundle in $OutDir ($rawMb MB raw)" -ForegroundColor Green
