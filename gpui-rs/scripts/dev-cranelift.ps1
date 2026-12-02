<#
.SYNOPSIS
    Opt-in Cranelift debug builds/tests for the `gpui-rs` Rust workspace on nightly Rust.
.DESCRIPTION
    Ensures the `rustc-codegen-cranelift-preview` component is installed on the `nightly`
    toolchain (installing it if missing), then runs `cargo +nightly --config .cargo/cranelift.toml`
    with `--offline` and its own isolated target directory (`$env:ZN_CRANELIFT_TARGET_DIR`,
    `<CARGO_TARGET_DIR>-clif` if `CARGO_TARGET_DIR` is set, else `gpui-rs/target-clif`),
    never sharing the normal target directory.
.EXAMPLE
    ./gpui-rs/scripts/dev-cranelift.ps1 build -p zn-gpui-app
.EXAMPLE
    ./gpui-rs/scripts/dev-cranelift.ps1 test --lib -p zn-cite-runtime
.EXAMPLE
    ./gpui-rs/scripts/dev-cranelift.ps1 run -p zn-gpui-app -- --demo
#>

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$userArgs = @($args)
if ($userArgs.Count -eq 0 -or $userArgs[0] -in @("-h", "--help", "/?")) {
    Write-Host "Usage: ./gpui-rs/scripts/dev-cranelift.ps1 <cargo-subcommand> [cargo-args...]"
    Write-Host ""
    Write-Host "Examples:"
    Write-Host "  ./gpui-rs/scripts/dev-cranelift.ps1 build -p zn-gpui-app"
    Write-Host "  ./gpui-rs/scripts/dev-cranelift.ps1 test --lib -p zn-cite-runtime"
    Write-Host "  ./gpui-rs/scripts/dev-cranelift.ps1 run -p zn-gpui-app '--' --demo"
    Write-Host ""
    Write-Host "Environment:"
    Write-Host "  ZN_CRANELIFT_TARGET_DIR   Override target dir (default: <CARGO_TARGET_DIR>-clif if CARGO_TARGET_DIR is set, else gpui-rs/target-clif)"
    Write-Host "  ZN_CRANELIFT_KEEP_WRAPPER Set to 1 to keep RUSTC_WRAPPER / ~/.cargo rustc-wrapper (bypassed by default; kache can deadlock on nightly v8)"
    exit 0
}

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$GpuiRsRoot = Split-Path -Parent $ScriptDir
$RepoRoot = Split-Path -Parent $GpuiRsRoot
$ConfigPath = Join-Path $RepoRoot ".cargo\cranelift.toml"
$ManifestPath = Join-Path $GpuiRsRoot "Cargo.toml"

if (-not (Test-Path -LiteralPath $ConfigPath -PathType Leaf)) {
    throw "Cranelift config not found at: $ConfigPath"
}

$NormalTargetDir = if ($env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR
} else {
    Join-Path $GpuiRsRoot "target"
}

$TargetDir = if ($env:ZN_CRANELIFT_TARGET_DIR) {
    $env:ZN_CRANELIFT_TARGET_DIR
} elseif ($env:CARGO_TARGET_DIR) {
    "$($env:CARGO_TARGET_DIR.TrimEnd('\', '/'))-clif"
} else {
    Join-Path $GpuiRsRoot "target-clif"
}

