<#
.SYNOPSIS
    Build Zinc desktop packages for the current OS using cargo-packager.
.DESCRIPTION
    Runs `cargo packager --release` for `gpui-rs/crates/zn-gpui-app` with the default
    package formats for the current platform:
      - Windows: nsis (per-user .exe installer with Word add-in + browser connector)
      - macOS:   app, dmg (Zinc.app + drag-install .dmg)
      - Linux:   deb, appimage (.deb package + .AppImage)

    On Windows, cargo-packager 0.11.8 does not expose an `installer-hooks` config key.
    When cargo-packager's default `installer.nsi` is available (under `$CARGO_HOME/registry/src`
    from `cargo install cargo-packager --locked`, or via `-NsisTemplate`), this script
    generates a patched template that `!include`s `gpui-rs/packaging/nsis/hooks.nsh` and
    invokes all four NSIS_HOOK_{PREINSTALL,POSTINSTALL,PREUNINSTALL,POSTUNINSTALL} macros.
    Otherwise it falls back to `[package.metadata.packager.nsis]`'s `preinstall-section`.

    Writes `.sha256` and `.version` sidecar files alongside each generated package, and
    optionally Authenticode-signs the Windows installer when `$env:ZN_SIGN_CERT` is set.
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
    [string]$NsisTemplate = "",
    [string]$OutDir = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$GpuiRsRoot = Split-Path -Parent $ScriptDir
$RepoRoot = Split-Path -Parent $GpuiRsRoot
$AppCrateDir = Join-Path $GpuiRsRoot "crates" | Join-Path -ChildPath "zn-gpui-app"

$RunningWindows = if (Test-Path variable:IsWindows) { $IsWindows } else { $true }
$RunningMacOS = if (Test-Path variable:IsMacOS) { $IsMacOS } else { $false }
$RunningLinux = if (Test-Path variable:IsLinux) { $IsLinux } else { (-not $RunningWindows -and -not $RunningMacOS) }

if (-not $OutDir) {
    $OutDir = Join-Path $GpuiRsRoot "dist" | Join-Path -ChildPath "packager"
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
if (-not $Version) {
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
}
$Version = $Version.TrimStart("v")

$GitSha = "00000000"
try {
    $shaOut = & git -C $RepoRoot rev-parse --short=8 HEAD 2>$null
    if ($LASTEXITCODE -eq 0 -and $shaOut) {
        $GitSha = $shaOut.Trim()
    }
} catch {
    # git unavailable in source tarball
}
$BuildDate = (Get-Date).ToUniversalTime().ToString("yyyyMMdd")
$BuildStamp = "$Version+$GitSha-$BuildDate"

Write-Host "[package] Platform: $(if ($RunningWindows) { 'Windows' } elseif ($RunningMacOS) { 'macOS' } else { 'Linux' }) | Version: $Version ($BuildStamp) | Formats: $($Formats -join ', ')" -ForegroundColor Cyan

# Export staging knobs for before-packaging-command (gpui-rs/scripts/stage-packager.ps1)
$env:ZN_RELEASE = $Version
if ($Offline) { $env:ZN_OFFLINE = "1" } else { Remove-Item Env:ZN_OFFLINE -ErrorAction SilentlyContinue }
if ($SkipBuild) { $env:ZN_SKIP_BUILD = "1" } else { Remove-Item Env:ZN_SKIP_BUILD -ErrorAction SilentlyContinue }
if ($SkipWord) { $env:ZN_SKIP_WORD = "1" } else { Remove-Item Env:ZN_SKIP_WORD -ErrorAction SilentlyContinue }
if ($SkipConnector) { $env:ZN_SKIP_CONNECTOR = "1" } else { Remove-Item Env:ZN_SKIP_CONNECTOR -ErrorAction SilentlyContinue }

function Find-CargoPackagerNsisTemplate {
    param([string]$ExplicitPath)
    if ($ExplicitPath) {
        if (-not (Test-Path -LiteralPath $ExplicitPath -PathType Leaf)) {
            throw "Specified -NsisTemplate was not found: $ExplicitPath"
        }
        return [IO.Path]::GetFullPath($ExplicitPath)
    }
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path ([Environment]::GetFolderPath("UserProfile")) ".cargo" }
    $regSrc = Join-Path $cargoHome "registry\src"
    if (-not (Test-Path -LiteralPath $regSrc -PathType Container)) {
        return $null
    }
    $candidates = @(
        Get-ChildItem -Path $regSrc -Filter "installer.nsi" -Recurse -File -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match 'cargo-packager-[^\\]+\\.*nsis\\installer\.nsi$' } |
        Sort-Object FullName -Descending
    )
    if ($candidates.Count -gt 0) {
        return $candidates[0].FullName
    }
    return $null
}

