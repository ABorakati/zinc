<#
.SYNOPSIS
    Stage a 100% self-contained, Bun-free and Node-free Zinc GPUI standalone distribution.
.DESCRIPTION
    Builds `zinc-gpui.exe` (unless -SkipBuild is passed) and stages the executable plus all
    runtime vendor assets (Lucide SVGs, Google Fonts TTFs, CSL styles, icon.ico, and optional
    citeproc_commonjs.js / Zotero translators when opted in) into `gpui-rs/dist/zinc/`. Verifies
    zero Bun/Node artifacts exist.
#>
[CmdletBinding()]
param(
    [switch]$Release,
    [switch]$Offline,
    [switch]$SkipBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$GpuiRsRoot = Split-Path -Parent $ScriptDir
$RepoRoot = Split-Path -Parent $GpuiRsRoot
. (Join-Path $ScriptDir "windows-packaging-common.ps1")
$ManifestPath = Join-Path $GpuiRsRoot "Cargo.toml"
$TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $GpuiRsRoot "target" }
$ProfileDir = if ($Release) { "release" } else { "debug" }
$DistRoot = Join-Path $GpuiRsRoot "dist"
$CliTargetDir = Join-Path $TargetDir "cli"
$BundleDir = Join-Path $DistRoot "zinc"
$VendorDir = Join-Path $BundleDir "vendor"

Write-Host "[bundle-standalone] Profile: $ProfileDir" -ForegroundColor Cyan

# 1. Build Zinc as zinc_app.dll. The zinc command and the starter (which becomes zinc-gpui.exe and loads that DLL) have
# the Visual C++ runtime linked in: the command's folder is on the PATH, where a DLL would be offered to other programs,
# and the starter must open at once.
if (-not $SkipBuild) {
    $cargoArgs = @(
        "build",
        "-p", "zn-gpui-dll",
        "--manifest-path", $ManifestPath,
        "--target-dir", $TargetDir
    )
    if ($Release) { $cargoArgs += "--release" }
    if ($Offline) { $cargoArgs += "--offline" }

    Write-Host "[bundle-standalone] Running: cargo $($cargoArgs -join ' ')"
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }

    $cliArgs = @("build", "-p", "zn-cli", "-p", "zn-starter", "--bins", "--manifest-path", $ManifestPath, "--target-dir", $CliTargetDir)
    if ($Release) { $cliArgs += "--release" }
    if ($Offline) { $cliArgs += "--offline" }
    $flagsVar = "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS"
    $flagsBefore = [Environment]::GetEnvironmentVariable($flagsVar)
    [Environment]::SetEnvironmentVariable($flagsVar, "$flagsBefore -C target-feature=+crt-static".Trim())
    try {
        Write-Host "[bundle-standalone] Running: cargo $($cliArgs -join ' ')"
        & cargo @cliArgs
    } finally {
        [Environment]::SetEnvironmentVariable($flagsVar, $flagsBefore)
    }
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build of zn-cli and zn-starter failed with exit code $LASTEXITCODE"
    }
}

$AppDllSrc = Join-Path (Join-Path $TargetDir $ProfileDir) "zinc_app.dll"
if (-not (Test-Path -LiteralPath $AppDllSrc -PathType Leaf)) {
    throw "Expected built app not found at: $AppDllSrc"
}
$StarterSrc = Join-Path (Join-Path $CliTargetDir $ProfileDir) "zinc-starter.exe"
if (-not (Test-Path -LiteralPath $StarterSrc -PathType Leaf)) {
    throw "Expected built starter not found at: $StarterSrc"
}
$CliBinarySrc = Join-Path (Join-Path $CliTargetDir $ProfileDir) "zinc.exe"
if (-not (Test-Path -LiteralPath $CliBinarySrc -PathType Leaf)) {
    throw "Expected built CLI binary not found at: $CliBinarySrc"
}

