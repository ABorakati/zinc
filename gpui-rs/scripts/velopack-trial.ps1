<#
.SYNOPSIS
    Pack two Zinc build folders with Velopack (`vpk`), install version 1 silently, and print
    tester instructions for verifying in-app update to version 2.
.DESCRIPTION
    Packs -Build1 (version 1) and -Build2 (version 2) into one Velopack releases directory so
    the second pack produces both a full and a delta `.nupkg` alongside `releases.win.json`.
    Copies the v1 Setup.exe before pack 2 overwrites Setup.exe, installs v1 silently with
    `--silent`, and prints the exact steps to test Settings > Updates against the local folder
    feed (`ZN_VELOPACK_SOURCE`).

    Zinc installs only packages listed in a signed `zinc-packages.json`, so -SigningKey signs the releases folder
    with a test key. Make one first and build -Build1 (the copy that checks the update) with its public half:
        $env:ZN_UPDATE_PUBKEY = bun gpui-rs/scripts/sign-update-list.ts new-key C:\tmp\velo\test-key.json

    Uses PackId `ZincTrial` by default so nothing collides with a real Zinc install.
.EXAMPLE
    pwsh -NoProfile -File gpui-rs/scripts/velopack-trial.ps1 -Build1 C:\tmp\velo\b1 -Build2 C:\tmp\velo\b2 -SigningKey C:\tmp\velo\test-key.json
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Build1,

    [Parameter(Mandatory = $true)]
    [string]$Build2,

    [Parameter(Mandatory = $true)]
    [string]$SigningKey,

    [string]$Version1 = "0.3.2-trial.1",
    [string]$Version2 = "0.3.2-trial.2",
    [string]$PackId = "ZincTrial",
    [string]$PackTitle = "Zinc Trial",
    [string]$OutDir = "",
    [switch]$SkipVeloAppCheck,
    [switch]$SkipInstall
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$GpuiRsRoot = Split-Path -Parent $ScriptDir
$DefaultIcon = Join-Path $GpuiRsRoot "assets\icon.ico"

# 1. Verify vpk is installed
if (-not (Get-Command "vpk" -ErrorAction SilentlyContinue)) {
    throw "vpk was not found on PATH. Install it with: dotnet tool install -g vpk"
}

$Build1Full = [IO.Path]::GetFullPath($Build1)
$Build2Full = [IO.Path]::GetFullPath($Build2)
foreach ($dir in @($Build1Full, $Build2Full)) {
    if (-not (Test-Path -LiteralPath $dir -PathType Container)) {
        throw "Build directory not found: $dir"
    }
    if (-not (Test-Path -LiteralPath (Join-Path $dir "zinc-gpui.exe") -PathType Leaf)) {
        throw "Expected zinc-gpui.exe in build directory: $dir"
    }
}

$WorkRoot = if ($OutDir) {
    Split-Path -Parent ([IO.Path]::GetFullPath($OutDir))
} else {
    Join-Path $GpuiRsRoot "dist\velopack-trial"
}
$ReleasesDir = if ($OutDir) {
    [IO.Path]::GetFullPath($OutDir)
} else {
    Join-Path $WorkRoot "releases"
}
$StageRoot = Join-Path $WorkRoot "stage"
$Stage1 = Join-Path $StageRoot "build-1"
$Stage2 = Join-Path $StageRoot "build-2"

function Copy-CleanBuild {
    param(
        [Parameter(Mandatory = $true)][string]$SourceDir,
        [Parameter(Mandatory = $true)][string]$DestDir
    )
    if (Test-Path -LiteralPath $DestDir) {
        Remove-Item -LiteralPath $DestDir -Recurse -Force
    }
    New-Item -ItemType Directory -Path $DestDir -Force | Out-Null
    Copy-Item -Path (Join-Path $SourceDir "*") -Destination $DestDir -Recurse -Force

    # Strip components that will become separate installs (and any legacy uninstaller).
    foreach ($sub in @("word", "connector", "installer")) {
        $p = Join-Path $DestDir $sub
        if (Test-Path -LiteralPath $p) {
            Remove-Item -LiteralPath $p -Recurse -Force
        }
    }
    Get-ChildItem -LiteralPath $DestDir -Filter "uninstall*.exe" -File -ErrorAction SilentlyContinue |
        Remove-Item -Force
}

function Resolve-PackIcon {
    param([Parameter(Mandatory = $true)][string]$StageDir)
    $vendorIcon = Join-Path $StageDir "vendor\icon.ico"
    if (Test-Path -LiteralPath $vendorIcon -PathType Leaf) {
        return $vendorIcon
    }
    if (Test-Path -LiteralPath $DefaultIcon -PathType Leaf) {
        return $DefaultIcon
    }
    throw "No icon.ico found in $vendorIcon or $DefaultIcon"
}

