<#
.SYNOPSIS
    Fail when the packaged zinc-gpui.exe cannot start on a processor without AVX2 or AVX.
.DESCRIPTION
    Runs a command that does nothing (`--precompile-js` without a folder: usage line, exit 2) under
    Intel's Software Development Emulator, which stops at the first instruction the chosen
    processor does not have. That covers everything that runs before `main` (issue #35).
    Only the program and its zinc_app.dll are copied, so the Visual C++ runtime comes from System32, which the emulator
    does not check (its copy routines choose by the real processor, not the emulated one).
.EXAMPLE
    pwsh gpui-rs/scripts/test-old-cpu.ps1 -Dir gpui-rs/dist/velopack-stage
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Dir,
    [string]$Sde = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$work = Join-Path ([IO.Path]::GetTempPath()) "zinc-old-cpu"
New-Item -ItemType Directory -Path $work -Force | Out-Null
if (-not $Sde) {
    $name = "sde-external-10.17.0-2026-12-02-win"
    $archive = Join-Path $work "$name.tar.xz"
    $sha512 = "3d1e79e3c3506664eedcddd7d7c107a6806beb25ed5d21ec10a389af19f25c487cabd1d722dfeafac0741578b28a94dd7af178fe5bc837363cf4ada29b17104f"
    if (-not (Test-Path -LiteralPath $archive)) {
        Invoke-WebRequest -Uri "https://downloadmirror.intel.com/934942/$name.tar.xz" -OutFile $archive
    }
    if ((Get-FileHash -LiteralPath $archive -Algorithm SHA512).Hash -ne $sha512) {
        Remove-Item -LiteralPath $archive -Force
        throw "SHA-512 of the Intel SDE download does not match"
    }
    & (Join-Path $env:SystemRoot "System32\tar.exe") -xf $archive -C $work
    if ($LASTEXITCODE -ne 0) { throw "could not unpack $archive" }
    $Sde = Join-Path $work "$name\sde.exe"
}

$exe = Join-Path $work "zinc-gpui.exe"
Copy-Item -LiteralPath (Join-Path $Dir "zinc-gpui.exe") -Destination $exe -Force
Copy-Item -LiteralPath (Join-Path $Dir "zinc_app.dll") -Destination $work -Force
$failed = @()
# Sandy Bridge: AVX but no AVX2. Nehalem: neither.
foreach ($chip in "snb", "nhm") {
    $output = (& $Sde "-$chip" -- $exe --precompile-js 2>&1 | Out-String)
    if ($LASTEXITCODE -ne 2 -or $output -match "SDE-ERROR") {
        Write-Host $output
        $failed += $chip
    } else {
        Write-Host "[test-old-cpu] -$chip starts"
    }
}
if ($failed) { throw "zinc-gpui.exe uses instructions these processors do not have: $($failed -join ', ')" }
# Not Zinc's own 2 from the last run: GitHub Actions ends a step with the last program's exit code.
exit 0
