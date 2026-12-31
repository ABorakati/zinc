//! Quiet Paper "What's New" modal dialog showing recent release highlights from `CHANGELOG.md`.

use std::sync::{Arc, OnceLock};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, FontWeight, Hsla, Image, ImageFormat, InteractiveElement, IntoElement,
    ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, StyledImage as _, div,
    img, px,
};
use zn_ui_state::{
    RELEASE_PICTURES, ReleaseNoteGroup, ReleaseNoteItem, ReleaseNotePicture, ReleaseNotesEntry,
    current_installed_release_version, normalize_release_version, recent_release_notes,
};
use zn_ui_theme::{
    ButtonVariant, ThemeTokens, button, divider, icon, icon_button, mix_hsla, with_alpha,
};

use super::{OverlayHostView, open_browser_url};

const ZINC_RELEASES_URL: &str = "https://github.com/ABorakati/zinc/releases";
const MAX_VERSION_PILLS: usize = 6;

pub(crate) fn default_whats_new_selected_idx() -> usize {
    let all_releases = recent_release_notes();
    let visible_releases = &all_releases[..all_releases.len().min(MAX_VERSION_PILLS)];
    let installed = current_installed_release_version();
    zn_ui_state::backend::whats_new::default_selected_release_index(
        visible_releases,
        installed.as_deref(),
    )
}

fn release_version_label(
    entry: &ReleaseNotesEntry,
    installed: Option<&str>,
    installed_matches_named_release: bool,
) -> String {
    if entry.version.eq_ignore_ascii_case("unreleased") {
        if !installed_matches_named_release && let Some(ver) = installed {
            return format!("v{ver}");
        }
        return zn_ui_theme::tr(zn_i18n::MsgId::ChromeWhatsNewUpcoming).to_string();
    }
    if entry.version.starts_with(['v', 'V']) {
        entry.version.clone()
    } else {
        format!("v{}", entry.version)
    }
}

fn group_badge_colors(heading: &str, theme: &ThemeTokens) -> (Hsla, Hsla, Hsla, Hsla) {
    if heading.eq_ignore_ascii_case("added") {
        let accent = theme.success_foreground;
        let fg = if theme.dark {
            mix_hsla(accent, 0.82, theme.foreground)
        } else {
            mix_hsla(accent, 0.85, theme.foreground)
        };
        (
            with_alpha(accent, 0.18),
            with_alpha(accent, 0.42),
            fg,
            accent,
        )
    } else if heading.eq_ignore_ascii_case("changed")
        || heading.eq_ignore_ascii_case("improved")
        || heading.eq_ignore_ascii_case("performance")
    {
        (
            theme.primary_soft,
            theme.primary_line,
            theme.primary_deep,
            theme.primary,
        )
    } else {
        (
            theme.muted,
            theme.border,
            theme.muted_foreground,
            theme.muted_foreground,
        )
    }
}

/// The picture, at most as wide as the text. Nothing when Zinc no longer has it built in.
fn render_note_picture(picture: &ReleaseNotePicture, theme: &ThemeTokens) -> Option<AnyElement> {
    // Made once: GPUI keeps the decoded picture by the hash of its bytes.
    static IMAGES: OnceLock<Vec<Arc<Image>>> = OnceLock::new();
    let at = RELEASE_PICTURES.iter().position(|p| p.name == picture.file)?;
    let images = IMAGES.get_or_init(|| {
        RELEASE_PICTURES
            .iter()
            .map(|p| Arc::new(Image::from_bytes(ImageFormat::Webp, p.webp.to_vec())))
            .collect()
    });
    let file = &RELEASE_PICTURES[at];
    let (width, height) = (f32::from(file.width), f32::from(file.height));
    let selector = format!("whats-new-picture-{}", file.name);
    Some(
        div()
            .id(file.name)
            .debug_selector(move || selector)
            .role(Role::Image)
            .aria_label(SharedString::from(picture.alt.clone()))
            .flex_none()
            .w_full()
            .max_w(px(width / 2.))
            .aspect_ratio(width / height)
            .mt(px(6.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .overflow_hidden()
            .child(
                img(Arc::clone(&images[at]))
                    .size_full()
                    .object_fit(gpui::ObjectFit::Contain)
                    .rounded(px(theme.radius_md)),
            )
            .into_any_element(),
    )
}

fn render_note_item(item: &ReleaseNoteItem, dot_color: Hsla, theme: &ThemeTokens) -> AnyElement {
    let mut text_col = div().flex().flex_col().gap(px(2.)).flex_1().min_w_0();

    if !item.title.is_empty() {
        text_col = text_col.child(
            div()
                .text_size(px(12.5 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(SharedString::from(item.title.clone())),
        );
    }

    if !item.body.is_empty() {
        text_col = text_col.child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(if item.title.is_empty() {
                    theme.foreground
                } else {
                    theme.muted_foreground
                })
                .child(SharedString::from(item.body.clone())),
        );
    }
    text_col = text_col.children(
        item.pictures
            .iter()
            .filter_map(|picture| render_note_picture(picture, theme)),
    );

    div()
        .flex()
        .flex_row()
        .flex_none()
        .items_start()
        .gap(px(9.))
        .w_full()
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card_surface_bg())
        .px(px(11.))
        .py(px(9.))
        .child(
            div()
                .flex_none()
                .w(px(6.))
                .h(px(6.))
                .mt(px(6.))
                .rounded_full()
                .bg(dot_color),
        )
        .child(text_col)
        .into_any_element()
}

fn render_note_group(group: &ReleaseNoteGroup, theme: &ThemeTokens) -> AnyElement {
    let (badge_bg, badge_border, badge_fg, dot_color) = group_badge_colors(&group.heading, theme);

    let mut items_col = div().flex().flex_col().gap(px(7.)).w_full();
    for item in &group.items {
        items_col = items_col.child(render_note_item(item, dot_color, theme));
    }

    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(8.))
        .w_full()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_none()
                        .px(px(8.))
                        .py(px(2.))
                        .rounded_full()
                        .border_1()
                        .border_color(badge_border)
                        .bg(badge_bg)
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(badge_fg)
                        .child(SharedString::from(group.heading.clone())),
                )
                .child(div().flex_1().h(px(1.)).bg(theme.border_soft)),
        )
        .child(items_col)
        .into_any_element()
}

