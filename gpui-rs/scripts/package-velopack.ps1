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
    Pass `-StageOnly` and then `-PackOnly` to insert an external signing step (such as SignPath
    in GitHub Actions) between staging `gpui-rs/dist/velopack-stage/` and running `vpk pack`.
.EXAMPLE
    pwsh gpui-rs/scripts/package-velopack.ps1
.EXAMPLE
    pwsh gpui-rs/scripts/package-velopack.ps1 -Version 0.2.0 -DownloadPreviousRepo "https://github.com/ABorakati/zinc"
.EXAMPLE
    pwsh gpui-rs/scripts/package-velopack.ps1 -StageOnly
    pwsh gpui-rs/scripts/package-velopack.ps1 -PackOnly
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [switch]$Offline,
    [switch]$SkipBuild,
    [switch]$SkipWord,
    [switch]$SkipConnector,
    [switch]$StageOnly,
    [switch]$PackOnly,
    [string]$DownloadPreviousRepo = "",
    [string]$ReleaseNotes = "",
    [string]$OutDir = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if ($StageOnly -and $PackOnly) {
    throw "-StageOnly and -PackOnly cannot be combined."
}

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

# 1. Verify Velopack CLI (`vpk`) is installed (not needed for -StageOnly)
$VpkExe = $null
if (-not $StageOnly) {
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
}

$StageDir = Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "velopack-stage"

# 2. Resolve version and build stamp (<version>+<short-sha>-<yyyymmdd>)
if ($PackOnly -and -not $env:ZN_BUILD_STAMP) {
    $stagedVersionFile = Join-Path $StageDir "version.txt"
    if (Test-Path -LiteralPath $stagedVersionFile -PathType Leaf) {
        $stagedStamp = (Get-Content -LiteralPath $stagedVersionFile -Raw).Trim()
        if ($stagedStamp) {
            $env:ZN_BUILD_STAMP = $stagedStamp
        }
    }
}
$BuildInfo = Resolve-ZincBuildInfo -GpuiRsRoot $GpuiRsRoot -RepoRoot $RepoRoot -Version $Version
$Version = $BuildInfo.Version
$BuildStamp = $BuildInfo.BuildStamp

$env:ZN_RELEASE = $Version
$env:ZN_BUILD_STAMP = $BuildStamp

$modeLabel = if ($StageOnly) { "stage-only" } elseif ($PackOnly) { "pack-only" } else { "full" }
Write-Host "[package-velopack] Windows x64 ($modeLabel) | Version: $Version ($BuildStamp)$(if ($VpkExe) { " | vpk: $VpkExe" })" -ForegroundColor Cyan

if (-not $PackOnly) {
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
    $BundleDll = Join-Path $BundleDir "zinc_app.dll"
    if (-not (Test-Path -LiteralPath $BundleDll -PathType Leaf)) {
        throw "Expected zinc_app.dll not found at: $BundleDll"
    }
    $BundleCliExe = Join-Path $BundleDir "bin\zinc.exe"
    if (-not (Test-Path -LiteralPath $BundleCliExe -PathType Leaf)) {
        throw "Expected bin\zinc.exe not found at: $BundleCliExe"
    }

    # 4. Assemble clean Velopack staging directory (gpui-rs/dist/velopack-stage/)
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

    Assert-VisualCppRuntime -Root $StageDir -Tag "package-velopack"

    # 5. Sign executables (staged Word DLL and connector host are signed by their helpers)
    $StagedExe = Join-Path $StageDir "zinc-gpui.exe"
    Invoke-OptionalCodeSign -TargetFile $StagedExe
    Invoke-OptionalCodeSign -TargetFile (Join-Path $StageDir "zinc_app.dll")
    Invoke-OptionalCodeSign -TargetFile (Join-Path $StageDir "bin\zinc.exe")

    if ($StageOnly) {
        Write-Host "[package-velopack] -StageOnly complete: payload staged in $StageDir" -ForegroundColor Green
        return
    }
} else {
    if (-not (Test-Path -LiteralPath $StageDir -PathType Container)) {
        throw "-PackOnly requested, but staging directory does not exist: $StageDir"
    }
    foreach ($req in @("zinc-gpui.exe", "zinc_app.dll", "bin\zinc.exe")) {
        $reqPath = Join-Path $StageDir $req
        if (-not (Test-Path -LiteralPath $reqPath -PathType Leaf)) {
            throw "-PackOnly requested, but required staged file is missing: $reqPath"
        }
    }
    Assert-VisualCppRuntime -Root $StageDir -Tag "package-velopack"
    $StagedExe = Join-Path $StageDir "zinc-gpui.exe"
}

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

