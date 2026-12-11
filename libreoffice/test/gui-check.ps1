<#
.SYNOPSIS  The extension inside a real, windowed LibreOffice, WITHOUT using the visible screen: LibreOffice runs on a separate,
           never-shown Windows desktop (CreateDesktop), with the .oxt installed into a throwaway profile, a synthetic library
           and scratch settings. gui_drive.py opens a document and the Zinc deck; the pane logs where its window went and
           saves a picture of the page; this script also captures the whole LibreOffice window (PrintWindow).
.EXAMPLE   pwsh libreoffice/test/gui-check.ps1 -Program "<LibreOffice>\program" -Out C:\scratch\gui
#>
param([Parameter(Mandatory)][string]$Program, [Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$oxt = Join-Path $here '..\dist\zinc-libreoffice.oxt'
if (-not (Test-Path $oxt)) { throw 'build the extension first: pwsh libreoffice/build.ps1' }
if (Test-Path $Out) { Remove-Item -Recurse -Force $Out }
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$profile = Join-Path $Out 'profile'
$logdir = Join-Path $Out 'logs'
New-Item -ItemType Directory -Force (Join-Path $profile 'user'), $logdir | Out-Null

# a fresh profile without the first-start dialogs (a modal dialog on an invisible desktop would wait forever)
@'
<?xml version="1.0" encoding="UTF-8"?>
<oor:items xmlns:oor="http://openoffice.org/2001/registry" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
<item oor:path="/org.openoffice.Office.Common/Misc"><prop oor:name="ShowTipOfTheDay" oor:op="fuse"><value>false</value></prop></item>
<item oor:path="/org.openoffice.Office.Common/Misc"><prop oor:name="FirstRun" oor:op="fuse"><value>false</value></prop></item>
<item oor:path="/org.openoffice.Office.Common/Misc"><prop oor:name="ShowDonation" oor:op="fuse"><value>false</value></prop></item>
</oor:items>
'@ | Set-Content -Encoding utf8 (Join-Path $profile 'user\registrymodifications.xcu')
$profileUrl = ([Uri]$profile).AbsoluteUri

& (Join-Path $Program 'unopkg.com') add --suppress-license "-env:UserInstallation=$profileUrl" $oxt
if ($LASTEXITCODE) { throw 'unopkg add failed' }

$db = Join-Path $Out 'library.sqlite'
bun (Join-Path $here 'make-library.ts') $db
if ($LASTEXITCODE) { throw 'library build failed' }
$cache = Join-Path $logdir 'pane-cache'
New-Item -ItemType Directory -Force (Join-Path $cache 'styles'), (Join-Path $cache 'locales') | Out-Null
$fix = Join-Path $here '..\..\core\test\cite\fixtures'
Copy-Item (Join-Path $fix 'vancouver.csl') (Join-Path $cache 'styles')
Copy-Item (Join-Path $fix 'locales-en-US.xml') (Join-Path $cache 'locales')
'{"style":"vancouver"}' | Set-Content -Encoding utf8 (Join-Path $Out 'settings.json')

# inherited by soffice, and from it by the pane: never the user's library, settings or caches
$env:ZN_DB = $db
$env:ZN_LO_PANE_SETTINGS = Join-Path $Out 'settings.json'
$env:ZN_LO_PANE_CACHE = $cache
$env:ZN_LO_PANE_SHOT = Join-Path $Out 'page.png'
$env:ZN_LO_LOG_DIR = $logdir
# the page clicks its first search result (cites it at the cursor), as a user would
$env:ZN_LO_PANE_EVAL = "document.querySelector('#results li')?.click()"
# a Release pane honours ZN_LO_PANE_EVAL only with this test-hook switch
$env:ZN_TEST_HOOKS = '1'

. (Join-Path $here 'hidden-desktop.ps1')

$pipe = "zinc_gui_$PID"
[HiddenDesktop]::Create("ZincGuiCheck$PID")
$soffice = Join-Path $Program 'soffice.exe'
$sofficePid = [HiddenDesktop]::Start("`"$soffice`" -env:UserInstallation=$profileUrl --norestore --nologo --nolockcheck `"--accept=pipe,name=$pipe;urp;StarOffice.ComponentContext`"")
Write-Host "soffice started on the hidden desktop, pid $sofficePid"
try {
    $psi = [Diagnostics.ProcessStartInfo]::new((Join-Path $Program 'python.exe'))
    $psi.ArgumentList.Add((Join-Path $here 'gui_drive.py')); $psi.ArgumentList.Add($pipe); $psi.ArgumentList.Add($logdir); $psi.ArgumentList.Add($env:ZN_LO_PANE_SHOT)
    $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.UseShellExecute = $false
    $drv = [Diagnostics.Process]::Start($psi)
    $line = $drv.StandardOutput.ReadLine()
    $line | Set-Content -Encoding utf8 (Join-Path $Out 'result.json')
    $r = $line | ConvertFrom-Json
    if ($r.frameHwnd) { Write-Host ([HiddenDesktop]::Capture([IntPtr]$r.frameHwnd, (Join-Path $Out 'libreoffice.png'))) }
    $drv.StandardInput.WriteLine('quit')
    if (-not $drv.WaitForExit(30000)) { $drv.Kill() }
    $line
}
finally {
    Start-Sleep -Seconds 2
    Get-Process -Id $sofficePid -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Get-Process soffice.bin -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$Program*" } | Stop-Process -Force -ErrorAction SilentlyContinue
    Get-Process ZincLibreOfficePane -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$profile*" } | Stop-Process -Force -ErrorAction SilentlyContinue
    [HiddenDesktop]::Close()
}
