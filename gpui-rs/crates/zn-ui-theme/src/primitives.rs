use std::time::Duration;

use gpui::{
    BoxShadow, Div, ElementId, FontWeight, Hsla, InteractiveElement, Keystroke, ParentElement,
    Role, ScrollHandle, SharedString, Stateful, StatefulInteractiveElement, Styled, Svg,
    TimedTransformation, Toggled, Transformation, div, point, px,
};

use crate::assets::icon;
use crate::glass::pressable;
use crate::rtl::{DirExt, LogicalStyled, tr};
use crate::tokens::{ThemeTokens, with_alpha};
use zn_i18n::MsgId;

/// Raised 14px rounded card matching `const CARD = "min-w-0 rounded-[14px] bg-background shadow-raised"`.
///
/// The shadow's 1px ring is only ~5% opaque, so the card also draws a real 1px
/// stroke in the theme border colour; it follows the rounded corners.
pub fn card_surface(theme: &ThemeTokens) -> Div {
    div()
        .min_w_0()
        .rounded(px(theme.radius_panel))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .shadow(theme.card_shadow())
}

/// Says what happens to the files that are being dragged over a pane, at the bottom of the pane.
/// The pane has to be `relative`.
pub fn file_drop_label(text: impl Into<SharedString>, theme: &ThemeTokens) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom(px(28.))
        .px(px(16.))
        .flex()
        .justify_center()
        .child(
            div()
                .debug_selector(|| "file-drop-label".into())
                .max_w_full()
                .min_w_0()
                .truncate()
                .rounded_full()
                .bg(theme.primary)
                .shadow(theme.card_shadow())
                .px(px(16.))
                .py(px(8.))
                .text_size(px(13. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.primary_foreground)
                .child(text.into()),
        )
}

/// Default outer corner radius of a pane card (`CornerStyle::Rounded`).
/// Use `theme.radius_panel` at runtime so Subtle and Sharp corner styles apply.
pub const CARD_RADIUS: f32 = 14.;
/// Border width of a pane card.
pub const CARD_BORDER_WIDTH: f32 = 1.;
/// Default inner corner radius for a child inside a 1px pane card border (`CornerStyle::Rounded`).
/// Prefer `theme.radius_panel_inner()` at runtime so Subtle and Sharp corner styles match.
pub const CARD_INNER_RADIUS: f32 = CARD_RADIUS - CARD_BORDER_WIDTH;

/// 1px hairline divider (`border-soft`).
pub fn divider(theme: &ThemeTokens) -> Div {
    div().h(px(1.)).w_full().flex_none().bg(theme.border_soft)
}

/// A small "busy" mark: the `loader` icon turning once every 0.9 seconds. Draw it only while
/// work is running; it asks the window for a new frame while it is on screen.
pub fn spinner(size_px: f32, color: Hsla) -> Svg {
    icon("loader", size_px, color).with_timed_transformation(TimedTransformation::rotation(
        Duration::from_millis(900),
        Transformation::default(),
    ))
}

/// Vertical 1px divider inside toolbars.
pub fn v_divider(height_px: f32, theme: &ThemeTokens) -> Div {
    div()
        .w(px(1.))
        .h(px(height_px))
        .flex_none()
        .bg(theme.border)
}

/// Small rounded pill count badge (`h-[18px] min-w-[22px] rounded-full bg-border-soft px-1.5`).
pub fn count_badge(n: i64, theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_none()
        .h(px(theme.fixed_height(18.)))
        .min_w(px(22.))
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme.border_soft)
        .px(px(6.))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.secondary_foreground)
                .whitespace_nowrap()
                .child(format_number(n)),
        )
}

/// The label of the file that opens with its paper.
pub fn main_file_label(theme: &ThemeTokens) -> Div {
    div()
        .debug_selector(|| "main-file-label".into())
        .flex_none()
        .rounded(px(theme.radius_sm))
        // Translucent, so that it is visible on a selected row too.
        .bg(with_alpha(theme.primary_deep, 0.12))
        .px(px(5.))
        .py(px(1.))
        .text_size(px(10. * theme.scale))
        .text_color(theme.primary_deep)
        .whitespace_nowrap()
        .child(crate::tr(zn_i18n::MsgId::FileLabelMain))
}

