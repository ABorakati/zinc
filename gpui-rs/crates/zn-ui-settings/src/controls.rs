use gpui::{
    Anchor, AnyElement, App, ClickEvent, Div, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    Role, SharedString, Stateful, StatefulInteractiveElement, Styled, Toggled, Window, anchored, deferred,
    div, px,
};
use zn_ui_theme::{
    DirExt, LogicalStyled, ThemeTokens, WhenExt, divider, focus_ring_shadows, icon, with_alpha,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeTone {
    Success,
    Primary,
    Muted,
    Warning,
    Error,
}

/// Uppercase group heading inside a settings card, followed by a hairline divider.
pub fn group_heading(title: &str, theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .child(
            div().pt(px(12.)).pb(px(4.)).child(
                div()
                    .text_size(px(11. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .text_start(theme.dir)
                    .child(title.to_uppercase()),
            ),
        )
        .child(divider(theme))
}

/// Inline setting row: label + description on the left, control right-aligned.
pub fn setting_row(
    label: &str,
    description: Option<&str>,
    last: bool,
    control: AnyElement,
    theme: &ThemeTokens,
) -> Div {
    let mut left = div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .flex_1()
        .min_w_0()
        .child(
            div()
                .text_size(px(13.5 * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .text_start(theme.dir)
                .child(label.to_owned()),
        );
    if let Some(desc) = description {
        left = left.child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .text_start(theme.dir)
                .child(desc.to_owned()),
        );
    }

    let mut row = div()
        .flex()
        .flex_col()
        .w_full()
        .child(
            div()
                .flex()
                .flex_row_dir(theme.dir)
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x(px(16.))
                .gap_y(px(8.))
                .py(px(12.))
                .w_full()
                .child(left.min_w(px(140.)))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_end_dir(theme.dir)
                        .max_w_full()
                        .child(control),
                ),
        );
    if !last {
        row = row.child(divider(theme));
    }
    row
}

/// Block setting row: label + description on top, full-width control underneath.
pub fn setting_row_block(
    label: &str,
    description: Option<&str>,
    last: bool,
    control: AnyElement,
    theme: &ThemeTokens,
) -> Div {
    let mut header = div().flex().flex_col().gap(px(2.)).w_full().child(
        div()
            .text_size(px(13.5 * theme.scale))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.foreground)
            .text_start(theme.dir)
            .child(label.to_owned()),
    );
    if let Some(desc) = description {
        header = header.child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .text_start(theme.dir)
                .child(desc.to_owned()),
        );
    }

    let mut row = div()
        .flex()
        .flex_col()
        .w_full()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .py(px(12.))
                .w_full()
                .child(header)
                .child(div().flex().flex_col().w_full().min_w_0().child(control)),
        );
    if !last {
        row = row.child(divider(theme));
    }
    row
}