function New-PatchedNsisTemplate {
    param(
        [Parameter(Mandatory = $true)][string]$BaseTemplatePath,
        [Parameter(Mandatory = $true)][string]$HooksNshPath,
        [Parameter(Mandatory = $true)][string]$OutputTemplatePath
    )
    $content = [IO.File]::ReadAllText($BaseTemplatePath)
    $includeLine = "!include `"$HooksNshPath`""

    # 1. Include hooks.nsh right after LogicLib.nsh (or at the top of the template)
    if ($content -match '(?m)^!include\s+"?LogicLib\.nsh"?\s*$') {
        $content = [regex]::Replace($content, '(?m)^(!include\s+"?LogicLib\.nsh"?\s*)$', "`$1`r`n$includeLine", 1)
    } else {
        $content = "$includeLine`r`n$content"
    }

    # 2. Replace {{{preinstall_section}}} (or {{preinstall_section}}) with NSIS_HOOK_PREINSTALL
    $preSectionBlock = "Section `"-ZincPreInstall`"`r`n  !insertmacro NSIS_HOOK_PREINSTALL`r`nSectionEnd"
    if ($content -match '\{\{\{?\s*preinstall_section\s*\}\}\}?') {
        $content = [regex]::Replace($content, '\{\{\{?\s*preinstall_section\s*\}\}\}?', $preSectionBlock, 1)
    } else {
        $content = [regex]::Replace($content, '(?m)^(Section\s+"?Install"?\b)', "$preSectionBlock`r`n`r`n`$1", 1)
    }

    # 3. Inject NSIS_HOOK_POSTINSTALL at the end of Section Install
    $installPattern = '(?ms)(Section\s+"?Install"?\b.*?)(^\s*SectionEnd\b)'
    if (-not [regex]::IsMatch($content, $installPattern)) {
        throw "Could not locate 'Section Install ... SectionEnd' in base NSIS template: $BaseTemplatePath"
    }
    $content = [regex]::Replace($content, $installPattern, "`$1`r`n  !insertmacro NSIS_HOOK_POSTINSTALL`r`n`$2", 1)

    # 4. Inject NSIS_HOOK_PREUNINSTALL at the start and NSIS_HOOK_POSTUNINSTALL at the end of Section Uninstall
    $uninstallPattern = '(?ms)(Section\s+"?Uninstall"?[^\r\n]*\r?\n)(.*?)(^\s*SectionEnd\b)'
    if (-not [regex]::IsMatch($content, $uninstallPattern)) {
        throw "Could not locate 'Section Uninstall ... SectionEnd' in base NSIS template: $BaseTemplatePath"
    }
    $content = [regex]::Replace(
        $content,
        $uninstallPattern,
        "`$1  !insertmacro NSIS_HOOK_PREUNINSTALL`r`n`$2`r`n  !insertmacro NSIS_HOOK_POSTUNINSTALL`r`n`$3",
        1
    )

    $outDirParent = Split-Path -Parent $OutputTemplatePath
    New-Item -ItemType Directory -Path $outDirParent -Force | Out-Null
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [IO.File]::WriteAllText($OutputTemplatePath, $content, $utf8NoBom)
}

function Invoke-OptionalCodeSign {
    param([Parameter(Mandatory = $true)][string]$TargetFile)
    if (-not $RunningWindows -or -not $env:ZN_SIGN_CERT) { return }
    $signtool = Get-Command "signtool.exe" -ErrorAction SilentlyContinue
    if (-not $signtool) {
        $kitCandidates = @(
            Get-ChildItem -Path "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending
        )
        if ($kitCandidates.Count -gt 0) { $signtool = $kitCandidates[0].FullName }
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
        if ($env:ZN_SIGN_PASSWORD) { $signArgs += @("/p", $env:ZN_SIGN_PASSWORD) }
    } else {
        $signArgs += @("/sha1", $env:ZN_SIGN_CERT)
    }
    $signArgs += $TargetFile
    Write-Host "[package] Signing $(Split-Path -Leaf $TargetFile) with signtool..."
    & $signtool @signArgs
    if ($LASTEXITCODE -ne 0) {
        throw "signtool failed with exit code $LASTEXITCODE for $TargetFile"
    }
}

