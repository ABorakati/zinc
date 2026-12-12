<#
.SYNOPSIS
  Registers the Zinc native-messaging host (`zinc-host.exe`) for Chrome and Edge for the current user.

.DESCRIPTION
  Chrome finds a native-messaging host through the registry:
    HKCU\Software\Google\Chrome\NativeMessagingHosts\org.zinc.connector_host
  whose default value is the path of a host-manifest JSON. This script
    1. checks that the compiled host exists (`cargo build -p zn-connector-host --bin zinc-host`),
    2. writes the host manifest (allowed_origins = the Zinc Connector extension id) to
       %LOCALAPPDATA%\zinc-connector-host\,
    3. creates the registry value above.
  It changes nothing else: no Chrome profile, no machine-wide key. Undo with uninstall.ps1.

.PARAMETER ExtensionId
  One or more extension ids to allow. The default is the list $KnownExtensionIds below: the id the extension's manifest "key" pins
  (same on every machine) plus the Chrome Web Store and Edge Add-ons ids, once filled in.
  Giving -ExtensionId replaces that list.

.PARAMETER ManifestOnly
  Write the host manifest and stop: no registry values. Used by the tests.

.PARAMETER HostExe
  The compiled host. Defaults to dist\zinc-host.exe next to this script.

.PARAMETER ManifestDir
  Where the host manifest is written. Defaults to %LOCALAPPDATA%\zinc-connector-host. The Windows installer passes
  its own folder (<app>\connector), so the manifest lives and dies with the installed app.

.PARAMETER HostName
  The native-messaging host name (registry key name and the manifest's "name"). The extension asks for the default;
  the installer's test builds pass another one so they never overwrite a real registration.
#>
[CmdletBinding()]
param(
  [string[]]$ExtensionId = @(),
  [string]$HostExe,
  [string]$ManifestDir,
  [string]$HostName = "org.zinc.connector_host",
  [switch]$ManifestOnly
)
$ErrorActionPreference = "Stop"

# ---- The extension ids the host accepts (native messaging "allowed_origins"): THE one list. -------------------------------------------
# An unpacked install has the id its manifest "key" pins. A store install gets an id from the store, a different one per store; after
# the first upload of the store zip, paste the id here (docs/developer-guide/extension-release.md), rebuild the installer and reinstall.
# An empty value is a slot not filled yet: it is skipped.
$KnownExtensionIds = [ordered]@{
  "unpacked"         = "pakgagonakcalfbmckaolkpidcojacaf"  # pinned by the connector's manifest key; unpacked installs and the website zip
  "chrome-web-store" = ""                                  # FILL IN: Chrome Web Store item id (unlisted item)
  "edge-addons"      = ""                                  # FILL IN: Microsoft Edge Add-ons product id (unlisted item)
}
if (-not $ExtensionId -or $ExtensionId.Count -eq 0) { $ExtensionId = @($KnownExtensionIds.Values | Where-Object { $_ }) }
# -File passes "a,b" as one string, so a comma, semicolon or space also separates ids
$ExtensionId = @($ExtensionId | ForEach-Object { $_ -split '[,; ]+' } | Where-Object { $_ } | Select-Object -Unique)
# Windows PowerShell 5.1 leaves $PSScriptRoot empty in parameter defaults, so resolve paths here
$here = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
if (-not $HostExe) { $HostExe = Join-Path $here "dist\zinc-host.exe" }
$localAppData = if ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { [Environment]::GetFolderPath("LocalApplicationData") }

$hostName = $HostName
$legacyHostName = "com.zotero_next.connector_host"
if ($hostName -notmatch '^[a-z0-9_]+(\.[a-z0-9_]+)+$') { throw "HostName must be lower-case dotted words (a-z, 0-9, _), as Chrome requires." }
if ($ExtensionId.Count -eq 0) { throw "No extension id to allow." }
foreach ($id in $ExtensionId) { if ($id -notmatch '^[a-p]{32}$') { throw "ExtensionId must be 32 letters a-p (see chrome://extensions): '$id'" } }
if (-not (Test-Path -LiteralPath $HostExe)) {
  throw "Host not found: $HostExe`nBuild it first:  cargo build --release --manifest-path core/native/Cargo.toml -p zn-connector-host --bin zinc-host"
}
$HostExe = (Resolve-Path -LiteralPath $HostExe).Path

$dir = if ($ManifestDir) { $ManifestDir } else { Join-Path $localAppData "zinc-connector-host" }
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$manifestPath = Join-Path $dir "$hostName.json"

function Remove-LegacyConnectorHost {
  param(
    [string]$TargetDir,
    [switch]$IncludeRegistry
  )
  if ($hostName -eq $legacyHostName) { return }
  $legacyManifest = Join-Path $TargetDir "$legacyHostName.json"
  if (Test-Path -LiteralPath $legacyManifest -PathType Leaf) {
    Remove-Item -LiteralPath $legacyManifest -Force -ErrorAction SilentlyContinue
  }
  if (-not $ManifestDir) {
    $legacyDir = Join-Path $localAppData "zotero-next-connector-host"
    $legacyDirManifest = Join-Path $legacyDir "$legacyHostName.json"
    if (Test-Path -LiteralPath $legacyDirManifest -PathType Leaf) {
      Remove-Item -LiteralPath $legacyDirManifest -Force -ErrorAction SilentlyContinue
    }
    if (Test-Path -LiteralPath $legacyDir -PathType Container) {
      try { [IO.Directory]::Delete($legacyDir, $false) } catch { }
    }
  }
  if ($IncludeRegistry) {
    foreach ($browser in "Google\Chrome", "Microsoft\Edge") {
      $legacyKey = "HKCU:\Software\$browser\NativeMessagingHosts\$legacyHostName"
      if (Test-Path -LiteralPath $legacyKey) {
        Remove-Item -LiteralPath $legacyKey -Recurse -Force -ErrorAction SilentlyContinue
      }
    }
  }
}

$manifest = [ordered]@{
  name            = $hostName
  description     = "Zinc Connector host: saves from the browser extension into the Zinc library"
  path            = $HostExe
  type            = "stdio"
  allowed_origins = @($ExtensionId | ForEach-Object { "chrome-extension://$_/" })
}
# Chrome reads the file as UTF-8 without a BOM.
[System.IO.File]::WriteAllText($manifestPath, ($manifest | ConvertTo-Json), (New-Object System.Text.UTF8Encoding($false)))

if ($ManifestOnly) {
  Remove-LegacyConnectorHost -TargetDir $dir
  Write-Host "Wrote $manifestPath (manifest only)"
  return
}

# Chrome and Edge (also Chromium) each look under their own key; the same manifest and extension id serve both.
foreach ($browser in "Google\Chrome", "Microsoft\Edge") {
  $key = "HKCU:\Software\$browser\NativeMessagingHosts\$hostName"
  New-Item -Path $key -Force | Out-Null
  Set-ItemProperty -Path $key -Name "(default)" -Value $manifestPath
}
Remove-LegacyConnectorHost -TargetDir $dir -IncludeRegistry

Write-Host "Registered native messaging host '$hostName' for Chrome and Edge"
Write-Host "  manifest : $manifestPath"
Write-Host "  host exe : $HostExe"
foreach ($id in $ExtensionId) { Write-Host "  allowed  : chrome-extension://$id/" }
Write-Host ""
Write-Host "Next: chrome://extensions or edge://extensions -> Developer mode -> Load unpacked -> extension\dist"