$NormalizedTarget = [System.IO.Path]::GetFullPath($TargetDir).TrimEnd('\', '/')
$NormalizedNormal = [System.IO.Path]::GetFullPath($NormalTargetDir).TrimEnd('\', '/')
if ($NormalizedTarget.Equals($NormalizedNormal, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Refusing to share the normal target dir '$NormalTargetDir' for Cranelift builds."
}

# Verify nightly toolchain is installed.
$toolchains = & rustup toolchain list 2>&1
if ($LASTEXITCODE -ne 0) {
    throw "rustup toolchain list failed: $toolchains"
}
if (-not ($toolchains | Where-Object { $_ -match '^nightly(\b|-)' })) {
    throw "Nightly Rust toolchain is not installed. Run: rustup toolchain install nightly"
}

# Install rustc-codegen-cranelift-preview on nightly if missing (the only network step).
$installedComponents = & rustup component list --installed --toolchain nightly 2>&1
if ($LASTEXITCODE -ne 0) {
    throw "rustup component list failed: $installedComponents"
}
if (-not ($installedComponents | Where-Object { $_ -match '^rustc-codegen-cranelift' })) {
    Write-Host "[dev-cranelift] Installing rustc-codegen-cranelift-preview for nightly..." -ForegroundColor Cyan
    & rustup component add rustc-codegen-cranelift-preview --toolchain nightly
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to install rustc-codegen-cranelift-preview on nightly (exit $LASTEXITCODE)."
    }
}

# Build cargo argument list:
#   cargo +nightly --config <cranelift.toml> [--offline] <subcommand> [--manifest-path gpui-rs/Cargo.toml] <rest...>
$hasOffline = $false
$hasManifest = $false
$beforeDashDash = $true
foreach ($a in $userArgs) {
    if ($a -eq "--") {
        $beforeDashDash = $false
        continue
    }
    if ($beforeDashDash) {
        if ($a -eq "--offline") { $hasOffline = $true }
        if ($a -eq "--manifest-path" -or $a -like "--manifest-path=*") { $hasManifest = $true }
        if ($a -eq "--target-dir" -or $a -like "--target-dir=*") {
            # Guard against explicitly pointing at the normal target dir.
            $idx = [Array]::IndexOf($userArgs, $a)
            $explicitTarget = if ($a -like "--target-dir=*") {
                $a.Substring("--target-dir=".Length)
            } elseif ($idx + 1 -lt $userArgs.Count) {
                $userArgs[$idx + 1]
            } else {
                ""
            }
            if ($explicitTarget) {
                $normExplicit = [System.IO.Path]::GetFullPath($explicitTarget).TrimEnd('\', '/')
                if ($normExplicit.Equals($NormalizedNormal, [System.StringComparison]::OrdinalIgnoreCase)) {
                    throw "Refusing to share the normal target dir '$NormalTargetDir' for Cranelift builds."
                }
            }
        }
    }
}

$cargoArgs = @("+nightly", "--config", $ConfigPath)
if (-not $hasOffline) {
    $cargoArgs += "--offline"
}

$subcommand = $userArgs[0]
$cargoArgs += $subcommand

# Inject --manifest-path gpui-rs/Cargo.toml after the subcommand unless already given
# or the user invoked a non-manifest command like `help` or `--version`.
if (-not $hasManifest -and -not $subcommand.StartsWith("-") -and $subcommand -notin @("help", "version")) {
    $cargoArgs += @("--manifest-path", $ManifestPath)
}

if ($userArgs.Count -gt 1) {
    $cargoArgs += $userArgs[1..($userArgs.Count - 1)]
}

# Ensure .cargo/config.toml's relative linker path resolves cleanly even if invoked outside repo/gpui-rs root.
$cwd = (Get-Location).Path
$needsPop = $false
$hasLinkerRel = (Test-Path -LiteralPath (Join-Path $cwd "gpui-rs\scripts\win-link.cmd") -PathType Leaf) -or
                (Test-Path -LiteralPath (Join-Path $cwd "scripts\win-link.cmd") -PathType Leaf)

$prevTargetDir = $env:CARGO_TARGET_DIR
$hadTargetDir = Test-Path Env:CARGO_TARGET_DIR
$prevWrapper = $env:RUSTC_WRAPPER
$hadWrapper = Test-Path Env:RUSTC_WRAPPER
$bypassWrapper = $env:ZN_CRANELIFT_KEEP_WRAPPER -ne "1"

try {
    if (-not $hasLinkerRel) {
        Push-Location -LiteralPath $RepoRoot
        $needsPop = $true
    }
    $env:CARGO_TARGET_DIR = $TargetDir
    if ($bypassWrapper) {
        # Disable machine-local rustc-wrapper (e.g. kache in ~/.cargo/config.toml), which can
        # deadlock on large nightly crates like v8. Set ZN_CRANELIFT_KEEP_WRAPPER=1 to keep it.
        $env:RUSTC_WRAPPER = ""
    }

    Write-Host "[dev-cranelift] CARGO_TARGET_DIR=$TargetDir" -ForegroundColor DarkGray
    Write-Host "[dev-cranelift] cargo $($cargoArgs -join ' ')" -ForegroundColor Cyan

    & cargo @cargoArgs
    exit $LASTEXITCODE
} finally {
    if ($needsPop) {
        Pop-Location
    }
    if ($hadTargetDir) {
        $env:CARGO_TARGET_DIR = $prevTargetDir
    } else {
        Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
    }
    if ($bypassWrapper) {
        if ($hadWrapper) {
            $env:RUSTC_WRAPPER = $prevWrapper
        } else {
            Remove-Item Env:RUSTC_WRAPPER -ErrorAction SilentlyContinue
        }
    }
}