/// Styled keycap (`h-6 rounded-md border border-border bg-muted px-2 text-[11px] font-medium`).
pub fn kbd_cap(keys: &str, theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_none()
        .h(px(theme.fixed_height(22.)))
        .min_w(px(22.))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_b_2()
        .border_color(theme.border)
        .bg(theme.muted)
        .px(px(6.))
        .child(
            div()
                .font_family(theme.font_mono.clone())
                .text_size(px(10.5 * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(keys.to_owned()),
        )
}

/// Renders a full shortcut chord (e.g. `"Ctrl+Shift+K"` or `"Ctrl++ / Ctrl+-"`) as crisp `<kbd>`
/// keycap pills separated by subtle `+` / `/` delimiters.
pub fn kbd_chord(chord: &str, theme: &ThemeTokens) -> Div {
    let mut row = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(4.));

    let alternatives: Vec<&str> = chord.split(" / ").collect();
    for (alt_idx, alt) in alternatives.iter().enumerate() {
        if alt_idx > 0 {
            row = row.child(
                div()
                    .px(px(2.))
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child("/"),
            );
        }
        let parts = split_shortcut_keys(alt.trim());
        for (p_idx, part) in parts.iter().enumerate() {
            if p_idx > 0 {
                row = row.child(
                    div()
                        .text_size(px(10. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("+"),
                );
            }
            row = row.child(kbd_cap(part, theme));
        }
    }
    row
}

fn split_shortcut_keys(raw: &str) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    if raw == "+" || raw == "-" || raw == "?" {
        return vec![raw.to_owned()];
    }
    if let Some(prefix) = raw.strip_suffix("++") {
        let mut out: Vec<String> = prefix
            .split('+')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        out.push("+".to_owned());
        return out;
    }
    if let Some(prefix) = raw.strip_suffix("+-") {
        let mut out: Vec<String> = prefix
            .split('+')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        out.push("-".to_owned());
        return out;
    }
    raw.split('+')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A pill that shows the current choice and opens a menu to change it.
#[allow(clippy::too_many_arguments)]
pub fn menu_chip(
    id: &'static str,
    symbol: &'static str,
    name: SharedString,
    value: SharedString,
    changed: bool,
    theme: &ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover_bg = with_alpha(theme.accent, 0.7);
    let ring = focus_ring_shadows(theme);
    let fg = if changed { theme.primary_deep } else { theme.foreground };
    div()
        .id(id)
        .debug_selector(move || id.into())
        .tab_index(0)
        .role(Role::Button)
        .aria_label(format!("{name}: {value}"))
        .flex()
        .flex_row_dir(theme.dir)
        .flex_none()
        .h(px(theme.fixed_height(24.)))
        .items_center()
        .gap(px(5.))
        .rounded_full()
        .border_1()
        .px(px(9.))
        .cursor_pointer()
        .focus_visible(move |s| s.shadow(ring))
        .when(changed, |d| d.bg(theme.primary_tint).border_color(theme.primary_line))
        .when(!changed, |d| {
            d.bg(theme.background)
                .border_color(theme.border)
                .hover(move |s| s.bg(hover_bg))
        })
        .on_click(on_click)
        .child(icon(symbol, 12., theme.muted_foreground))
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .text_color(fg)
                .whitespace_nowrap()
                .child(value),
        )
        .child(icon("chevron-down", 11., theme.muted_foreground))
}

/// Interactive category/filter pill chip (`All | Author-Date | Numeric | Note`).
pub fn filter_chip(
    id: impl Into<SharedString>,
    label: &str,
    count: Option<usize>,
    active: bool,
    theme: &ThemeTokens,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover_bg = with_alpha(theme.accent, 0.7);
    let ring = focus_ring_shadows(theme);
    let mut chip = div()
        .id(id.into())
        .tab_index(0)
        .role(Role::Button)
        .aria_label(label.to_owned())
        .aria_toggled(if active { Toggled::True } else { Toggled::False })
        .flex()
        .flex_row()
        .flex_none()
        .h(px(theme.fixed_height(24.)))
        .items_center()
        .gap(px(5.))
        .rounded_full()
        .border_1()
        .px(px(10.))
        .cursor_pointer()
        .focus_visible(move |s| s.shadow(ring))
        .when(active, |d| {
            d.bg(theme.primary_tint)
                .border_color(theme.primary_line)
        })
        .when(!active, |d| {
            d.bg(theme.background)
                .border_color(theme.border)
                .hover(move |s| s.bg(hover_bg))
        })
        .on_click(move |_ev, window, cx| on_click(window, cx))
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active {
                    theme.primary_deep
                } else {
                    theme.muted_foreground
                })
                .whitespace_nowrap()
                .child(label.to_owned()),
        );

    if let Some(n) = count {
        chip = chip.child(
            div()
                .text_size(px(10. * theme.scale))
                .text_color(if active {
                    theme.primary
                } else {
                    theme.muted_foreground
                })
                .whitespace_nowrap()
                .child(n.to_string()),
        );
    }

    chip
}