# 2. Prepare clean bundle directory
if (Test-Path -LiteralPath $BundleDir) {
    Remove-Item -LiteralPath $BundleDir -Recurse -Force
}
New-Item -ItemType Directory -Path $VendorDir -Force | Out-Null

# 3. Copy standalone executables (local embeddings run in-process via pure-Rust wgpu 30; zero ONNX/DirectML DLLs)
Copy-Item -LiteralPath $StarterSrc -Destination (Join-Path $BundleDir "zinc-gpui.exe") -Force
Copy-Item -LiteralPath $AppDllSrc -Destination (Join-Path $BundleDir "zinc_app.dll") -Force
New-Item -ItemType Directory -Path (Join-Path $BundleDir "bin") -Force | Out-Null
Copy-Item -LiteralPath $CliBinarySrc -Destination (Join-Path $BundleDir "bin\zinc.exe") -Force

Add-VisualCppRuntime -Dir $BundleDir -Tag "bundle-standalone"

# 4. Copy Lucide SVG icons once at package time (no node_modules in dist)
$IconsDst = Join-Path $VendorDir "icons"
New-Item -ItemType Directory -Path $IconsDst -Force | Out-Null
$IconCandidates = @(
    $env:ZN_ICONS_DIR,
    (Join-Path $GpuiRsRoot "assets\icons"),
    (Join-Path $RepoRoot "website\node_modules\lucide-static\icons")
) | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Container) }

$IconsSrc = $IconCandidates | Select-Object -First 1
if (-not $IconsSrc) {
    throw "Could not find Lucide icons directory (set ZN_ICONS_DIR or check gpui-rs/assets/icons)."
}
$IconFiles = @(Get-ChildItem -LiteralPath $IconsSrc -Filter "*.svg" -File)
foreach ($f in $IconFiles) {
    Copy-Item -LiteralPath $f.FullName -Destination (Join-Path $IconsDst $f.Name) -Force
}
Write-Host "[bundle-standalone] Staged $($IconFiles.Count) icons from $IconsSrc"

# 5. Copy the Google Fonts TTFs (variable fonts, plus static Bold/Italic and Arabic/Hebrew faces)
$FontsDst = Join-Path $VendorDir "fonts"
New-Item -ItemType Directory -Path $FontsDst -Force | Out-Null
$FontsSrcCandidates = @(
    $env:ZN_FONTS_DIR,
    (Join-Path $GpuiRsRoot "assets\fonts")
) | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Container) }

$FontsSrc = $FontsSrcCandidates | Select-Object -First 1
if (-not $FontsSrc) {
    throw "Could not find bundled fonts directory (set ZN_FONTS_DIR or check gpui-rs/assets/fonts)."
}
$RequiredFonts = @(
    "Inter-Variable.ttf",
    "SourceSerif4-Variable.ttf",
    "SourceSerif4-Italic-Variable.ttf",
    "Manrope-Variable.ttf",
    "IBMPlexSans-Variable.ttf",
    "SourceSans3-Variable.ttf",
    "Literata-Variable.ttf",
    "Literata-Italic-Variable.ttf",
    "Inter-Bold.ttf",
    "Inter-Italic.ttf",
    "Inter-BoldItalic.ttf",
    "Manrope-Regular.ttf",
    "Manrope-Bold.ttf",
    "IBMPlexSans-Bold.ttf",
    "IBMPlexSans-Italic.ttf",
    "SourceSans3-Regular.ttf",
    "SourceSans3-Bold.ttf",
    "SourceSans3-Italic.ttf",
    "SourceSerif4-Bold.ttf",
    "SourceSerif4-Italic.ttf",
    "Literata-Bold.ttf",
    "Literata-Italic.ttf",
    "NotoSansArabic-Regular.ttf",
    "NotoSansArabic-Bold.ttf",
    "NotoSansHebrew-Regular.ttf",
    "NotoSansHebrew-Bold.ttf"
)
$StagedFonts = 0
foreach ($fontName in $RequiredFonts) {
    $srcPath = Join-Path $FontsSrc $fontName
    if (-not (Test-Path -LiteralPath $srcPath -PathType Leaf)) {
        throw "Missing required font file: $srcPath"
    }
    Copy-Item -LiteralPath $srcPath -Destination (Join-Path $FontsDst $fontName) -Force
    $StagedFonts++
}
Write-Host "[bundle-standalone] Staged $StagedFonts TTF fonts from $FontsSrc"

