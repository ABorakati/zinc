<#
.SYNOPSIS
    Build Zinc desktop packages for the current OS using cargo-packager.
.DESCRIPTION
    Runs `cargo packager --release` for `gpui-rs/crates/zn-gpui-app` with the default
    package formats for the current platform:
      - Windows: nsis (per-user setup .exe with the Word add-in and the browser connector, plus the
                 portable .zip)
      - macOS:   app, dmg (Zinc.app + drag-install .dmg)
      - Linux:   deb, appimage (.deb package + .AppImage)

    Windows: the installer is built from Zinc's own NSIS template
    (`gpui-rs/packaging/nsis/installer.nsi`, the `template` key under
    `[package.metadata.packager.nsis]`). `gpui-rs/scripts/stage-packager.ps1` (cargo-packager's
    `before-packaging-command`) stages the payload: it builds the app, the Word add-in and the connector host
    with the same functions as `package-windows.ps1` (`windows-packaging-common.ps1`). This script passes the
    staging folders and the build stamp to the template through environment variables, then names the outputs
    the release tooling expects, in `gpui-rs/dist/release/`:
      Zinc-<version>-win-x64-setup.exe   (+ .sha256, .version)
      Zinc-<version>-win-x64.zip         (+ .sha256, .version)   the portable copy
    Other platforms write `.sha256` and `.version` sidecars next to each package in `gpui-rs/dist/packager/`.
    The Windows installer is signed (and the app and add-in binaries with it) when `$env:ZN_SIGN_CERT` is set.
.EXAMPLE
    pwsh gpui-rs/scripts/package.ps1
.EXAMPLE
    pwsh gpui-rs/scripts/package.ps1 -Version 0.2.0 -Offline
.EXAMPLE
    pwsh gpui-rs/scripts/package.ps1 -Formats deb
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [string[]]$Formats = @(),
    [switch]$Offline,
    [switch]$SkipBuild,
    [switch]$SkipWord,
    [switch]$SkipConnector,
    [string]$OutDir = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$GpuiRsRoot = Split-Path -Parent $ScriptDir
$RepoRoot = Split-Path -Parent $GpuiRsRoot
$AppCrateDir = Join-Path $GpuiRsRoot "crates" | Join-Path -ChildPath "zn-gpui-app"
. (Join-Path $ScriptDir "windows-packaging-common.ps1")
$PSDefaultParameterValues["Invoke-OptionalCodeSign:Tag"] = "package"
$PSDefaultParameterValues["Write-ArtifactMetadata:Tag"] = "package"

$RunningWindows = if (Test-Path variable:IsWindows) { $IsWindows } else { $true }
$RunningMacOS = if (Test-Path variable:IsMacOS) { $IsMacOS } else { $false }
$RunningLinux = if (Test-Path variable:IsLinux) { $IsLinux } else { (-not $RunningWindows -and -not $RunningMacOS) }

if (-not $OutDir) {
    # Windows packages go where the release tooling and CI look for them (the same folder as package-windows.ps1)
    $OutDir = if ($RunningWindows) { Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "release" } else { Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "packager" }
}
$OutDir = [IO.Path]::GetFullPath($OutDir)

# 1. Verify cargo-packager is installed
$packagerCmd = Get-Command "cargo-packager" -ErrorAction SilentlyContinue
if (-not $packagerCmd) {
    throw "cargo-packager was not found on PATH. Install it with: cargo install cargo-packager --locked"
}

# 2. Resolve default formats for the current OS
if (-not $Formats -or $Formats.Count -eq 0) {
    if ($RunningWindows) {
        $Formats = @("nsis")
    } elseif ($RunningMacOS) {
        $Formats = @("app", "dmg")
    } else {
        $Formats = @("deb", "appimage")
    }
}
# Normalize comma-separated entries (e.g., -Formats "app,dmg")
$Formats = @($Formats | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim().ToLowerInvariant() } | Where-Object { $_ })

# 3. Resolve version and build stamp
$BuildInfo = Resolve-ZincBuildInfo -GpuiRsRoot $GpuiRsRoot -RepoRoot $RepoRoot -Version $Version
$Version = $BuildInfo.Version
$BuildStamp = $BuildInfo.BuildStamp

Write-Host "[package] Platform: $(if ($RunningWindows) { 'Windows' } elseif ($RunningMacOS) { 'macOS' } else { 'Linux' }) | Version: $Version ($BuildStamp) | Formats: $($Formats -join ', ')" -ForegroundColor Cyan

