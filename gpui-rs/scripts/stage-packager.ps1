<#
.SYNOPSIS
    Cross-platform pre-packaging staging script invoked by cargo-packager's `before-packaging-command`.
.DESCRIPTION
    1. Builds the release `zinc-gpui` binary and stages `gpui-rs/dist/zinc/` via
       `bundle-standalone.ps1 -Release` (Windows) or `bundle-standalone.sh --release` (macOS/Linux).
    2. Writes `version.txt` (`<version>+<short-sha>-<yyyymmdd>`).
    3. Stages `gpui-rs/dist/packager-resources/` containing `vendor/` and `version.txt` on all platforms.
    4. On Windows, also stages the Microsoft Word COM add-in (`word/`), the pure-Rust browser connector
       native-messaging host (`connector/`, plus the unpacked MV3 extension when a sibling checkout exists),
       and the NSIS installer helper (`installer/zinc-installer-helper.ps1`).
    5. Optionally Authenticode-signs Windows binaries when `$env:ZN_SIGN_CERT` is set.

    Environment knobs (typically set by `gpui-rs/scripts/package.ps1`):
      ZN_RELEASE        Version override (default: `version` in `gpui-rs/Cargo.toml`)
      ZN_OFFLINE=1      Pass `--offline` to Cargo commands
      ZN_SKIP_BUILD=1   Reuse previously built binaries when already present
      ZN_SKIP_WORD=1    Skip building/staging the Word COM add-in on Windows
      ZN_SKIP_CONNECTOR=1 Skip building/staging the browser connector host on Windows
      ZN_CONNECTOR_DIR  Path to sibling `zotero-next-connector` checkout (optional)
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
$BundleDir = Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "zinc"
$ResourcesDir = Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "packager-resources"

$RunningWindows = if (Test-Path variable:IsWindows) { $IsWindows } else { $true }
$Offline = ($env:ZN_OFFLINE -eq "1")
$SkipBuild = ($env:ZN_SKIP_BUILD -eq "1")
$SkipWord = ($env:ZN_SKIP_WORD -eq "1")
$SkipConnector = ($env:ZN_SKIP_CONNECTOR -eq "1")

# 1. Resolve version and build stamp (<version>+<short-sha>-<yyyymmdd>)
$Version = ""
if ($env:ZN_RELEASE) {
    $Version = $env:ZN_RELEASE.Trim()
} else {
    $cargoToml = Get-Content -LiteralPath (Join-Path $GpuiRsRoot "Cargo.toml") -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        $Version = "0.1.0"
    }
}
$Version = $Version.TrimStart("v")

$GitSha = "00000000"
try {
    $shaOut = & git -C $RepoRoot rev-parse --short=8 HEAD 2>$null
    if ($LASTEXITCODE -eq 0 -and $shaOut) {
        $GitSha = $shaOut.Trim()
    }
} catch {
    # git unavailable in source tarball; keep default sha
}
$BuildDate = (Get-Date).ToUniversalTime().ToString("yyyyMMdd")
$BuildStamp = "$Version+$GitSha-$BuildDate"

Write-Host "[stage-packager] Version: $Version (stamp: $BuildStamp) | Windows=$RunningWindows" -ForegroundColor Cyan

# Helper: optional Authenticode signing on Windows
function Invoke-OptionalCodeSign {
    param([Parameter(Mandatory = $true)][string]$TargetFile)

    if (-not $RunningWindows -or -not $env:ZN_SIGN_CERT) {
        return
    }
    $signtool = Get-Command "signtool.exe" -ErrorAction SilentlyContinue
    if (-not $signtool) {
        $kitCandidates = @(
            Get-ChildItem -Path "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending
        )
        if ($kitCandidates.Count -gt 0) {
            $signtool = $kitCandidates[0].FullName
        }
    } else {
        $signtool = $signtool.Source
    }
    if (-not $signtool) {
        throw "ZN_SIGN_CERT is set, but signtool.exe was not found on PATH or in Windows Kits."
    }

    $timestampUrl = if ($env:ZN_SIGN_TIMESTAMP) { $env:ZN_SIGN_TIMESTAMP } else { "http://timestamp.digicert.com" }
    $signArgs = @("sign", "/fd", "SHA256", "/tr", $timestampUrl, "/td", "SHA256")
    if (Test-Path -LiteralPath $env:ZN_SIGN_CERT -PathType Leaf) {
        $signArgs += @("/f", $env:ZN_SIGN_CERT)
        if ($env:ZN_SIGN_PASSWORD) {
            $signArgs += @("/p", $env:ZN_SIGN_PASSWORD)
        }
    } else {
        $signArgs += @("/sha1", $env:ZN_SIGN_CERT)
    }
    $signArgs += $TargetFile

    Write-Host "[stage-packager] Signing $(Split-Path -Leaf $TargetFile) with signtool..."
    & $signtool @signArgs
    if ($LASTEXITCODE -ne 0) {
        throw "signtool failed with exit code $LASTEXITCODE for $TargetFile"
    }
}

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
    Invoke-OptionalCodeSign -TargetFile $ExePath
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
}

