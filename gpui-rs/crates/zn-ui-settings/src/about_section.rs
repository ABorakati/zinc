//! Settings > About: Zinc's version and licence, the bundled third-party components
//! (citeproc-rs, CSL styles, GPUI, SQLite, fonts, and icons), and a searchable virtualised list
//! of every Rust library compiled into Zinc.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use gpui::{
    App, AppContext, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, ScrollStrategy, SharedString, StatefulInteractiveElement, Styled, Subscription,
    UniformListScrollHandle, Window, div, px, uniform_list,
};
use serde::Deserialize;
use zn_i18n::MsgId;
use zn_ui_state::AppState;
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, WhenExt, ZnTextInput, button, divider,
    format_number, hot_call, icon, icon_button, tr, tr_args, with_alpha,
};

use crate::controls::{BadgeTone, setting_row, setting_row_block, status_badge};
use crate::sections::SettingMeta;
use crate::view::{SettingsView, zinc_version_label};

const ZINC_REPO_URL: &str = "https://github.com/ABorakati/zinc";
const RUST_CRATES_JSON: &str = include_str!("../../../assets/third-party/rust-crates.json");
const LICENSE_SUMMARY_TOP_N: usize = 5;

enum BundledText {
    Static(&'static str),
    Msg(MsgId),
}

impl BundledText {
    fn resolve(&self) -> SharedString {
        match self {
            Self::Static(s) => SharedString::new_static(s),
            Self::Msg(id) => tr(*id),
        }
    }

    #[cfg(test)]
    fn trim(&self) -> String {
        self.resolve().trim().to_owned()
    }
}

impl std::fmt::Display for BundledText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.resolve().as_ref())
    }
}

struct BundledComponent {
    name: BundledText,
    purpose: BundledText,
    license: BundledText,
    url: &'static str,
}

const BUNDLED_COMPONENTS: &[BundledComponent] = &[
    BundledComponent {
        name: BundledText::Static("citeproc-rs (Zinc's fork)"),
        purpose: BundledText::Msg(MsgId::SettingsAboutCiteprocPurpose),
        license: BundledText::Static("MPL-2.0"),
        url: "https://github.com/ABorakati/citeproc-rs",
    },
    BundledComponent {
        name: BundledText::Msg(MsgId::SettingsAboutCslStylesName),
        purpose: BundledText::Msg(MsgId::SettingsAboutCslStylesPurpose),
        license: BundledText::Static("CC-BY-SA 3.0"),
        url: "https://github.com/citation-style-language/styles",
    },
    BundledComponent {
        name: BundledText::Static("GPUI"),
        purpose: BundledText::Msg(MsgId::SettingsAboutGpuiPurpose),
        license: BundledText::Static("Apache-2.0"),
        url: "https://github.com/zed-industries/zed",
    },
    BundledComponent {
        name: BundledText::Static("SQLite & sqlite-wasm"),
        purpose: BundledText::Msg(MsgId::SettingsAboutSqlitePurpose),
        license: BundledText::Msg(MsgId::SettingsAboutPublicDomain),
        url: "https://sqlite.org",
    },
    BundledComponent {
        name: BundledText::Msg(MsgId::SettingsAboutBundledFonts),
        purpose: BundledText::Static("Inter, IBM Plex Sans, Source Sans 3, Source Serif 4, Literata, Manrope, Noto Sans Arabic, and Noto Sans Hebrew."),
        license: BundledText::Static("SIL OFL 1.1"),
        url: "https://scripts.sil.org/OFL",
    },
    BundledComponent {
        name: BundledText::Static("Lucide icons"),
        purpose: BundledText::Msg(MsgId::SettingsAboutIconsPurpose),
        license: BundledText::Static("ISC"),
        url: "https://lucide.dev",
    },
    BundledComponent {
        name: BundledText::Static("Academicons"),
        purpose: BundledText::Msg(MsgId::SettingsAboutDoiIconPurpose),
        license: BundledText::Static("SIL OFL 1.1"),
        url: "https://github.com/jpswalsh/academicons",
    },
    BundledComponent {
        name: BundledText::Static("LobeHub Icons and the Oh My Pi mark"),
        purpose: BundledText::Msg(MsgId::SettingsAboutLobeIconsPurpose),
        license: BundledText::Static("MIT"),
        url: "https://github.com/lobehub/lobe-icons",
    },
];