impl OverlayHostView {
    pub(crate) fn render_whats_new_modal(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let all_releases = recent_release_notes();
        let visible_releases = &all_releases[..all_releases.len().min(MAX_VERSION_PILLS)];
        let selected_idx = self
            .whats_new_selected_idx
            .min(visible_releases.len().saturating_sub(1));
        let active_release = visible_releases.get(selected_idx);

        let installed = current_installed_release_version();
        let installed_matches_named = installed.as_deref().is_some_and(|cur| {
            visible_releases.iter().any(|entry| {
                !entry.version.eq_ignore_ascii_case("unreleased")
                    && normalize_release_version(&entry.version) == cur
            })
        });

        let active_badge = active_release.map(|entry| {
            release_version_label(entry, installed.as_deref(), installed_matches_named)
        });
        let active_date = active_release.and_then(|entry| entry.date.clone());

        // Header: icon + title + active version badge + release date + close button.
        let mut meta_row = div().flex().flex_row().items_center().gap(px(6.));
        if let Some(badge) = active_badge {
            meta_row = meta_row.child(
                div()
                    .flex_none()
                    .px(px(7.))
                    .py(px(1.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.primary_soft)
                    .text_size(px(11. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.primary_deep)
                    .child(SharedString::from(badge)),
            );
        }
        if let Some(date) = active_date {
            meta_row = meta_row.child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(date)),
            );
        }

        let header = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_start()
            .justify_between()
            .gap(px(12.))
            .w_full()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(32.))
                            .h(px(32.))
                            .rounded(px(theme.radius_md))
                            .border_1()
                            .border_color(theme.primary_line)
                            .bg(theme.primary_soft)
                            .child(icon("sparkles", 16., theme.primary)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .min_w_0()
                            .child(
                                div()
                                    .font_family(theme.font_title.clone())
                                    .text_size(px(16. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.popover_foreground)
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeWhatsNewTitle)),
                            )
                            .child(meta_row),
                    ),
            )
            .child(
                icon_button("whats-new-close-btn", "x", 28., 15., false, false, theme)
                    .debug_selector(|| "whats-new-close-btn".into())
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
            );

        let mut root = div()
            .debug_selector(|| "whats-new-modal".into())
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .max_h(px(540.))
            .child(header);

        // Version switcher pills when more than one release is available.
        if visible_releases.len() > 1 {
            let mut pills = div()
                .flex()
                .flex_row()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .w_full();

            for (idx, entry) in visible_releases.iter().enumerate() {
                let is_selected = idx == selected_idx;
                let pill_label =
                    release_version_label(entry, installed.as_deref(), installed_matches_named);
                let pill_bg = if is_selected {
                    theme.primary_soft
                } else {
                    theme.card_surface_bg()
                };
                let pill_border = if is_selected {
                    theme.primary_line
                } else {
                    theme.border_soft
                };
                let pill_fg = if is_selected {
                    theme.primary_deep
                } else {
                    theme.muted_foreground
                };
                let hover_bg = theme.muted;
                let hover_fg = theme.foreground;

                pills = pills.child(
                    div()
                        .id(("whats-new-ver", idx))
                        .debug_selector(move || format!("whats-new-ver-{idx}"))
                        .flex_none()
                        .px(px(10.))
                        .py(px(4.))
                        .rounded_full()
                        .border_1()
                        .border_color(pill_border)
                        .bg(pill_bg)
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(if is_selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(pill_fg)
                        .cursor_pointer()
                        .when(!is_selected, |d| {
                            d.hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.whats_new_selected_idx = idx;
                            cx.notify();
                        }))
                        .child(SharedString::from(pill_label)),
                );
            }

            root = root.child(pills);
        }

        // Scrollable release highlights body.
        let active_is_unreleased = active_release
            .is_some_and(|entry| entry.version.eq_ignore_ascii_case("unreleased"));
        let mut body_content = div().flex().flex_col().gap(px(14.)).w_full();
        if !installed_matches_named
            && !active_is_unreleased
            && let Some(ver) = installed.as_deref()
        {
            let tag_url = format!("{ZINC_RELEASES_URL}/tag/v{ver}");
            body_content = body_content.child(
                div()
                    .debug_selector(|| "whats-new-unbundled-callout".into())
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .w_full()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.primary_soft)
                    .px(px(11.))
                    .py(px(9.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .flex_1()
                            .min_w_0()
                            .child(icon("info", 14., theme.primary))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(zn_ui_theme::tf(
                                        zn_i18n::MsgId::ChromeWhatsNewNotBundled,
                                        &[("ver", zn_i18n::Arg::Ltr(&ver))],
                                    )),
                            ),
                    )
                    .child(
                        button(
                            "whats-new-tag-release-btn",
                            zn_ui_theme::tf(
                                zn_i18n::MsgId::ChromeWhatsNewViewNotes,
                                &[("ver", zn_i18n::Arg::Ltr(&ver))],
                            ),
                            Some("external-link"),
                            ButtonVariant::Outline,
                            26.,
                            theme,
                        )
                        .debug_selector(|| "whats-new-tag-release-btn".into())
                        .on_click(move |_, _, cx| {
                            let _ = open_browser_url(&tag_url, cx);
                        }),
                    ),
            );
        }
        if let Some(release) = active_release {
            for group in &release.groups {
                body_content = body_content.child(render_note_group(group, theme));
            }
        } else {
            body_content = body_content.child(
                div()
                    .py(px(20.))
                    .text_size(px(12.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeWhatsNewReleasesHint)),
            );
        }

        let scroll_body = div()
            .id("whats-new-body")
            .occlude()
            .flex_1()
            .min_h(px(140.))
            .max_h(px(360.))
            .overflow_y_scroll()
            .pr(px(4.))
            .child(body_content);

        // Footer: All Releases link + Got it primary button.
        let footer = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .pt(px(2.))
            .w_full()
            .child(
                button(
                    "whats-new-releases-btn",
                    zn_ui_theme::tr(zn_i18n::MsgId::ChromeAllReleasesBtn),
                    Some("external-link"),
                    ButtonVariant::Outline,
                    30.,
                    theme,
                )
                .debug_selector(|| "whats-new-releases-btn".into())
                .on_click(|_, _, cx| {
                    let _ = open_browser_url(ZINC_RELEASES_URL, cx);
                }),
            )
            .child(
                button(
                    "whats-new-got-it-btn",
                    zn_ui_theme::tr(zn_i18n::MsgId::ChromeGotItBtn),
                    None,
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .debug_selector(|| "whats-new-got-it-btn".into())
                .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
            );

        root.child(scroll_body)
            .child(divider(theme))
            .child(footer)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_ui_theme::{ColorSchemeId, FontChoice, ThemeMode};

    fn composite_over(fg: Hsla, bg: Hsla) -> (f32, f32, f32) {
        let rf: gpui::Rgba = fg.into();
        let rb: gpui::Rgba = bg.into();
        let a = rf.a.clamp(0.0, 1.0);
        (
            rf.r * a + rb.r * (1.0 - a),
            rf.g * a + rb.g * (1.0 - a),
            rf.b * a + rb.b * (1.0 - a),
        )
    }

    fn rel_luminance((r, g, b): (f32, f32, f32)) -> f32 {
        let lin = |c: f32| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    fn contrast_ratio(a: (f32, f32, f32), b: (f32, f32, f32)) -> f32 {
        let (hi, lo) = {
            let la = rel_luminance(a);
            let lb = rel_luminance(b);
            if la >= lb { (la, lb) } else { (lb, la) }
        };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn added_badge_has_accessible_contrast_in_light_and_dark_themes() {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let theme = ThemeTokens::build(
                mode,
                ColorSchemeId::Paper,
                "#2f6fdc",
                FontChoice::Inter,
                13.0,
            );
            let (badge_bg, badge_border, badge_fg, _dot) = group_badge_colors("Added", &theme);
            assert!((badge_bg.a - 0.18).abs() < 0.01);
            assert!((badge_border.a - 0.42).abs() < 0.01);

            let effective_bg = composite_over(badge_bg, theme.background);
            let effective_fg = composite_over(badge_fg, Hsla::from(gpui::Rgba {
                r: effective_bg.0,
                g: effective_bg.1,
                b: effective_bg.2,
                a: 1.0,
            }));
            let ratio = contrast_ratio(effective_fg, effective_bg);
            assert!(
                ratio >= 4.5,
                "Added badge contrast ratio in {mode:?} mode was {ratio:.2}:1 (expected >= 4.5:1)"
            );
        }
    }
}
