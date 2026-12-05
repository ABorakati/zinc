<#
.SYNOPSIS
    End-to-end check of the Windows installer (NSIS template + helper script) with isolated fixtures.
.DESCRIPTION
    Run with PowerShell 7.4+ on Windows. It never builds or runs Zinc. It renders
    `gpui-rs/packaging/nsis/installer.nsi` the way cargo-packager does, with fixture payloads, compiles it
    with makensis and runs the real installers and uninstallers silently. Everything lives in a scratch
    folder under `gpui-rs/dist/`: the install folder, the settings folder, the shortcut folders and private
    registry keys. Before it compiles, it rewrites every registry key and shortcut folder of the template
    and refuses to go on if one still points outside the fixture.

    It checks:
      - a full install registers the Word add-in and the browser connector
      - an update from an installer that offers neither component keeps both (and does not stop the connector host)
      - an installer that offers only Word removes the add-in when it is deselected and leaves the connector alone
      - an installer that offers both removes the connector when it is deselected
      - uninstall with and without /REMOVEDATA deletes only the known settings and log files
      - a logs folder that is a junction is not followed
      - the Word add-in is only unregistered on uninstall (never `-RemoveData`)
.PARAMETER MakensisPath
    makensis.exe. Default: `makensis` on PATH, then the NSIS folder cargo-packager downloads, then Program Files.
#>
[CmdletBinding()]
param([string]$MakensisPath = '')

#Requires -Version 7.4
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$id = [guid]::NewGuid().ToString('N').Substring(0, 12)
$scratch = Join-Path $repo "gpui-rs\dist\installer-check-$id"
$app = Join-Path $scratch 'app'
$appData = Join-Path $scratch 'appdata'
$settings = Join-Path $appData 'zotero-next-gpui'
$startMenu = Join-Path $scratch 'startmenu'
$desktop = Join-Path $scratch 'desktop'
$localAppData = Join-Path $scratch 'localappdata'
$processEnv = Join-Path $scratch 'process-env'
$productName = "Zinc Installer Check $id"
$registry = "Software\ZincInstallerCheck-$id"
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$productName"
$innoKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\ZincInstallerCheck-$id-inno_is1"
$wordKey = "HKCU:\$registry\word"
$hostName = 'com.zotero_next.connector_host'
$hostManifest = Join-Path $app "connector\$hostName.json"
$browserKeys = @('Google\Chrome', 'Microsoft\Edge') | ForEach-Object {
    "HKCU:\$registry\$_\NativeMessagingHosts\$hostName"
}
$templatePath = Join-Path $repo 'gpui-rs\packaging\nsis\installer.nsi'
$helperPath = Join-Path $repo 'gpui-rs\packaging\nsis\zinc-installer-helper.ps1'

if ($scratch.Contains('$')) { throw "The repository path must not contain '`$': $scratch" }

function Resolve-Makensis([string]$Hint) {
    $candidates = @()
    if ($Hint) { $candidates += $Hint }
    $onPath = Get-Command makensis -ErrorAction SilentlyContinue
    if ($onPath) { $candidates += $onPath.Source }
    if ($env:LOCALAPPDATA) {
        $cache = Join-Path $env:LOCALAPPDATA 'cargo-packager\NSIS'
        $candidates += (Join-Path $cache 'makensis.exe'), (Join-Path $cache 'Bin\makensis.exe')
    }
    $candidates += (Join-Path ${env:ProgramFiles(x86)} 'NSIS\makensis.exe'), (Join-Path $env:ProgramFiles 'NSIS\makensis.exe')
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) { return $candidate }
    }
    throw 'makensis.exe was not found. Pass -MakensisPath, or put NSIS on PATH.'
}

function Write-Fixture([string]$Path, [string]$Content = 'fixture') {
    New-Item -ItemType Directory -Path (Split-Path -Parent $Path) -Force | Out-Null
    Set-Content -LiteralPath $Path -Value $Content
}