/// One third-party Rust library entry embedded from `assets/third-party/rust-crates.json`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RustCrate {
    pub name: String,
    pub version: String,
    pub license: String,
    #[serde(default)]
    pub repository: Option<String>,
}

impl RustCrate {
    pub(crate) fn repository_url(&self) -> Option<&str> {
        self.repository
            .as_deref()
            .and_then(|s| zn_ui_theme::platform::validate_external_url(s).ok())
    }
}

/// Parse the embedded Rust library list once and return a shared slice.
pub(crate) fn rust_crates() -> &'static [RustCrate] {
    static CRATES: OnceLock<Vec<RustCrate>> = OnceLock::new();
    CRATES.get_or_init(|| {
        serde_json::from_str(RUST_CRATES_JSON)
            .expect("embedded rust-crates.json must be valid JSON")
    })
}

/// Filter Rust libraries by name or licence (case-insensitive substring match).
pub(crate) fn filter_crates<'a>(crates: &'a [RustCrate], query: &str) -> Vec<&'a RustCrate> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return crates.iter().collect();
    }
    crates
        .iter()
        .filter(|entry| {
            entry.name.to_ascii_lowercase().contains(&needle)
                || entry.license.to_ascii_lowercase().contains(&needle)
        })
        .collect()
}

/// Count crates per licence string, ordered by count descending then alphabetically.
pub(crate) fn license_counts(crates: &[RustCrate]) -> Vec<(String, usize)> {
    let mut map: BTreeMap<&str, usize> = BTreeMap::new();
    for entry in crates {
        *map.entry(entry.license.as_str()).or_insert(0) += 1;
    }
    let mut counts: Vec<(String, usize)> = map
        .into_iter()
        .map(|(lic, n)| (lic.to_owned(), n))
        .collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts
}

/// Format the top `top_n` licences into a single summary line, folding the remainder into "Other".
pub(crate) fn format_license_summary(counts: &[(String, usize)], top_n: usize) -> String {
    let mut parts: Vec<String> = counts
        .iter()
        .take(top_n)
        .map(|(lic, n)| format!("{lic}: {}", format_number(*n as i64)))
        .collect();
    let rest: usize = counts.iter().skip(top_n).map(|(_, n)| *n).sum();
    if rest > 0 {
        let rest_str = format_number(rest as i64);
        parts.push(
            tr_args(MsgId::SettingsAboutOtherCount, &[("count", rest_str.as_str())]).to_string(),
        );
    }
    parts.join(" · ")
}

fn license_summary_line() -> String {
    static COUNTS: OnceLock<Vec<(String, usize)>> = OnceLock::new();
    let counts = COUNTS.get_or_init(|| license_counts(rust_crates()));
    format_license_summary(counts, LICENSE_SUMMARY_TOP_N)
}

fn open_url_safely(url: &str, cx: &mut App) {
    if let Ok(valid) = zn_ui_theme::platform::validate_external_url(url) {
        cx.open_url(valid);
    }
}

/// State for Settings > About (the crate filter box and virtualised list scroll handle).
pub(crate) struct AboutSection {
    filter_input: Entity<ZnTextInput>,
    scroll_handle: UniformListScrollHandle,
    _subscription: Subscription,
}

