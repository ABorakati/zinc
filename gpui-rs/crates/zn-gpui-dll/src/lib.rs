//! Zinc as `zinc_app.dll`. The installed `zinc-gpui.exe` is `zn-starter`: Windows checks a program for
//! viruses before it runs, so the program is tiny and can show a window while this file is checked.
#![cfg(windows)]

#[global_allocator]
static GLOBAL: rusty_alloc_api::RustyAlloc = rusty_alloc_api::RustyAlloc;

/// Runs Zinc until it quits. `zn-starter` calls it once, on the first thread of the process.
#[unsafe(no_mangle)]
pub extern "C" fn zinc_main(first_picture_drawn: extern "C" fn()) {
    zn_gpui_app::desktop::run(Some(first_picture_drawn));
}