function Assert-Paths([string]$Base, [string[]]$Paths, [bool]$Present = $true) {
    foreach ($path in $Paths) {
        $fullPath = Join-Path $Base $path
        if ((Test-Path -LiteralPath $fullPath) -ne $Present) {
            throw "Expected present=$Present at $fullPath"
        }
    }
}

# Renders the template like cargo-packager (its {{placeholders}}), redirects every registry key and shortcut
# folder into the fixture, and refuses to compile when something still points outside it.
function Get-IsolatedTemplate([string]$OutFile) {
    $values = [ordered]@{
        compression              = 'off'
        manufacturer             = 'Zinc Installer Check'
        product_name             = $productName
        version                  = '0.0.1'
        version_with_build       = '0.0.1.0'
        short_description        = 'Zinc installer check'
        installer_icon           = ''
        main_binary_name         = 'zinc-gpui'
        main_binary_path         = $script:mainBinary
        identifier               = "test.zinc.installer.check.$id"
        copyright                = 'Zinc installer check'
        out_file                 = $OutFile
        additional_plugins_path  = ''
        uninstaller_sign_cmd     = ''
    }
    $nsi = Get-Content -Raw -LiteralPath $templatePath
    foreach ($key in $values.Keys) { $nsi = $nsi.Replace("{{$key}}", $values[$key]) }
    if ($nsi.Contains('{{')) { throw 'The template has a placeholder this script does not fill in.' }
    $nsi = $nsi.
        Replace('{C4D2B7A0-5E31-4F68-9A1B-3D8E6F20A5C7}_is1', "ZincInstallerCheck-$id-inno_is1").
        Replace('Software\Classes\zinc', "$registry\protocol").
        Replace('Software\ZoteroNextWord', "$registry\word-launcher").
        Replace('$SMPROGRAMS', $startMenu).
        Replace('$DESKTOP', $desktop).
        Replace('$LOCALAPPDATA', $localAppData)

    $idPattern = [regex]::Escape("ZincInstallerCheck-$id")
    foreach ($raw in ($nsi -split '\r?\n')) {
        $line = $raw.Trim()
        if ($line -eq '' -or $line.StartsWith(';')) { continue }
        if ($line -match '\bHK(LM|CR|U|CC|DD|PD)\b|\bHKEY_') { throw "Unsafe registry hive: $line" }
        if ($line -match '\bHKCU\b' -and $line -notmatch ('\$\{(UNINSTKEY|MANUPRODUCTKEY|INNOKEY)\}|' + $idPattern + '|Software\\\$\{PRODUCTNAME\}')) {
            throw "Unsafe registry entry: $line"
        }
        if ($line -match 'C4D2B7A0') { throw "Real Inno Setup key left in: $line" }
        if ($line -match '\$(SMPROGRAMS|DESKTOP|STARTMENU|SMSTARTUP|QUICKLAUNCH|APPDATA|LOCALAPPDATA|PROGRAMFILES\d*|COMMONFILES\d*|DOCUMENTS|PROFILE)\b') {
            throw "Unsafe folder: $line"
        }
    }
    if ($nsi -notmatch '(?m)^!define PRODUCTNAME ".*Zinc Installer Check ') { throw 'The product name is not isolated.' }
    if ($nsi -notmatch '(?m)^!define UNINSTKEY ".*\\\$\{PRODUCTNAME\}"') { throw 'The uninstall key is not isolated.' }
    if ($nsi -notmatch '(?m)^!define MANUPRODUCTKEY "Software\\\$\{PRODUCTNAME\}\\Setup"') { throw 'The setup key is not isolated.' }
    if ($nsi -notmatch ('(?m)^!define INNOKEY ".*' + $idPattern)) { throw 'The Inno Setup key is not isolated.' }
    if (-not $nsi.Contains('Choose No to keep settings and logs.')) { throw 'The uninstall prompt text is missing.' }
    return $nsi
}

