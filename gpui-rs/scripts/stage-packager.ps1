<#
.SYNOPSIS
    Cross-platform pre-packaging staging script invoked by cargo-packager's `before-packaging-command`.
.DESCRIPTION
    1. Builds the release `zinc-gpui` binary and stages `gpui-rs/dist/zinc/` via
       `bundle-standalone.ps1 -Release` (Windows) or `bundle-standalone.sh --release` (macOS/Linux).
    2. Writes `version.txt` (`<version>+<short-sha>-<yyyymmdd>`) into `dist/zinc/`.
    3. Stages `gpui-rs/dist/packager-resources/` (the cargo-packager `resources` folder): `vendor/` and
       `version.txt` on macOS/Linux, `version.txt` only on Windows (the Windows installer installs `dist/zinc/`
       itself, so the large `vendor/` folder is not copied twice).
    4. On Windows, also stages the installer components into `gpui-rs/dist/packager-components/`
       (`$env:ZN_COMPONENTS_DIR`), which `gpui-rs/packaging/nsis/installer.nsi` installs per component:
         installer/   zinc-installer-helper.ps1 (run by the installer and uninstaller)
         word/        the Microsoft Word COM add-in (addin/, install.ps1, uninstall.ps1)
         connector/   zinc-host.exe, install.ps1, uninstall.ps1, connector-howto.html, extension/
       The Word add-in and the connector are built by the shared functions in `windows-packaging-common.ps1`.
    5. Optionally Authenticode-signs Windows binaries when `$env:ZN_SIGN_CERT` is set.

    Environment knobs (typically set by `gpui-rs/scripts/package.ps1`):
      ZN_RELEASE        Version override (default: `version` in `gpui-rs/Cargo.toml`)
      ZN_BUILD_STAMP    Build stamp override (package.ps1 fixes it once per build)
      ZN_OFFLINE=1      Pass `--offline` to Cargo commands
      ZN_SKIP_BUILD=1   Reuse previously built binaries when already present
      ZN_SKIP_WORD=1    Leave the Word COM add-in out of the Windows installer
      ZN_SKIP_CONNECTOR=1 Leave the browser connector host out of the Windows installer
      ZN_COMPONENTS_DIR Folder for the staged installer components (default: gpui-rs/dist/packager-components)
      ZN_CONNECTOR_DIR  Path to unpacked browser extension build (optional)
      ZN_SIGN_CERT      PFX path or SHA-1 thumbprint for optional Authenticode signing (Windows)
      ZN_SIGN_PASSWORD  PFX password (optional, Windows)
      ZN_SIGN_TIMESTAMP Timestamp server URL (default: http://timestamp.digicert.com)
#>
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$GpuiRsRoot = Split-Path -Parent $ScriptDir
$RepoRoot = Split-Path -Parent $GpuiRsRoot
. (Join-Path $ScriptDir "windows-packaging-common.ps1")
$PSDefaultParameterValues["Invoke-OptionalCodeSign:Tag"] = "stage-packager"
$BundleDir = Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "zinc"
$ResourcesDir = Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "packager-resources"
$ComponentsDir = if ($env:ZN_COMPONENTS_DIR) { $env:ZN_COMPONENTS_DIR } else { Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "packager-components" }

$RunningWindows = if (Test-Path variable:IsWindows) { $IsWindows } else { $true }
$Offline = ($env:ZN_OFFLINE -eq "1")
$SkipBuild = ($env:ZN_SKIP_BUILD -eq "1")
$SkipWord = ($env:ZN_SKIP_WORD -eq "1")
$SkipConnector = ($env:ZN_SKIP_CONNECTOR -eq "1")

# 1. Resolve version and build stamp (<version>+<short-sha>-<yyyymmdd>)
$BuildInfo = Resolve-ZincBuildInfo -GpuiRsRoot $GpuiRsRoot -RepoRoot $RepoRoot
$Version = $BuildInfo.Version
$BuildStamp = $BuildInfo.BuildStamp

Write-Host "[stage-packager] Version: $Version (stamp: $BuildStamp) | Windows=$RunningWindows" -ForegroundColor Cyan

# 2. Build & stage standalone app + vendor/ (icons, fonts, citeproc-js, styles, translators, QuickJS bytecode)
if ($RunningWindows) {
    $bundleParams = @{ Release = $true }
    if ($Offline) { $bundleParams["Offline"] = $true }
    if ($SkipBuild) { $bundleParams["SkipBuild"] = $true }
    & (Join-Path $ScriptDir "bundle-standalone.ps1") @bundleParams

    $ExePath = Join-Path $BundleDir "zinc-gpui.exe"
    if (-not (Test-Path -LiteralPath $ExePath -PathType Leaf)) {
        throw "Expected zinc-gpui.exe not found at: $ExePath"
    }
    $CliExePath = Join-Path $BundleDir "zinc-cli.exe"
    if (-not (Test-Path -LiteralPath $CliExePath -PathType Leaf)) {
        throw "Expected zinc-cli.exe not found at: $CliExePath"
    }
    Invoke-OptionalCodeSign -TargetFile $ExePath
    Invoke-OptionalCodeSign -TargetFile $CliExePath
} else {
    $bundleArgs = @("--release")
    if ($Offline) { $bundleArgs += "--offline" }
    if ($SkipBuild) { $bundleArgs += "--skip-build" }
    & bash (Join-Path $ScriptDir "bundle-standalone.sh") @bundleArgs
    if ($LASTEXITCODE -ne 0) {
        throw "bundle-standalone.sh failed with exit code $LASTEXITCODE"
    }

    $BinPath = Join-Path $BundleDir "zinc-gpui"
    if (-not (Test-Path -LiteralPath $BinPath -PathType Leaf)) {
        throw "Expected zinc-gpui binary not found at: $BinPath"
    }
    $CliBinPath = Join-Path $BundleDir "zinc-cli"
    if (-not (Test-Path -LiteralPath $CliBinPath -PathType Leaf)) {
        throw "Expected zinc-cli binary not found at: $CliBinPath"
    }
}

# Write version stamp into dist/zinc
$VersionTxtPath = Join-Path $BundleDir "version.txt"
Set-Content -LiteralPath $VersionTxtPath -Value $BuildStamp -Encoding UTF8 -NoNewline

# 3. Assemble a clean packager-resources/ directory
if (Test-Path -LiteralPath $ResourcesDir) {
    Remove-Item -LiteralPath $ResourcesDir -Recurse -Force
}
New-Item -ItemType Directory -Path $ResourcesDir -Force | Out-Null
if (-not $RunningWindows) {
    Copy-Item -LiteralPath (Join-Path $BundleDir "vendor") -Destination (Join-Path $ResourcesDir "vendor") -Recurse -Force
}
Copy-Item -LiteralPath $VersionTxtPath -Destination (Join-Path $ResourcesDir "version.txt") -Force

# 4. Windows-only installer components: helper script, Word COM add-in, browser connector (+ optional extension)
if ($RunningWindows) {
    if (Test-Path -LiteralPath $ComponentsDir) {
        Remove-Item -LiteralPath $ComponentsDir -Recurse -Force
    }
    New-Item -ItemType Directory -Path $ComponentsDir -Force | Out-Null

    # 4a. Installer helper script (run by the installer and the uninstaller)
    $InstallerSrc = Join-Path $GpuiRsRoot "packaging\nsis\zinc-installer-helper.ps1"
    if (-not (Test-Path -LiteralPath $InstallerSrc -PathType Leaf)) {
        throw "Installer helper not found at: $InstallerSrc"
    }
    $InstallerDstDir = Join-Path $ComponentsDir "installer"
    New-Item -ItemType Directory -Path $InstallerDstDir -Force | Out-Null
    Copy-Item -LiteralPath $InstallerSrc -Destination (Join-Path $InstallerDstDir "zinc-installer-helper.ps1") -Force

    # 4b. Microsoft Word COM add-in
    if (-not $SkipWord) {
        $WordScriptsDir = Join-Path $RepoRoot "word"
        $WordStageCache = Join-Path $GpuiRsRoot "dist\packager-cache\word"
        Build-ZincWordAddin -RepoRoot $RepoRoot -StageDir $WordStageCache -SkipBuild:$SkipBuild -Tag "stage-packager"

        $WordDst = Join-Path $ComponentsDir "word"
        New-Item -ItemType Directory -Path $WordDst -Force | Out-Null
        Copy-Item -LiteralPath (Join-Path $WordStageCache "addin") -Destination (Join-Path $WordDst "addin") -Recurse -Force
        foreach ($scriptName in @("install.ps1", "uninstall.ps1")) {
            $srcScript = Join-Path $WordScriptsDir $scriptName
            if (-not (Test-Path -LiteralPath $srcScript -PathType Leaf)) {
                throw "Word add-in script not found at: $srcScript"
            }
            Copy-Item -LiteralPath $srcScript -Destination (Join-Path $WordDst $scriptName) -Force
        }
        Write-Host "[stage-packager] Staged Word COM add-in into $WordDst"
    } else {
        Write-Host "[stage-packager] ZN_SKIP_WORD=1: leaving the Word COM add-in out" -ForegroundColor Yellow
    }

    # 4c. Browser connector native-messaging host (+ optional unpacked MV3 extension)
    if (-not $SkipConnector) {
        $ConnDst = Join-Path $ComponentsDir "connector"
        $conn = Build-ZincConnector -RepoRoot $RepoRoot -GpuiRsRoot $GpuiRsRoot -StageDir $ConnDst -SkipBuild:$SkipBuild -Offline:$Offline -Tag "stage-packager"
        Write-Host "[stage-packager] Staged browser connector into $ConnDst (how-to: $($conn.HasHowto), extension: $($conn.HasExtension))"
    } else {
        Write-Host "[stage-packager] ZN_SKIP_CONNECTOR=1: leaving the browser connector out" -ForegroundColor Yellow
    }
}

Write-Host "[stage-packager] Staging complete: $ResourcesDir" -ForegroundColor Green
