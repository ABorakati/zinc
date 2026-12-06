<#
.SYNOPSIS
    Package the native Rust GPUI Zinc app for Windows x64 using Velopack (`vpk`).
.DESCRIPTION
    Builds `zinc-gpui.exe` and stages the standalone distribution (`vendor/`, `version.txt`,
    installer helper script, Microsoft Word COM add-in, and Browser Connector native-messaging
    host), then invokes `vpk pack` to produce:
      Zinc-win-Setup.exe      (+ .sha256, .version)
      Zinc-win-Portable.zip   (+ .sha256, .version)
      Zinc-<ver>-win-full.nupkg (and delta .nupkg when a previous release was downloaded)
      releases.win.json, assets.win.json, RELEASES

    Binaries and the setup executable are Authenticode-signed when `$env:ZN_SIGN_CERT` is set.
.EXAMPLE
    pwsh gpui-rs/scripts/package-velopack.ps1
.EXAMPLE
    pwsh gpui-rs/scripts/package-velopack.ps1 -Version 0.2.0 -DownloadPreviousRepo "https://github.com/ABorakati/zinc"
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [switch]$Offline,
    [switch]$SkipBuild,
    [switch]$SkipWord,
    [switch]$SkipConnector,
    [string]$DownloadPreviousRepo = "",
    [string]$ReleaseNotes = "",
    [string]$OutDir = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$GpuiRsRoot = Split-Path -Parent $ScriptDir
$RepoRoot = Split-Path -Parent $GpuiRsRoot
. (Join-Path $ScriptDir "windows-packaging-common.ps1")
$PSDefaultParameterValues["Invoke-OptionalCodeSign:Tag"] = "package-velopack"
$PSDefaultParameterValues["Write-ArtifactMetadata:Tag"] = "package-velopack"

if (-not $OutDir) {
    $OutDir = Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "release"
}
$OutDir = [IO.Path]::GetFullPath($OutDir)

# 1. Verify Velopack CLI (`vpk`) is installed
$vpkCmd = Get-Command "vpk" -ErrorAction SilentlyContinue
$VpkExe = if ($vpkCmd) {
    $vpkCmd.Source
} else {
    $dotnetTool = Join-Path $env:USERPROFILE ".dotnet\tools\vpk.exe"
    if (Test-Path -LiteralPath $dotnetTool -PathType Leaf) {
        $dotnetTool
    } else {
        $null
    }
}
if (-not $VpkExe) {
    throw "vpk was not found on PATH or at $env:USERPROFILE\.dotnet\tools\vpk.exe. Install it with: dotnet tool install -g vpk"
}

# 2. Resolve version and build stamp (<version>+<short-sha>-<yyyymmdd>)
$BuildInfo = Resolve-ZincBuildInfo -GpuiRsRoot $GpuiRsRoot -RepoRoot $RepoRoot -Version $Version
$Version = $BuildInfo.Version
$BuildStamp = $BuildInfo.BuildStamp

$env:ZN_RELEASE = $Version
$env:ZN_BUILD_STAMP = $BuildStamp

Write-Host "[package-velopack] Windows x64 | Version: $Version ($BuildStamp) | vpk: $VpkExe" -ForegroundColor Cyan

# 3. Build & stage standalone app + vendor/ into gpui-rs/dist/zinc/
$BundleDir = Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "zinc"
$bundleParams = @{ Release = $true }
if ($Offline) { $bundleParams["Offline"] = $true }
if ($SkipBuild) { $bundleParams["SkipBuild"] = $true }
& (Join-Path $ScriptDir "bundle-standalone.ps1") @bundleParams

$BundleExe = Join-Path $BundleDir "zinc-gpui.exe"
if (-not (Test-Path -LiteralPath $BundleExe -PathType Leaf)) {
    throw "Expected zinc-gpui.exe not found at: $BundleExe"
}

# 4. Assemble clean Velopack staging directory (gpui-rs/dist/velopack-stage/)
$StageDir = Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "velopack-stage"
if (Test-Path -LiteralPath $StageDir) {
    Remove-Item -LiteralPath $StageDir -Recurse -Force
}
New-Item -ItemType Directory -Path $StageDir -Force | Out-Null

foreach ($entry in (Get-ChildItem -LiteralPath $BundleDir -Force)) {
    Copy-Item -LiteralPath $entry.FullName -Destination (Join-Path $StageDir $entry.Name) -Recurse -Force
}

Set-Content -LiteralPath (Join-Path $StageDir "version.txt") -Value $BuildStamp -Encoding UTF8 -NoNewline

# 4a. Installer helper script
$InstallerSrc = Join-Path $GpuiRsRoot "packaging\nsis\zinc-installer-helper.ps1"
if (-not (Test-Path -LiteralPath $InstallerSrc -PathType Leaf)) {
    throw "Installer helper not found at: $InstallerSrc"
}
$InstallerDstDir = Join-Path $StageDir "installer"
New-Item -ItemType Directory -Path $InstallerDstDir -Force | Out-Null
Copy-Item -LiteralPath $InstallerSrc -Destination (Join-Path $InstallerDstDir "zinc-installer-helper.ps1") -Force

