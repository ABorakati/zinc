pub mod app;
#[cfg(not(target_arch = "wasm32"))]
pub mod global_hotkey;
pub mod layout_editor;
#[cfg(not(target_arch = "wasm32"))]
pub mod mcp_cite;
#[cfg(not(target_arch = "wasm32"))]
pub mod rich_clipboard;
#[cfg(not(target_arch = "wasm32"))]
pub mod tray;
#[cfg(not(target_arch = "wasm32"))]
pub mod win_native;
#[cfg(not(target_arch = "wasm32"))]
pub mod window_frame;

pub use app::*;

#[cfg(not(target_arch = "wasm32"))]
fn hsla_to_rgb24(c: gpui::Hsla) -> u32 {
    let rgba = c.to_rgb();
    let r = (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    (r << 16) | (g << 8) | b
}

#[cfg(not(target_arch = "wasm32"))]
pub fn sync_native_window_theme(tokens: &zn_ui_theme::ThemeTokens) {
    win_native::apply_dwm_frame_theme(
        tokens.dark,
        hsla_to_rgb24(tokens.canvas),
        hsla_to_rgb24(tokens.foreground),
        hsla_to_rgb24(tokens.border),
    );
}

#[cfg(target_arch = "wasm32")]
pub fn sync_native_window_theme(_tokens: &zn_ui_theme::ThemeTokens) {}
