<#
.SYNOPSIS
    Shared staging helpers for the Windows packaging scripts (dot-source this file).
.DESCRIPTION
    Used by gpui-rs/scripts/stage-packager.ps1 and gpui-rs/scripts/package.ps1 (cargo-packager / NSIS),
    so every Windows package stages the same payload:
      Resolve-ZincBuildInfo   version, short commit and build stamp (<version>+<short-sha>-<yyyymmdd>)
      Invoke-OptionalCodeSign Authenticode signing with signtool when $env:ZN_SIGN_CERT is set
      Write-ArtifactMetadata  <file>.sha256 and <file>.version sidecars
      Build-ZincWordAddin     builds the Word COM add-in with word/build.ps1 and signs its DLL
      Build-ZincConnector     builds zinc-host.exe and stages it with its scripts, how-to and extension
      Add-VisualCppRuntime    copies the Visual C++ runtime DLLs the programs of a folder load into it
      Assert-VisualCppRuntime fails when a staged program needs a Visual C++ runtime DLL that is not beside it
    Every function takes the repository paths it needs as parameters; none reads script-level variables.
#>

function Resolve-ZincBuildInfo {
    param(
        [Parameter(Mandatory = $true)][string]$GpuiRsRoot,
        [Parameter(Mandatory = $true)][string]$RepoRoot,
        [string]$Version = ""
    )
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
        # git unavailable in a source tarball; keep the default sha
    }
    $BuildDate = (Get-Date).ToUniversalTime().ToString("yyyyMMdd")
    # A parent script (package.ps1) fixes the stamp once so every stage of one build agrees on it.
    $BuildStamp = if ($env:ZN_BUILD_STAMP) { $env:ZN_BUILD_STAMP.Trim() } else { "$Version+$GitSha-$BuildDate" }

    $numParts = @($Version -split '[^0-9]+' | Where-Object { $_ -ne "" })
    while ($numParts.Count -lt 4) { $numParts += "0" }
    $NumVersion = ($numParts[0..3] -join ".")

    return [pscustomobject]@{
        Version    = $Version
        GitSha     = $GitSha
        BuildDate  = $BuildDate
        BuildStamp = $BuildStamp
        NumVersion = $NumVersion
    }
}

function Invoke-OptionalCodeSign {
    param(
        [Parameter(Mandatory = $true)][string]$TargetFile,
        [string]$Tag = "package"
    )
    if (-not $env:ZN_SIGN_CERT) {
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
        # Certificate thumbprint / subject from the Windows certificate store
        $signArgs += @("/sha1", $env:ZN_SIGN_CERT)
    }
    $signArgs += $TargetFile

    Write-Host "[$Tag] Signing $(Split-Path -Leaf $TargetFile) with signtool..."
    & $signtool @signArgs
    if ($LASTEXITCODE -ne 0) {
        throw "signtool failed with exit code $LASTEXITCODE for $TargetFile"
    }
}

