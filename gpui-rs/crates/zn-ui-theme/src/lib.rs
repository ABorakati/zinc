pub mod assets;
pub mod bidi;
pub mod platform;
pub mod primitives;
pub mod telemetry;
pub mod text_input;
pub mod tokens;

pub use assets::{ZincAssets, icon, register_bundled_fonts};
pub use bidi::{
    BlockAlign, Dir, FieldDir, auto_bidi, base_dir, bidi_isolate, block_align, block_dir,
    field_direction, is_rtl, is_rtl_language, language_to_iso6391, safe_truncate_chars,
};
pub use gpui;
pub use primitives::{
    ButtonVariant, WhenExt, button, card_surface, count_badge, divider, format_number,
    icon_button, toggle_switch, v_divider,
};
pub use text_input::{TextInputEvent, ZnTextInput, bind_text_input_keys};
pub use tokens::{
    ColorSchemeId, FontChoice, ThemeMode, ThemeTokens, attachment_icon, collection_folder_color,
    item_type_icon, item_type_label, mix_hsla, parse_hex_color, with_alpha,
};

#[cfg(feature = "hot-reload")]
pub use subsecond;

/// Wraps a GPUI render/handler closure in `subsecond::call` when `hot-reload` is active,
/// enabling sub-second live UI hot-patching via `dx serve --hotpatch` without restarting the app.
#[inline]
pub fn hot_call<R>(mut f: impl FnMut() -> R) -> R {
    #[cfg(feature = "hot-reload")]
    {
        subsecond::call(move || f())
    }
    #[cfg(not(feature = "hot-reload"))]
    {
        f()
    }
}

/// Registers a callback invoked whenever `subsecond` applies a live patch so GPUI repaints all windows.
pub fn register_hot_reload_handler(handler: impl Fn() + Send + Sync + 'static) {
    #[cfg(feature = "hot-reload")]
    {
        subsecond::register_handler(std::sync::Arc::new(handler));
    }
    #[cfg(not(feature = "hot-reload"))]
    {
        let _ = handler;
    }
}
