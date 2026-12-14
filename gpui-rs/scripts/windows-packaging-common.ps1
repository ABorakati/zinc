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
        $buildCargo = if ($env:ZN_CARGO) { $env:ZN_CARGO } else { "cargo" }
        Write-Host "[$Tag] Building pure-Rust connector host: $buildCargo $($hostCargoArgs -join ' ')" -ForegroundColor Cyan
        & $buildCargo @hostCargoArgs | Out-Host
        if ($LASTEXITCODE -ne 0) {
            throw "$buildCargo build zn-connector-host failed with exit code $LASTEXITCODE"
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