# 6. Copy optional citeproc_commonjs.js (only when explicitly requested via ZN_CITEPROC_JS or ZN_BUNDLE_CITEPROC_JS=1)
$CiteprocSrc = $null
if ($env:ZN_CITEPROC_JS -and (Test-Path -LiteralPath $env:ZN_CITEPROC_JS -PathType Leaf)) {
    $CiteprocSrc = $env:ZN_CITEPROC_JS
} elseif ($env:ZN_BUNDLE_CITEPROC_JS -eq "1") {
    $DefaultCiteproc = Join-Path $GpuiRsRoot "assets\vendor\citeproc\citeproc_commonjs.js"
    if (Test-Path -LiteralPath $DefaultCiteproc -PathType Leaf) {
        $CiteprocSrc = $DefaultCiteproc
    }
}

$StagedCiteproc = $false
if ($CiteprocSrc) {
    Copy-Item -LiteralPath $CiteprocSrc -Destination (Join-Path $VendorDir "citeproc_commonjs.js") -Force
    $StagedCiteproc = $true
    Write-Host "[bundle-standalone] Staged optional citeproc_commonjs.js"
    $CiteprocLicense = Join-Path (Split-Path -Parent $CiteprocSrc) "LICENSE"
    if (Test-Path -LiteralPath $CiteprocLicense -PathType Leaf) {
        Copy-Item -LiteralPath $CiteprocLicense -Destination (Join-Path $VendorDir "citeproc-LICENSE.txt") -Force
    }
} else {
    Write-Host "[bundle-standalone] Skipping optional citeproc_commonjs.js (citeproc-rs is built in)"
}

# 7. Copy CSL styles (if present)
$StylesSrc = Join-Path $RepoRoot "data\styles"
$StagedStyles = 0
if (Test-Path -LiteralPath $StylesSrc -PathType Container) {
    $CslFiles = @(Get-ChildItem -LiteralPath $StylesSrc -Filter "*.csl" -File)
    if ($CslFiles.Count -gt 0) {
        $StylesDst = Join-Path $VendorDir "styles"
        New-Item -ItemType Directory -Path $StylesDst -Force | Out-Null
        foreach ($f in $CslFiles) {
            Copy-Item -LiteralPath $f.FullName -Destination (Join-Path $StylesDst $f.Name) -Force
        }
        $StagedStyles = $CslFiles.Count
    }
}
Write-Host "[bundle-standalone] Staged $StagedStyles CSL styles"

# 8. Optionally copy Zotero translators (default OFF; native Rust HTML metadata extraction is
#    built in. Only bundle Zotero translators when explicitly opted in via
#    $env:ZN_BUNDLE_ZOTERO_TRANSLATORS -eq "1").
$TranslatorsSrc = Join-Path $RepoRoot "core\vendor\zotero\translators"
$StagedTranslators = 0
if ($env:ZN_BUNDLE_ZOTERO_TRANSLATORS -eq "1") {
    if (Test-Path -LiteralPath $TranslatorsSrc -PathType Container) {
        $TransFiles = @(Get-ChildItem -LiteralPath $TranslatorsSrc -Filter "*.js" -File)
        if ($TransFiles.Count -gt 0) {
            $TranslatorsDst = Join-Path $VendorDir "translators"
            New-Item -ItemType Directory -Path $TranslatorsDst -Force | Out-Null
            foreach ($f in $TransFiles) {
                Copy-Item -LiteralPath $f.FullName -Destination (Join-Path $TranslatorsDst $f.Name) -Force
            }
            $StagedTranslators = $TransFiles.Count
        }
        Write-Host "[bundle-standalone] Staged $StagedTranslators optional Zotero translators from $TranslatorsSrc"
    } else {
        Write-Warning "[bundle-standalone] ZN_BUNDLE_ZOTERO_TRANSLATORS=1 set, but translator directory not found: $TranslatorsSrc"
    }
} else {
    Write-Host "[bundle-standalone] Skipping optional Zotero translators (native Rust HTML metadata extraction is built in; set ZN_BUNDLE_ZOTERO_TRANSLATORS=1 to bundle)"
}

