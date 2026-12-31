pub mod arming;
pub mod assets;
pub mod bidi;
pub mod daily_log;
pub mod glass;
pub mod overscroll;
pub mod platform;
pub mod primitives;
pub mod rtl;
pub mod scroll_inertia;
pub mod skeleton;
pub mod telemetry;
pub mod text_input;
pub mod tokens;
pub mod window_chrome;
pub mod work_strip;

pub use arming::{ARM_AFTER, Arming};
pub use assets::{
    ZincAssets, ensure_font_choice_loaded, ensure_font_family_loaded, icon,
    register_bundled_fonts, register_initial_bundled_fonts,
};
pub use bidi::{
    BlockAlign, Dir, FieldDir, auto_bidi, base_dir, bidi_isolate, block_align, block_dir,
    field_direction, is_rtl, is_rtl_language, language_to_iso6391, safe_truncate_chars,
};
pub use glass::{
    GLOW_FADE_IN_SECS, GLOW_FADE_OUT_SECS, GlassTokens, GlowState, PRESS_OFFSET,
    SCROLL_ACTIVITY_SUPPRESS_MS, glass_panel, glow_layer, glow_layer_rounded, is_scroll_active,
    notify_scroll_activity, pressable, sidebar_glow_layer,
};
#[cfg(not(target_arch = "wasm32"))]
pub use glass::on_scroll_activity;
pub use gpui;
pub use overscroll::{
    ElasticScroll, MAX_STRETCH, Overscroll, ScrollEdges, WheelRoute, elastic_listener,
    elastic_viewport, route_wheel, stretch_layer,
};
pub use scroll_inertia::{
    ClampedScrollStep, InertiaStep, KINETIC_FRICTION, KINETIC_MAX_START_PX_S,
    KINETIC_MIN_START_PX_S, KINETIC_STOP_PX_S, ScrollInertia, ScrollInertiaEngine,
    clamp_scroll_step, elastic_viewport_with_inertia, inertia_listener,
};
pub use primitives::{
    ButtonVariant, CARD_BORDER_WIDTH, CARD_INNER_RADIUS, CARD_RADIUS, WhenExt, button,
    card_surface, count_badge, default_icon_label, divider, file_drop_label, focus_ring_shadows,
    format_number, icon_button, is_context_menu_key, is_tab_key, list_checkbox, main_file_label, scroll_thumb_overlay, spinner,
    toggle_switch, v_divider,
};
pub use rtl::{
    DirExt, LogicalStep, LogicalStyled, dir_from_text_dir, tf, to_shared_string, tp, tr, tr_args,
    tr_plural,
};
pub use zn_i18n;
pub use text_input::{TextInputEvent, ZnTextInput, bind_text_input_keys, is_typing};
pub use tokens::{
    BasePalette, CardSurfaceStyle, ColorSchemeId, ContrastLevel, CornerStyle, CustomThemeOverrides,
    FontChoice, ItemHeaderStyle, JournalColorStyle, ModeColorOverrides, SectionHeaderStyle,
    ThemeAppearance, ThemeMode, ThemeTokens, TintedPillColors, TitleFontChoice, attachment_icon,
    collection_folder_color, default_custom_journal, is_web_snapshot_content_type, item_type_icon,
    item_type_label, localized_item_type_label, mix_hsla, parse_hex_color, with_alpha,
};
pub use work_strip::WorkStrip;
pub use window_chrome::{
    CloseWindow, MACOS_TRAFFIC_LIGHTS_INSET_PX, MACOS_TRAFFIC_LIGHT_MENUBAR_Y_PX,
    MACOS_TRAFFIC_LIGHT_X_PX, MACOS_TRAFFIC_LIGHT_Y_PX, TopChromePlatform,
    WIN_CAPTION_BTN_NARROW_W_PX, WIN_CAPTION_BTN_W_PX, WindowDragState, client_decorations,
    macos_traffic_light_y, resolve_top_chrome, resolve_top_chrome_for, window_control_buttons,
    window_drag_area, window_frame, windows_caption_buttons,
};

/// Whether live UI hot-reload via `subsecond` is compiled in and active.
///
/// Always `false` in release builds and on `wasm32` targets.
pub const HOT_RELOAD_ACTIVE: bool = cfg!(all(
    debug_assertions,
    feature = "hot-reload",
    not(target_arch = "wasm32")
));

#[cfg(all(debug_assertions, feature = "hot-reload", not(target_arch = "wasm32")))]
pub use subsecond;

/// Wraps a GPUI render/handler closure in `subsecond::call` when `hot-reload` is active,
/// enabling sub-second live UI hot-patching via `dx serve --hotpatch` without restarting the app.
#[inline]
pub fn hot_call<R>(mut f: impl FnMut() -> R) -> R {
    #[cfg(all(debug_assertions, feature = "hot-reload", not(target_arch = "wasm32")))]
    {
        subsecond::call(move || f())
    }
    #[cfg(not(all(debug_assertions, feature = "hot-reload", not(target_arch = "wasm32"))))]
    {
        f()
    }
}

/// Registers a callback invoked whenever `subsecond` applies a live patch so GPUI repaints all windows.
pub fn register_hot_reload_handler(handler: impl Fn() + Send + Sync + 'static) {
    #[cfg(all(debug_assertions, feature = "hot-reload", not(target_arch = "wasm32")))]
    {
        subsecond::register_handler(std::sync::Arc::new(handler));
    }
    #[cfg(not(all(debug_assertions, feature = "hot-reload", not(target_arch = "wasm32"))))]
    {
        let _ = handler;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_call_executes_closure_and_returns_value() {
        let mut called = 0usize;
        let out = hot_call(|| {
            called += 1;
            42
        });
        assert_eq!(out, 42);
        assert_eq!(called, 1);
        assert_eq!(
            HOT_RELOAD_ACTIVE,
            cfg!(all(
                debug_assertions,
                feature = "hot-reload",
                not(target_arch = "wasm32")
            ))
        );
    }
}
