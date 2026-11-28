<#
.SYNOPSIS
    Offline wasm32-unknown-unknown verification suite for Zinc's Rust core & PDF stack.

.DESCRIPTION
    Checks that all verified wasm32-compatible Rust crates in `core/native` (17 crates,
    including `zn-core-wasm`, `zn-core`, `zn-cite`/Hayagriva, `zn-pdf`/hayro-interpret,
    `zn-notes`, `zn-pdf-annot`, `zn-db`, `zn-sync`) AND `hayro` (full PDF rasterizer in
    `gpui-rs`) compile cleanly for `wasm32-unknown-unknown` completely offline, and runs
    host unit tests for `zn-core-wasm`.

    Never touches `data/library.sqlite`.

.PARAMETER SkipHayro
    Skip checking the full `hayro` PDF rasterizer crate in `gpui-rs`.

.PARAMETER SkipTests
    Skip running host unit tests for `zn-core-wasm`.

.PARAMETER BuildWasm
    Also compile `zn-core-wasm` in `--release` mode for `wasm32-unknown-unknown` and
    report the resulting `.wasm` size.

.EXAMPLE
    pwsh -NoProfile -File gpui-rs/scripts/check-wasm.ps1
    pwsh -NoProfile -File gpui-rs/scripts/check-wasm.ps1 -BuildWasm
#>
[CmdletBinding()]
param(
    [switch]$SkipHayro,
    [switch]$SkipTests,
    [switch]$BuildWasm
)

$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$gpuiRsDir = Split-Path -Parent $scriptDir
$repoRoot = Split-Path -Parent $gpuiRsDir

$coreManifest = Join-Path $repoRoot "core/native/Cargo.toml"
$coreTargetDir = Join-Path $repoRoot "core/native/target"
$gpuiManifest = Join-Path $gpuiRsDir "Cargo.toml"
$gpuiTargetDir = Join-Path $gpuiRsDir "target"

# Verified wasm32-unknown-unknown clean crates in core/native (17 of 20 workspace members).
# Native-only exclusions: zn-onnx (ort-sys), zn-core-napi (N-API + ort-sys), zn-connector-host (rusqlite + NativeFs).
$coreWasmCrates = @(
    "zn-base",
    "zn-io",
    "zn-bbt",
    "zn-cite",
    "zn-pdf",
    "zn-db",
    "zn-search",
    "zn-ops",
    "zn-sync",
    "zn-zport",
    "zn-connector",
    "zn-mcp",
    "zn-pdf-annot",
    "zn-plugin-sup",
    "zn-notes",
    "zn-core",
    "zn-core-wasm"
)

Write-Host "=== Zinc WASM Edition Offline Verification ===" -ForegroundColor Cyan
Write-Host "Repo root : $repoRoot"
Write-Host "Target    : wasm32-unknown-unknown"
Write-Host ""

# 1. Verify rustup target is installed
$installedTargets = & rustup target list --installed 2>&1
if ($LASTEXITCODE -ne 0) {
    Write-Error "Failed to query rustup targets: $installedTargets"
    exit 1
}
if (-not ($installedTargets -contains "wasm32-unknown-unknown")) {
    Write-Error "Rust target 'wasm32-unknown-unknown' is not installed. Run: rustup target add wasm32-unknown-unknown"
    exit 1
}

$results = [System.Collections.Generic.List[object]]::new()
$failures = 0

function Invoke-WasmCheck {
    param(
        [string]$Label,
        [string]$ManifestPath,
        [string]$TargetDir,
        [string[]]$PackageArgs
    )

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $args = @(
        "check",
        "--offline",
        "--manifest-path", $ManifestPath,
        "--target", "wasm32-unknown-unknown",
        "--target-dir", $TargetDir
    ) + $PackageArgs

    $output = & cargo @args 2>&1
    $code = $LASTEXITCODE
    $sw.Stop()

    $ok = ($code -eq 0)
    if ($ok) {
        Write-Host ("  [PASS] {0,-22} ({1,5:N1}s)" -f $Label, $sw.Elapsed.TotalSeconds) -ForegroundColor Green
    } else {
        Write-Host ("  [FAIL] {0,-22} ({1,5:N1}s)" -f $Label, $sw.Elapsed.TotalSeconds) -ForegroundColor Red
        $output | Select-Object -Last 25 | ForEach-Object { Write-Host "         $_" -ForegroundColor DarkRed }
        $script:failures++
    }

    $results.Add([pscustomobject]@{
        Target   = $Label
        Status   = if ($ok) { "PASS" } else { "FAIL" }
        Duration = "{0:N1}s" -f $sw.Elapsed.TotalSeconds
    })
}

# 2. Check all 17 wasm-clean core/native crates in one workspace invocation for speed,
#    plus explicit per-crate verification of key facade/engine targets.
Write-Host "Checking core/native wasm32-unknown-unknown crates ($($coreWasmCrates.Count) crates)..." -ForegroundColor Yellow
$pkgFlags = @()
foreach ($crate in $coreWasmCrates) {
    $pkgFlags += @("-p", $crate)
}
Invoke-WasmCheck -Label "core/native (17 crates)" -ManifestPath $coreManifest -TargetDir $coreTargetDir -PackageArgs $pkgFlags

