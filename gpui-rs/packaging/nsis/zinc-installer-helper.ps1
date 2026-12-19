<#
.SYNOPSIS
    Windows installer/uninstaller helper for Zinc (compatible with Windows PowerShell 5.1).
.DESCRIPTION
    Called by the NSIS installer in `gpui-rs/packaging/nsis/installer.nsi` (installed to `<install dir>\installer\`
    so the uninstaller can run it too). Actions:
      - CheckRunning:    exit 1 when Zinc runs from the install folder.
      - CheckWord:       exit 1 when Microsoft Word runs.
      - CloseApp:        close running Zinc processes (exit 1 when one stays open).
      - PreInstall:      close running Zinc processes, remove legacy Bun files and, with `-StopConnector`
                         (the connector is selected), stop running browser connector hosts and
                         move a locked host binary aside (`.old-<timestamp>`). With `-ReportWord`, exit 4
                         after all that when Microsoft Word runs, so Setup needs no separate CheckWord run.
      - PostInstall:     register the browser connector host and the Microsoft Word COM add-in
                         (`-SkipConnector` / `-SkipWord` leave one out). Packaged Word add-in files
                         are staged into an external versioned folder (`%LOCALAPPDATA%\zinc-word-addin\v<tag>\word\`)
                         so Microsoft Word never locks files inside the app install directory, allowing
                         updates to stage and register even while Word is open; unlocked older `v*`
                         slots are pruned best-effort. Exit code: 1 connector not registered,
                         2 Word add-in not registered.
      - RemoveComponent: unregister and delete the browser connector or the Word add-in (`-Component`).
                         Exit code 4 when Word runs and the add-in is left as it is.
      - PreUninstall:    stop running connector hosts, unregister the browser connector and
                         Word add-in (skipping Word unregistration when Word is running; it only
                         unregisters, never passes `-RemoveData`), remove the external Word add-in
                         staging folder best-effort, and optionally remove only the
                         known Zinc settings and log files. It never infers deletions from `library.json`
                         or a database location, and never deletes `*.sqlite*`, `*.db`, `storage\`,
                         unknown files or folders, or `library.json`.
      - PostUninstall:   remove leftover connector host `.old-*` copies and generated manifests.
    Test hooks: `-TestHive` registers the Word add-in into a private registry hive file (skipping
    external Word staging unless `-WordStageRoot` is also passed); `-WordStageRoot` overrides
    `%LOCALAPPDATA%\zinc-word-addin`; `-AppDataOverride` replaces %APPDATA% for the settings cleanup.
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
    [switch]$StopConnector,
    [switch]$ReportWord,
    [switch]$RemoveSettings,
    [switch]$Silent,
    [string]$TestHive = "",
    [string]$AppDataOverride = "",
    [string]$WordStageRoot = ""
)

$ErrorActionPreference = "Stop"

$InstallDir = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
$HostName = "org.zinc.connector_host"
$LegacyHostName = "com.zotero_next.connector_host"

# Processes with one of these exe names, optionally only those started from under a folder. Get-Process reads
# names and paths quickly; the command line (which Windows PowerShell 5.1's Get-Process lacks) is looked up for
# the matches only, so nothing scans every process on the machine.
function Get-MatchingProcesses {
    param(
        [string[]]$Names,
        [string]$UnderDir = ""
    )
    $baseNames = @($Names | ForEach-Object { [IO.Path]::GetFileNameWithoutExtension($_) })
    $prefix = ""
    if ($UnderDir) {
        $prefix = ([IO.Path]::GetFullPath($UnderDir).TrimEnd('\') + '\').ToLowerInvariant()
    }
    $hits = @()
    foreach ($p in @(Get-Process -Name $baseNames -ErrorAction SilentlyContinue)) {
        $path = $p.Path
        if ($prefix) {
            if (-not $path) { continue }
            if (-not $path.ToLowerInvariant().StartsWith($prefix)) { continue }
        }
        $commandLine = $null
        try {
            $commandLine = (Get-CimInstance -ClassName Win32_Process -Filter "ProcessId=$($p.Id)" -ErrorAction Stop).CommandLine
        } catch {
            Write-Host "[zinc-installer] Could not read the command line of PID $($p.Id): $($_.Exception.Message)"
        }
        $hits += [pscustomobject]@{
            Name           = "$($p.ProcessName).exe"
            ProcessId      = $p.Id
            ExecutablePath = $path
            CommandLine    = $commandLine
        }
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
    if ($running.Count -eq 0) {
        return $true
    }
    foreach ($p in $running) {
        # Zinc run as an MCP server (started by an AI app) or a JS precompile step has no window, so the
        # polite close below never reaches it. It holds no unsaved state (SQLite commits are atomic): stop it.
        if ($p.CommandLine -and $p.CommandLine -match '\s--(mcp-stdio|precompile-js)(\s|$)') {
            Write-Host "[zinc-installer] Stopping windowless $($p.Name) (PID $($p.ProcessId))..."
            try { & taskkill.exe /F /PID $p.ProcessId 2>&1 | Out-Null } catch { }
            continue
        }
        # The app window gets a close request, so it saves pending edits before it exits.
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
    # Delete copies moved aside by earlier updates once free (including previous binary names).
    foreach ($pattern in @("zinc-host.exe.old-*", "zotero-next-host.exe.old-*")) {
        $oldFiles = @(Get-ChildItem -LiteralPath $ConnDir -Filter $pattern -File -ErrorAction SilentlyContinue)
        foreach ($f in $oldFiles) {
            try {
                Remove-Item -LiteralPath $f.FullName -Force -ErrorAction Stop
                Write-Host "[zinc-installer] Deleted earlier connector host: $($f.Name)"
            } catch {
                # Still in use; leave for a future install/uninstall.
            }
        }
    }
    foreach ($exeName in @("zinc-host.exe", "zotero-next-host.exe")) {
        $hostExe = Join-Path $ConnDir $exeName
        if (-not (Test-Path -LiteralPath $hostExe -PathType Leaf)) {
            continue
        }
        try {
            Remove-Item -LiteralPath $hostExe -Force -ErrorAction Stop
        } catch {
            $stamp = (Get-Date).ToString("yyyyMMddHHmmss")
            $asideName = "$exeName.old-$stamp"
            try {
                Rename-Item -LiteralPath $hostExe -NewName $asideName -Force -ErrorAction Stop
                Write-Host "[zinc-installer] Connector host in use: moved aside to $asideName"
            } catch {
                Write-Host "[zinc-installer] Warning: connector host is in use and could not be moved aside: $($_.Exception.Message)"
            }
        }
    }
}

function Stop-ConnectorHosts {
    param([string]$Dir)
    $connDir = Join-Path $Dir "connector"
    $procs = @(Get-MatchingProcesses -Names @("zinc-host.exe", "zotero-next-host.exe") -UnderDir $connDir)
    foreach ($p in $procs) {
        Write-Host "[zinc-installer] Ending connector host process $($p.ProcessId)"
        try { & taskkill.exe /F /PID $p.ProcessId 2>&1 | Out-Null } catch { }
    }
    if ($procs.Count -gt 0) {
        Start-Sleep -Milliseconds 500
    }
    Move-AsideRunningHost -ConnDir $connDir
}

function Remove-LegacyConnectorRegistration {
    param([string]$ConnDir)
    if (Test-Path -LiteralPath $ConnDir -PathType Container) {
        $legacyManifest = Join-Path $ConnDir "$LegacyHostName.json"
        if (Test-Path -LiteralPath $legacyManifest -PathType Leaf) {
            Remove-Item -LiteralPath $legacyManifest -Force -ErrorAction SilentlyContinue
        }
    }
    if (-not $TestHive) {
        foreach ($browser in @("Google\Chrome", "Microsoft\Edge")) {
            $legacyKey = "HKCU:\Software\$browser\NativeMessagingHosts\$LegacyHostName"
            if (Test-Path -LiteralPath $legacyKey) {
                Remove-Item -LiteralPath $legacyKey -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    }
}

# Runs the connector's install or uninstall script in this PowerShell, so no second one has to start: the script only
# writes a JSON manifest and two registry keys. It fails by throwing; the return value is 0 when it finished.
function Invoke-ConnectorScript {
    param([string]$ScriptName)
    $connDir = Join-Path $InstallDir "connector"
    $scriptPath = Join-Path $connDir $ScriptName
    if (-not (Test-Path -LiteralPath $scriptPath -PathType Leaf)) {
        Write-Host "[zinc-installer] Connector script not present, skipping: $scriptPath"
        return 0
    }
    $arguments = @{ ManifestDir = $connDir; HostName = $HostName }
    if ($ScriptName -eq "install.ps1") {
        $arguments.HostExe = Join-Path $connDir "zinc-host.exe"
    }
    Write-Host "[zinc-installer] Running connector $ScriptName..."
    $global:LASTEXITCODE = 0
    try {
        & $scriptPath @arguments | Out-Host
        $rc = $global:LASTEXITCODE
    } catch {
        Write-Host "[zinc-installer] Connector $ScriptName failed: $($_.Exception.Message)"
        $rc = 1
    }
    Write-Host "[zinc-installer] Connector $ScriptName exited with code $rc"
    return $rc
}

function Get-NativePowerShell {
    $native = Join-Path $env:WINDIR "Sysnative\WindowsPowerShell\v1.0\powershell.exe"
    if (Test-Path -LiteralPath $native -PathType Leaf) {
        return $native
    }
    return (Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0\powershell.exe")
}

function Get-UnixSecondsNow {
    $epoch = [DateTime]::new(1970, 1, 1, 0, 0, 0, [DateTimeKind]::Utc)
    return [long]([Math]::Floor(([DateTime]::UtcNow - $epoch).TotalSeconds))
}

function ConvertTo-SafeWordStageTag {
    param([string]$Raw)
    if (-not $Raw) { return "" }
    $s = $Raw.TrimStart([char]0xFEFF).Trim()
    if (-not $s) { return "" }
    if ($s -match '^[vV](?=\d)') {
        $s = $s.Substring(1)
    }
    $s = [regex]::Replace($s, '[^A-Za-z0-9._-]', '-')
    $s = [regex]::Replace($s, '-{2,}', '-')
    $s = $s.Trim('.', '-')
    if ($s.Length -gt 64) {
        $s = $s.Substring(0, 64).TrimEnd('.', '-')
    }
    return $s
}

function Get-WordStageTag {
    param([string]$Dir)
    $versionFile = Join-Path $Dir "version.txt"
    if (Test-Path -LiteralPath $versionFile -PathType Leaf) {
        try {
            $raw = [IO.File]::ReadAllText($versionFile, [Text.Encoding]::UTF8)
            $tag = ConvertTo-SafeWordStageTag -Raw $raw
            if ($tag) { return $tag }
        } catch {
            # Fall through to file metadata fallback.
        }
    }
    $dllPath = Join-Path $Dir "word\addin\ZoteroNextWord.dll"
    if (Test-Path -LiteralPath $dllPath -PathType Leaf) {
        try {
            $item = Get-Item -LiteralPath $dllPath -ErrorAction Stop
            $epoch = [DateTime]::new(1970, 1, 1, 0, 0, 0, [DateTimeKind]::Utc)
            $mtime = [long]([Math]::Floor(($item.LastWriteTimeUtc - $epoch).TotalSeconds))
            return "$($item.Length)-$mtime"
        } catch {
            # Fall through to timestamp fallback.
        }
    }
    return "$(Get-UnixSecondsNow)"
}

function Resolve-WordStageRoot {
    if ($WordStageRoot) {
        return [IO.Path]::GetFullPath($WordStageRoot).TrimEnd('\')
    }
    # Preserve existing -TestHive tests that assert AddinDir points inside $InstallDir\word\addin
    # unless a test explicitly supplies -WordStageRoot.
    if ($TestHive) {
        return ""
    }
    $localAppData = $env:LOCALAPPDATA
    if (-not $localAppData) {
        return ""
    }
    return [IO.Path]::GetFullPath((Join-Path $localAppData "zinc-word-addin")).TrimEnd('\')
}

function Test-WordSlotLocked {
    param([string]$SlotDir)
    if (-not (Test-Path -LiteralPath $SlotDir -PathType Container)) {
        return $false
    }
    $addinDir = Join-Path $SlotDir "word\addin"
    if (-not (Test-Path -LiteralPath $addinDir -PathType Container)) {
        return $false
    }
    $dlls = @(Get-ChildItem -LiteralPath $addinDir -Filter "*.dll" -File -Recurse -ErrorAction SilentlyContinue)
    foreach ($dll in $dlls) {
        $stream = $null
        try {
            $stream = [IO.File]::Open($dll.FullName, [IO.FileMode]::Open, [IO.FileAccess]::Write, [IO.FileShare]::None)
        } catch {
            return $true
        } finally {
            if ($stream) { $stream.Dispose() }
        }
    }
    return $false
}

function Copy-WordTree {
    param(
        [string]$SrcWordDir,
        [string]$DstWordDir
    )
    if (-not (Test-Path -LiteralPath $SrcWordDir -PathType Container)) {
        throw "Source Word add-in folder not found: $SrcWordDir"
    }
    New-Item -ItemType Directory -Path $DstWordDir -Force | Out-Null
    $entries = @(Get-ChildItem -LiteralPath $SrcWordDir -Force -ErrorAction Stop)
    foreach ($entry in $entries) {
        if ($entry.PSIsContainer -and $entry.Name -ieq "dist") {
            continue
        }
        $dst = Join-Path $DstWordDir $entry.Name
        Copy-Item -LiteralPath $entry.FullName -Destination $dst -Recurse -Force -ErrorAction Stop
    }
}

function Stage-WordAddin {
    param(
        [string]$Dir,
        [string]$StageRoot
    )
    $srcWordDir = Join-Path $Dir "word"
    if (-not (Test-Path -LiteralPath $StageRoot -PathType Container)) {
        New-Item -ItemType Directory -Path $StageRoot -Force | Out-Null
    }
    $tag = Get-WordStageTag -Dir $Dir
    $unixSecs = Get-UnixSecondsNow
    $slotName = "v$tag"
    $slotDir = Join-Path $StageRoot $slotName
    if ((Test-Path -LiteralPath $slotDir) -and (Test-WordSlotLocked -SlotDir $slotDir)) {
        $slotName = "v$tag-$unixSecs"
        $slotDir = Join-Path $StageRoot $slotName
        $attempt = 1
        while ((Test-Path -LiteralPath $slotDir) -and (Test-WordSlotLocked -SlotDir $slotDir)) {
            $slotName = "v$tag-$unixSecs-$attempt"
            $slotDir = Join-Path $StageRoot $slotName
            $attempt++
        }
    }

    $tmpName = ".staging-$PID-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
    $tmpDir = Join-Path $StageRoot $tmpName
    try {
        Copy-WordTree -SrcWordDir $srcWordDir -DstWordDir (Join-Path $tmpDir "word")
        if (Test-Path -LiteralPath $slotDir) {
            try {
                Remove-Item -LiteralPath $slotDir -Recurse -Force -ErrorAction Stop
            } catch {
                # Slot became locked between check and replace: fall back to a fresh timestamped slot.
                $slotName = "v$tag-$unixSecs"
                $slotDir = Join-Path $StageRoot $slotName
                $attempt = 1
                while (Test-Path -LiteralPath $slotDir) {
                    $slotName = "v$tag-$unixSecs-$attempt"
                    $slotDir = Join-Path $StageRoot $slotName
                    $attempt++
                }
            }
        }
        Move-Item -LiteralPath $tmpDir -Destination $slotDir -Force -ErrorAction Stop
    } finally {
        if (Test-Path -LiteralPath $tmpDir) {
            Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    $stagedWordDir = Join-Path $slotDir "word"
    $stagedAddinDir = Join-Path $stagedWordDir "addin"
    Write-Host "[zinc-installer] Staged Word add-in into $stagedWordDir"
    return [pscustomobject]@{
        SlotName = $slotName
        SlotDir  = $slotDir
        WordDir  = $stagedWordDir
        AddinDir = $stagedAddinDir
    }
}

function Remove-OldWordStageSlots {
    param(
        [string]$StageRoot,
        [string]$KeepSlotName
    )
    if (-not $StageRoot -or -not (Test-PlainDirectory -Path $StageRoot)) {
        return
    }
    $dirs = @(Get-ChildItem -LiteralPath $StageRoot -Directory -Force -ErrorAction SilentlyContinue)
    foreach ($d in $dirs) {
        if ($d.Name -eq $KeepSlotName) { continue }
        if (-not (($d.Name -like "v*") -or ($d.Name -like ".staging-*"))) { continue }
        if (-not (Test-PlainDirectory -Path $d.FullName)) { continue }
        try {
            Remove-Item -LiteralPath $d.FullName -Recurse -Force -ErrorAction Stop
            Write-Host "[zinc-installer] Pruned old Word add-in slot: $($d.Name)"
        } catch {
            # Still locked by an open WINWORD.EXE session; will be removed on a future update.
        }
    }
}

function Remove-WordStageRoot {
    param([string]$StageRoot)
    if (-not $StageRoot -or -not (Test-PlainDirectory -Path $StageRoot)) {
        return
    }
    $dirs = @(Get-ChildItem -LiteralPath $StageRoot -Directory -Force -ErrorAction SilentlyContinue)
    foreach ($d in $dirs) {
        if (-not (($d.Name -like "v*") -or ($d.Name -like ".staging-*"))) { continue }
        if (-not (Test-PlainDirectory -Path $d.FullName)) { continue }
        try {
            Remove-Item -LiteralPath $d.FullName -Recurse -Force -ErrorAction Stop
        } catch {
            # Still locked by an open WINWORD.EXE session; leave it for later cleanup.
        }
    }
    Remove-EmptyDirectory -Path $StageRoot
}

function Get-LatestStagedWordDir {
    param([string]$StageRoot)
    if (-not $StageRoot -or -not (Test-PlainDirectory -Path $StageRoot)) {
        return ""
    }
    $slots = @(Get-ChildItem -LiteralPath $StageRoot -Directory -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -like "v*" -and (Test-PlainDirectory -Path $_.FullName) } |
        Sort-Object -Property LastWriteTimeUtc -Descending)
    foreach ($slot in $slots) {
        $candidate = Join-Path $slot.FullName "word"
        if ((Test-Path -LiteralPath (Join-Path $candidate "uninstall.ps1") -PathType Leaf) -or
            (Test-Path -LiteralPath (Join-Path $candidate "addin\ZoteroNextWord.dll") -PathType Leaf)) {
            return $candidate
        }
    }
    return ""
}

# The Word add-in's scripts run in a PowerShell of their own: they load the add-in into the process and leave an
# AssemblyResolve handler behind, which overflows the stack once the script's variables are gone if this process
# goes on running.
function Invoke-WordScript {
    param(
        [string]$ScriptName,
        [string]$ScriptPathOverride = "",
        [string]$AddinDirOverride = ""
    )
    $wordDir = Join-Path $InstallDir "word"
    $scriptPath = if ($ScriptPathOverride) { $ScriptPathOverride } else { Join-Path $wordDir $ScriptName }
    $addinDir = if ($AddinDirOverride) { $AddinDirOverride } else { Join-Path $wordDir "addin" }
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
    Write-Host "[zinc-installer] Running Word add-in $ScriptName (AddinDir: $addinDir)..."
    & $ps @argsList | Out-Host
    $rc = $LASTEXITCODE
    Write-Host "[zinc-installer] Word add-in $ScriptName exited with code $rc"
    return $rc
}

# True for a real folder: not missing, not a file and not a junction or symlink.
function Test-PlainDirectory {
    param([string]$Path)
    try {
        $attrs = [IO.File]::GetAttributes($Path)
    } catch {
        return $false
    }
    $dir = [IO.FileAttributes]::Directory
    $reparse = [IO.FileAttributes]::ReparsePoint
    return (($attrs -band ($dir -bor $reparse)) -eq $dir)
}

function Remove-KnownFile {
    param([string]$Path)
    try {
        $attrs = [IO.File]::GetAttributes($Path)
    } catch {
        return
    }
    if (($attrs -band [IO.FileAttributes]::Directory) -ne 0) { return }
    try {
        [IO.File]::Delete($Path)
    } catch {
        Write-Host "[zinc-installer] Warning: could not delete $Path : $($_.Exception.Message)"
    }
}

# Removes a folder only when it is empty.
function Remove-EmptyDirectory {
    param([string]$Path)
    try {
        [IO.Directory]::Delete($Path, $false)
    } catch {
        # Not empty (it holds something that is not ours) or in use: leave it.
    }
}

# Windows 11's XAML taskbar / Start Menu icon host runs in an LPAC AppContainer sandbox that
# has read access to %LOCALAPPDATA%\Programs (FOLDERID_UserProgramFiles), %ProgramFiles%, and
# %SystemRoot%, but NOT to raw %LOCALAPPDATA%\Zinc where Velopack installs. Mirror vendor\icon.ico
# into %LOCALAPPDATA%\Programs\Zinc\icon.ico and point Start Menu / Desktop Zinc.lnk IconLocation
# there (preserving Velopack's AppUserModelID) so Windows 11 always displays Zinc's icon.
function Sync-WindowsShortcutIcon {
    param([string]$Dir)
    if ($TestHive -or $AppDataOverride) {
        return
    }
    $srcIcon = Join-Path $Dir "vendor\icon.ico"
    if (-not (Test-Path -LiteralPath $srcIcon -PathType Leaf)) {
        return
    }
    $localAppData = $env:LOCALAPPDATA
    $roamingAppData = $env:APPDATA
    if (-not $localAppData) {
        return
    }
    try {
        $progIconDir = Join-Path $localAppData "Programs\Zinc"
        if (-not (Test-Path -LiteralPath $progIconDir -PathType Container)) {
            New-Item -ItemType Directory -Path $progIconDir -Force | Out-Null
        }
        $dstIcon = Join-Path $progIconDir "icon.ico"
        Copy-Item -LiteralPath $srcIcon -Destination $dstIcon -Force

        $lnkCandidates = @()
        if ($roamingAppData) {
            $lnkCandidates += (Join-Path $roamingAppData "Microsoft\Windows\Start Menu\Programs\Zinc.lnk")
        }
        if ($env:USERPROFILE) {
            $lnkCandidates += (Join-Path $env:USERPROFILE "Desktop\Zinc.lnk")
        }

        $ws = $null
        $updatedAny = $false
        foreach ($lnk in $lnkCandidates) {
            if (-not (Test-Path -LiteralPath $lnk -PathType Leaf)) {
                continue
            }
            if (-not $ws) {
                $ws = New-Object -ComObject WScript.Shell
            }
            $sc = $ws.CreateShortcut($lnk)
            $desired = "$dstIcon,0"
            if ($sc.IconLocation -ne $desired) {
                $sc.IconLocation = $desired
                $sc.Save()
            }
            $updatedAny = $true
        }

        if ($updatedAny) {
            if (-not ('ZincShellIconNotify' -as [type])) {
                Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class ZincShellIconNotify {
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    public static extern void SHChangeNotify(int wEventId, uint uFlags, string dwItem1, string dwItem2);
}
'@
            }
            foreach ($lnk in $lnkCandidates) {
                if (Test-Path -LiteralPath $lnk -PathType Leaf) {
                    [ZincShellIconNotify]::SHChangeNotify(0x00002000, 0x0005, $lnk, $null)
                }
            }
            [ZincShellIconNotify]::SHChangeNotify(0x08000000, 0x0000, $null, $null)
        }
        Write-Host "[zinc-installer] Synced Windows 11 shortcut icon to $dstIcon"
    } catch {
        Write-Host "[zinc-installer] Warning: could not sync Windows shortcut icon: $($_.Exception.Message)"
    }
}

function Remove-WindowsShortcutIcon {
    if ($TestHive -or $AppDataOverride) {
        return
    }
    $localAppData = $env:LOCALAPPDATA
    if (-not $localAppData) {
        return
    }
    $progIconDir = Join-Path $localAppData "Programs\Zinc"
    if (Test-PlainDirectory -Path $progIconDir) {
        Remove-KnownFile -Path (Join-Path $progIconDir "icon.ico")
        Remove-EmptyDirectory -Path $progIconDir
    }
}

function Remove-ZincSettingsSafely {
    param([string]$BaseAppData)
    $settingsDir = Join-Path $BaseAppData "zotero-next-gpui"
    # Do not infer what to delete from library.json or a database location. A library can
    # leave attachments here without leaving its database or pointer. Delete only the files
    # Zinc itself writes here, and only inside real folders (never through a junction).
    if (-not (Test-PlainDirectory -Path $settingsDir)) {
        return
    }
    Write-Host "[zinc-installer] Removing Zinc settings and logs in $settingsDir (your library and attachments stay)..."
    foreach ($name in @("ui-state.json", "startup.json", "pane-layout.json")) {
        Remove-KnownFile -Path (Join-Path $settingsDir $name)
    }
    $logsDir = Join-Path $settingsDir "logs"
    if (Test-PlainDirectory -Path $logsDir) {
        foreach ($name in @("zinc.log", "zinc.log.1", "zinc.log.2", "zinc.log.3", "last-crash.log", ".running")) {
            Remove-KnownFile -Path (Join-Path $logsDir $name)
        }
        Remove-EmptyDirectory -Path $logsDir
    }
    Remove-EmptyDirectory -Path $settingsDir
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
        if ($StopConnector) {
            Stop-ConnectorHosts -Dir $InstallDir
        }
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
        if ($ReportWord -and (Test-WordRunning)) {
            exit 4
        }
    }

    "PostInstall" {
        $exitCode = 0
        Sync-WindowsShortcutIcon -Dir $InstallDir
        if (-not $SkipConnector) {
            $connRc = Invoke-ConnectorScript -ScriptName "install.ps1"
            if ($connRc -ne 0) {
                Write-Host "[zinc-installer] Warning: browser connector registration failed (exit code $connRc)."
                $exitCode = $exitCode -bor 1
            }
            Remove-LegacyConnectorRegistration -ConnDir (Join-Path $InstallDir "connector")
        }

        $wordInstall = Join-Path $InstallDir "word\install.ps1"
        if ((-not $SkipWord) -and (Test-Path -LiteralPath $wordInstall -PathType Leaf)) {
            $stageRoot = Resolve-WordStageRoot
            if ($stageRoot) {
                $staged = $null
                try {
                    $staged = Stage-WordAddin -Dir $InstallDir -StageRoot $stageRoot
                } catch {
                    Write-Host "[zinc-installer] Warning: Word add-in staging failed: $($_.Exception.Message)"
                    $exitCode = $exitCode -bor 2
                }
                if ($staged) {
                    if (-not $TestHive) {
                        try {
                            $launcherKey = "HKCU:\Software\ZoteroNextWord"
                            New-Item -Path $launcherKey -Force | Out-Null
                            Set-ItemProperty -Path $launcherKey -Name "Launcher" -Value (Join-Path $InstallDir "zinc-gpui.exe")
                        } catch {
                            Write-Host "[zinc-installer] Warning: could not write ZoteroNextWord Launcher registry key: $($_.Exception.Message)"
                        }
                    }
                    $stagedInstall = Join-Path $staged.WordDir "install.ps1"
                    $scriptToRun = if (Test-Path -LiteralPath $stagedInstall -PathType Leaf) { $stagedInstall } else { $wordInstall }
                    $wordRc = Invoke-WordScript -ScriptName "install.ps1" -ScriptPathOverride $scriptToRun -AddinDirOverride $staged.AddinDir
                    if ($wordRc -ne 0) {
                        Write-Host "[zinc-installer] Warning: Word add-in registration failed (exit code $wordRc)."
                        $exitCode = $exitCode -bor 2
                    } else {
                        if (-not $TestHive -and (Test-WordRunning)) {
                            Write-Host "[zinc-installer] Word is running: staged and registered $($staged.SlotName) for the next Word restart."
                        }
                        Remove-OldWordStageSlots -StageRoot $stageRoot -KeepSlotName $staged.SlotName
                    }
                }
            } elseif ($TestHive) {
                $wordRc = Invoke-WordScript -ScriptName "install.ps1"
                if ($wordRc -ne 0) {
                    Write-Host "[zinc-installer] Warning: Word add-in registration failed (exit code $wordRc)."
                    $exitCode = $exitCode -bor 2
                }
            } else {
                Write-Host "[zinc-installer] Warning: LOCALAPPDATA is not set; skipping external Word add-in staging and registration."
                $exitCode = $exitCode -bor 2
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
            Remove-LegacyConnectorRegistration -ConnDir (Join-Path $InstallDir "connector")
            Remove-Item -LiteralPath (Join-Path $InstallDir "connector") -Recurse -Force -ErrorAction SilentlyContinue
        } elseif ($Component -eq "word") {
            if (-not $TestHive -and (Test-WordRunning)) {
                Write-Host "[zinc-installer] Word is running: the Word add-in is left as it is."
                exit 4
            }
            $stageRoot = Resolve-WordStageRoot
            $installedUninstall = Join-Path $InstallDir "word\uninstall.ps1"
            $stagedWordDir = if ($stageRoot) { Get-LatestStagedWordDir -StageRoot $stageRoot } else { "" }
            $scriptToRun = if (Test-Path -LiteralPath $installedUninstall -PathType Leaf) {
                $installedUninstall
            } elseif ($stagedWordDir) {
                Join-Path $stagedWordDir "uninstall.ps1"
            } else {
                $installedUninstall
            }
            $addinDirToUse = if ($stagedWordDir -and (Test-Path -LiteralPath (Join-Path $stagedWordDir "addin\ZoteroNextWord.dll") -PathType Leaf)) {
                Join-Path $stagedWordDir "addin"
            } else {
                Join-Path $InstallDir "word\addin"
            }
            $wordRc = Invoke-WordScript -ScriptName "uninstall.ps1" -ScriptPathOverride $scriptToRun -AddinDirOverride $addinDirToUse
            if ($wordRc -ne 0) {
                Write-Host "[zinc-installer] Warning: Word add-in unregistration failed (exit code $wordRc)."
            }
            Remove-Item -LiteralPath (Join-Path $InstallDir "word") -Recurse -Force -ErrorAction SilentlyContinue
            if ($stageRoot) {
                Remove-WordStageRoot -StageRoot $stageRoot
            }
        }
    }

    "PreUninstall" {
        Stop-ConnectorHosts -Dir $InstallDir

        $connRc = Invoke-ConnectorScript -ScriptName "uninstall.ps1"
        if ($connRc -ne 0) {
            Write-Host "[zinc-installer] Warning: browser connector unregistration failed (exit code $connRc)."
        }
        Remove-LegacyConnectorRegistration -ConnDir (Join-Path $InstallDir "connector")

        $stageRoot = Resolve-WordStageRoot
        $installedUninstall = Join-Path $InstallDir "word\uninstall.ps1"
        $stagedWordDir = if ($stageRoot) { Get-LatestStagedWordDir -StageRoot $stageRoot } else { "" }
        $wordUninstall = if (Test-Path -LiteralPath $installedUninstall -PathType Leaf) {
            $installedUninstall
        } elseif ($stagedWordDir -and (Test-Path -LiteralPath (Join-Path $stagedWordDir "uninstall.ps1") -PathType Leaf)) {
            Join-Path $stagedWordDir "uninstall.ps1"
        } else {
            ""
        }
        $addinDirToUse = if ($stagedWordDir -and (Test-Path -LiteralPath (Join-Path $stagedWordDir "addin\ZoteroNextWord.dll") -PathType Leaf)) {
            Join-Path $stagedWordDir "addin"
        } else {
            Join-Path $InstallDir "word\addin"
        }
        if ($wordUninstall) {
            if (-not $TestHive -and (Test-WordRunning)) {
                Write-Host "[zinc-installer] Word is running: skipping Word add-in unregistration (left as-is)."
            } else {
                $wordRc = Invoke-WordScript -ScriptName "uninstall.ps1" -ScriptPathOverride $wordUninstall -AddinDirOverride $addinDirToUse
                if ($wordRc -ne 0) {
                    Write-Host "[zinc-installer] Warning: Word add-in unregistration failed (exit code $wordRc)."
                }
                if ($stageRoot) {
                    Remove-WordStageRoot -StageRoot $stageRoot
                }
            }
        } elseif ($stageRoot -and ($TestHive -or -not (Test-WordRunning))) {
            Remove-WordStageRoot -StageRoot $stageRoot
        }

        if ($RemoveSettings) {
            $baseAppData = if ($AppDataOverride) { $AppDataOverride } else { $env:APPDATA }
            if ($baseAppData) {
                Remove-ZincSettingsSafely -BaseAppData $baseAppData
            }
        }
        Remove-WindowsShortcutIcon
    }

    "PostUninstall" {
        $connDir = Join-Path $InstallDir "connector"
        if (Test-Path -LiteralPath $connDir -PathType Container) {
            foreach ($pattern in @("zinc-host.exe.old-*", "zotero-next-host.exe.old-*")) {
                $oldFiles = @(Get-ChildItem -LiteralPath $connDir -Filter $pattern -File -ErrorAction SilentlyContinue)
                foreach ($f in $oldFiles) {
                    Remove-Item -LiteralPath $f.FullName -Force -ErrorAction SilentlyContinue
                }
            }
            foreach ($manifestName in @("$HostName.json", "$LegacyHostName.json")) {
                $manifestFile = Join-Path $connDir $manifestName
                if (Test-Path -LiteralPath $manifestFile -PathType Leaf) {
                    Remove-Item -LiteralPath $manifestFile -Force -ErrorAction SilentlyContinue
                }
            }
            $metaDir = Join-Path $connDir "extension\_metadata"
            if (Test-Path -LiteralPath $metaDir -PathType Container) {
                Remove-Item -LiteralPath $metaDir -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    }
}

exit 0