# 8b. Precompile any shipped translator JavaScript to QuickJS bytecode with the freshly built
#     binary. Bytecode must match the linked QuickJS exactly, so it is generated here on the
#     packaging machine, never checked in. A failure means the binary is broken.
#     (The standalone citeproc-js worker is already AOT-compiled; no .qbc or .v8snap is produced.)
if ($StagedTranslators -gt 0) {
    Write-Host "[bundle-standalone] Precompiling translator JavaScript to QuickJS bytecode"
    # Release builds are Windows GUI programs: PowerShell waits for one (and sets $LASTEXITCODE) only when its output is piped.
    & (Join-Path $BundleDir "zinc-gpui.exe") --precompile-js $VendorDir | ForEach-Object { Write-Host $_ }
    if ($LASTEXITCODE -ne 0) {
        throw "'zinc-gpui.exe --precompile-js' failed (exit code $LASTEXITCODE); the built binary cannot precompile its JavaScript. Refusing to package."
    }
} else {
    Write-Host "[bundle-standalone] Skipping QuickJS bytecode precompilation (no shipped translators staged; citeproc-rs and native HTML metadata extraction are built in)"
}

# 9. Copy window icon (icon.ico)
$IconIcoCandidates = @(
    (Join-Path $GpuiRsRoot "assets\icon.ico")
) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf }
$IconIcoSrc = $IconIcoCandidates | Select-Object -First 1
if ($IconIcoSrc) {
    Copy-Item -LiteralPath $IconIcoSrc -Destination (Join-Path $VendorDir "icon.ico") -Force
    Write-Host "[bundle-standalone] Staged vendor/icon.ico from $IconIcoSrc"
} else {
    throw "Required Windows application icon not found in gpui-rs/assets/icon.ico"
}

# 10. Audit: confirm zero bun, node, or node_modules exist in dist/zinc
$ForbiddenNames = @("bun", "bun.exe", "node", "node.exe", "node_modules", "bun.lock", "bun.lockb", "package-lock.json")
$ForbiddenHits = @(
    Get-ChildItem -LiteralPath $BundleDir -Recurse -Force |
    Where-Object { $ForbiddenNames -contains $_.Name.ToLowerInvariant() }
)
if ($ForbiddenHits.Count -gt 0) {
    $paths = ($ForbiddenHits | ForEach-Object { $_.FullName }) -join ", "
    throw "Audit failed: forbidden Bun/Node artifacts found in bundle: $paths"
}

# 11. Compute exact bundle size
$AllFiles = @(Get-ChildItem -LiteralPath $BundleDir -Recurse -File)
$TotalBytes = ($AllFiles | Measure-Object -Property Length -Sum).Sum
if ($null -eq $TotalBytes) { $TotalBytes = 0 }
$TotalMB = [Math]::Round($TotalBytes / 1MB, 2)

Write-Host ""
Write-Host "[bundle-standalone] SUCCESS: $BundleDir" -ForegroundColor Green
Write-Host "[bundle-standalone] Files: $($AllFiles.Count) | Total size: $TotalMB MB ($TotalBytes bytes)"
Write-Host "[bundle-standalone] Verified: ZERO bun, node, or node_modules artifacts in gpui-rs/dist/zinc/"