function Invoke-VpkPack {
    param(
        [Parameter(Mandatory = $true)][string]$Version,
        [Parameter(Mandatory = $true)][string]$PackDir,
        [Parameter(Mandatory = $true)][string]$IconPath
    )
    $args = @(
        "pack",
        "--packId", $PackId,
        "--packTitle", $PackTitle,
        "--packVersion", $Version,
        "--packDir", $PackDir,
        "--mainExe", "zinc-gpui.exe",
        "--icon", $IconPath,
        "--runtime", "win-x64",
        "--outputDir", $ReleasesDir
    )
    if ($SkipVeloAppCheck) {
        $args += "--skipVeloAppCheck"
    }
    Write-Host "[velopack-trial] Running: vpk $($args -join ' ')" -ForegroundColor Cyan
    & vpk @args
    if ($LASTEXITCODE -ne 0) {
        throw "vpk pack failed for $Version with exit code $LASTEXITCODE"
    }
}

# 2. Stage clean build copies and reset releases directory
Write-Host "[velopack-trial] Staging builds into $StageRoot" -ForegroundColor Cyan
Copy-CleanBuild -SourceDir $Build1Full -DestDir $Stage1
Copy-CleanBuild -SourceDir $Build2Full -DestDir $Stage2

if (Test-Path -LiteralPath $ReleasesDir) {
    Remove-Item -LiteralPath $ReleasesDir -Recurse -Force
}
New-Item -ItemType Directory -Path $ReleasesDir -Force | Out-Null

# 3. Pack version 1 and preserve its Setup.exe before version 2 overwrites Setup.exe
$Icon1 = Resolve-PackIcon -StageDir $Stage1
Invoke-VpkPack -Version $Version1 -PackDir $Stage1 -IconPath $Icon1

$SetupCandidates = @(Get-ChildItem -LiteralPath $ReleasesDir -Filter "*-Setup.exe" -File -ErrorAction SilentlyContinue)
if ($SetupCandidates.Count -ne 1) {
    throw "Expected one *-Setup.exe in $ReleasesDir after packing $Version1, found $($SetupCandidates.Count)."
}
$V1SetupCopy = Join-Path $WorkRoot "$PackId-$Version1-Setup.exe"
Copy-Item -LiteralPath $SetupCandidates[0].FullName -Destination $V1SetupCopy -Force

# 4. Pack version 2 into the same releases directory so vpk builds a delta package
$Icon2 = Resolve-PackIcon -StageDir $Stage2
Invoke-VpkPack -Version $Version2 -PackDir $Stage2 -IconPath $Icon2

& bun (Join-Path $ScriptDir "sign-update-list.ts") sign $SigningKey $ReleasesDir
if ($LASTEXITCODE -ne 0) {
    throw "Signing the releases folder failed with exit code $LASTEXITCODE"
}

# 5. Report generated artifacts
Write-Host ""
Write-Host "[velopack-trial] Release artifacts in ${ReleasesDir}:" -ForegroundColor Green
Get-ChildItem -LiteralPath $ReleasesDir -File | Sort-Object Name | ForEach-Object {
    $mb = [Math]::Round($_.Length / 1MB, 2)
    Write-Host ("  {0,-48} {1,8:N2} MB" -f $_.Name, $mb)
}

# 6. Install version 1 silently
$InstallRoot = Join-Path $env:LOCALAPPDATA $PackId
$InstalledExe = Join-Path $InstallRoot "current\zinc-gpui.exe"
$UpdateExe = Join-Path $InstallRoot "Update.exe"

if (-not $SkipInstall) {
    Write-Host ""
    Write-Host "[velopack-trial] Installing $PackId $Version1 silently via $V1SetupCopy --silent" -ForegroundColor Cyan
    $proc = Start-Process -FilePath $V1SetupCopy -ArgumentList "--silent" -Wait -PassThru
    if ($proc.ExitCode -ne 0) {
        throw "Silent install of $V1SetupCopy failed with exit code $($proc.ExitCode)"
    }
    if (-not (Test-Path -LiteralPath $InstalledExe -PathType Leaf)) {
        throw "Expected installed executable not found at: $InstalledExe"
    }
    Write-Host "[velopack-trial] Installed $PackId $Version1 at $InstalledExe" -ForegroundColor Green
}

# 7. Print tester instructions
Write-Host ""
Write-Host "==================== TESTER STEPS ====================" -ForegroundColor Yellow
Write-Host "1. Launch installed v1 with ZN_VELOPACK_SOURCE pointing at the local releases folder:"
Write-Host "     `$env:ZN_VELOPACK_SOURCE = `"$ReleasesDir`""
Write-Host "     & `"$InstalledExe`" --tab settings"
Write-Host ""
Write-Host "2. Open Settings > Updates:"
Write-Host "   - Confirm the version badge shows Zinc $Version1."
Write-Host "   - Click 'Check for Updates' -> should find Zinc $Version2."
Write-Host "   - Click 'Download Update' -> progress bar & received/total MB fill, then 'Restart to Update' appears."
Write-Host "   - Click 'Restart to Update' -> observe:"
Write-Host "       * Does Zinc close, update, and relaunch with NO installer window, wizard, or prompt?"
Write-Host "       * After relaunch, open Settings > Updates and confirm Zinc $Version2 is running."
Write-Host ""
Write-Host "3. Clean up (uninstall $PackId) when done:"
Write-Host "     & `"$UpdateExe`" --uninstall --silent"
Write-Host "======================================================" -ForegroundColor Yellow
