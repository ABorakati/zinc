<#
.SYNOPSIS  Times a citation refresh in LibreOffice with the document's views locked during the batch (lockControllers) and
           without, on a long document (default 150 citations in the body and 300 in footnotes). LibreOffice runs windowed on a
           separate, never-shown Windows desktop, with a throwaway profile; -Headless runs it headless instead. Nothing appears
           on the visible screen. Prints the results as JSON and saves them to <Out>\bench.json.
.EXAMPLE   pwsh libreoffice/test/bench-lock.ps1 -Program "<LibreOffice>\program" -Out C:\scratch\bench
#>
param(
    [Parameter(Mandatory)][string]$Program,
    [Parameter(Mandatory)][string]$Out,
    [int]$Body = 150,
    [int]$Notes = 300,
    [int]$Runs = 3,
    [switch]$Headless
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
if (Test-Path $Out) { Remove-Item -Recurse -Force $Out }
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$profile = Join-Path $Out 'profile'
$scripts = Join-Path $profile 'user\Scripts\python'
New-Item -ItemType Directory -Force $scripts | Out-Null
Copy-Item (Join-Path $here 'zinc_bench.py') $scripts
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
# set the new profile up once, headless, so the windowed start is not a first start
Start-Process (Join-Path $Program 'soffice.exe') -ArgumentList "-env:UserInstallation=$profileUrl", '--headless', '--terminate_after_init' -Wait -WindowStyle Hidden

$pipe = "zinc_bench_$PID"
$soffice = Join-Path $Program 'soffice.exe'
$accept = "`"--accept=pipe,name=$pipe;urp;StarOffice.ComponentContext`""
if ($Headless) {
    $sofficePid = (Start-Process $soffice -ArgumentList "-env:UserInstallation=$profileUrl", '--headless', '--invisible', '--norestore', '--nologo', '--nodefault', '--nolockcheck', $accept -PassThru -WindowStyle Hidden).Id
}
else {
    . (Join-Path $here 'hidden-desktop.ps1')
    [HiddenDesktop]::Create("ZincBench$PID")
    $sofficePid = [HiddenDesktop]::Start("`"$soffice`" -env:UserInstallation=$profileUrl --norestore --nologo --nolockcheck $accept")
}
try {
    $mode = if ($Headless) { 'headless' } else { 'windowed' }
    $line = & (Join-Path $Program 'python.exe') (Join-Path $here 'bench_lock.py') $pipe $Body $Notes $Runs $mode
    $line | Set-Content -Encoding utf8 (Join-Path $Out 'bench.json')
    $line
}
finally {
    Start-Sleep -Seconds 2
    Get-Process -Id $sofficePid -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Get-Process soffice.bin -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$Program*" } | Stop-Process -Force -ErrorAction SilentlyContinue
    if (-not $Headless) { [HiddenDesktop]::Close() }
}