# Write version stamp into dist/zinc
$VersionTxtPath = Join-Path $BundleDir "version.txt"
Set-Content -LiteralPath $VersionTxtPath -Value $BuildStamp -Encoding UTF8 -NoNewline

# 3. Assemble clean packager-resources/ directory shared across platforms
if (Test-Path -LiteralPath $ResourcesDir) {
    Remove-Item -LiteralPath $ResourcesDir -Recurse -Force
}
New-Item -ItemType Directory -Path $ResourcesDir -Force | Out-Null

Copy-Item -LiteralPath (Join-Path $BundleDir "vendor") -Destination (Join-Path $ResourcesDir "vendor") -Recurse -Force
Copy-Item -LiteralPath $VersionTxtPath -Destination (Join-Path $ResourcesDir "version.txt") -Force

# 4. Windows-only extras: Word COM add-in, Browser Connector host (+ optional extension), NSIS helper
if ($RunningWindows) {
    # 4a. NSIS PowerShell helper script (run by installer/uninstaller hooks)
    $InstallerSrc = Join-Path $GpuiRsRoot "packaging\nsis\zinc-installer-helper.ps1"
    if (-not (Test-Path -LiteralPath $InstallerSrc -PathType Leaf)) {
        throw "NSIS installer helper not found at: $InstallerSrc"
    }
    $InstallerDstDir = Join-Path $ResourcesDir "installer"
    New-Item -ItemType Directory -Path $InstallerDstDir -Force | Out-Null
    Copy-Item -LiteralPath $InstallerSrc -Destination (Join-Path $InstallerDstDir "zinc-installer-helper.ps1") -Force

    # 4b. Microsoft Word COM add-in (always included by default; cargo-packager NSIS has no components page)
    if (-not $SkipWord) {
        $WordScriptsDir = Join-Path $RepoRoot "word"
        $WordBuildScript = Join-Path $WordScriptsDir "build.ps1"
        $WordStageCache = Join-Path $GpuiRsRoot "dist\packager-cache\word"
        $WordDllPath = Join-Path $WordStageCache "addin\ZoteroNextWord.dll"
        $WordSidebarPath = Join-Path $WordStageCache "addin\sidebar\index.html"

        if (-not ($SkipBuild -and (Test-Path -LiteralPath $WordDllPath -PathType Leaf) -and (Test-Path -LiteralPath $WordSidebarPath -PathType Leaf))) {
            if (-not (Test-Path -LiteralPath $WordBuildScript -PathType Leaf)) {
                throw "Word add-in build script not found at: $WordBuildScript"
            }
            if (Test-Path -LiteralPath $WordStageCache) {
                Remove-Item -LiteralPath $WordStageCache -Recurse -Force
            }
            Write-Host "[stage-packager] Building Word COM add-in into $WordStageCache..." -ForegroundColor Cyan
            & pwsh -NoProfile -File $WordBuildScript -OutDir $WordStageCache
            if ($LASTEXITCODE -ne 0) {
                throw "word/build.ps1 failed with exit code $LASTEXITCODE"
            }
        }
        if (-not (Test-Path -LiteralPath $WordDllPath -PathType Leaf) -or -not (Test-Path -LiteralPath $WordSidebarPath -PathType Leaf)) {
            throw "Word add-in staging incomplete in $WordStageCache (missing ZoteroNextWord.dll or sidebar/index.html)"
        }
        Invoke-OptionalCodeSign -TargetFile $WordDllPath

        $WordDst = Join-Path $ResourcesDir "word"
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
        Write-Host "[stage-packager] ZN_SKIP_WORD=1: skipping Word COM add-in staging" -ForegroundColor Yellow
    }

    # 4c. Browser Connector native-messaging host (+ optional unpacked MV3 extension)
    if (-not $SkipConnector) {
        $ConnDst = Join-Path $ResourcesDir "connector"
        $ConnHostDst = Join-Path $ConnDst "zotero-next-host.exe"
        $ConnScriptsSrc = Join-Path $RepoRoot "connector-host"
        $NativeManifest = Join-Path $RepoRoot "core\native\Cargo.toml"
        $NativeTargetDir = Join-Path $RepoRoot "core\native\target"
        $BuiltHostExe = Join-Path $NativeTargetDir "release\zotero-next-host.exe"

        New-Item -ItemType Directory -Path $ConnDst -Force | Out-Null
        if (-not ($SkipBuild -and (Test-Path -LiteralPath $BuiltHostExe -PathType Leaf))) {
            $hostCargoArgs = @(
                "build",
                "--release",
                "-p", "zn-connector-host",
                "--bin", "zotero-next-host",
                "--manifest-path", $NativeManifest,
                "--target-dir", $NativeTargetDir
            )
            if ($Offline) { $hostCargoArgs += "--offline" }
            Write-Host "[stage-packager] Building pure-Rust connector host: cargo $($hostCargoArgs -join ' ')" -ForegroundColor Cyan
            & cargo @hostCargoArgs
            if ($LASTEXITCODE -ne 0) {
                throw "cargo build zn-connector-host failed with exit code $LASTEXITCODE"
            }
        }
        if (-not (Test-Path -LiteralPath $BuiltHostExe -PathType Leaf)) {
            throw "Expected built connector host not found at: $BuiltHostExe"
        }
        Copy-Item -LiteralPath $BuiltHostExe -Destination $ConnHostDst -Force
        Invoke-OptionalCodeSign -TargetFile $ConnHostDst

        foreach ($scriptName in @("install.ps1", "uninstall.ps1")) {
            $srcScript = Join-Path $ConnScriptsSrc $scriptName
            if (-not (Test-Path -LiteralPath $srcScript -PathType Leaf)) {
                throw "Connector script not found at: $srcScript"
            }
            Copy-Item -LiteralPath $srcScript -Destination (Join-Path $ConnDst $scriptName) -Force
        }

        $HowtoSrc = @(
            (Join-Path $GpuiRsRoot "assets\connector-howto.html"),
            (Join-Path $RepoRoot "gpui-ui\installer\connector-howto.html")
        ) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
        if ($HowtoSrc) {
            Copy-Item -LiteralPath $HowtoSrc -Destination (Join-Path $ConnDst "connector-howto.html") -Force
        }

        # Optionally bundle the unpacked Chrome/Edge MV3 extension if a built sibling checkout exists.
        $ExtRepo = if ($env:ZN_CONNECTOR_DIR) { $env:ZN_CONNECTOR_DIR } else { Join-Path (Split-Path -Parent $RepoRoot) "zotero-next-connector" }
        $ExtBuildSrc = Join-Path $ExtRepo "build\manifestv3"
        $ExtDst = Join-Path $ConnDst "extension"
        $HasExt = $false
        if (Test-Path -LiteralPath (Join-Path $ExtBuildSrc "manifest.json") -PathType Leaf) {
            New-Item -ItemType Directory -Path $ExtDst -Force | Out-Null
            foreach ($entry in (Get-ChildItem -LiteralPath $ExtBuildSrc -Force | Where-Object { $_.Name -ne "_metadata" })) {
                Copy-Item -LiteralPath $entry.FullName -Destination (Join-Path $ExtDst $entry.Name) -Recurse -Force
            }
            $HasExt = $true
        }
        Write-Host "[stage-packager] Staged browser connector into $ConnDst (extension bundled: $HasExt)"
    } else {
        Write-Host "[stage-packager] ZN_SKIP_CONNECTOR=1: skipping browser connector staging" -ForegroundColor Yellow
    }
}

Write-Host "[stage-packager] Staging complete: $ResourcesDir" -ForegroundColor Green