/// Format an integer with locale grouping (`1234` -> `"1,234"` in English).
pub fn format_number(n: i64) -> String {
    zn_i18n::format_int(n)
}

/// Crisp 2px focus ring used by `:focus-visible` across shared interactive primitives.
pub fn focus_ring_shadows(theme: &ThemeTokens) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: theme.ring,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(2.),
        inset: false,
    }]
}

/// Returns `true` when `ks` is the platform keyboard context-menu shortcut (`Menu` / `ContextMenu`
/// key without Ctrl/Cmd/Alt, or `Shift+F10`).
pub fn is_context_menu_key(ks: &Keystroke) -> bool {
    let m = &ks.modifiers;
    if m.control || m.platform || m.alt {
        return false;
    }
    matches!(ks.key.as_str(), "menu" | "contextmenu")
        || (m.shift && ks.key.eq_ignore_ascii_case("f10"))
}

/// Returns `Some(true)` for `Shift+Tab` (focus previous), `Some(false)` for `Tab` (focus next),
/// and `None` for any other key or modified Tab (`Ctrl+Tab` switches tabs).
pub fn is_tab_key(ks: &Keystroke) -> Option<bool> {
    let m = &ks.modifiers;
    if m.control || m.platform || m.alt || m.function {
        return None;
    }
    if ks.key.eq_ignore_ascii_case("tab") {
        Some(m.shift)
    } else {
        None
    }
}

/// Plain-language fallback accessible label for an icon-only button when the caller has not
/// supplied a more specific `.aria_label(...)`.
pub fn default_icon_label(icon_name: &str) -> SharedString {
    let known = match icon_name {
        "panel-left" => Some(MsgId::A11yToggleSidebar),
        "panel-right" => Some(MsgId::A11yToggleItemPane),
        "x" => Some(MsgId::CommonClose),
        "plus" => Some(MsgId::CommonAdd),
        "minus" => Some(MsgId::CommonRemove),
        "search" => Some(MsgId::CommonSearch),
        "settings" => Some(MsgId::A11ySettings),
        "wrench" => Some(MsgId::A11yTools),
        "chevron-down" => Some(MsgId::CommonExpand),
        "chevron-up" => Some(MsgId::CommonCollapse),
        "chevron-left" => Some(MsgId::CommonPrevious),
        "chevron-right" => Some(MsgId::CommonNext),
        "refresh-cw" => Some(MsgId::CommonRefresh),
        "trash-2" => Some(MsgId::CommonDelete),
        "copy" => Some(MsgId::CommonCopy),
        "ellipsis" | "more-horizontal" | "more-vertical" => Some(MsgId::CommonMoreOptions),
        "sun" | "moon" => Some(MsgId::A11ySwitchTheme),
        "list" => Some(MsgId::A11yListView),
        "table" => Some(MsgId::A11yTableView),
        "bell" => Some(MsgId::A11yNotifications),
        "sliders-horizontal" => Some(MsgId::A11yCustomize),
        "layout-grid" => Some(MsgId::A11yEditLayout),
        "pin" => Some(MsgId::A11yPinTab),
        "columns-2" => Some(MsgId::A11ySplitView),
        "undo-2" => Some(MsgId::A11yUndo),
        "redo-2" => Some(MsgId::A11yRedo),
        "star" => Some(MsgId::A11yFavorite),
        "globe" => Some(MsgId::A11yOpenWebpage),
        "book-open" => Some(MsgId::A11yOpenDocument),
        "quote" => Some(MsgId::A11yCite),
        "paperclip" => Some(MsgId::A11yAttachments),
        "sticky-note" => Some(MsgId::A11yNotes),
        "tag" => Some(MsgId::A11yTags),
        "folder-plus" => Some(MsgId::A11yNewCollection),
        "keyboard" => Some(MsgId::A11yKeyboardShortcuts),
        _ => None,
    };
    if let Some(id) = known {
        return tr(id);
    }
    let spaced = icon_name.replace(['-', '_'], " ");
    let mut chars = spaced.chars();
    let Some(first) = chars.next() else {
        return tr(MsgId::CommonButton);
    };
    let mut out = String::with_capacity(spaced.len());
    for ch in first.to_uppercase() {
        out.push(ch);
    }
    out.push_str(chars.as_str());
    SharedString::from(out)
}

