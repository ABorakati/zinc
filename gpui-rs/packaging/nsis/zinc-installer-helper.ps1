<#
.SYNOPSIS
    Windows installer/uninstaller helper for Zinc (compatible with Windows PowerShell 5.1).
.DESCRIPTION
    Called by the NSIS installer in `gpui-rs/packaging/nsis/installer.nsi` (installed to `<install dir>\installer\`
    so the uninstaller can run it too). Actions:
      - CheckRunning:    exit 1 when Zinc runs from the install folder.
      - CheckWord:       exit 1 when Microsoft Word runs.
      - CloseApp:        close running Zinc processes (exit 1 when one stays open).
      - PreInstall:      close running Zinc processes, stop running browser connector hosts and
                         move a locked host binary aside (`.old-<timestamp>`), remove legacy Bun files.
      - PostInstall:     register the browser connector host and the Microsoft Word COM add-in
                         (`-SkipConnector` / `-SkipWord` leave one out; Word is also skipped with a log
                         line when it runs). Exit code: 1 connector not registered, 2 Word add-in not registered.
      - RemoveComponent: unregister and delete the browser connector or the Word add-in (`-Component`).
                         Exit code 4 when Word runs and the add-in is left as it is.
      - PreUninstall:    stop running connector hosts, unregister the browser connector and
                         Word add-in (skipping Word unregistration when Word is running), and
                         optionally remove Zinc settings/logs while NEVER deleting user libraries
                         (`*.sqlite*`, `*.db`), unreadable/valid `library.json` target folders,
                         or root `storage\` attachments.
      - PostUninstall:   remove leftover connector host `.old-*` copies and generated manifests.
    Test hooks: `-TestHive` registers the Word add-in into a private registry hive file; `-AppDataOverride`
    replaces %APPDATA% for the settings cleanup.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet("CheckRunning", "CheckWord", "CloseApp", "PreInstall", "PostInstall", "RemoveComponent", "PreUninstall", "PostUninstall")]
    [string]$Action,

    [Parameter(Mandatory = $true)]
    [string]$InstallDir,

    [ValidateSet("connector", "word")]
    [string]$Component,

    [switch]$SkipWord,
    [switch]$SkipConnector,
    [switch]$RemoveSettings,
    [switch]$Silent,
    [string]$TestHive = "",
    [string]$AppDataOverride = ""
)

$ErrorActionPreference = "Stop"

$InstallDir = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
$HostName = "com.zotero_next.connector_host"

function Get-NativePowerShell {
    $native = Join-Path $env:WINDIR "Sysnative\WindowsPowerShell\v1.0\powershell.exe"
    if (Test-Path -LiteralPath $native -PathType Leaf) {
        return $native
    }
    return (Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe")
}

function Get-MatchingProcesses {
    param(
        [string[]]$Names,
        [string]$UnderDir = ""
    )
    $lowerNames = @($Names | ForEach-Object { $_.ToLowerInvariant() })
    $prefix = ""
    if ($UnderDir) {
        $prefix = ([IO.Path]::GetFullPath($UnderDir).TrimEnd('\') + '\').ToLowerInvariant()
    }
    try {
        $procs = @(Get-CimInstance -ClassName Win32_Process -ErrorAction Stop)
    } catch {
        Write-Host "[zinc-installer] Process query failed: $($_.Exception.Message)"
        return @()
    }
    $hits = @()
    foreach ($p in $procs) {
        if (-not $p.Name) { continue }
        if ($lowerNames -notcontains $p.Name.ToLowerInvariant()) { continue }
        if ($prefix) {
            if (-not $p.ExecutablePath) { continue }
            if (-not $p.ExecutablePath.ToLowerInvariant().StartsWith($prefix)) { continue }
        }
        $hits += $p
    }
    return $hits
}

function Test-WordRunning {
    $procs = @(Get-Process -Name "WINWORD" -ErrorAction SilentlyContinue)
    return ($procs.Count -gt 0)
}

function Stop-ZincGracefully {
    param([string]$Dir)
    $appNames = @("zinc-gpui.exe", "zotero-next-gpui.exe", "zhw.exe")
    $running = @(Get-MatchingProcesses -Names $appNames -UnderDir $Dir)
    foreach ($p in $running) {
        Write-Host "[zinc-installer] Closing $($p.Name) (PID $($p.ProcessId))..."
        try { & taskkill.exe /PID $p.ProcessId 2>&1 | Out-Null } catch { }
    }
    $waited = 0
    while ((@(Get-MatchingProcesses -Names $appNames -UnderDir $Dir)).Count -gt 0 -and $waited -lt 15000) {
        Start-Sleep -Milliseconds 500
        $waited += 500
    }
    return ((@(Get-MatchingProcesses -Names $appNames -UnderDir $Dir)).Count -eq 0)
}

function Move-AsideRunningHost {
    param([string]$ConnDir)
    if (-not (Test-Path -LiteralPath $ConnDir -PathType Container)) {
        return
    }
    # Delete copies moved aside by earlier updates once free.
    $oldFiles = @(Get-ChildItem -LiteralPath $ConnDir -Filter "zotero-next-host.exe.old-*" -File -ErrorAction SilentlyContinue)
    foreach ($f in $oldFiles) {
        try {
            Remove-Item -LiteralPath $f.FullName -Force -ErrorAction Stop
            Write-Host "[zinc-installer] Deleted earlier connector host: $($f.Name)"
        } catch {
            # Still in use; leave for a future install/uninstall.
        }
    }
    $hostExe = Join-Path $ConnDir "zotero-next-host.exe"
    if (-not (Test-Path -LiteralPath $hostExe -PathType Leaf)) {
        return
    }
    try {
        Remove-Item -LiteralPath $hostExe -Force -ErrorAction Stop
        return
    } catch {
        $stamp = (Get-Date).ToString("yyyyMMddHHmmss")
        $asideName = "zotero-next-host.exe.old-$stamp"
        try {
            Rename-Item -LiteralPath $hostExe -NewName $asideName -Force -ErrorAction Stop
            Write-Host "[zinc-installer] Connector host in use: moved aside to $asideName"
        } catch {
            Write-Host "[zinc-installer] Warning: connector host is in use and could not be moved aside: $($_.Exception.Message)"
        }
    }
}

function Stop-ConnectorHosts {
    param([string]$Dir)
    $connDir = Join-Path $Dir "connector"
    $procs = @(Get-MatchingProcesses -Names @("zotero-next-host.exe") -UnderDir $connDir)
    foreach ($p in $procs) {
        Write-Host "[zinc-installer] Ending connector host process $($p.ProcessId)"
        try { & taskkill.exe /F /PID $p.ProcessId 2>&1 | Out-Null } catch { }
    }
    if ($procs.Count -gt 0) {
        Start-Sleep -Milliseconds 500
    }
    Move-AsideRunningHost -ConnDir $connDir
}

function Invoke-ConnectorScript {
    param([string]$ScriptName)
    $connDir = Join-Path $InstallDir "connector"
    $scriptPath = Join-Path $connDir $ScriptName
    if (-not (Test-Path -LiteralPath $scriptPath -PathType Leaf)) {
        Write-Host "[zinc-installer] Connector script not present, skipping: $scriptPath"
        return 0
    }
    $ps = Get-NativePowerShell
    $argsList = @(
        "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
        "-File", $scriptPath,
        "-ManifestDir", $connDir,
        "-HostName", $HostName
    )
    if ($ScriptName -eq "install.ps1") {
        $argsList += @("-HostExe", (Join-Path $connDir "zotero-next-host.exe"))
    }
    Write-Host "[zinc-installer] Running connector $ScriptName..."
    & $ps @argsList | Out-Host
    $rc = $LASTEXITCODE
    Write-Host "[zinc-installer] Connector $ScriptName exited with code $rc"
    return $rc
}

function Invoke-WordScript {
    param(
        [string]$ScriptName,
        [switch]$PassRemoveData
    )
    $wordDir = Join-Path $InstallDir "word"
    $scriptPath = Join-Path $wordDir $ScriptName
    $addinDir = Join-Path $wordDir "addin"
    if (-not (Test-Path -LiteralPath $scriptPath -PathType Leaf)) {
        Write-Host "[zinc-installer] Word add-in script not present, skipping: $scriptPath"
        return 0
    }
    $ps = Get-NativePowerShell
    $argsList = @(
        "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
        "-File", $scriptPath,
        "-AddinDir", $addinDir
    )
    if ($TestHive) {
        $argsList += @("-TestHive", $TestHive)
    }
    if ($PassRemoveData) {
        $argsList += "-RemoveData"
    }
    Write-Host "[zinc-installer] Running Word add-in $ScriptName..."
    & $ps @argsList | Out-Host
    $rc = $LASTEXITCODE
    Write-Host "[zinc-installer] Word add-in $ScriptName exited with code $rc"
    return $rc
}

function Test-HoldsLibraryDatabase {
    param([string]$Dir)
    if (-not (Test-Path -LiteralPath $Dir -PathType Container)) {
        return $false
    }
    $files = @(Get-ChildItem -LiteralPath $Dir -File -ErrorAction SilentlyContinue)
    foreach ($f in $files) {
        $lower = $f.Name.ToLowerInvariant()
        if ($lower.Contains(".sqlite") -or $lower.EndsWith(".db")) {
            return $true
        }
    }
    return $false
}

function Remove-ZincSettingsSafely {
    param([string]$BaseAppData)
    $settingsDir = Join-Path $BaseAppData "zotero-next-gpui"
    if (-not (Test-Path -LiteralPath $settingsDir -PathType Container)) {
        return
    }

    # Exact parity with Inno's commit 7c4cb63b protection:
    # - Never delete *.sqlite* or *.db files anywhere under settingsDir.
    # - Never follow or delete reparse points (junctions / symlinks).
    # - If library.json exists and is unreadable/malformed, protect ALL subfolders except `logs` and keep library.json.
    # - If library.json has a valid `path`, protect its parent directory and keep library.json.
    # - If settingsDir itself holds a library database, protect settingsDir\storage.
    $protectedLibDir = ""
    $protectAllFolders = $false
    $libraryJsonPath = Join-Path $settingsDir "library.json"
    if (Test-Path -LiteralPath $libraryJsonPath -PathType Leaf) {
        try {
            $raw = [IO.File]::ReadAllText($libraryJsonPath)
            $parsed = $raw | ConvertFrom-Json
            if ($parsed -and $parsed.PSObject.Properties["path"] -and ($parsed.path -is [string]) -and $parsed.path.Trim().Length -gt 0) {
                $libPath = $parsed.path.Trim().Replace('/', '\')
                if (-not [IO.Path]::IsPathRooted($libPath)) {
                    $libPath = Join-Path $settingsDir $libPath
                }
                $parentDir = Split-Path -Parent $libPath
                if ($parentDir) {
                    $protectedLibDir = [IO.Path]::GetFullPath($parentDir).TrimEnd('\').ToLowerInvariant()
                } else {
                    $protectAllFolders = $true
                }
            } else {
                $protectAllFolders = $true
            }
        } catch {
            $protectAllFolders = $true
        }
    }

    $rootStorageDir = ""
    if (Test-HoldsLibraryDatabase -Dir $settingsDir) {
        $rootStorageDir = (Join-Path $settingsDir "storage").TrimEnd('\').ToLowerInvariant()
    }

    function Test-IsProtectedFolder {
        param([string]$Dir)
        $l = $Dir.TrimEnd('\').ToLowerInvariant()
        if ($protectAllFolders) {
            return ((Split-Path -Leaf $l) -ne "logs")
        }
        if ($protectedLibDir -and ($l -eq $protectedLibDir -or $l.StartsWith($protectedLibDir + '\'))) {
            return $true
        }
        if ($rootStorageDir -and ($l -eq $rootStorageDir -or $l.StartsWith($rootStorageDir + '\'))) {
            return $true
        }
        if (Test-HoldsLibraryDatabase -Dir $Dir) {
            return $true
        }
        return $false
    }

    function Remove-TreeSafe {
        param([string]$Dir)
        if (-not (Test-Path -LiteralPath $Dir -PathType Container)) { return }
        $entries = @(Get-ChildItem -LiteralPath $Dir -Force -ErrorAction SilentlyContinue)
        foreach ($entry in $entries) {
            $isDir = (($entry.Attributes -band [IO.FileAttributes]::Directory) -ne 0)
            $isReparse = (($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)
            if ($isDir) {
                if (-not $isReparse -and -not (Test-IsProtectedFolder -Dir $entry.FullName)) {
                    Remove-TreeSafe -Dir $entry.FullName
                }
            } else {
                $lower = $entry.Name.ToLowerInvariant()
                $isDb = ($lower.Contains(".sqlite") -or $lower.Contains(".db"))
                $isProtectedJson = ($lower -eq "library.json" -and ($protectedLibDir -or $protectAllFolders))
                if (-not $isDb -and -not $isProtectedJson) {
                    Remove-Item -LiteralPath $entry.FullName -Force -ErrorAction SilentlyContinue
                }
            }
        }
        # Remove the directory itself only if completely empty.
        $remaining = @(Get-ChildItem -LiteralPath $Dir -Force -ErrorAction SilentlyContinue)
        if ($remaining.Count -eq 0) {
            Remove-Item -LiteralPath $Dir -Force -ErrorAction SilentlyContinue
        }
    }

    Write-Host "[zinc-installer] Removing Zinc settings and logs in $settingsDir (preserving any libraries and attachments)..."
    Remove-TreeSafe -Dir $settingsDir
}

switch ($Action) {
    "CheckRunning" {
        $appNames = @("zinc-gpui.exe", "zotero-next-gpui.exe", "zhw.exe")
        if ((@(Get-MatchingProcesses -Names $appNames -UnderDir $InstallDir)).Count -gt 0) {
            exit 1
        }
    }

    "CheckWord" {
        if (Test-WordRunning) {
            exit 1
        }
    }

    "CloseApp" {
        if (-not (Stop-ZincGracefully -Dir $InstallDir)) {
            Write-Host "[zinc-installer] Zinc is still running and did not close."
            exit 1
        }
    }

    "PreInstall" {
        if (-not (Stop-ZincGracefully -Dir $InstallDir)) {
            Write-Host "[zinc-installer] Zinc is still running and did not close."
            exit 1
        }
        Stop-ConnectorHosts -Dir $InstallDir
        foreach ($legacyFile in @("zotero-next-gpui.exe", "zhw.exe", "zn_pdf.dll")) {
            $p = Join-Path $InstallDir $legacyFile
            if (Test-Path -LiteralPath $p -PathType Leaf) {
                Remove-Item -LiteralPath $p -Force -ErrorAction SilentlyContinue
            }
        }
        foreach ($legacyDir in @("reader-host", "note-host", "pdfium-licenses")) {
            $p = Join-Path $InstallDir $legacyDir
            if (Test-Path -LiteralPath $p -PathType Container) {
                Remove-Item -LiteralPath $p -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    }

    "PostInstall" {
        $exitCode = 0
        if (-not $SkipConnector) {
            $connRc = Invoke-ConnectorScript -ScriptName "install.ps1"
            if ($connRc -ne 0) {
                Write-Host "[zinc-installer] Warning: browser connector registration failed (exit code $connRc)."
                $exitCode = $exitCode -bor 1
            }
        }

        $wordInstall = Join-Path $InstallDir "word\install.ps1"
        if ((-not $SkipWord) -and (Test-Path -LiteralPath $wordInstall -PathType Leaf)) {
            if (-not $TestHive -and (Test-WordRunning)) {
                Write-Host "[zinc-installer] Word is running: skipping Word add-in registration (left as-is). Close Word and re-run Setup or run `"$wordInstall`" -AddinDir `"$InstallDir\word\addin`" later."
            } else {
                if (-not $TestHive) {
                    try {
                        $launcherKey = "HKCU:\Software\ZoteroNextWord"
                        New-Item -Path $launcherKey -Force | Out-Null
                        Set-ItemProperty -Path $launcherKey -Name "Launcher" -Value (Join-Path $InstallDir "zinc-gpui.exe")
                    } catch {
                        Write-Host "[zinc-installer] Warning: could not write ZoteroNextWord Launcher registry key: $($_.Exception.Message)"
                    }
                }
                $wordRc = Invoke-WordScript -ScriptName "install.ps1"
                if ($wordRc -ne 0) {
                    Write-Host "[zinc-installer] Warning: Word add-in registration failed (exit code $wordRc)."
                    $exitCode = $exitCode -bor 2
                }
            }
        }
        exit $exitCode
    }

    "RemoveComponent" {
        if ($Component -eq "connector") {
            Stop-ConnectorHosts -Dir $InstallDir
            $connRc = Invoke-ConnectorScript -ScriptName "uninstall.ps1"
            if ($connRc -ne 0) {
                Write-Host "[zinc-installer] Warning: browser connector unregistration failed (exit code $connRc)."
            }
            Remove-Item -LiteralPath (Join-Path $InstallDir "connector") -Recurse -Force -ErrorAction SilentlyContinue
        } elseif ($Component -eq "word") {
            if (-not $TestHive -and (Test-WordRunning)) {
                Write-Host "[zinc-installer] Word is running: the Word add-in is left as it is."
                exit 4
            }
            $wordRc = Invoke-WordScript -ScriptName "uninstall.ps1"
            if ($wordRc -ne 0) {
                Write-Host "[zinc-installer] Warning: Word add-in unregistration failed (exit code $wordRc)."
            }
            Remove-Item -LiteralPath (Join-Path $InstallDir "word") -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    "PreUninstall" {
        Stop-ConnectorHosts -Dir $InstallDir

        $connRc = Invoke-ConnectorScript -ScriptName "uninstall.ps1"
        if ($connRc -ne 0) {
            Write-Host "[zinc-installer] Warning: browser connector unregistration failed (exit code $connRc)."
        }

        $wordUninstall = Join-Path $InstallDir "word\uninstall.ps1"
        if (Test-Path -LiteralPath $wordUninstall -PathType Leaf) {
            if (-not $TestHive -and (Test-WordRunning)) {
                Write-Host "[zinc-installer] Word is running: skipping Word add-in unregistration (left as-is)."
            } else {
                $passRemoveData = ($RemoveSettings -and (-not $AppDataOverride))
                $wordRc = Invoke-WordScript -ScriptName "uninstall.ps1" -PassRemoveData:$passRemoveData
                if ($wordRc -ne 0) {
                    Write-Host "[zinc-installer] Warning: Word add-in unregistration failed (exit code $wordRc)."
                }
            }
        }

        if ($RemoveSettings) {
            $baseAppData = if ($AppDataOverride) { $AppDataOverride } else { $env:APPDATA }
            if ($baseAppData) {
                Remove-ZincSettingsSafely -BaseAppData $baseAppData
            }
        }
    }

    "PostUninstall" {
        $connDir = Join-Path $InstallDir "connector"
        if (Test-Path -LiteralPath $connDir -PathType Container) {
            $oldFiles = @(Get-ChildItem -LiteralPath $connDir -Filter "zotero-next-host.exe.old-*" -File -ErrorAction SilentlyContinue)
            foreach ($f in $oldFiles) {
                Remove-Item -LiteralPath $f.FullName -Force -ErrorAction SilentlyContinue
            }
            $manifestFile = Join-Path $connDir "$HostName.json"
            if (Test-Path -LiteralPath $manifestFile -PathType Leaf) {
                Remove-Item -LiteralPath $manifestFile -Force -ErrorAction SilentlyContinue
            }
            $metaDir = Join-Path $connDir "extension\_metadata"
            if (Test-Path -LiteralPath $metaDir -PathType Container) {
                Remove-Item -LiteralPath $metaDir -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    }
}

exit 0