/// Small pill status badge used across Sync, Integrations, Updates, and Experimental.
pub fn status_badge(label: impl Into<SharedString>, tone: BadgeTone, theme: &ThemeTokens) -> Div {
    let (bg, fg, border): (Hsla, Hsla, Option<Hsla>) = match tone {
        BadgeTone::Success => (theme.success, theme.success_foreground, None),
        BadgeTone::Primary => (with_alpha(theme.primary, 0.14), theme.primary_deep, None),
        BadgeTone::Muted => (theme.muted, theme.muted_foreground, Some(theme.border)),
        BadgeTone::Warning => (theme.warning, theme.warning_foreground, None),
        BadgeTone::Error => (theme.error, theme.error_foreground, None),
    };

    let mut el = div()
        .flex()
        .flex_none()
        .max_w_full()
        .min_w_0()
        .h(px(theme.fixed_height(22.)))
        .items_center()
        .overflow_hidden()
        .rounded_full()
        .bg(bg)
        .px(px(8.));
    if let Some(bc) = border {
        el = el.border_1().border_color(bc);
    }
    el.child(
        div()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(px(11. * theme.scale))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .child(label.into()),
    )
}

/// Segmented pill row of exclusive options (`rounded-lg bg-muted p-[3px]`, active `bg-background shadow-sm`).
pub fn segmented<T: Copy + PartialEq + 'static>(
    id_prefix: &'static str,
    current: T,
    options: &[(T, &str)],
    theme: &ThemeTokens,
    on_select: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let mut bar = div()
        .flex()
        .flex_row_dir(theme.dir)
        .flex_none()
        .items_center()
        .rounded(px(theme.radius_lg))
        .bg(theme.muted)
        .p(px(3.));

    let hover_bg = with_alpha(theme.foreground, 0.04);

    for (idx, &(value, label)) in options.iter().enumerate() {
        let active = value == current;
        let cb = on_select.clone();
        let ring = focus_ring_shadows(theme);
        let label_owned = SharedString::from(label.to_owned());
        let tab = div()
            .id(SharedString::from(format!("{id_prefix}-{idx}")))
            .debug_selector(move || format!("{id_prefix}-{idx}"))
            .tab_index(0)
            .role(Role::RadioButton)
            .aria_label(label_owned.clone())
            .aria_toggled(if active { Toggled::True } else { Toggled::False })
            .flex()
            .h(px(theme.fixed_height(30.)))
            .items_center()
            .justify_center()
            .rounded(px(theme.radius_md))
            .px(px(10.))
            .cursor_pointer()
            .focus_visible(move |s| s.shadow(ring))
            .when(active, |d| d.bg(theme.background).shadow(theme.sm_shadow()))
            .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
            .on_click(move |_ev, window, cx| cb(value, window, cx))
            .child(
                div()
                    .text_size(px(12.5 * theme.scale))
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if active {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    })
                    .whitespace_nowrap()
                    .child(label_owned),
            );
        bar = bar.child(tab);
    }

    bar
}

/// Self-contained Select dropdown (`h-7 rounded-md border border-input px-2`). When open, its
/// menu floats over the page below the trigger, so opening it never changes the row's height.
pub fn choice_dropdown<T: Copy + PartialEq + 'static>(
    dropdown_id: &'static str,
    width_px: f32,
    current: T,
    options: &[(T, &str, Option<&str>)],
    is_open: bool,
    theme: &ThemeTokens,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
    on_select: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let current_label = options
        .iter()
        .find(|(v, _, _)| *v == current)
        .map(|(_, l, _)| (*l).to_owned())
        .unwrap_or_default();
    dropdown(
        dropdown_id,
        width_px,
        current_label.into(),
        |v| v == current,
        &owned(options),
        is_open,
        theme,
        on_toggle,
        on_select,
    )
}

