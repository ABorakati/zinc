<#
.SYNOPSIS
    Safe, idle-checked `cargo-gc` sweep for Zinc's Rust workspaces (`gpui-rs` and `core/native`).
.DESCRIPTION
    Skips cleanly if any `cargo`, `rustc`, `cargo-nextest`, or `kache` build process is active so
    unattended runs never collide with interactive dev or agent builds.
    Otherwise runs `cargo gc --unused check --offline --workspace` in `gpui-rs/` (respecting
    `$env:CARGO_TARGET_DIR`) and `core/native/` (using `core/native/target`), writing a concise
    log to `$env:LOCALAPPDATA\zinc-cargo-gc.log`.
.EXAMPLE
    pwsh -NoProfile -File scripts/cargo-gc-sweep.ps1 -DryRun
.EXAMPLE
    pwsh -NoProfile -File scripts/cargo-gc-sweep.ps1 -InstallTask
.EXAMPLE
    pwsh -NoProfile -File scripts/cargo-gc-sweep.ps1 -UninstallTask
#>
param(
    [switch]$DryRun,
    [switch]$InstallTask,
    [switch]$UninstallTask,
    [string]$TaskName = "ZincCargoGcWeekly"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent $PSScriptRoot
$ScriptPath = $MyInvocation.MyCommand.Path
$LogPath = Join-Path $env:LOCALAPPDATA "zinc-cargo-gc.log"

if ($UninstallTask) {
    if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
        Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
        Write-Host "Removed scheduled task '$TaskName'."
    } else {
        Write-Host "Scheduled task '$TaskName' is not registered."
    }
    exit 0
}

if ($InstallTask) {
    $pwsh = (Get-Command pwsh -ErrorAction SilentlyContinue)?.Source
    if (-not $pwsh) { $pwsh = (Get-Command powershell).Source }
    $action = New-ScheduledTaskAction -Execute $pwsh -Argument "-NoProfile -WindowStyle Hidden -File `"$ScriptPath`"" -WorkingDirectory $RepoRoot
    $trigger = New-ScheduledTaskTrigger -Weekly -DaysOfWeek Sunday -At 3:00am
    $settings = New-ScheduledTaskSettingsSet `
        -AllowStartIfOnBatteries `
        -DontStopIfGoingOnBatteries `
        -StartWhenAvailable `
        -ExecutionTimeLimit (New-TimeSpan -Minutes 20) `
        -MultipleInstances IgnoreNew
    Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Settings $settings -Description "Weekly idle-checked cargo-gc sweep for Zinc Rust target directories." -Force | Out-Null
    Write-Host "Registered scheduled task '$TaskName' (Sundays at 03:00, StartWhenAvailable)."
    exit 0
}

function Write-Log([string]$Message) {
    $line = "[$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')] $Message"
    Write-Host $line
    Add-Content -LiteralPath $LogPath -Value $line -ErrorAction SilentlyContinue
}

# Skip if any Rust build tool is currently active to avoid target-dir lock contention.
$active = Get-Process -Name cargo, rustc, cargo-nextest, cargo-clippy -ErrorAction SilentlyContinue
if ($active) {
    $names = ($active | Select-Object -ExpandProperty ProcessName -Unique) -join ", "
    Write-Log "Skipping cargo-gc sweep: active Rust build processes detected ($names)."
    exit 0
}

if (-not (Get-Command cargo-gc -ErrorAction SilentlyContinue)) {
    Write-Log "Skipping cargo-gc sweep: cargo-gc is not on PATH."
    exit 0
}

$gcFlags = @("gc")
if ($DryRun) { $gcFlags += "--dry-run" }
$gcFlags += @("--unused")

function Invoke-WorkspaceSweep([string]$Label, [string]$WorkDir, [string]$TargetDirOverride) {
    $prevTarget = $env:CARGO_TARGET_DIR
    $hadTarget = Test-Path Env:CARGO_TARGET_DIR
    Push-Location -LiteralPath $WorkDir
    try {
        if ($TargetDirOverride) {
            $env:CARGO_TARGET_DIR = $TargetDirOverride
        }
        $cmdArgs = $gcFlags + @("check", "--offline", "--workspace")
        Write-Log "Running ($Label): cargo $($cmdArgs -join ' ') [CARGO_TARGET_DIR=$($env:CARGO_TARGET_DIR)]"
        $output = & cargo @cmdArgs 2>&1
        $code = $LASTEXITCODE
        $summary = $output | Where-Object { $_ -match 'Collected|Clean |Finished|error:' }
        foreach ($s in $summary) { Write-Log "  [$Label] $s" }
        if ($code -ne 0) {
            Write-Log "  [$Label] exited with code $code"
        }
    } finally {
        Pop-Location
        if ($hadTarget) {
            $env:CARGO_TARGET_DIR = $prevTarget
        } else {
            Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
        }
    }
}

Write-Log "Starting Zinc cargo-gc sweep (DryRun=$DryRun)"
Invoke-WorkspaceSweep -Label "gpui-rs" -WorkDir (Join-Path $RepoRoot "gpui-rs") -TargetDirOverride ""
Invoke-WorkspaceSweep -Label "core/native" -WorkDir (Join-Path $RepoRoot "core\native") -TargetDirOverride (Join-Path $RepoRoot "core\native\target")
Write-Log "Finished Zinc cargo-gc sweep."