function New-Installer([string]$Flavor, [switch]$Word, [switch]$Connector) {
    $outDir = Join-Path $scratch $Flavor
    $bundle = Join-Path $outDir 'bundle'
    $components = Join-Path $outDir 'components'
    $script:mainBinary = Join-Path $bundle 'zinc-gpui.exe'
    Write-Fixture $script:mainBinary $Flavor
    Write-Fixture (Join-Path $bundle 'version.txt') "0.0.1-$Flavor"
    Write-Fixture (Join-Path $bundle 'vendor\icon.ico')
    New-Item -ItemType Directory -Path (Join-Path $components 'installer') -Force | Out-Null
    Copy-Item -LiteralPath $helperPath -Destination (Join-Path $components 'installer\zinc-installer-helper.ps1')
    if ($Word) {
        Write-Fixture (Join-Path $components 'word\addin\ZoteroNextWord.dll')
        Write-Fixture (Join-Path $components 'word\install.ps1') @"
param([string]`$AddinDir, [string]`$TestHive)
`$ErrorActionPreference = 'Stop'
New-Item -Path '$wordKey' -Force | Out-Null
Set-ItemProperty -LiteralPath '$wordKey' -Name AddinDir -Value `$AddinDir
"@
        Write-Fixture (Join-Path $components 'word\uninstall.ps1') @"
param([string]`$AddinDir, [string]`$TestHive, [switch]`$RemoveData)
`$ErrorActionPreference = 'Stop'
if (`$RemoveData) { throw 'Installer must not request recursive Word data removal.' }
Remove-Item -LiteralPath '$wordKey' -Recurse
"@
    }
    if ($Connector) {
        $connDir = Join-Path $components 'connector'
        Write-Fixture (Join-Path $connDir 'zotero-next-host.exe')
        Write-Fixture (Join-Path $connDir 'connector-howto.html')
        Write-Fixture (Join-Path $connDir 'extension\manifest.json') '{}'
        foreach ($script in 'install.ps1', 'uninstall.ps1') {
            $source = Get-Content -Raw -LiteralPath (Join-Path $repo "connector-host\$script")
            $isolated = $source.Replace('HKCU:\Software\$browser\', "HKCU:\$registry\" + '$browser\')
            if ($isolated -ceq $source) { throw "Could not isolate connector $script" }
            Write-Fixture (Join-Path $connDir $script) $isolated
        }
    }

    $setup = Join-Path $outDir 'setup.exe'
    $nsiPath = Join-Path $outDir 'isolated.nsi'
    [IO.File]::WriteAllText($nsiPath, (Get-IsolatedTemplate $setup), [Text.UTF8Encoding]::new($false))
    $env:ZN_BUNDLE_DIR = $bundle
    $env:ZN_COMPONENTS_DIR = $components
    $env:ZN_BUILD_STAMP = "0.0.1-$Flavor"
    $output = & $makensis /V1 $nsiPath 2>&1
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $setup -PathType Leaf)) {
        throw "makensis $Flavor exit $LASTEXITCODE`n$($output -join "`n")"
    }
    Write-Host "makensis $Flavor exit 0"
    return $setup
}

# Runs a setup or uninstall program silently with the test hooks. An uninstaller runs in place (`_?=`, which must come
# last): it then stays in the folder and Windows lets this script wait for it.
function Invoke-Setup([string]$Exe, [string]$Case, [string[]]$Switches = @(), [switch]$Uninstall) {
    $parts = @('/S') + $Switches + @("/ZNAPPDATA=`"$appData`"", '/ZNTESTHIVE=fixture')
    if ($Uninstall) { $parts += "_?=$app" } else { $parts += "/DIR=`"$app`"" }
    $psi = [Diagnostics.ProcessStartInfo]::new($Exe)
    $psi.Arguments = $parts -join ' '
    $psi.UseShellExecute = $false
    foreach ($name in 'APPDATA', 'LOCALAPPDATA', 'TEMP', 'TMP') { $psi.Environment[$name] = $processEnv }
    New-Item -ItemType Directory -Path $processEnv -Force | Out-Null
    $proc = [Diagnostics.Process]::Start($psi)
    if (-not $proc.WaitForExit(300000)) {
        $proc.Kill($true)
        throw "$Case did not finish in 5 minutes"
    }
    if ($proc.ExitCode -ne 0) { throw "$Case exit $($proc.ExitCode)" }
    Write-Host "$Case exit 0"
    if ($Uninstall) {
        # The uninstaller cannot delete itself while it runs in place
        Assert-Paths $app @('uninstall.exe')
        Remove-Item -LiteralPath (Join-Path $app 'uninstall.exe') -Force
    }
}

function Assert-Connector([bool]$Present) {
    Assert-Paths $app @('connector\zotero-next-host.exe', 'connector\install.ps1', 'connector\uninstall.ps1',
        'connector\extension\manifest.json', 'connector\connector-howto.html', "connector\$hostName.json") $Present
    foreach ($key in $browserKeys) {
        if ((Test-Path -LiteralPath $key) -ne $Present) { throw "Unexpected registration at $key" }
        if ($Present -and (Get-Item -LiteralPath $key).GetValue('') -ne $hostManifest) { throw "Wrong manifest at $key" }
    }
    if ($Present -and (Get-Content -Raw -LiteralPath $hostManifest | ConvertFrom-Json).path -ne (Join-Path $app 'connector\zotero-next-host.exe')) {
        throw 'Connector manifest does not point at the installed host'
    }
    Assert-Paths $startMenu @('Zinc Connector - how to install.lnk') $Present
}

function Assert-Word([bool]$Present) {
    Assert-Paths $app @('word\addin\ZoteroNextWord.dll', 'word\install.ps1', 'word\uninstall.ps1') $Present
    if ((Test-Path -LiteralPath $wordKey) -ne $Present) { throw 'Unexpected Word registration' }
    if ($Present -and (Get-ItemPropertyValue -LiteralPath $wordKey -Name AddinDir) -ne (Join-Path $app 'word\addin')) {
        throw 'Word registration does not point at the installed add-in'
    }
}

function Assert-Installed([bool]$Present) {
    if ((Test-Path -LiteralPath $uninstallKey) -ne $Present) { throw "Expected uninstall entry present=$Present" }
    if ((Test-Path -LiteralPath "HKCU:\$registry\protocol") -ne $Present) { throw "Expected zinc: protocol present=$Present" }
    Assert-Paths $app @('zinc-gpui.exe', 'uninstall.exe', 'installer\zinc-installer-helper.ps1') $Present
}

$makensis = Resolve-Makensis $MakensisPath
Write-Host "makensis: $makensis"
if (Test-Path -LiteralPath $innoKey) { throw "Unexpected key $innoKey" }

$known = @('ui-state.json', 'startup.json', 'pane-layout.json', 'logs\zinc.log', 'logs\zinc.log.1', 'logs\zinc.log.2',
    'logs\zinc.log.3', 'logs\last-crash.log', 'logs\.running')
$protected = @('attachments\ABC\paper.pdf', 'storage\DEF\paper.pdf', 'logs\attachments\paper.pdf',
    'logs\unknown.log', 'unknown.json', 'sample.sqlite', 'sample.sqlite-wal', 'nested\documents.db')
$uninstaller = Join-Path $app 'uninstall.exe'
$allComponents = '/COMPONENTS="app,word,connector"'
$junction = Join-Path $settings 'logs'

try {
    New-Item -ItemType Directory -Path $startMenu, $desktop, $localAppData -Force | Out-Null
    $full = New-Installer full -Word -Connector

    Invoke-Setup $full full-install @($allComponents)
    Assert-Installed $true
    Assert-Word $true
    Assert-Connector $true

    # An installer that offers neither component must leave an installed add-in and connector alone, and must not
    # stop the connector host (which deletes or renames its exe).
    Write-Fixture (Join-Path $app 'connector\zotero-next-host.exe.old-fixture')
    Write-Fixture (Join-Path $app 'word\addin\installed-extra.txt')
    $appOnly = New-Installer app-only
    Invoke-Setup $appOnly app-only-upgrade
    if ((Get-Content -LiteralPath (Join-Path $app 'zinc-gpui.exe')) -ne 'app-only') { throw 'App did not update' }
    Assert-Installed $true
    Assert-Word $true
    Assert-Connector $true
    Assert-Paths $app @('connector\zotero-next-host.exe.old-fixture', 'word\addin\installed-extra.txt')
    Remove-Item -LiteralPath $appOnly

    # Remove settings and logs: only the known files go
    foreach ($path in ($known + $protected)) { Write-Fixture (Join-Path $settings $path) }
    Invoke-Setup $uninstaller remove-settings-without-pointer @('/REMOVEDATA') -Uninstall
    Assert-Paths $settings $known $false
    Assert-Paths $settings $protected
    Assert-Installed $false
    Assert-Paths $app @('connector', 'word', 'zinc-gpui.exe') $false
    Assert-Word $false
    Assert-Connector $false

    # A component the installer offers and the user deselects is removed; one it does not offer is left alone
    Invoke-Setup $full full-reinstall @($allComponents)
    Assert-Word $true
    Assert-Connector $true
    $wordOnly = New-Installer word-only -Word
    Invoke-Setup $wordOnly deselect-word-only @('/COMPONENTS=app')
    Assert-Word $false
    Assert-Connector $true
    Remove-Item -LiteralPath $wordOnly
    Invoke-Setup $full deselect-connector @('/COMPONENTS=app')
    Assert-Connector $false

    # No /REMOVEDATA: nothing is deleted, whatever library.json holds
    Write-Fixture (Join-Path $settings 'library.json') 'unreadable JSON'
    Write-Fixture (Join-Path $settings 'ui-state.json')
    Invoke-Setup $uninstaller uninstall-keep-settings -Uninstall
    Assert-Installed $false
    Assert-Paths $settings @('library.json', 'ui-state.json')
    Assert-Paths $settings $protected

    # A logs folder that is a junction is not followed
    Move-Item -LiteralPath $junction -Destination (Join-Path $scratch 'saved-logs')
    Write-Fixture (Join-Path $scratch 'saved-logs\zinc.log')
    New-Item -ItemType Junction -Path $junction -Target (Join-Path $scratch 'saved-logs') | Out-Null
    Invoke-Setup $full fresh-app-only @('/COMPONENTS=app')
    Assert-Installed $true
    Invoke-Setup $uninstaller remove-settings-with-pointer-and-junction @('/REMOVEDATA') -Uninstall
    Assert-Paths $settings @('ui-state.json') $false
    Assert-Paths $settings ($protected + @('library.json', 'logs\zinc.log'))
    Write-Host 'All isolated installer assertions passed.'
} finally {
    Remove-Item Env:ZN_BUNDLE_DIR, Env:ZN_COMPONENTS_DIR, Env:ZN_BUILD_STAMP -ErrorAction SilentlyContinue
    foreach ($key in $uninstallKey, "HKCU:\Software\$productName", "HKCU:\$registry") {
        if (Test-Path -LiteralPath $key) { Remove-Item -LiteralPath $key -Recurse -Force }
    }
    # Remove the junction itself first: never delete through it
    if ((Test-Path -LiteralPath $junction) -and ((Get-Item -LiteralPath $junction -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        [IO.Directory]::Delete($junction, $false)
    }
    if (Test-Path -LiteralPath $scratch) { Remove-Item -LiteralPath $scratch -Recurse -Force }
}
