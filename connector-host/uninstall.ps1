<#
.SYNOPSIS
  Removes what install.ps1 created: the Chrome and Edge registry values and the host manifest. The compiled host and
  the extension are left alone (remove the extension in chrome://extensions or edge://extensions).
#>
[CmdletBinding()]
param(
  # Match what was given to install.ps1. With -ManifestDir only the manifest file is removed (the folder belongs to the installer).
  [string]$ManifestDir,
  [string]$HostName = "org.zinc.connector_host"
)
$ErrorActionPreference = "Stop"

$hostName = $HostName
$legacyHostName = "com.zotero_next.connector_host"
foreach ($browser in "Google\Chrome", "Microsoft\Edge") {
  $key = "HKCU:\Software\$browser\NativeMessagingHosts\$hostName"
  if (Test-Path $key) {
    Remove-Item -Path $key -Recurse -Force
    Write-Host "Removed $key"
  } else {
    Write-Host "No registry key at $key"
  }
  if ($hostName -ne $legacyHostName) {
    $legacyKey = "HKCU:\Software\$browser\NativeMessagingHosts\$legacyHostName"
    if (Test-Path $legacyKey) {
      Remove-Item -Path $legacyKey -Recurse -Force -ErrorAction SilentlyContinue
    }
  }
}

$localAppData = if ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { [Environment]::GetFolderPath("LocalApplicationData") }
if ($ManifestDir) {
  foreach ($name in @($hostName, $legacyHostName) | Select-Object -Unique) {
    $manifest = Join-Path $ManifestDir "$name.json"
    if (Test-Path -LiteralPath $manifest) {
      Remove-Item -LiteralPath $manifest -Force
      Write-Host "Removed $manifest"
    }
  }
} else {
  $dir = Join-Path $localAppData "zinc-connector-host"
  if (Test-Path -LiteralPath $dir) {
    Remove-Item -LiteralPath $dir -Recurse -Force
    Write-Host "Removed $dir"
  }
  $legacyDir = Join-Path $localAppData "zotero-next-connector-host"
  if (Test-Path -LiteralPath $legacyDir) {
    Remove-Item -LiteralPath $legacyDir -Recurse -Force -ErrorAction SilentlyContinue
  }
}