# 4b. Microsoft Word COM add-in
if (-not $SkipWord) {
    $WordScriptsDir = Join-Path $RepoRoot "word"
    $WordStageCache = Join-Path $GpuiRsRoot "dist\packager-cache\word"
    Build-ZincWordAddin -RepoRoot $RepoRoot -StageDir $WordStageCache -SkipBuild:$SkipBuild -Tag "package-velopack"

    $WordDst = Join-Path $StageDir "word"
    New-Item -ItemType Directory -Path $WordDst -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $WordStageCache "addin") -Destination (Join-Path $WordDst "addin") -Recurse -Force
    foreach ($scriptName in @("install.ps1", "uninstall.ps1")) {
        $srcScript = Join-Path $WordScriptsDir $scriptName
        if (-not (Test-Path -LiteralPath $srcScript -PathType Leaf)) {
            throw "Word add-in script not found at: $srcScript"
        }
        Copy-Item -LiteralPath $srcScript -Destination (Join-Path $WordDst $scriptName) -Force
    }
    Write-Host "[package-velopack] Staged Word COM add-in into $WordDst"
} else {
    Write-Host "[package-velopack] -SkipWord: leaving the Word COM add-in out" -ForegroundColor Yellow
}

# 4c. Browser connector native-messaging host (+ optional unpacked MV3 extension)
if (-not $SkipConnector) {
    $ConnDst = Join-Path $StageDir "connector"
    $conn = Build-ZincConnector -RepoRoot $RepoRoot -GpuiRsRoot $GpuiRsRoot -StageDir $ConnDst -SkipBuild:$SkipBuild -Offline:$Offline -Tag "package-velopack"
    Write-Host "[package-velopack] Staged browser connector into $ConnDst (how-to: $($conn.HasHowto), extension: $($conn.HasExtension))"
} else {
    Write-Host "[package-velopack] -SkipConnector: leaving the browser connector out" -ForegroundColor Yellow
}

# 5. Sign main executable (staged Word DLL and connector host are signed by their helpers)
$StagedExe = Join-Path $StageDir "zinc-gpui.exe"
Invoke-OptionalCodeSign -TargetFile $StagedExe

# 6. Prepare clean output directory and optionally download previous Velopack release for delta generation
if (Test-Path -LiteralPath $OutDir) {
    Remove-Item -LiteralPath $OutDir -Recurse -Force
}
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

if ($DownloadPreviousRepo) {
    $dlArgs = @(
        "download", "github",
        "--repoUrl", $DownloadPreviousRepo,
        "--channel", "win",
        "--outputDir", $OutDir
    )
    if ($env:GITHUB_TOKEN) {
        $dlArgs += @("--token", $env:GITHUB_TOKEN)
    }
    Write-Host "[package-velopack] Checking previous Velopack releases from $DownloadPreviousRepo (channel: win)..." -ForegroundColor Cyan
    try {
        & $VpkExe @dlArgs | Out-Host
        if ($LASTEXITCODE -ne 0) {
            Write-Warning "[package-velopack] Could not download previous Velopack release (exit code $LASTEXITCODE; expected if no prior Velopack release exists). Continuing without delta base."
            $global:LASTEXITCODE = 0
        }
    } catch {
        Write-Warning "[package-velopack] Could not download previous Velopack release ($($_.Exception.Message)). Continuing without delta base."
        $global:LASTEXITCODE = 0
    }
}

# 7. Run `vpk pack`
$IconPath = Join-Path $GpuiRsRoot "assets\icon.ico"
if (-not (Test-Path -LiteralPath $IconPath -PathType Leaf)) {
    throw "Expected Windows application icon not found at: $IconPath"
}

$packArgs = @(
    "pack",
    "--packId", "Zinc",
    "--packTitle", "Zinc",
    "--packVersion", $Version,
    "--packDir", $StageDir,
    "--mainExe", "zinc-gpui.exe",
    "--icon", $IconPath,
    "--runtime", "win-x64",
    "--channel", "win",
    "--outputDir", $OutDir
)
if ($ReleaseNotes -and (Test-Path -LiteralPath $ReleaseNotes -PathType Leaf)) {
    $packArgs += @("--releaseNotes", [IO.Path]::GetFullPath($ReleaseNotes))
}

Write-Host "[package-velopack] Running: vpk $($packArgs -join ' ')" -ForegroundColor Cyan
& $VpkExe @packArgs
if ($LASTEXITCODE -ne 0) {
    throw "vpk pack failed with exit code $LASTEXITCODE"
}

# 8. Validate expected Velopack artifacts, sign installer, and write .sha256 / .version sidecars
$SetupPath = Join-Path $OutDir "Zinc-win-Setup.exe"
$PortablePath = Join-Path $OutDir "Zinc-win-Portable.zip"
$ReleasesJsonPath = Join-Path $OutDir "releases.win.json"
$FullNupkgs = @(Get-ChildItem -Path $OutDir -Filter "*-full.nupkg" -File -ErrorAction SilentlyContinue)

if (-not (Test-Path -LiteralPath $SetupPath -PathType Leaf)) {
    throw "Expected Velopack installer not found at: $SetupPath"
}
if (-not (Test-Path -LiteralPath $ReleasesJsonPath -PathType Leaf)) {
    throw "Expected Velopack release feed not found at: $ReleasesJsonPath"
}
if ($FullNupkgs.Count -eq 0) {
    throw "Expected Velopack full package (*-full.nupkg) not found in: $OutDir"
}

Invoke-OptionalCodeSign -TargetFile $SetupPath
Write-ArtifactMetadata -ArtifactPath $SetupPath -Stamp $BuildStamp

if (Test-Path -LiteralPath $PortablePath -PathType Leaf) {
    Write-ArtifactMetadata -ArtifactPath $PortablePath -Stamp $BuildStamp
}

Write-Host ""
Write-Host "[package-velopack] SUCCESS: Windows Velopack release artifacts written to $OutDir" -ForegroundColor Green
