<#
.SYNOPSIS
  Run the desktop app under `dx serve --hot-patch`: code changes patch into the running app.

.DESCRIPTION
  Builds Zinc in debug, opens it, and watches the source. Saving a Rust file rebuilds only what
  changed and patches it into the running app (usually a few seconds), without restarting it or
  losing the window's state. View `render` functions and the long-lived callbacks (subscriptions,
  observers, pollers) wrapped in `zn_ui_theme::hot_call` pick up the new code at once. Changes that
  the patcher cannot apply (struct layouts, new fields, statics, `Cargo.toml`) need a full rebuild:
  press `r` in this window.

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
    [string]$Data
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
Push-Location $GpuiRsRoot
try {
    # dx records the app crate's rustc command through its own rustc wrapper. A compiler cache
    # set as the global `build.rustc-wrapper` (kache, sccache) answers from its cache first, so dx
    # never sees that command ("Missing rustc capture"): turn it off for this build only.
    dx serve --hot-patch --windows -p zn-gpui-app --bin zinc-gpui --open false `
        "--cargo-args=--config=build.rustc-wrapper=''"
} finally {
    Pop-Location
}
