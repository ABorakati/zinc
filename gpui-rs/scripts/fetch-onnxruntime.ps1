<#
.SYNOPSIS
    Put Microsoft's ONNX Runtime (DirectML build) and DirectML.dll into a folder.
.DESCRIPTION
    Zinc loads onnxruntime.dll from beside zinc-gpui.exe when an AI feature is first used. The two
    packages are pinned by SHA-256 and cached in the user's temp folder.
.EXAMPLE
    pwsh gpui-rs/scripts/fetch-onnxruntime.ps1 -Into gpui-rs/target/debug
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Into,
    [string]$CacheDir = (Join-Path ([IO.Path]::GetTempPath()) "zinc-onnxruntime")
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
Add-Type -AssemblyName System.IO.Compression.FileSystem

$Packages = @(
    @{
        Id      = "microsoft.ml.onnxruntime.directml"
        Version = "1.24.4"
        Sha256  = "57e9f11b73437bef7a309496135d4c1f96b1a8e9ddba60013fa27bfc1d788681"
        Files   = @{
            "runtimes/win-x64/native/onnxruntime.dll" = "onnxruntime.dll"
            "LICENSE"                                 = "onnxruntime-LICENSE.txt"
            "ThirdPartyNotices.txt"                   = "onnxruntime-ThirdPartyNotices.txt"
        }
    },
    @{
        Id      = "microsoft.ai.directml"
        Version = "1.15.4"
        Sha256  = "4e7cb7ddce8cf837a7a75dc029209b520ca0101470fcdf275c1f49736a3615b9"
        Files   = @{
            "bin/x64-win/DirectML.dll" = "DirectML.dll"
            "LICENSE.txt"              = "DirectML-LICENSE.txt"
        }
    }
)

New-Item -ItemType Directory -Path $CacheDir, $Into -Force | Out-Null
$Into = (Resolve-Path -LiteralPath $Into).Path
foreach ($package in $Packages) {
    $name = "$($package.Id).$($package.Version).nupkg"
    $path = Join-Path $CacheDir $name
    if (-not (Test-Path -LiteralPath $path) -or (Get-FileHash -LiteralPath $path).Hash -ne $package.Sha256) {
        $url = "https://api.nuget.org/v3-flatcontainer/$($package.Id)/$($package.Version)/$name"
        Write-Host "[fetch-onnxruntime] Downloading $url"
        Invoke-WebRequest -Uri $url -OutFile $path
        $actual = (Get-FileHash -LiteralPath $path).Hash
        if ($actual -ne $package.Sha256) {
            Remove-Item -LiteralPath $path -Force
            throw "SHA-256 of $name is $actual, expected $($package.Sha256)"
        }
    }
    $zip = [IO.Compression.ZipFile]::OpenRead($path)
    try {
        foreach ($entryName in $package.Files.Keys) {
            $entry = $zip.GetEntry($entryName)
            if (-not $entry) { throw "$name has no $entryName" }
            # Removed first: an older build can have left a link into the `ort` crate's download cache here.
            $target = Join-Path $Into $package.Files[$entryName]
            Remove-Item -LiteralPath $target -Force -ErrorAction SilentlyContinue
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $target)
        }
    } finally {
        $zip.Dispose()
    }
}
Write-Host "[fetch-onnxruntime] onnxruntime.dll and DirectML.dll are in $Into"