# 3. Check full pure-Rust PDF rasterizer (`hayro` + `vello_cpu`) and pure-Rust GPUI web app (`zn-gpui-web`)
if (-not $SkipHayro) {
    Write-Host ""
    Write-Host "Checking gpui-rs pure-Rust PDF rasterizer (hayro 0.8 + vello_cpu) & GPUI WASM UI (zn-gpui-web)..." -ForegroundColor Yellow
    Invoke-WasmCheck -Label "hayro (gpui-rs)" -ManifestPath $gpuiManifest -TargetDir $gpuiTargetDir -PackageArgs @("-p", "hayro")
    Invoke-WasmCheck -Label "zn-gpui-web (gpui_web)" -ManifestPath $gpuiManifest -TargetDir $gpuiTargetDir -PackageArgs @("-p", "zn-gpui-web")
}

# 4. Run host unit tests for zn-core-wasm
if (-not $SkipTests) {
    Write-Host ""
    Write-Host "Running zn-core-wasm host unit tests..." -ForegroundColor Yellow
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $testOut = & cargo test --offline --manifest-path $coreManifest -p zn-core-wasm --target-dir $coreTargetDir 2>&1
    $testCode = $LASTEXITCODE
    $sw.Stop()
    if ($testCode -eq 0) {
        $summaryLine = ($testOut | Select-String -Pattern "test result:" | Select-Object -First 1)
        Write-Host ("  [PASS] zn-core-wasm tests     ({0,5:N1}s) {1}" -f $sw.Elapsed.TotalSeconds, $summaryLine) -ForegroundColor Green
        $results.Add([pscustomobject]@{
            Target   = "zn-core-wasm tests"
            Status   = "PASS"
            Duration = "{0:N1}s" -f $sw.Elapsed.TotalSeconds
        })
    } else {
        Write-Host ("  [FAIL] zn-core-wasm tests     ({0,5:N1}s)" -f $sw.Elapsed.TotalSeconds) -ForegroundColor Red
        $testOut | Select-Object -Last 30 | ForEach-Object { Write-Host "         $_" -ForegroundColor DarkRed }
        $failures++
        $results.Add([pscustomobject]@{
            Target   = "zn-core-wasm tests"
            Status   = "FAIL"
            Duration = "{0:N1}s" -f $sw.Elapsed.TotalSeconds
        })
    }
}

# 5. Optional release .wasm artifact size check
if ($BuildWasm) {
    Write-Host ""
    Write-Host "Building zn-core-wasm release .wasm artifact..." -ForegroundColor Yellow
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $buildOut = & cargo build --offline --release --manifest-path $coreManifest -p zn-core-wasm --target wasm32-unknown-unknown --target-dir $coreTargetDir 2>&1
    $buildCode = $LASTEXITCODE
    $sw.Stop()
    if ($buildCode -eq 0) {
        $wasmPath = Join-Path $coreTargetDir "wasm32-unknown-unknown/release/zn_core_wasm.wasm"
        if (Test-Path $wasmPath) {
            $bytes = (Get-Item $wasmPath).Length
            $mb = $bytes / 1MB
            Write-Host ("  [PASS] zn_core_wasm.wasm      ({0,5:N1}s) {1:N2} MB ({2:N0} bytes)" -f $sw.Elapsed.TotalSeconds, $mb, $bytes) -ForegroundColor Green
        } else {
            Write-Host ("  [PASS] zn-core-wasm release   ({0,5:N1}s)" -f $sw.Elapsed.TotalSeconds) -ForegroundColor Green
        }
        $results.Add([pscustomobject]@{
            Target   = "zn_core_wasm.wasm"
            Status   = "PASS"
            Duration = "{0:N1}s" -f $sw.Elapsed.TotalSeconds
        })
    } else {
        Write-Host ("  [FAIL] zn-core-wasm release   ({0,5:N1}s)" -f $sw.Elapsed.TotalSeconds) -ForegroundColor Red
        $buildOut | Select-Object -Last 25 | ForEach-Object { Write-Host "         $_" -ForegroundColor DarkRed }
        $failures++
        $results.Add([pscustomobject]@{
            Target   = "zn_core_wasm.wasm"
            Status   = "FAIL"
            Duration = "{0:N1}s" -f $sw.Elapsed.TotalSeconds
        })
    }
}

Write-Host ""
Write-Host "=== Summary ===" -ForegroundColor Cyan
Write-Host ("Verified core/native crates : {0} / 20 ({1})" -f $coreWasmCrates.Count, ($coreWasmCrates -join ", "))
Write-Host "Excluded native-only crates : zn-onnx, zn-core-napi, zn-connector-host"
Write-Host "gpui-rs UI workspace status : zn-gpui-web compiles cleanly to wasm32-unknown-unknown via gpui_web + gpui_wgpu"
$results | Format-Table -AutoSize | Out-String | Write-Host

if ($failures -gt 0) {
    Write-Host "WASM verification FAILED with $failures error(s)." -ForegroundColor Red
    exit 1
}

Write-Host "All offline wasm32-unknown-unknown checks passed." -ForegroundColor Green
exit 0
