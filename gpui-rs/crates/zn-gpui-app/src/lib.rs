#[cfg(not(target_arch = "wasm32"))]
mod ai_apps;
#[cfg(not(target_arch = "wasm32"))]
mod answer_reader;
pub mod app;
#[cfg(not(target_arch = "wasm32"))]
mod chat_addon;
#[cfg(not(target_arch = "wasm32"))]
mod chat_context;
#[cfg(not(target_arch = "wasm32"))]
mod chat_helper;
#[cfg(not(target_arch = "wasm32"))]
pub mod chat_controller;
#[cfg(not(target_arch = "wasm32"))]
mod chat_questions;
#[cfg(not(target_arch = "wasm32"))]
mod chat_plugin_tools;
#[cfg(not(target_arch = "wasm32"))]
mod chat_tools;
#[cfg(not(target_arch = "wasm32"))]
pub mod desktop;
#[cfg(not(target_arch = "wasm32"))]
pub mod foreground_app;
#[cfg(not(target_arch = "wasm32"))]
pub mod global_hotkey;
pub mod layout_editor;
#[cfg(not(target_arch = "wasm32"))]
pub mod last_sync;
#[cfg(not(target_arch = "wasm32"))]
pub mod linux_desktop;
#[cfg(not(target_arch = "wasm32"))]
pub mod mcp_cite;
#[cfg(not(target_arch = "wasm32"))]
pub mod prompt_window;
#[cfg(not(target_arch = "wasm32"))]
pub mod question_words;
#[cfg(not(target_arch = "wasm32"))]
pub mod link_inbox;
#[cfg(not(target_arch = "wasm32"))]
mod scripted;
#[cfg(not(target_arch = "wasm32"))]
mod speech_place;
#[cfg(not(target_arch = "wasm32"))]
pub mod sidebar_instance;
#[cfg(not(target_arch = "wasm32"))]
pub mod single_instance;
#[cfg(not(target_arch = "wasm32"))]
mod stall_monitor;
#[cfg(not(target_arch = "wasm32"))]
pub mod tray;
#[cfg(not(target_arch = "wasm32"))]
pub mod upgrade_window;
#[cfg(not(target_arch = "wasm32"))]
pub mod win_native;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod window_check;
#[cfg(not(target_arch = "wasm32"))]
pub mod window_frame;
pub mod window_open;
#[cfg(not(target_arch = "wasm32"))]
pub mod window_session;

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

/// [`zn_clipboard::paste_into_previous_window`], with the portal token kept next to `prefs.json`.
#[cfg(not(target_arch = "wasm32"))]
pub fn paste_into_previous_window() -> bool {
    zn_clipboard::paste_into_previous_window(zn_ui_state::backend::prefs_path().as_deref())
}

/// Embedded Zinc application icon PNG used for X11 `_NET_WM_ICON` and Linux desktop integration.
#[cfg(not(target_arch = "wasm32"))]
pub const ZINC_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon.png");

/// Decode and cache the Zinc window icon once for `gpui::WindowOptions.icon` (X11 `_NET_WM_ICON`).
#[cfg(not(target_arch = "wasm32"))]
pub fn zinc_window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    static ICON: std::sync::OnceLock<Option<std::sync::Arc<image::RgbaImage>>> =
        std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        image::load_from_memory_with_format(ZINC_ICON_PNG, image::ImageFormat::Png)
            .ok()
            .map(|img| std::sync::Arc::new(img.to_rgba8()))
    })
    .clone()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod icon_tests {
    use super::zinc_window_icon;

    #[test]
    fn zinc_window_icon_decodes_embedded_png() {
        let icon = zinc_window_icon().expect("embedded icon.png should decode");
        assert!(icon.width() > 0 && icon.height() > 0);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod clipboard_tests {
    #[test]
    fn remote_desktop_token_path_follows_the_real_prefs_json() {
        let prefs = zn_ui_state::backend::prefs_path();
        assert_eq!(
            zn_clipboard::remote_desktop_token_path(prefs.as_deref()),
            prefs
                .as_deref()
                .and_then(|p| p.parent())
                .filter(|d| !d.as_os_str().is_empty())
                .map(|d| d.join("remote-desktop-token"))
        );
    }
}