# 4. On Windows NSIS builds, patch cargo-packager's default installer.nsi with hooks.nsh when available
$OverlayConfigPath = $null
if ($RunningWindows -and ($Formats -contains "nsis")) {
    $hooksNsh = Join-Path $GpuiRsRoot "packaging\nsis\hooks.nsh"
    $baseNsi = Find-CargoPackagerNsisTemplate -ExplicitPath $NsisTemplate
    if ($baseNsi -and (Test-Path -LiteralPath $hooksNsh -PathType Leaf)) {
        $patchedNsi = Join-Path $GpuiRsRoot "dist\packager-nsis\installer.nsi"
        New-PatchedNsisTemplate -BaseTemplatePath $baseNsi -HooksNshPath $hooksNsh -OutputTemplatePath $patchedNsi
        Write-Host "[package] Patched NSIS template with hooks.nsh: $patchedNsi" -ForegroundColor Cyan

        # Place temporary Packager.toml overlay inside zn-gpui-app so all relative paths match Cargo.toml.
        $OverlayConfigPath = Join-Path $AppCrateDir ".packager-windows-generated.toml"
        $escapedTemplate = $patchedNsi.Replace('\', '/')
        $escapedOutDir = $OutDir.Replace('\', '/')
        $overlayToml = @"
# Auto-generated by gpui-rs/scripts/package.ps1 (temporary; deleted after cargo packager finishes)
name = "zinc"
product-name = "Zinc"
version = "$Version"
identifier = "io.github.aborakati.zinc"
description = "A fast, modern, Zotero-compatible reference manager"
long-description = "Zinc is a pure-Rust, Zotero-compatible reference manager built on Zed's GPUI. It reads and writes your Zotero library, formats citations with citeproc-js, renders PDFs natively, and supports sandboxed WebAssembly plugins."
homepage = "https://aborakati.github.io/zinc/"
publisher = "Zinc"
copyright = "AGPL-3.0-or-later. Not affiliated with the Zotero project."
category = "Productivity"
out-dir = "$escapedOutDir"
binaries-dir = "../../dist/zinc"
before-packaging-command = "pwsh -NoProfile -File ../../scripts/stage-packager.ps1"
icons = [
    "../../assets/icon.ico",
    "../../assets/icon.png",
]
resources = [
    { src = "../../dist/packager-resources", target = "." },
]

[[binaries]]
path = "zinc-gpui"
main = true

[[deep-link-protocols]]
name = "Zinc Protocol"
schemes = ["zinc"]
role = "viewer"

[nsis]
install-mode = "currentUser"
installer-icon = "../../assets/icon.ico"
compression = "lzma"
template = "$escapedTemplate"
"@
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [IO.File]::WriteAllText($OverlayConfigPath, $overlayToml, $utf8NoBom)
    } else {
        Write-Warning (
            "[package] Could not locate cargo-packager's default installer.nsi under `$CARGO_HOME\registry\src. " +
            "Falling back to [package.metadata.packager.nsis].preinstall-section (PreInstall + PreUninstall run, " +
            "but PostInstall Word/connector registration requires passing -NsisTemplate <path> or installing " +
            "cargo-packager from source via 'cargo install cargo-packager --locked')."
        )
    }
}

# 5. Invoke cargo packager --release
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

$packagerArgs = @(
    "packager",
    "--release",
    "--formats", ($Formats -join ","),
    "--out-dir", $OutDir
)
if ($OverlayConfigPath) {
    $packagerArgs += @("--config", $OverlayConfigPath)
}

Push-Location $AppCrateDir
try {
    Write-Host "[package] Running in ${AppCrateDir}: cargo $($packagerArgs -join ' ')" -ForegroundColor Cyan
    & cargo @packagerArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo packager failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
    if ($OverlayConfigPath -and (Test-Path -LiteralPath $OverlayConfigPath -PathType Leaf)) {
        Remove-Item -LiteralPath $OverlayConfigPath -Force -ErrorAction SilentlyContinue
    }
}

# 6. Sign Windows installer(s) and write .sha256 + .version metadata sidecars
$artifactPatterns = @("*.exe", "*.dmg", "*.deb", "*.AppImage")
$artifacts = @()
foreach ($pat in $artifactPatterns) {
    $artifacts += @(Get-ChildItem -Path $OutDir -Filter $pat -File -ErrorAction SilentlyContinue)
}

foreach ($art in $artifacts) {
    if ($RunningWindows -and $art.Extension -ieq ".exe") {
        Invoke-OptionalCodeSign -TargetFile $art.FullName
    }
    $hash = (Get-FileHash -LiteralPath $art.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    $leaf = $art.Name
    Set-Content -LiteralPath "$($art.FullName).sha256" -Value "$hash  $leaf" -Encoding Ascii
    Set-Content -LiteralPath "$($art.FullName).version" -Value $BuildStamp -Encoding Ascii
    Write-Host "[package] SHA-256 ($leaf): $hash"
}

Write-Host ""
Write-Host "[package] SUCCESS: packages written to $OutDir" -ForegroundColor Green
