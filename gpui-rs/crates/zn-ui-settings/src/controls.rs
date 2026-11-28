use gpui::{
    AnyElement, App, Div, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px, relative,
};
use zn_ui_theme::{ThemeTokens, WhenExt, divider, icon, with_alpha};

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
                .child(label.to_owned()),
        );
    if let Some(desc) = description {
        left = left.child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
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
                .flex_row()
                .items_center()
                .gap(px(24.))
                .py(px(12.))
                .w_full()
                .child(left)
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_end()
                        .max_w(relative(0.58))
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
            .child(label.to_owned()),
    );
    if let Some(desc) = description {
        header = header.child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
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
        .h(px(22.))
        .min_w(px(22.))
        .items_center()
        .justify_center()
        .rounded(px(5.))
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
    let mut chip = div()
        .id(id.into())
        .flex()
        .flex_row()
        .flex_none()
        .h(px(24.))
        .items_center()
        .gap(px(5.))
        .rounded_full()
        .border_1()
        .px(px(10.))
        .cursor_pointer()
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
                    with_alpha(theme.muted_foreground, 0.8)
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
        BadgeTone::Primary => (with_alpha(theme.primary, 0.14), theme.primary, None),
        BadgeTone::Muted => (theme.muted, theme.muted_foreground, Some(theme.border)),
        BadgeTone::Warning => (theme.warning, theme.warning_foreground, None),
        BadgeTone::Error => (theme.error, theme.error_foreground, None),
    };

    let mut el = div()
        .flex()
        .flex_none()
        .h(px(22.))
        .items_center()
        .rounded_full()
        .bg(bg)
        .px(px(8.));
    if let Some(bc) = border {
        el = el.border_1().border_color(bc);
    }
    el.child(
        div()
            .text_size(px(11. * theme.scale))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .whitespace_nowrap()
            .child(label.into()),
    )
}

/// Segmented pill row of exclusive options (`rounded-lg bg-muted p-[3px]`, active `bg-background shadow-sm`).
pub fn segmented<T: Copy + PartialEq + 'static>(
    id_prefix: &'static str,
    current: T,
    options: &[(T, &'static str)],
    theme: &ThemeTokens,
    on_select: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let mut bar = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .rounded(px(8.))
        .bg(theme.muted)
        .p(px(3.));

    let hover_bg = with_alpha(theme.foreground, 0.04);

    for (idx, &(value, label)) in options.iter().enumerate() {
        let active = value == current;
        let cb = on_select.clone();
        let tab = div()
            .id(SharedString::from(format!("{id_prefix}-{idx}")))
            .flex()
            .h(px(30.))
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .px(px(10.))
            .cursor_pointer()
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
                    .child(label),
            );
        bar = bar.child(tab);
    }

    bar
}

/// Self-contained Select dropdown (`h-7 rounded-md border border-input px-2`, expanding menu below when open).
pub fn choice_dropdown<T: Copy + PartialEq + 'static>(
    dropdown_id: &'static str,
    width_px: f32,
    current: T,
    options: &[(T, &'static str, Option<&'static str>)],
    is_open: bool,
    theme: &ThemeTokens,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
    on_select: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let current_label = options
        .iter()
        .find(|(v, _, _)| *v == current)
        .map(|(_, l, _)| *l)
        .unwrap_or("");

    let hover_bg = theme.accent;
    let trigger = div()
        .id(dropdown_id)
        .flex()
        .flex_row()
        .h(px(28.))
        .w(px(width_px))
        .items_center()
        .justify_between()
        .gap(px(8.))
        .rounded(px(6.))
        .border_1()
        .border_color(if is_open { theme.ring } else { theme.input })
        .bg(theme.background)
        .px(px(8.))
        .cursor_pointer()
        .hover(move |s| s.bg(with_alpha(hover_bg, 0.55)))
        .on_click(move |_ev, window, cx| on_toggle(window, cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(13. * theme.scale))
                .text_color(theme.foreground)
                .child(current_label),
        )
        .child(icon("chevrons-up-down", 14., theme.muted_foreground));

    let mut wrapper = div().flex().flex_col().items_end().child(trigger);

    if is_open {
        let mut menu = div()
            .mt(px(4.))
            .w(px(width_px.max(220.)))
            .flex()
            .flex_col()
            .gap(px(1.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .p(px(4.))
            .shadow(theme.raised_shadow());

        for (idx, &(value, label, hint)) in options.iter().enumerate() {
            let active = value == current;
            let cb = on_select.clone();
            let mut item = div()
                .id(SharedString::from(format!("{dropdown_id}-opt-{idx}")))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .rounded(px(6.))
                .px(px(8.))
                .py(px(5.))
                .cursor_pointer()
                .when(active, |d| d.bg(theme.accent))
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_ev, window, cx| cb(value, window, cx))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .min_w_0()
                        .child(if active {
                            icon("check", 13., theme.primary).into_any_element()
                        } else {
                            div().size(px(13.)).flex_none().into_any_element()
                        })
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .font_weight(if active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(theme.popover_foreground)
                                .whitespace_nowrap()
                                .child(label),
                        ),
                );
            if let Some(h) = hint {
                item = item.child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(h),
                );
            }
            menu = menu.child(item);
        }
        wrapper = wrapper.child(menu);
    }

    wrapper
}

/// String-keyed Select dropdown for string-backed preferences (Reader options, CSL styles).
pub fn choice_dropdown_str(
    dropdown_id: &'static str,
    width_px: f32,
    current: &str,
    options: &[(&'static str, &'static str, Option<&'static str>)],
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

    let hover_bg = theme.accent;
    let trigger = div()
        .id(dropdown_id)
        .flex()
        .flex_row()
        .h(px(28.))
        .w(px(width_px))
        .items_center()
        .justify_between()
        .gap(px(8.))
        .rounded(px(6.))
        .border_1()
        .border_color(if is_open { theme.ring } else { theme.input })
        .bg(theme.background)
        .px(px(8.))
        .cursor_pointer()
        .hover(move |s| s.bg(with_alpha(hover_bg, 0.55)))
        .on_click(move |_ev, window, cx| on_toggle(window, cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(13. * theme.scale))
                .text_color(theme.foreground)
                .child(current_label.to_owned()),
        )
        .child(icon("chevrons-up-down", 14., theme.muted_foreground));

    let mut wrapper = div().flex().flex_col().items_end().child(trigger);

    if is_open {
        let mut menu = div()
            .mt(px(4.))
            .w(px(width_px.max(220.)))
            .flex()
            .flex_col()
            .gap(px(1.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .p(px(4.))
            .shadow(theme.raised_shadow());

        for (idx, &(value, label, hint)) in options.iter().enumerate() {
            let active = value == current;
            let cb = on_select.clone();
            let mut item = div()
                .id(SharedString::from(format!("{dropdown_id}-opt-{idx}")))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .rounded(px(6.))
                .px(px(8.))
                .py(px(5.))
                .cursor_pointer()
                .when(active, |d| d.bg(theme.accent))
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_ev, window, cx| cb(value, window, cx))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .min_w_0()
                        .child(if active {
                            icon("check", 13., theme.primary).into_any_element()
                        } else {
                            div().size(px(13.)).flex_none().into_any_element()
                        })
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .font_weight(if active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(theme.popover_foreground)
                                .whitespace_nowrap()
                                .child(label),
                        ),
                );
            if let Some(h) = hint {
                item = item.child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(h),
                );
            }
            menu = menu.child(item);
        }
        wrapper = wrapper.child(menu);
    }

    wrapper
}