function Write-ArtifactMetadata {
    param(
        [Parameter(Mandatory = $true)][string]$ArtifactPath,
        [Parameter(Mandatory = $true)][string]$Stamp,
        [string]$Tag = "package"
    )
    $hash = (Get-FileHash -LiteralPath $ArtifactPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $leaf = Split-Path -Leaf $ArtifactPath
    Set-Content -LiteralPath "$ArtifactPath.sha256" -Value "$hash  $leaf" -Encoding Ascii
    Set-Content -LiteralPath "$ArtifactPath.version" -Value $Stamp -Encoding Ascii
    Write-Host "[$Tag] SHA-256 ($leaf): $hash"
}

# The names of the DLLs a program or DLL loads at start or on first use (its import and delay-import tables); none for a
# file that is not a Windows binary.
function Get-PeImports {
    param([Parameter(Mandatory = $true)][string]$Path)
    $stream = [IO.File]::OpenRead($Path)
    try {
        $reader = [IO.BinaryReader]::new($stream)
        $u16 = { param($at) $stream.Position = $at; $reader.ReadUInt16() }
        $u32 = { param($at) $stream.Position = $at; $reader.ReadUInt32() }
        if ($stream.Length -lt 0x40 -or (& $u16 0) -ne 0x5A4D) { return }
        $pe = & $u32 0x3C
        if ($pe + 24 -gt $stream.Length -or (& $u32 $pe) -ne 0x4550) { return }
        $optional = $pe + 24
        $directories = $optional + $(if ((& $u16 $optional) -eq 0x20B) { 112 } else { 96 })
        $sections = $optional + (& $u16 ($pe + 20))
        $sectionCount = & $u16 ($pe + 6)
        $toOffset = {
            param($rva)
            for ($i = 0; $i -lt $sectionCount; $i++) {
                $s = $sections + 40 * $i
                $start = & $u32 ($s + 12)
                if ($rva -ge $start -and $rva -lt $start + (& $u32 ($s + 16))) { return $rva - $start + (& $u32 ($s + 20)) }
            }
            throw "$Path has an import table outside its sections"
        }
        # directory index, size of one entry, where the entry holds the DLL's name
        foreach ($table in @(@(1, 20, 12), @(13, 32, 4))) {
            $rva = & $u32 ($directories + 8 * $table[0])
            if ($rva -eq 0) { continue }
            for ($entry = & $toOffset $rva; ($name = & $u32 ($entry + $table[2])) -ne 0; $entry += $table[1]) {
                $stream.Position = & $toOffset $name
                $text = [Text.StringBuilder]::new()
                while (($c = $reader.ReadByte()) -ne 0) { [void]$text.Append([char]$c) }
                $text.ToString()
            }
        }
    } finally {
        $stream.Dispose()
    }
}

# The Visual C++ runtime DLLs that the .exe and .dll files directly in $Dir load and that are not in $Dir.
function Get-MissingVisualCppRuntime {
    param([Parameter(Mandatory = $true)][string]$Dir)
    Get-ChildItem -LiteralPath $Dir -File | Where-Object { $_.Extension -in ".exe", ".dll" } |
        ForEach-Object { Get-PeImports -Path $_.FullName } |
        Where-Object { $_ -match '^(msvcp|vcruntime|concrt|vccorlib|vcomp|vcamp|mfc|atl)\d' } |
        ForEach-Object { $_.ToLowerInvariant() } | Sort-Object -Unique |
        Where-Object { -not (Test-Path -LiteralPath (Join-Path $Dir $_) -PathType Leaf) }
}

# Copies the Visual C++ runtime DLLs that the programs in $Dir load into $Dir, from the newest Visual Studio on this
# machine. Windows does not come with them: on a PC where no other program installed them Zinc cannot start, and the
# installer, which runs Zinc once, reports "Install Partially Succeeded".
function Add-VisualCppRuntime {
    param(
        [Parameter(Mandatory = $true)][string]$Dir,
        [string]$Tag = "package"
    )
    $missing = @(Get-MissingVisualCppRuntime -Dir $Dir)
    if ($missing.Count -eq 0) { return }
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (-not (Test-Path -LiteralPath $vswhere -PathType Leaf)) {
        throw "Visual Studio (or its Build Tools) is needed for the Visual C++ runtime DLLs: $($missing -join ', ')"
    }
    # never older than the compiler of any linked library: the runtime only works with code built by the same or an earlier one
    $newest = & $vswhere -all -products '*' -find 'VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\vcruntime140.dll' |
        Sort-Object { [version](Get-Item -LiteralPath $_).VersionInfo.FileVersionRaw } | Select-Object -Last 1
    if (-not $newest) { throw "No Visual C++ runtime DLLs for x64 found in Visual Studio" }
    $source = Split-Path -Parent $newest
    # a copied DLL can need another one
    while ($missing.Count -gt 0) {
        foreach ($name in $missing) {
            Copy-Item -LiteralPath (Join-Path $source $name) -Destination (Join-Path $Dir $name) -ErrorAction Stop
            Write-Host "[$Tag] Staged Visual C++ runtime $name from $source"
        }
        $missing = @(Get-MissingVisualCppRuntime -Dir $Dir)
    }
}

# Throws when a program or DLL anywhere under $Root needs a Visual C++ runtime DLL that is not in its own folder.
function Assert-VisualCppRuntime {
    param(
        [Parameter(Mandatory = $true)][string]$Root,
        [string]$Tag = "package"
    )
    $problems = @(
        foreach ($dir in @(Get-Item -LiteralPath $Root) + @(Get-ChildItem -LiteralPath $Root -Directory -Recurse)) {
            $missing = @(Get-MissingVisualCppRuntime -Dir $dir.FullName)
            if ($missing.Count -gt 0) { "$($dir.FullName): $($missing -join ', ')" }
        }
    )
    if ($problems.Count -gt 0) {
        throw "Zinc would not start on a PC without the Visual C++ runtime. Missing: $($problems -join '; ')"
    }
    Write-Host "[$Tag] Verified: every program under $Root has the Visual C++ runtime it needs" -ForegroundColor Green
}

# Builds the Word COM add-in into $StageDir (addin\ZoteroNextWord.dll, addin\sidebar\index.html) with word/build.ps1,
# unless -SkipBuild is set and a complete earlier build is there. Signs the add-in DLL when ZN_SIGN_CERT is set.
function Build-ZincWordAddin {
    param(
        [Parameter(Mandatory = $true)][string]$RepoRoot,
        [Parameter(Mandatory = $true)][string]$StageDir,
        [switch]$SkipBuild,
        [string]$Tag = "package"
    )
    $dll = Join-Path $StageDir "addin\ZoteroNextWord.dll"
    $sidebar = Join-Path $StageDir "addin\sidebar\index.html"
    $buildScript = Join-Path (Join-Path $RepoRoot "word") "build.ps1"
    if (-not ($SkipBuild -and (Test-Path -LiteralPath $dll -PathType Leaf) -and (Test-Path -LiteralPath $sidebar -PathType Leaf))) {
        if (-not (Test-Path -LiteralPath $buildScript -PathType Leaf)) {
            throw "Word add-in build script not found at: $buildScript"
        }
        if (Test-Path -LiteralPath $StageDir) {
            Remove-Item -LiteralPath $StageDir -Recurse -Force
        }
        Write-Host "[$Tag] Building Word COM add-in into $StageDir..." -ForegroundColor Cyan
        & pwsh -NoProfile -File $buildScript -OutDir $StageDir | Out-Host
        if ($LASTEXITCODE -ne 0) {
            throw "word/build.ps1 failed with exit code $LASTEXITCODE"
        }
    }
    if (-not (Test-Path -LiteralPath $dll -PathType Leaf) -or -not (Test-Path -LiteralPath $sidebar -PathType Leaf)) {
        throw "Word add-in staging incomplete in $StageDir (missing ZoteroNextWord.dll or sidebar/index.html)"
    }
    Invoke-OptionalCodeSign -TargetFile $dll -Tag $Tag
    Write-Host "[$Tag] Staged Word COM add-in from $StageDir"
}

# Builds the pure-Rust connector host and stages it in $StageDir with connector-host/install.ps1, uninstall.ps1,
# the connector how-to page and, when a built sibling checkout exists, the unpacked Chrome/Edge MV3 extension.
# Returns @{ HasHowto; HasExtension }.
function Build-ZincConnector {
    param(
        [Parameter(Mandatory = $true)][string]$RepoRoot,
        [Parameter(Mandatory = $true)][string]$GpuiRsRoot,
        [Parameter(Mandatory = $true)][string]$StageDir,
        [switch]$SkipBuild,
        [switch]$Offline,
        [string]$Tag = "package"
    )
    $hostDst = Join-Path $StageDir "zinc-host.exe"
    $scriptsSrc = Join-Path $RepoRoot "connector-host"
    $nativeManifest = Join-Path (Join-Path $RepoRoot "core\native") "Cargo.toml"
    $nativeTargetDir = Join-Path (Join-Path $RepoRoot "core\native") "target"
    $builtHost = Join-Path $nativeTargetDir "release\zinc-host.exe"

    New-Item -ItemType Directory -Path $StageDir -Force | Out-Null
    if (-not ($SkipBuild -and (Test-Path -LiteralPath $builtHost -PathType Leaf))) {
        $hostCargoArgs = @(
            "build",
            "--release",
            "-p", "zn-connector-host",
            "--bin", "zinc-host",
            "--manifest-path", $nativeManifest,
            "--target-dir", $nativeTargetDir
        )
        if ($Offline) { $hostCargoArgs += "--offline" }
        Write-Host "[$Tag] Building pure-Rust connector host: cargo $($hostCargoArgs -join ' ')" -ForegroundColor Cyan
        # The Visual C++ runtime is linked in: a DLL beside the host would be in use, and so block an installer, for as long
        # as a browser runs it.
        $flagsVar = "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS"
        $flagsBefore = [Environment]::GetEnvironmentVariable($flagsVar)
        [Environment]::SetEnvironmentVariable($flagsVar, "$flagsBefore -C target-feature=+crt-static".Trim())
        try {
            & cargo @hostCargoArgs | Out-Host
        } finally {
            [Environment]::SetEnvironmentVariable($flagsVar, $flagsBefore)
        }
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build zn-connector-host failed with exit code $LASTEXITCODE"
        }
    }
    if (-not (Test-Path -LiteralPath $builtHost -PathType Leaf)) {
        throw "Expected built connector host not found at: $builtHost"
    }
    Copy-Item -LiteralPath $builtHost -Destination $hostDst -Force
    Invoke-OptionalCodeSign -TargetFile $hostDst -Tag $Tag

    foreach ($scriptName in @("install.ps1", "uninstall.ps1")) {
        $srcScript = Join-Path $scriptsSrc $scriptName
        if (-not (Test-Path -LiteralPath $srcScript -PathType Leaf)) {
            throw "Connector script not found at: $srcScript"
        }
        Copy-Item -LiteralPath $srcScript -Destination (Join-Path $StageDir $scriptName) -Force
    }

    $hasHowto = $false
    $howtoSrc = Join-Path $GpuiRsRoot "assets\connector-howto.html"
    if (Test-Path -LiteralPath $howtoSrc -PathType Leaf) {
        Copy-Item -LiteralPath $howtoSrc -Destination (Join-Path $StageDir "connector-howto.html") -Force
        $hasHowto = $true
    }

    # Optionally bundle the unpacked Chrome/Edge MV3 extension from the in-repo extension/dist build
    # (or an explicit ZN_CONNECTOR_DIR override).
    $extBuildSrc = if ($env:ZN_CONNECTOR_DIR) {
        if (Test-Path -LiteralPath (Join-Path $env:ZN_CONNECTOR_DIR "manifest.json") -PathType Leaf) {
            $env:ZN_CONNECTOR_DIR
        } elseif (Test-Path -LiteralPath (Join-Path $env:ZN_CONNECTOR_DIR "dist\manifest.json") -PathType Leaf) {
            Join-Path $env:ZN_CONNECTOR_DIR "dist"
        } else {
            Join-Path $env:ZN_CONNECTOR_DIR "build\manifestv3"
        }
    } else {
        Join-Path $RepoRoot "extension\dist"
    }
    $extDst = Join-Path $StageDir "extension"
    if (Test-Path -LiteralPath $extDst) {
        Remove-Item -LiteralPath $extDst -Recurse -Force
    }
    $hasExtension = $false
    if (Test-Path -LiteralPath (Join-Path $extBuildSrc "manifest.json") -PathType Leaf) {
        New-Item -ItemType Directory -Path $extDst -Force | Out-Null
        foreach ($entry in (Get-ChildItem -LiteralPath $extBuildSrc -Force | Where-Object { $_.Name -ne "_metadata" })) {
            Copy-Item -LiteralPath $entry.FullName -Destination (Join-Path $extDst $entry.Name) -Recurse -Force
        }
        $hasExtension = (Test-Path -LiteralPath (Join-Path $extDst "manifest.json") -PathType Leaf)
    }
    Write-Host "[$Tag] Staged browser connector host in $StageDir (extension bundled: $hasExtension)"
    return [pscustomobject]@{ HasHowto = $hasHowto; HasExtension = $hasExtension }
}