/// Square ghost/toggle icon button (TopBar `PanelButton`, Reader toolbar `IconButton`, ItemPane `IconBtn`).
pub fn icon_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    box_px: f32,
    icon_px: f32,
    active: bool,
    accent: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let fg = if accent {
        theme.primary
    } else if active {
        theme.foreground
    } else {
        theme.muted_foreground
    };
    let hover_bg = with_alpha(theme.foreground, 0.05);
    let ring = focus_ring_shadows(theme);
    let el = div()
        .id(id)
        .tab_index(0)
        .role(Role::Button)
        .aria_label(default_icon_label(icon_name))
        .flex()
        .flex_none()
        .size(px(box_px))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_md))
        .cursor_pointer()
        .child(icon(theme.dir.directional_icon(icon_name), icon_px, fg));
    let el = if active {
        pressable(el.bg(theme.border), theme, theme.border, false)
    } else {
        pressable(el, theme, hover_bg, false)
    };
    el.focus_visible(move |s| s.shadow(ring))
}

/// Toggle switch matching `ui/Switch` in Settings.
pub fn toggle_switch(
    id: impl Into<ElementId>,
    checked: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let track_bg = if checked { theme.primary } else { theme.switch_off };
    let thumb_bg = theme.background;
    let ring = focus_ring_shadows(theme);
    div()
        .id(id)
        .tab_index(0)
        .role(Role::Switch)
        .aria_toggled(if checked { Toggled::True } else { Toggled::False })
        .flex()
        .flex_none()
        .items_center()
        .w(px(36.))
        .h(px(20.))
        .rounded_full()
        .p(px(2.))
        .bg(track_bg)
        .cursor_pointer()
        .focus_visible(move |s| s.shadow(ring))
        .when(checked, |d| d.justify_end_dir(theme.dir))
        .when(!checked, |d| d.justify_start_dir(theme.dir))
        .child(
            div()
                .size(px(16.))
                .rounded_full()
                .bg(thumb_bg)
                .shadow(theme.sm_shadow()),
        )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonVariant {
    Primary,
    Outline,
    Ghost,
    Danger,
}

/// Quiet Paper button (`sm` or `md`).
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon_name: Option<&str>,
    variant: ButtonVariant,
    height_px: f32,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let (bg, fg, border, hover_bg): (Hsla, Hsla, Option<Hsla>, Hsla) = match variant {
        ButtonVariant::Primary => (
            theme.primary,
            theme.primary_foreground,
            None,
            with_alpha(theme.primary, 0.90),
        ),
        ButtonVariant::Outline => (
            theme.background,
            theme.foreground,
            Some(theme.input),
            theme.muted,
        ),
        ButtonVariant::Ghost => (
            Hsla::transparent_black(),
            theme.foreground,
            None,
            with_alpha(theme.foreground, 0.06),
        ),
        ButtonVariant::Danger => (
            theme.destructive,
            theme.destructive_foreground,
            None,
            with_alpha(theme.destructive, 0.90),
        ),
    };
    let ring = focus_ring_shadows(theme);

    let mut d = div()
        .id(id)
        .tab_index(0)
        .role(Role::Button)
        .aria_label(label.clone())
        .flex()
        .flex_row_dir(theme.dir)
        .flex_none()
        .h(px(theme.fixed_height(height_px)))
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(theme.radius_md))
        .px(px(12.))
        .bg(bg)
        .cursor_pointer();
    d = pressable(d, theme, hover_bg, variant != ButtonVariant::Ghost);
    d = d.focus_visible(move |s| s.shadow(ring));

    if let Some(bc) = border {
        d = d.border_1().border_color(bc);
    }
    if variant == ButtonVariant::Primary {
        d = d.shadow(theme.primary_shadow());
    }
    if let Some(ic) = icon_name {
        d = d.child(icon(theme.dir.directional_icon(ic), 14., fg));
    }
    d.child(
        div()
            .text_size(px(12.5 * theme.scale))
            .font_weight(if variant == ButtonVariant::Primary {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .text_color(fg)
            .whitespace_nowrap()
            .child(label),
    )
}

/// Compact Quiet Paper selection checkbox (supports unchecked, checked, and indeterminate).
pub fn list_checkbox(
    id: impl Into<ElementId>,
    checked: bool,
    indeterminate: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let active = checked || indeterminate;
    let border_col = if active {
        theme.primary
    } else {
        with_alpha(theme.muted_foreground, 0.55)
    };
    let hover_border = theme.primary;
    let hover_bg = if active {
        with_alpha(theme.primary, 0.88)
    } else {
        with_alpha(theme.primary, 0.10)
    };
    let ring = focus_ring_shadows(theme);
    let toggled = if indeterminate {
        Toggled::Mixed
    } else if checked {
        Toggled::True
    } else {
        Toggled::False
    };
    let mut box_el = div()
        .id(id)
        .tab_index(0)
        .role(Role::CheckBox)
        .aria_label(tr(MsgId::A11ySelectItem))
        .aria_toggled(toggled)
        .flex()
        .flex_none()
        .size(px(16.))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_color(border_col)
        .bg(if active {
            theme.primary
        } else {
            Hsla::transparent_black()
        })
        .cursor_pointer()
        .hover(move |s| s.border_color(hover_border).bg(hover_bg))
        .focus_visible(move |s| s.shadow(ring));
    if checked {
        box_el = box_el.child(icon("check", 11., theme.primary_foreground));
    } else if indeterminate {
        box_el = box_el.child(icon("minus", 11., theme.primary_foreground));
    }
    box_el
}

/// Thin right-edge scrollbar thumb indicator for scrollable popovers and nested lists.
/// Renders nothing when the list fits without vertical scrolling.
pub fn scroll_thumb_overlay(handle: &ScrollHandle, theme: &ThemeTokens) -> Option<Div> {
    let max_y = f32::from(handle.max_offset().y);
    if max_y <= 1.0 {
        return None;
    }
    let viewport_h = f32::from(handle.bounds().size.height);
    if viewport_h <= 8.0 {
        return None;
    }
    let track_pad = 3.0_f32;
    let track_h = (viewport_h - track_pad * 2.0).max(8.0);
    let content_h = viewport_h + max_y;
    let thumb_h = ((viewport_h / content_h) * track_h).clamp(22.0, track_h);
    let scroll_y = (-f32::from(handle.offset().y)).clamp(0.0, max_y);
    let frac = (scroll_y / max_y).clamp(0.0, 1.0);
    let thumb_top = track_pad + frac * (track_h - thumb_h);

    Some(
        div()
            .absolute()
            .top(px(thumb_top))
            .inset_e(theme.dir, px(2.))
            .w(px(4.))
            .h(px(thumb_h))
            .rounded_full()
            .bg(with_alpha(theme.muted_foreground, 0.42)),
    )
}

/// Extension helper to keep `.when(...)` ergonomic in all UI crates without extra imports.
pub trait WhenExt: Sized {
    fn when(self, condition: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if condition { f(self) } else { self }
    }
}

impl<T> WhenExt for T {}

#[cfg(test)]
mod tests {
    use gpui::{Element as _, Keystroke, Role, StatefulInteractiveElement as _, Toggled};

    use super::{
        ButtonVariant, button, default_icon_label, icon_button, is_context_menu_key, is_tab_key,
        list_checkbox, toggle_switch,
    };
    use crate::tokens::ThemeTokens;

    #[test]
    fn shared_primitives_expose_accesskit_roles_and_labels() {
        let theme = ThemeTokens::default();

        let btn = button(
            "test-delete",
            "Delete",
            Some("trash-2"),
            ButtonVariant::Danger,
            30.,
            &theme,
        );
        assert_eq!(btn.a11y_role(), Some(Role::Button));
        let mut node = gpui::accesskit::Node::new(Role::Button);
        btn.write_a11y_info(&mut node);
        assert_eq!(node.label(), Some("Delete"));

        let ic = icon_button("test-close", "x", 28., 14., false, false, &theme);
        assert_eq!(ic.a11y_role(), Some(Role::Button));
        let mut ic_node = gpui::accesskit::Node::new(Role::Button);
        ic.write_a11y_info(&mut ic_node);
        assert_eq!(ic_node.label(), Some("Close"));
        assert_eq!(default_icon_label("panel-left"), "Toggle sidebar");

        let sw_on = toggle_switch("test-sw-on", true, &theme).aria_label("Auto sync");
        assert_eq!(sw_on.a11y_role(), Some(Role::Switch));
        let mut sw_node = gpui::accesskit::Node::new(Role::Switch);
        sw_on.write_a11y_info(&mut sw_node);
        assert_eq!(sw_node.label(), Some("Auto sync"));
        assert_eq!(sw_node.toggled(), Some(Toggled::True));

        let cb_mixed = list_checkbox("test-cb", false, true, &theme);
        assert_eq!(cb_mixed.a11y_role(), Some(Role::CheckBox));
        let mut cb_node = gpui::accesskit::Node::new(Role::CheckBox);
        cb_mixed.write_a11y_info(&mut cb_node);
        assert_eq!(cb_node.toggled(), Some(Toggled::Mixed));
    }

    #[test]
    fn context_menu_and_tab_key_helpers_match_expected_keystrokes() {
        assert!(is_context_menu_key(&Keystroke::parse("shift-f10").unwrap()));
        assert!(is_context_menu_key(&Keystroke::parse("menu").unwrap()));
        assert!(!is_context_menu_key(&Keystroke::parse("f10").unwrap()));
        assert!(!is_context_menu_key(
            &Keystroke::parse("ctrl-shift-f10").unwrap()
        ));

        assert_eq!(is_tab_key(&Keystroke::parse("tab").unwrap()), Some(false));
        assert_eq!(
            is_tab_key(&Keystroke::parse("shift-tab").unwrap()),
            Some(true)
        );
        assert_eq!(is_tab_key(&Keystroke::parse("ctrl-tab").unwrap()), None);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn focusable_primitives_advance_with_tab_and_activate_with_enter_and_space(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::cell::RefCell;
        use std::rc::Rc;

        use gpui::{
            Context, IntoElement, KeyDownEvent, KeyUpEvent, ParentElement as _, Render,
            Styled as _, Window, div, point, px, size,
        };

        struct PrimitivesHarness {
            clicks: Rc<RefCell<Vec<&'static str>>>,
            theme: ThemeTokens,
        }

        impl Render for PrimitivesHarness {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let c1 = self.clicks.clone();
                let c2 = self.clicks.clone();
                let c3 = self.clicks.clone();
                let c4 = self.clicks.clone();
                div()
                    .size_full()
                    .flex()
                    .gap(px(8.))
                    .child(
                        button(
                            "prim-btn",
                            "Confirm",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            &self.theme,
                        )
                        .on_click(move |_, _, _| c1.borrow_mut().push("button")),
                    )
                    .child(
                        icon_button("prim-icon", "settings", 28., 14., false, false, &self.theme)
                            .on_click(move |_, _, _| c2.borrow_mut().push("icon")),
                    )
                    .child(
                        toggle_switch("prim-switch", false, &self.theme)
                            .on_click(move |_, _, _| c3.borrow_mut().push("switch")),
                    )
                    .child(
                        list_checkbox("prim-check", false, false, &self.theme)
                            .on_click(move |_, _, _| c4.borrow_mut().push("checkbox")),
                    )
            }
        }

        let clicks = Rc::new(RefCell::new(Vec::new()));
        let clicks_view = clicks.clone();
        let (view, vcx) = cx.add_window_view(move |_, _| PrimitivesHarness {
            clicks: clicks_view,
            theme: ThemeTokens::default(),
        });

        let draw = |vcx: &mut gpui::VisualTestContext| {
            let v = view.clone();
            vcx.draw(point(px(0.), px(0.)), size(px(400.), px(120.)), move |_, _| {
                v.into_element()
            });
        };
        let press = |vcx: &mut gpui::VisualTestContext, key: &'static str| {
            let ks = Keystroke::parse(key).unwrap();
            vcx.simulate_event(KeyDownEvent {
                keystroke: ks.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            vcx.simulate_event(KeyUpEvent { keystroke: ks });
            vcx.run_until_parked();
        };

        draw(vcx);
        for key in ["enter", "space", "space", "enter"] {
            vcx.update(|window, cx| window.focus_next(cx));
            vcx.run_until_parked();
            draw(vcx);
            press(vcx, key);
        }

        assert_eq!(
            *clicks.borrow(),
            vec!["button", "icon", "switch", "checkbox"]
        );
    }
}