# Export the staging knobs read by before-packaging-command (gpui-rs/scripts/stage-packager.ps1) and, on Windows,
# by the NSIS template (gpui-rs/packaging/nsis/installer.nsi)
$BundleDir = Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "zinc"
$ComponentsDir = Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "packager-components"
$env:ZN_RELEASE = $Version
$env:ZN_BUILD_STAMP = $BuildStamp
$env:ZN_BUNDLE_DIR = $BundleDir
$env:ZN_COMPONENTS_DIR = $ComponentsDir
if ($Offline) { $env:ZN_OFFLINE = "1" } else { Remove-Item Env:ZN_OFFLINE -ErrorAction SilentlyContinue }
if ($SkipBuild) { $env:ZN_SKIP_BUILD = "1" } else { Remove-Item Env:ZN_SKIP_BUILD -ErrorAction SilentlyContinue }
if ($SkipWord) { $env:ZN_SKIP_WORD = "1" } else { Remove-Item Env:ZN_SKIP_WORD -ErrorAction SilentlyContinue }
if ($SkipConnector) { $env:ZN_SKIP_CONNECTOR = "1" } else { Remove-Item Env:ZN_SKIP_CONNECTOR -ErrorAction SilentlyContinue }

# 4. Invoke cargo packager --release
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

# cargo-packager names the Windows installer zinc-gpui_<version>_x64-setup.exe: drop an earlier one so the new file is unambiguous
if ($RunningWindows) {
    Get-ChildItem -Path $OutDir -Filter "*_x64-setup.exe" -File -ErrorAction SilentlyContinue | Remove-Item -Force
}

# cargo-packager 0.11 downloads AppRun with mode 0764 (0744 after the usual umask), and current
# appimagetool refuses an AppRun other users cannot run. It skips files already in its tool cache,
# so put an executable copy there first.
if (-not $RunningWindows -and -not $RunningMacOS -and ($Formats -contains "appimage")) {
    $cacheRoot = if ($env:XDG_CACHE_HOME) { $env:XDG_CACHE_HOME } else { Join-Path $HOME ".cache" }
    $toolsDir = Join-Path $cacheRoot ".cargo-packager" | Join-Path -ChildPath "AppImage"
    $arch = (& uname -m).Trim()
    $appRun = Join-Path $toolsDir "AppRun-$arch"
    if (-not (Test-Path -LiteralPath $appRun -PathType Leaf)) {
        New-Item -ItemType Directory -Path $toolsDir -Force | Out-Null
        & curl -fsSL -o $appRun "https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/AppRun-$arch"
        if ($LASTEXITCODE -ne 0) { throw "AppRun download failed with exit code $LASTEXITCODE" }
    }
    & chmod 755 $appRun
    if ($LASTEXITCODE -ne 0) { throw "chmod of $appRun failed" }
}

$packagerArgs = @(
    "packager",
    "--release",
    "--formats", ($Formats -join ","),
    "--out-dir", $OutDir
)

Push-Location $AppCrateDir
try {
    Write-Host "[package] Running in ${AppCrateDir}: cargo $($packagerArgs -join ' ')" -ForegroundColor Cyan
    & cargo @packagerArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo packager failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

# 5. Windows: name the outputs the release tooling expects (installer and portable zip), sign and checksum them
if ($RunningWindows -and ($Formats -contains "nsis")) {
    $built = @(Get-ChildItem -Path $OutDir -Filter "*_x64-setup.exe" -File -ErrorAction SilentlyContinue)
    if ($built.Count -ne 1) {
        throw "Expected one cargo-packager installer (*_x64-setup.exe) in $OutDir, found $($built.Count)."
    }
    $SetupPath = Join-Path $OutDir "Zinc-$Version-win-x64-setup.exe"
    if (Test-Path -LiteralPath $SetupPath) {
        Remove-Item -LiteralPath $SetupPath -Force
    }
    Move-Item -LiteralPath $built[0].FullName -Destination $SetupPath
    Invoke-OptionalCodeSign -TargetFile $SetupPath
    Write-ArtifactMetadata -ArtifactPath $SetupPath -Stamp $BuildStamp

    # Portable copy: the staged app folder (zinc-gpui.exe, vendor/, version.txt), as package-windows.ps1 writes it
    $ZipPath = Join-Path $OutDir "Zinc-$Version-win-x64.zip"
    if (Test-Path -LiteralPath $ZipPath) {
        Remove-Item -LiteralPath $ZipPath -Force
    }
    Write-Host "[package] Creating portable archive: $ZipPath"
    Compress-Archive -Path (Join-Path $BundleDir "*") -DestinationPath $ZipPath -CompressionLevel Optimal
    Write-ArtifactMetadata -ArtifactPath $ZipPath -Stamp $BuildStamp
}

# 6. macOS and Linux: write .sha256 and .version metadata sidecars
if (-not $RunningWindows) {
    $artifactPatterns = @("*.dmg", "*.deb", "*.AppImage")
    $artifacts = @()
    foreach ($pat in $artifactPatterns) {
        $artifacts += @(Get-ChildItem -Path $OutDir -Filter $pat -File -ErrorAction SilentlyContinue)
    }
    foreach ($art in $artifacts) {
        Write-ArtifactMetadata -ArtifactPath $art.FullName -Stamp $BuildStamp
    }
}

Write-Host ""
Write-Host "[package] SUCCESS: packages written to $OutDir" -ForegroundColor Green
