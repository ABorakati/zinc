<#
.SYNOPSIS
    End-to-end Windows Velopack update verifier using real `vpk` and real `Update.exe`.
.DESCRIPTION
    Builds a tiny standalone Rust probe app (linking the exact `velopack` crate version declared in
    `gpui-rs/Cargo.toml`) at versions 0.5.5 and 0.6.0, packs both into a single throwaway releases
    directory with `vpk pack` (generating real full + delta `.nupkg` packages, `releases.win.json`,
    and real Velopack `Update.exe`), extracts the 0.5.5 portable archive into a temporary folder
    (never touching `%LOCALAPPDATA%\Zinc`, the registry, or Start Menu shortcuts), runs 0.5.5 to
    update from the local 0.6.0 release directory via real `Update.exe`, and exits non-zero unless
    the swapped installed executable reports version 0.6.0.
.EXAMPLE
    pwsh -NoProfile -File gpui-rs/scripts/test-velopack-e2e.ps1
.EXAMPLE
    pwsh -NoProfile -File gpui-rs/scripts/test-velopack-e2e.ps1 -Offline -KeepTemp
#>
[CmdletBinding()]
param(
    [string]$Version1 = "0.5.5",
    [string]$Version2 = "0.6.0",
    [string]$PackId = "ZincE2EProbe",
    [string]$PackTitle = "Zinc E2E Probe",
    [string]$Probe055 = "",
    [string]$Probe060 = "",
    [int]$TimeoutSeconds = 90,
    [switch]$Offline,
    [switch]$KeepTemp
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$GpuiRsRoot = Split-Path -Parent $ScriptDir
$DefaultIcon = Join-Path $GpuiRsRoot "assets\icon.ico"

# 1. Locate real `vpk` CLI
$vpkCmd = Get-Command "vpk" -ErrorAction SilentlyContinue
$VpkExe = if ($vpkCmd) {
    $vpkCmd.Source
} else {
    $dotnetTool = Join-Path $env:USERPROFILE ".dotnet\tools\vpk.exe"
    if (Test-Path -LiteralPath $dotnetTool -PathType Leaf) { $dotnetTool } else { $null }
}
if (-not $VpkExe) {
    throw "vpk was not found on PATH or at $env:USERPROFILE\.dotnet\tools\vpk.exe. Install it with: dotnet tool install -g vpk"
}

$WorkRoot = Join-Path ([IO.Path]::GetTempPath()) ("zn-velopack-e2e-" + [Guid]::NewGuid().ToString("N"))
$ReleasesDir = Join-Path $WorkRoot "releases"
$Stage1 = Join-Path $WorkRoot "stage-v1"
$Stage2 = Join-Path $WorkRoot "stage-v2"
$InstallDir = Join-Path $WorkRoot "install"
$ReceiptPath = Join-Path $WorkRoot "update-receipt.txt"

function Build-ProbeCrate {
    param(
        [Parameter(Mandatory = $true)][string]$Version,
        [Parameter(Mandatory = $true)][string]$OutExe,
        [Parameter(Mandatory = $true)][string]$CrateDir,
        [Parameter(Mandatory = $true)][string]$TargetDir
    )
    $env:PROBE_VERSION = $Version
    $cargoArgs = @("build", "--manifest-path", (Join-Path $CrateDir "Cargo.toml"), "--target-dir", $TargetDir)
    if ($Offline) {
        $cargoArgs += "--offline"
    }
    Write-Host "[test-velopack-e2e] Building probe v$Version..." -ForegroundColor Cyan
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed for probe v$Version (exit $LASTEXITCODE)"
    }
    $built = Join-Path $TargetDir "debug\zinc-e2e-probe.exe"
    if (-not (Test-Path -LiteralPath $built -PathType Leaf)) {
        throw "Expected built probe executable at: $built"
    }
    New-Item -ItemType Directory -Path (Split-Path -Parent $OutExe) -Force | Out-Null
    Copy-Item -LiteralPath $built -Destination $OutExe -Force
}

function Invoke-VpkPack {
    param(
        [Parameter(Mandatory = $true)][string]$Version,
        [Parameter(Mandatory = $true)][string]$PackDir
    )
    $packArgs = @(
        "pack",
        "--packId", $PackId,
        "--packTitle", $PackTitle,
        "--packVersion", $Version,
        "--packDir", $PackDir,
        "--mainExe", "zinc-e2e-probe.exe",
        "--runtime", "win-x64",
        "--channel", "win",
        "--outputDir", $ReleasesDir
    )
    if (Test-Path -LiteralPath $DefaultIcon -PathType Leaf) {
        $packArgs += @("--icon", $DefaultIcon)
    }
    Write-Host "[test-velopack-e2e] Running: vpk $($packArgs -join ' ')" -ForegroundColor Cyan
    & $VpkExe @packArgs
    if ($LASTEXITCODE -ne 0) {
        throw "vpk pack failed for v$Version (exit $LASTEXITCODE)"
    }
}

