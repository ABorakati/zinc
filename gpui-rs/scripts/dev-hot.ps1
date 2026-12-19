<#
.SYNOPSIS
  Run the desktop app under `dx serve`: saving a Rust file rebuilds what changed and restarts it.

.DESCRIPTION
  Builds Zinc in debug, opens it, and watches the source. Saving a Rust file rebuilds only the
  crates that changed and restarts the app (about 30-60 s for a UI crate). Press `r` in this
  window for a full rebuild.

  -HotPatch switches to live code patching (Dioxus `subsecond`): the change is compiled into a
  patch and swapped into the running app instead of restarting it. On Windows this is not working
  yet for Zinc: the patch builds in about 10 s, but applying it crashes the app (see
  `docs/developer-guide/building.md`, "Live code patching"). It needs a dx with the Windows fixes
  described there.

  Needs `dx` (Dioxus CLI) 0.7.10, the version that matches `subsecond` in gpui-rs/Cargo.toml:
  https://github.com/DioxusLabs/dioxus/releases/tag/v0.7.10 (dx-x86_64-pc-windows-msvc.zip) into
  ~/.cargo/bin. The first build compiles the whole app in dx's own `desktop-dev` profile and takes
  a while; later starts reuse it.

  -Library opens that library file instead of the one Settings picked; -Data keeps the app's
  settings and logs in a separate folder (both default to off, so the normal library opens).

.EXAMPLE
  ./gpui-rs/scripts/dev-hot.ps1 -Library C:\Users\me\ZincTry\library\library.sqlite -Data C:\Users\me\ZincTry
#>
param(
    [string]$Library,
    [string]$Data,
    [switch]$HotPatch
)
Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$GpuiRsRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
if (-not (Get-Command dx -ErrorAction SilentlyContinue)) {
    throw "dx not found. Install dx 0.7.10 (see this script's help: Get-Help $($MyInvocation.MyCommand.Path))."
}
if ($Library) { $env:ZN_DB = $Library }
if ($Data) {
    $env:ZN_CONFIG_DIR = Join-Path $Data "config"
    $env:ZN_DATA_DIR = Join-Path $Data "data"
}
$dxArgs = @("serve", "--windows", "-p", "zn-gpui-app", "--bin", "zinc-gpui", "--open", "false")
if ($HotPatch) {
    # dx records each crate's rustc command through its own rustc wrapper. A compiler cache set
    # as the global `build.rustc-wrapper` (kache, sccache) answers from its cache first, so dx
    # never sees that command ("Missing rustc capture"): turn it off for this build only.
    $dxArgs += @("--hot-patch", "--features", "hot-reload", '--cargo-args=--config=build.rustc-wrapper=''""''')
}
Push-Location $GpuiRsRoot
try {
    dx @dxArgs
} finally {
    Pop-Location
}