function Assert-WindowsIcoFormat([string]$Path) {
    $bytes = [IO.File]::ReadAllBytes($Path)
    if ($bytes.Length -lt 22) { throw "Invalid ICO file (too small): $Path" }
    $reserved = [BitConverter]::ToUInt16($bytes, 0)
    $icoType = [BitConverter]::ToUInt16($bytes, 2)
    $count = [BitConverter]::ToUInt16($bytes, 4)
    if ($reserved -ne 0 -or $icoType -ne 1 -or $count -lt 4) {
        throw "Invalid ICO header in $Path (reserved=$reserved type=$icoType count=$count)"
    }
    $seenSizes = @{}
    for ($i = 0; $i -lt $count; $i++) {
        $off = 6 + ($i * 16)
        $w = if ($bytes[$off] -eq 0) { 256 } else { [int]$bytes[$off] }
        $h = if ($bytes[$off + 1] -eq 0) { 256 } else { [int]$bytes[$off + 1] }
        $imgOff = [BitConverter]::ToInt32($bytes, $off + 12)
        if ($w -ne $h) { throw "Non-square ICO entry ${w}x${h} in $Path" }
        $seenSizes[$w] = $true
        $isPng = ($bytes[$imgOff] -eq 0x89 -and $bytes[$imgOff + 1] -eq 0x50 -and $bytes[$imgOff + 2] -eq 0x4E -and $bytes[$imgOff + 3] -eq 0x47)
        $isDib = ($bytes[$imgOff] -eq 0x28 -and $bytes[$imgOff + 1] -eq 0x00 -and $bytes[$imgOff + 2] -eq 0x00 -and $bytes[$imgOff + 3] -eq 0x00)
        if ($w -lt 256 -and -not $isDib) {
            throw "ICO entry ${w}x${h} in $Path must be uncompressed 32-bit BMP-DIB (0x28), not PNG"
        }
        if ($w -eq 256 -and -not ($isPng -or $isDib)) {
            throw "ICO entry 256x256 in $Path has unrecognized image header"
        }
    }
    foreach ($req in @(16, 24, 32, 48, 64, 256)) {
        if (-not $seenSizes.ContainsKey($req)) {
            throw "ICO $Path is missing required ${req}x${req} entry"
        }
    }
}

function Assert-PeHasEmbeddedIcon([string]$ExePath) {
    if (-not ('ZincIconVerify' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class ZincIconVerify {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern IntPtr LoadLibraryExW(string lpFileName, IntPtr hFile, uint dwFlags);
    [DllImport("kernel32.dll")]
    public static extern bool FreeLibrary(IntPtr hModule);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindResourceW(IntPtr hModule, IntPtr lpName, IntPtr lpType);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern IntPtr LoadImageW(IntPtr hinst, IntPtr name, uint type, int cx, int cy, uint fuLoad);
    [DllImport("user32.dll")]
    public static extern bool DestroyIcon(IntPtr hIcon);
}
'@
    }
    $mod = [ZincIconVerify]::LoadLibraryExW($ExePath, [IntPtr]::Zero, 2)
    if ($mod -eq [IntPtr]::Zero) {
        throw "Failed to open PE binary as datafile for icon check: $ExePath"
    }
    try {
        $groupRes = [ZincIconVerify]::FindResourceW($mod, [IntPtr]1, [IntPtr]14)
        if ($groupRes -eq [IntPtr]::Zero) {
            throw "PE binary is missing embedded RT_GROUP_ICON #1: $ExePath"
        }
        foreach ($sz in @(16, 32, 48)) {
            $hIcon = [ZincIconVerify]::LoadImageW($mod, [IntPtr]1, 1, $sz, $sz, 0)
            if ($hIcon -eq [IntPtr]::Zero) {
                throw "LoadImageW failed for RT_GROUP_ICON #1 at ${sz}x${sz} in $ExePath"
            }
            [ZincIconVerify]::DestroyIcon($hIcon) | Out-Null
        }
    } finally {
        [ZincIconVerify]::FreeLibrary($mod) | Out-Null
    }
}

Assert-WindowsIcoFormat $IconPath
$StagedVendorIcon = Join-Path $StageDir "vendor\icon.ico"
if (-not (Test-Path -LiteralPath $StagedVendorIcon -PathType Leaf)) {
    throw "Expected staged vendor\icon.ico not found at: $StagedVendorIcon"
}
Assert-WindowsIcoFormat $StagedVendorIcon
Assert-PeHasEmbeddedIcon $StagedExe
Write-Host "[package-velopack] Verified icon.ico format and embedded RT_GROUP_ICON #1 in $StagedExe" -ForegroundColor Green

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

Assert-PeHasEmbeddedIcon $SetupPath
Write-Host "[package-velopack] Verified embedded icon resource in $SetupPath" -ForegroundColor Green

Invoke-OptionalCodeSign -TargetFile $SetupPath
Write-ArtifactMetadata -ArtifactPath $SetupPath -Stamp $BuildStamp

if (Test-Path -LiteralPath $PortablePath -PathType Leaf) {
    Write-ArtifactMetadata -ArtifactPath $PortablePath -Stamp $BuildStamp
}

Write-Host ""
Write-Host "[package-velopack] SUCCESS: Windows Velopack release artifacts written to $OutDir" -ForegroundColor Green