/// String-keyed Select dropdown for string-backed preferences (Reader options, CSL styles).
pub fn choice_dropdown_str(
    dropdown_id: &'static str,
    width_px: f32,
    current: &str,
    options: &[(&'static str, &str, Option<&str>)],
    is_open: bool,
    theme: &ThemeTokens,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
    on_select: impl Fn(&'static str, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let current_label = options
        .iter()
        .find(|(v, _, _)| *v == current)
        .map(|(_, l, _)| *l)
        .unwrap_or(current);
    dropdown(
        dropdown_id,
        width_px,
        current_label.to_owned().into(),
        |v| v == current,
        &owned(options),
        is_open,
        theme,
        on_toggle,
        on_select,
    )
}

/// Select dropdown for lists made while the app runs (voices, languages): an entry is picked
/// by its place in `options`, and `active` is the place of the current one.
#[allow(clippy::too_many_arguments)]
pub fn choice_dropdown_list(
    dropdown_id: &'static str,
    width_px: f32,
    current_label: SharedString,
    options: &[(usize, SharedString, Option<SharedString>)],
    active: Option<usize>,
    is_open: bool,
    theme: &ThemeTokens,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
    on_select: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    dropdown(
        dropdown_id,
        width_px,
        current_label,
        |v| Some(v) == active,
        options,
        is_open,
        theme,
        on_toggle,
        on_select,
    )
}

fn owned<T: Copy>(
    options: &[(T, &str, Option<&str>)],
) -> Vec<(T, SharedString, Option<SharedString>)> {
    options
        .iter()
        .map(|&(v, label, hint)| (v, label.to_owned().into(), hint.map(|h| h.to_owned().into())))
        .collect()
}

/// Gap between a dropdown's trigger and its menu.
const DROPDOWN_MENU_GAP: f32 = 4.;
/// The menu is never narrower than this (or than the trigger).
const DROPDOWN_MENU_MIN_W: f32 = 220.;

#[allow(clippy::too_many_arguments)]
fn dropdown<T: Copy + 'static>(
    dropdown_id: &'static str,
    width_px: f32,
    current_label: SharedString,
    is_active: impl Fn(T) -> bool,
    options: &[(T, SharedString, Option<SharedString>)],
    is_open: bool,
    theme: &ThemeTokens,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
    on_select: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let trigger = dropdown_trigger(dropdown_id, current_label.clone(), is_open, theme)
        .h(px(theme.fixed_height(28.)))
        .w(px(width_px))
        .on_click(move |_ev, window, cx| on_toggle(window, cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(13. * theme.scale))
                .text_color(theme.foreground)
                .text_start(theme.dir)
                .child(current_label),
        )
        .child(icon("chevrons-up-down", 14., theme.muted_foreground));

    let mut wrapper = div()
        .relative()
        .flex()
        .flex_col()
        .items_end_dir(theme.dir)
        .child(trigger);
    if !is_open {
        return wrapper;
    }

    // At least as wide as the trigger, and as wide as its widest entry: a label never runs
    // into its hint.
    let mut menu = dropdown_menu(dropdown_id, theme).min_w(px(width_px.max(DROPDOWN_MENU_MIN_W)));
    for (idx, (value, label, hint)) in options.iter().cloned().enumerate() {
        let cb = on_select.clone();
        let id = SharedString::from(format!("{dropdown_id}-opt-{idx}"));
        menu = menu.child(
            dropdown_option(id, label, hint, is_active(value), theme).on_click(move |_ev, window, cx| cb(value, window, cx)),
        );
    }

    // A zero-size point at the trigger's logical end corner; the menu hangs from it, drawn after
    // the rest of the page so later rows don't paint over it, and kept inside the window.
    let anchor = if theme.dir.is_rtl() {
        Anchor::TopLeft
    } else {
        Anchor::TopRight
    };
    wrapper = wrapper.child(
        div()
            .absolute()
            .top(px(28. + DROPDOWN_MENU_GAP))
            .inset_e(theme.dir, px(0.))
            .child(deferred(
                anchored()
                    .anchor(anchor)
                    .snap_to_window_with_margin(px(8.))
                    .child(menu),
            )),
    );
    wrapper
}

/// The field of a dropdown, without its text and its arrows.
pub(crate) fn dropdown_trigger(
    id: impl Into<SharedString>,
    label: SharedString,
    is_open: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let (id, hover_bg, ring) = (id.into(), theme.accent, focus_ring_shadows(theme));
    let selector = id.to_string();
    div()
        .id(id)
        .debug_selector(move || selector)
        .tab_index(0)
        .role(Role::ComboBox)
        .aria_label(label)
        .aria_expanded(is_open)
        .flex()
        .flex_row_dir(theme.dir)
        .items_center()
        .justify_between()
        .gap(px(8.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(if is_open { theme.ring } else { theme.input })
        .bg(theme.background)
        .px(px(8.))
        .cursor_pointer()
        .hover(move |s| s.bg(with_alpha(hover_bg, 0.55)))
        .focus_visible(move |s| s.shadow(ring))
}

/// The box of a dropdown's menu, for [`dropdown_option`]s.
pub(crate) fn dropdown_menu(dropdown_id: &str, theme: &ThemeTokens) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!("{dropdown_id}-menu")))
        .role(Role::ListBox)
        .occlude()
        .max_h(px(280.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(1.))
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
        .p(px(4.))
        .shadow(theme.raised_shadow())
}

/// An entry of a menu: a check mark for the current one, its label, and a hint at the end.
pub(crate) fn dropdown_option(
    id: SharedString,
    label: SharedString,
    hint: Option<SharedString>,
    active: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    dropdown_option_with(id, label, hint, None, active, theme)
}

/// [`dropdown_option`] with a symbol while it is not the current one.
pub(crate) fn dropdown_option_with(
    id: SharedString,
    label: SharedString,
    hint: Option<SharedString>,
    symbol: Option<&str>,
    active: bool,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover_bg = theme.accent;
    let ring = focus_ring_shadows(theme);
    let selector = id.to_string();
    let text = div()
        .min_w_0()
        .truncate()
        .text_size(px(12.5 * theme.scale))
        .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
        .text_color(theme.popover_foreground)
        .whitespace_nowrap()
        .child(label.clone());
    div()
        .id(id)
        .debug_selector(move || selector)
        .tab_index(0)
        .role(Role::ListBoxOption)
        .aria_label(match &hint {
            Some(hint) => format!("{label}, {hint}").into(),
            None => label,
        })
        .aria_selected(active)
        .flex()
        .flex_none()
        .flex_row_dir(theme.dir)
        .items_center()
        .justify_between()
        .gap(px(16.))
        .rounded(px(theme.radius_md))
        .px(px(8.))
        .py(px(5.))
        .cursor_pointer()
        .when(active, |d| d.bg(theme.accent))
        .hover(move |s| s.bg(hover_bg))
        .focus_visible(move |s| s.shadow(ring))
        .child(
            div()
                .flex()
                .flex_row_dir(theme.dir)
                .min_w_0()
                .items_center()
                .gap(px(6.))
                .child(match symbol {
                    _ if active => icon("check", 13., theme.primary).into_any_element(),
                    Some(symbol) => icon(symbol, 13., theme.muted_foreground).into_any_element(),
                    None => div().size(px(13.)).flex_none().into_any_element(),
                })
                .child(text),
        )
        .children(hint.map(|hint| {
            div()
                .flex_none()
                .text_size(px(11. * theme.scale))
                .text_color(theme.muted_foreground)
                .whitespace_nowrap()
                .child(hint)
        }))
}

#[cfg(test)]
mod tests {
    use gpui::{Element as _, IntoElement, Role, Toggled};
    use zn_ui_theme::ThemeTokens;

    use super::filter_chip;

    #[test]
    fn filter_chip_exposes_button_role_label_and_toggled_state() {
        let theme = ThemeTokens::default();
        let chip = filter_chip("chip-all", "All", Some(12), true, &theme, |_, _| {}).into_element();
        assert_eq!(chip.a11y_role(), Some(Role::Button));
        let mut node = gpui::accesskit::Node::new(Role::Button);
        chip.write_a11y_info(&mut node);
        assert_eq!(node.label(), Some("All"));
        assert_eq!(node.toggled(), Some(Toggled::True));
    }
}