try {
    New-Item -ItemType Directory -Path $ReleasesDir, $Stage1, $Stage2, $InstallDir -Force | Out-Null

    # 2. Prepare v1 and v2 probe executables
    $Exe1 = Join-Path $Stage1 "zinc-e2e-probe.exe"
    $Exe2 = Join-Path $Stage2 "zinc-e2e-probe.exe"

    if ($Probe055 -and $Probe060) {
        Copy-Item -LiteralPath ([IO.Path]::GetFullPath($Probe055)) -Destination $Exe1 -Force
        Copy-Item -LiteralPath ([IO.Path]::GetFullPath($Probe060)) -Destination $Exe2 -Force
    } else {
        $cargoToml = Get-Content -LiteralPath (Join-Path $GpuiRsRoot "Cargo.toml") -Raw
        $verMatch = [regex]::Match($cargoToml, 'velopack\s*=\s*"([^"]+)"')
        if (-not $verMatch.Success) {
            throw "Could not determine velopack version from gpui-rs/Cargo.toml"
        }
        $VelopackVersion = $verMatch.Groups[1].Value

        $CrateDir = Join-Path $WorkRoot "probe-crate"
        $SrcDir = Join-Path $CrateDir "src"
        $TargetDir = Join-Path $WorkRoot "probe-target"
        New-Item -ItemType Directory -Path $SrcDir -Force | Out-Null

        @"
[package]
name = "zinc-e2e-probe"
version = "0.1.0"
edition = "2021"

[dependencies]
velopack = "=$VelopackVersion"
"@ | Set-Content -LiteralPath (Join-Path $CrateDir "Cargo.toml") -Encoding UTF8

        @'
use std::env;
use std::fs;
use std::path::PathBuf;
use velopack::{sources::FileSource, UpdateCheck, UpdateManager, VelopackApp};

const PROBE_VERSION: &str = match option_env!("PROBE_VERSION") {
    Some(v) => v,
    None => "0.0.0",
};

fn main() {
    VelopackApp::build().run();

    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--print-version") {
        let manifest_ver = velopack::locator::auto_locate_app_manifest(
            velopack::locator::LocationContext::FromCurrentExe,
        )
        .ok()
        .map(|loc| loc.get_manifest_version_full_string())
        .unwrap_or_else(|| "unmanaged".to_owned());
        println!("probe={PROBE_VERSION} manifest={manifest_ver}");
        return;
    }

    if args.first().map(String::as_str) == Some("--update-from") {
        let source_dir = args.get(1).expect("missing --update-from <dir>");
        let receipt_path = args
            .iter()
            .position(|a| a == "--receipt")
            .and_then(|idx| args.get(idx + 1))
            .map(PathBuf::from)
            .expect("missing --receipt <path>");

        let um = UpdateManager::new(FileSource::new(source_dir), None, None)
            .expect("UpdateManager::new failed");
        match um.check_for_updates().expect("check_for_updates failed") {
            UpdateCheck::UpdateAvailable(info) => {
                let target_ver = info.TargetFullRelease.Version.clone();
                let used_delta = !info.DeltasToTarget.is_empty();
                um.download_updates(&info, None)
                    .expect("download_updates failed");
                fs::write(
                    &receipt_path,
                    format!(
                        "from={PROBE_VERSION}\nto={target_ver}\ndelta={used_delta}\n"
                    ),
                )
                .expect("write receipt");
                um.wait_exit_then_apply_updates(&*info, true, false, Vec::<String>::new())
                    .expect("wait_exit_then_apply_updates failed");
            }
            UpdateCheck::NoUpdateAvailable | UpdateCheck::RemoteIsEmpty => {
                panic!("expected update from {PROBE_VERSION} in {source_dir}, found none");
            }
        }
        return;
    }

    eprintln!("usage: zinc-e2e-probe --print-version | --update-from <dir> --receipt <path>");
    std::process::exit(2);
}
'@ | Set-Content -LiteralPath (Join-Path $SrcDir "main.rs") -Encoding UTF8

        Build-ProbeCrate -Version $Version1 -OutExe $Exe1 -CrateDir $CrateDir -TargetDir $TargetDir
        Build-ProbeCrate -Version $Version2 -OutExe $Exe2 -CrateDir $CrateDir -TargetDir $TargetDir
    }

    # 3. Pack v1, preserve its portable zip before v2 overwrites it, then pack v2
    Invoke-VpkPack -Version $Version1 -PackDir $Stage1

    $PortableV1 = Join-Path $ReleasesDir "$PackId-win-Portable.zip"
    if (-not (Test-Path -LiteralPath $PortableV1 -PathType Leaf)) {
        $PortableCandidates = @(Get-ChildItem -LiteralPath $ReleasesDir -Filter "*-Portable.zip" -File)
        if ($PortableCandidates.Count -ne 1) {
            throw "Expected one *-Portable.zip in $ReleasesDir after packing v$Version1, found $($PortableCandidates.Count)."
        }
        $PortableV1 = $PortableCandidates[0].FullName
    }
    $PortableV1Copy = Join-Path $WorkRoot "$PackId-$Version1-Portable.zip"
    Copy-Item -LiteralPath $PortableV1 -Destination $PortableV1Copy -Force

    Invoke-VpkPack -Version $Version2 -PackDir $Stage2

    $ReleasesJson = Join-Path $ReleasesDir "releases.win.json"
    if (-not (Test-Path -LiteralPath $ReleasesJson -PathType Leaf)) {
        throw "Missing releases.win.json in $ReleasesDir"
    }
    $FullNupkgs = @(Get-ChildItem -LiteralPath $ReleasesDir -Filter "*$Version2*-full.nupkg" -File)
    if ($FullNupkgs.Count -eq 0) {
        throw "Expected full .nupkg for v$Version2 in $ReleasesDir"
    }
    $DeltaNupkgs = @(Get-ChildItem -LiteralPath $ReleasesDir -Filter "*$Version2*-delta.nupkg" -File)
    Write-Host "[test-velopack-e2e] Packed v$Version1 -> v$Version2 (full=$($FullNupkgs.Count), delta=$($DeltaNupkgs.Count))" -ForegroundColor Green

    # 4. Extract v1 portable archive into throwaway install folder (never touches %LOCALAPPDATA%\Zinc)
    Expand-Archive -LiteralPath $PortableV1Copy -DestinationPath $InstallDir -Force
    $InstalledExe = Join-Path $InstallDir "current\zinc-e2e-probe.exe"
    $UpdateExe = Join-Path $InstallDir "Update.exe"
    $SqVersion = Join-Path $InstallDir "current\sq.version"
    foreach ($p in @($InstalledExe, $UpdateExe, $SqVersion)) {
        if (-not (Test-Path -LiteralPath $p -PathType Leaf)) {
            throw "Expected extracted Velopack file missing: $p"
        }
    }

    $BeforeOut = (& $InstalledExe --print-version | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or $BeforeOut -notmatch "probe=$([regex]::Escape($Version1))\b" -or $BeforeOut -notmatch "manifest=$([regex]::Escape($Version1))\b") {
        throw "Unexpected pre-update version output: '$BeforeOut' (exit $LASTEXITCODE)"
    }
    Write-Host "[test-velopack-e2e] Pre-update check OK: $BeforeOut" -ForegroundColor Green

    # 5. Run v1 against the local v2 releases directory using real Update.exe
    $proc = Start-Process -FilePath $InstalledExe `
        -ArgumentList @("--update-from", $ReleasesDir, "--receipt", $ReceiptPath) `
        -Wait -PassThru -NoNewWindow
    if ($proc.ExitCode -ne 0) {
        throw "Probe v$Version1 updater invocation failed with exit code $($proc.ExitCode)"
    }
    if (-not (Test-Path -LiteralPath $ReceiptPath -PathType Leaf)) {
        throw "Probe v$Version1 did not write update receipt at $ReceiptPath"
    }
    Write-Host "[test-velopack-e2e] Update receipt:`n$(Get-Content -LiteralPath $ReceiptPath -Raw)" -ForegroundColor Cyan

    # 6. Wait for real Update.exe to swap current/ from v1 to v2
    $Deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    $UpdatedOk = $false
    $LastOut = ""
    while ((Get-Date) -lt $Deadline) {
        $manifestText = Get-Content -LiteralPath $SqVersion -Raw -ErrorAction SilentlyContinue
        if ($manifestText -and $manifestText -match "<version>$([regex]::Escape($Version2))</version>") {
            try {
                $LastOut = (& $InstalledExe --print-version 2>&1 | Out-String).Trim()
                if ($LASTEXITCODE -eq 0 -and $LastOut -match "probe=$([regex]::Escape($Version2))\b" -and $LastOut -match "manifest=$([regex]::Escape($Version2))\b") {
                    $UpdatedOk = $true
                    break
                }
            } catch {
                $LastOut = $_.Exception.Message
            }
        }
        Start-Sleep -Milliseconds 250
    }

    if (-not $UpdatedOk) {
        $curManifest = Get-Content -LiteralPath $SqVersion -Raw -ErrorAction SilentlyContinue
        throw "Velopack update did not reach v$Version2 within ${TimeoutSeconds}s. Last probe output='$LastOut'. sq.version='$curManifest'"
    }

    Write-Host "[test-velopack-e2e] SUCCESS: real vpk + Update.exe updated $Version1 -> $Version2 ($LastOut)" -ForegroundColor Green
}
finally {
    if ($KeepTemp) {
        Write-Host "[test-velopack-e2e] Keeping temp dir: $WorkRoot" -ForegroundColor Yellow
    } elseif (Test-Path -LiteralPath $WorkRoot) {
        Remove-Item -LiteralPath $WorkRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
