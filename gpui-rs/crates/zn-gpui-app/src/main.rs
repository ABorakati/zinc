// Release builds on Windows are GUI programs, so no console window opens beside Zinc. Debug builds keep the
// console for their logs. Command-line modes (`--mcp-stdio`, `--precompile-js`) still read and write through
// the pipes their caller hands them.
//
// Windows packages do not contain this program: there `zinc-gpui.exe` is `zn-starter`, which loads the app
// from `zinc_app.dll` (`zn-gpui-dll`). Both run `zn_gpui_app::desktop::run`.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

// Pure-Rust mimalloc-style global allocator on desktop; wasm32 stays on default dlmalloc
// to avoid a 32 MiB initial segment alignment pad in browser linear memory.
#[cfg(not(target_arch = "wasm32"))]
#[global_allocator]
static GLOBAL: rusty_alloc_api::RustyAlloc = rusty_alloc_api::RustyAlloc;

fn main() {
    // Drawing PDF pages leaves tens of megabytes in the allocator's cache of each worker thread.
    #[cfg(target_os = "linux")]
    gpui::on_worker_idle(|| rusty_alloc::alloc::collect(true));
    #[cfg(not(target_arch = "wasm32"))]
    zn_gpui_app::desktop::run(None);
}