impl AboutSection {
    pub(crate) fn new(cx: &mut Context<SettingsView>) -> Self {
        let filter_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::SettingsAboutFilterPh),
                cx,
            )
            .with_transparent_bg()
            .with_font_size(12.5)
        });
        let scroll_handle = UniformListScrollHandle::new();
        let scroll_for_sub = scroll_handle.clone();
        let input_for_sub = filter_input.clone();
        let subscription = cx.subscribe(
            &filter_input,
            move |_this, _, event: &TextInputEvent, cx| {
                hot_call(|| match event {
                    TextInputEvent::Changed(_) => {
                        scroll_for_sub.scroll_to_item(0, ScrollStrategy::Top);
                        cx.notify();
                    }
                    TextInputEvent::Cancel => {
                        scroll_for_sub.scroll_to_item(0, ScrollStrategy::Top);
                        input_for_sub.update(cx, |inp, cx| inp.set_text("", cx));
                        cx.notify();
                    }
                    TextInputEvent::Submit(_) => {}
                })
            },
        );
        Self {
            filter_input,
            scroll_handle,
            _subscription: subscription,
        }
    }

    pub(crate) fn clear_filter(&mut self, cx: &mut Context<SettingsView>) {
        self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        self.filter_input
            .update(cx, |inp, cx| inp.set_text("", cx));
        cx.notify();
    }

    /// Render one of the `about.*` rows.
    pub(crate) fn render_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        theme: &ThemeTokens,
        state: Entity<AppState>,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        match meta.id {
            "about.zinc" => self.render_zinc_row(meta, last, theme, state),
            "about.bundled" => self.render_bundled_row(meta, last, theme),
            "about.crates" => self.render_crates_row(meta, last, theme, cx),
            _ => setting_row(
                crate::sections::localized_setting_label(meta).as_ref(),
                crate::sections::localized_setting_description(meta).as_deref(),
                last,
                div().into_any_element(),
                theme,
            ),
        }
    }

    fn render_zinc_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        theme: &ThemeTokens,
        state: Entity<AppState>,
    ) -> Div {
        let ctrl = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(px(8.))
            .child(status_badge(
                zinc_version_label(),
                BadgeTone::Primary,
                theme,
            ))
            .child(status_badge("Apache-2.0", BadgeTone::Muted, theme))
            .child(
                button(
                    "settings-about-whats-new",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsAboutWhatsNew),
                    Some("sparkles"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .debug_selector(|| "settings-about-whats-new".into())
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.open_whats_new(cx));
                }),
            )
            .child(
                button(
                    "settings-about-github",
                    "GitHub",
                    Some("external-link"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(|_ev, _window, cx| {
                    open_url_safely(ZINC_REPO_URL, cx);
                }),
            )
            .into_any_element();
        setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, ctrl, theme)
    }

    fn render_bundled_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        theme: &ThemeTokens,
    ) -> Div {
        let hover_bg = with_alpha(theme.accent, 0.65);
        let mut list = div()
            .flex()
            .flex_col()
            .w_full()
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.background)
            .overflow_hidden();

        for (idx, item) in BUNDLED_COMPONENTS.iter().enumerate() {
            let url = item.url;
            let row = div()
                .id(("settings-about-bundled", idx))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_ev, _window, cx| {
                    open_url_safely(url, cx);
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(item.name.resolve()),
                        )
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(item.purpose.resolve()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .child(status_badge(item.license.resolve(), BadgeTone::Muted, theme))
                        .child(icon("external-link", 12., theme.muted_foreground)),
                );

            list = list.child(row);
            if idx + 1 < BUNDLED_COMPONENTS.len() {
                list = list.child(divider(theme));
            }
        }

        setting_row_block(
            crate::sections::localized_setting_label(meta).as_ref(),
            crate::sections::localized_setting_description(meta).as_deref(),
            last,
            list.into_any_element(),
            theme,
        )
    }

    fn render_crates_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        theme: &ThemeTokens,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let all = rust_crates();
        let query = self.filter_input.read(cx).text().to_owned();
        let has_query = !query.trim().is_empty();
        let filtered = filter_crates(all, &query);
        let matched_count = filtered.len();
        let total_count = all.len();

        let mut filter_box = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .flex_1()
            .min_w_0()
            .h(px(theme.fixed_height(30.)))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .px(px(8.))
            .child(icon("search", 13., theme.muted_foreground))
            .child(div().flex_1().min_w_0().child(self.filter_input.clone()));

        if has_query {
            filter_box = filter_box.child(
                icon_button(
                    "settings-about-crates-clear",
                    "x",
                    20.,
                    12.,
                    false,
                    false,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.about.clear_filter(cx);
                })),
            );
        }

        let count_label = if has_query {
            let shown_s = format_number(matched_count as i64);
            let total_s = format_number(total_count as i64);
            tr_args(
                MsgId::SettingsAboutLibrariesOf,
                &[("shown", shown_s.as_str()), ("total", total_s.as_str())],
            )
        } else {
            let total_s = format_number(total_count as i64);
            tr_args(MsgId::SettingsAboutLibrariesCount, &[("count", total_s.as_str())])
        };

        let top_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .w_full()
            .child(filter_box)
            .child(
                div()
                    .flex_none()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(count_label),
            );

        let summary_text = license_summary_line();
        let summary_line = div()
            .text_size(px(11.5 * theme.scale))
            .text_color(theme.muted_foreground)
            .child(tr_args(
                MsgId::SettingsAboutTopLicences,
                &[("summary", summary_text.as_str())],
            ));

        let list_panel = if filtered.is_empty() {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .w_full()
                .rounded(px(theme.radius_lg))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .py(px(24.))
                .child(icon("search", 14., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsAboutNoCratesMatch)),
                )
        } else {
            let row_h = 30.0 * theme.scale;
            let list_h = (matched_count as f32 * row_h).min(360.0);
            let theme_for_list = theme.clone();
            let list = uniform_list(
                "settings-about-crates-list",
                matched_count,
                move |range, _window: &mut Window, _cx: &mut App| {
                    let hover_bg = with_alpha(theme_for_list.accent, 0.65);
                    range
                        .map(|ix| {
                            let entry = filtered[ix];
                            let url = entry.repository_url().map(str::to_owned);
                            let clickable = url.is_some();
                            let name_text = SharedString::from(entry.name.clone());
                            let ver_text = SharedString::from(entry.version.clone());
                            let lic_text = SharedString::from(entry.license.clone());

                            div()
                                .id(("settings-about-crate", ix))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .h(px(row_h))
                                .w_full()
                                .px(px(10.))
                                .border_b_1()
                                .border_color(theme_for_list.border_soft)
                                .when(clickable, |d| {
                                    d.cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_click(move |_ev, _window, cx| {
                                            if let Some(ref u) = url {
                                                open_url_safely(u, cx);
                                            }
                                        })
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.))
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            div()
                                                .text_size(px(12.5 * theme_for_list.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme_for_list.foreground)
                                                .truncate()
                                                .child(name_text),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .font_family(theme_for_list.font_mono.clone())
                                                .text_size(px(11. * theme_for_list.scale))
                                                .text_color(theme_for_list.muted_foreground)
                                                .whitespace_nowrap()
                                                .child(ver_text),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_none()
                                        .items_center()
                                        .gap(px(6.))
                                        .max_w(px(260.))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11.5 * theme_for_list.scale))
                                                .text_color(theme_for_list.muted_foreground)
                                                .child(lic_text),
                                        )
                                        .when(clickable, |d| {
                                            d.child(icon(
                                                "external-link",
                                                11.,
                                                theme_for_list.muted_foreground,
                                            ))
                                        }),
                                )
                        })
                        .collect()
                },
            )
            .track_scroll(&self.scroll_handle)
            .w_full()
            .h(px(list_h));

            div()
                .w_full()
                .rounded(px(theme.radius_lg))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .overflow_hidden()
                .child(list)
        };

        let body = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .w_full()
            .child(top_bar)
            .child(summary_line)
            .child(list_panel)
            .into_any_element();

        setting_row_block(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, body, theme)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_rust_crates_json_parses_and_has_no_empty_names_or_licences() {
        let crates = rust_crates();
        assert!(
            crates.len() > 500,
            "expected more than 500 embedded Rust crates, got {}",
            crates.len()
        );
        for entry in crates {
            assert!(
                !entry.name.trim().is_empty(),
                "crate entry has an empty name: {entry:?}"
            );
            assert!(
                !entry.license.trim().is_empty(),
                "crate '{}' has an empty licence",
                entry.name
            );
        }
    }

    #[test]
    fn filter_matches_by_name_and_by_licence_case_insensitively() {
        let all = rust_crates();
        assert_eq!(filter_crates(all, "").len(), all.len());
        assert_eq!(filter_crates(all, "   ").len(), all.len());

        let by_name_lower = filter_crates(all, "serde");
        let by_name_upper = filter_crates(all, "SERDE");
        assert!(!by_name_lower.is_empty());
        assert_eq!(by_name_lower.len(), by_name_upper.len());
        assert!(by_name_lower.iter().any(|c| c.name == "serde"));

        let by_lic_lower = filter_crates(all, "zlib");
        let by_lic_upper = filter_crates(all, "ZLIB");
        assert!(!by_lic_lower.is_empty());
        assert_eq!(by_lic_lower.len(), by_lic_upper.len());
        assert!(by_lic_lower.iter().all(|c| {
            c.name.to_ascii_lowercase().contains("zlib")
                || c.license.to_ascii_lowercase().contains("zlib")
        }));

        let by_spdx = filter_crates(all, "mit or apache-2.0");
        assert!(!by_spdx.is_empty());

        let none = filter_crates(all, "definitely-no-crate-with-this-name-xyz-999");
        assert!(none.is_empty());
    }

    #[test]
    fn license_summary_counts_add_up() {
        let all = rust_crates();
        let counts = license_counts(all);
        assert!(!counts.is_empty());

        let total: usize = counts.iter().map(|(_, n)| *n).sum();
        assert_eq!(total, all.len());
        assert!(
            counts.windows(2).all(|w| w[0].1 >= w[1].1),
            "licence counts must be sorted descending"
        );

        let top_sum: usize = counts.iter().take(LICENSE_SUMMARY_TOP_N).map(|(_, n)| *n).sum();
        let rest_sum: usize = counts.iter().skip(LICENSE_SUMMARY_TOP_N).map(|(_, n)| *n).sum();
        assert_eq!(top_sum + rest_sum, all.len());

        let summary = format_license_summary(&counts, LICENSE_SUMMARY_TOP_N);
        let (top_lic, top_count) = &counts[0];
        assert!(
            summary.contains(&format!("{top_lic}: {}", format_number(*top_count as i64))),
            "summary should include top licence: {summary}"
        );
        if rest_sum > 0 {
            assert!(
                summary.contains(&format!("Other: {}", format_number(rest_sum as i64))),
                "summary should include Other count: {summary}"
            );
        }
    }

    #[test]
    fn bundled_components_and_repo_link_have_valid_urls() {
        assert!(zn_ui_theme::platform::validate_external_url(ZINC_REPO_URL).is_ok());
        assert!(!BUNDLED_COMPONENTS.is_empty());
        for item in BUNDLED_COMPONENTS {
            assert!(!item.name.trim().is_empty());
            assert!(!item.purpose.trim().is_empty());
            assert!(!item.license.trim().is_empty());
            assert!(
                zn_ui_theme::platform::validate_external_url(item.url).is_ok(),
                "invalid bundled URL for {}: {}",
                item.name,
                item.url
            );
        }
    }
}
