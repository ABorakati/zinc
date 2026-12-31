//! Settings > Plugins > Web Extractors & Site Translators.
//!
//! Displays:
//! 1. Installed `.znplugin` WASM `web-extractor` plugins (`zinc:plugin/web-extractor@0.1.0`) with
//!    their priority, active state, and URL pattern counts, plus an install shortcut.
//! 2. Optional user-synced Zotero site translators (`AGPL-3.0`, not bundled with Zinc) with
//!    one-click Download / Update, Open Folder, Remove, and the "Prefer installed site
//!    translators" priority toggle.

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

use gpui::{
    App, Context, Div, Entity, FontWeight, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, div, px,
};
use zn_i18n::MsgId;
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_state::ToastKind;
use zn_ui_state::{AppState, WebExtractorsStatus};
use zn_ui_theme::{
    ButtonVariant, ThemeTokens, button, divider, icon, toggle_switch, tr, tr_args, tr_plural,
};

use crate::controls::{BadgeTone, setting_row_block, status_badge};
use crate::sections::SettingMeta;
#[cfg(not(target_arch = "wasm32"))]
use crate::view::open_directory_in_file_manager;
use crate::view::SettingsView;

/// Upstream Zotero community translators repository (AGPL-3.0, unbundled).
pub(crate) const ZOTERO_TRANSLATORS_REPO_URL: &str = "https://github.com/zotero/translators";

fn open_url_safely(url: &str, cx: &mut App) {
    if let Ok(valid) = zn_ui_theme::platform::validate_external_url(url) {
        cx.open_url(valid);
    }
}

/// Visual status summary for the optional Zotero translators card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TranslatorStatusPresentation {
    pub badge_label: String,
    pub badge_tone: BadgeTone,
    pub summary_line: String,
    pub primary_button_label: gpui::SharedString,
}

/// Computes user-facing status labels for the optional Zotero site translators card.
pub(crate) fn translator_status_presentation(
    status: &WebExtractorsStatus,
) -> TranslatorStatusPresentation {
    if status.sync_busy {
        return TranslatorStatusPresentation {
            badge_label: tr(MsgId::StatusSyncing).to_string(),
            badge_tone: BadgeTone::Primary,
            summary_line: tr(MsgId::SettingsExtDownloadingArchive).to_string(),
            primary_button_label: tr(MsgId::StatusSyncing),
        };
    }

    if status.translator_count == 0 {
        return TranslatorStatusPresentation {
            badge_label: tr(MsgId::FirstRunBadgeNotInstalled).to_string(),
            badge_tone: BadgeTone::Muted,
            summary_line: tr(MsgId::SettingsExtBuiltinSummary).to_string(),
            primary_button_label: tr(MsgId::SettingsExtDownloadTranslators),
        };
    }

    let badge_label = if status.web_translator_count > 0 {
        let web_s = status.web_translator_count.to_string();
        let total_s = status.translator_count.to_string();
        tr_args(
            MsgId::SettingsExtWebAndTotal,
            &[("web", web_s.as_str()), ("total", total_s.as_str())],
        )
        .to_string()
    } else {
        let count_s = status.translator_count.to_string();
        tr_args(MsgId::SettingsExtInstalledCount, &[("count", count_s.as_str())]).to_string()
    };

    let mut parts = Vec::new();
    if let Some(sha) = status.translator_commit.as_deref().filter(|s| !s.is_empty()) {
        let short: String = sha.chars().take(7).collect();
        parts.push(tr_args(MsgId::SettingsExtCommit, &[("short", short.as_str())]).to_string());
    }
    if let Some(ts) = status.translator_fetched_at.as_deref().filter(|s| !s.is_empty()) {
        let date_part = ts.split('T').next().unwrap_or(ts);
        parts.push(tr_args(MsgId::SettingsExtSyncedDate, &[("date", date_part)]).to_string());
    }
    let summary_line = if parts.is_empty() {
        tr(MsgId::SettingsExtLoadedLocal).to_string()
    } else {
        parts.join(" · ")
    };

    TranslatorStatusPresentation {
        badge_label,
        badge_tone: BadgeTone::Success,
        summary_line,
        primary_button_label: tr(MsgId::SettingsExtUpdateTranslators),
    }
}

/// Short human-readable summary of the active URL capture priority order.
pub(crate) fn pipeline_order_caption(prefer_site_translators: bool) -> gpui::SharedString {
    if prefer_site_translators {
        tr(MsgId::SettingsExtOrderPreferSite)
    } else {
        tr(MsgId::SettingsExtOrderPreferBuiltin)
    }
}

/// Renders the `plugins.web_extractors` settings block in Settings > Plugins.
pub(crate) fn render_wasm_extractors_row(
    meta: &SettingMeta,
    last: bool,
    status: &WebExtractorsStatus,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card)
        .p(px(12.));

    // Header row: pipeline caption + Install button
    card = card.child(
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(8.))
                    .min_w(px(220.))
                    .flex_1()
                    .child(
                        div()
                            .flex_none()
                            .pt(px(2.))
                            .child(icon("globe", 14., theme.muted_foreground)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(pipeline_order_caption(status.prefer_site_translators)),
                    ),
            )
            .child(
                div().flex_none().child(
                    button(
                        "settings-install-wasm-extractor",
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsInstallExtractorPlugin),
                        Some("plus"),
                        ButtonVariant::Outline,
                        26.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.browse_install_plugin(cx);
                    })),
                ),
            ),
    );

    if status.wasm_extractors.is_empty() {
        card = card.child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.))
                .w_full()
                .min_w_0()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.muted)
                .px(px(10.))
                .py(px(8.))
                .child(
                    div()
                        .flex_none()
                        .pt(px(2.))
                        .child(icon("puzzle", 13., theme.muted_foreground)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(
                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsExtractorsEmptyWasm),
                        ),
                ),
        );
    } else {
        let mut list = div().flex().flex_col().gap(px(6.)).w_full().min_w_0();
        for ext in &status.wasm_extractors {
            let pattern_label = match ext.url_patterns.len() {
                0 => tr(MsgId::SettingsExtAllUrls).to_string(),
                n => {
                    let n_s = n.to_string();
                    tr_plural(
                        MsgId::SettingsExtUrlRulesCount,
                        n as u64,
                        &[("n", n_s.as_str())],
                    )
                    .to_string()
                }
            };
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .min_w_0()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .px(px(10.))
                    .py(px(7.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .min_w(px(180.))
                            .flex_1()
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(ext.label.clone()),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{} · {pattern_label}", ext.plugin_id)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .child(status_badge(
                                {
                                    let p_s = ext.default_priority.to_string();
                                    tr_args(MsgId::SettingsExtPriority, &[("n", p_s.as_str())])
                                },
                                BadgeTone::Muted,
                                theme,
                            ))
                            .child(if ext.active {
                                status_badge(zn_ui_theme::tr(zn_i18n::MsgId::SettingsStatusActive).as_ref(), BadgeTone::Success, theme)
                            } else {
                                status_badge(zn_ui_theme::tr(zn_i18n::MsgId::SettingsStatusDeclared).as_ref(), BadgeTone::Muted, theme)
                            }),
                    ),
            );
        }
        card = card.child(list);
    }

    setting_row_block(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, card.into_any_element(), theme)
}

/// Renders the `plugins.zotero_translators` settings block in Settings > Plugins.
pub(crate) fn render_zotero_translators_row(
    state: &Entity<AppState>,
    meta: &SettingMeta,
    last: bool,
    status: &WebExtractorsStatus,
    theme: &ThemeTokens,
    _cx: &mut Context<SettingsView>,
) -> Div {
    let pres = translator_status_presentation(status);
    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card)
        .p(px(12.));

    // Top status header
    let st_sync = state.clone();
    let sync_busy = status.sync_busy;
    let mut action_buttons = div().flex().flex_row().flex_wrap().items_center().gap(px(6.));

    #[cfg(not(target_arch = "wasm32"))]
    {
        action_buttons = action_buttons.child(
            button(
                "settings-sync-zotero-translators",
                pres.primary_button_label,
                Some("refresh-cw"),
                ButtonVariant::Primary,
                26.,
                theme,
            )
            .on_click(move |_ev, _window, cx| {
                if sync_busy {
                    return;
                }
                st_sync.update(cx, |s, cx| s.sync_optional_zotero_translators(cx));
            }),
        );

        let folder_to_open: Option<PathBuf> = status
            .translator_dir
            .as_deref()
            .or(status.default_translators_dir.as_deref())
            .map(PathBuf::from);
        if let Some(folder_to_open) = folder_to_open {
            let st_open = state.clone();
            action_buttons = action_buttons.child(
                button(
                    "settings-open-translators-dir",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsOpenFolder),
                    Some("folder-open"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    let _ = std::fs::create_dir_all(&folder_to_open);
                    let res = open_directory_in_file_manager(&folder_to_open);
                    st_open.update(cx, |s, cx| match res {
                        Ok(_) => {}
                        Err(err) => s.toast(
                            tr(MsgId::SettingsExtCouldNotOpenFolder),
                            Some(err),
                            ToastKind::Error,
                            cx,
                        ),
                    });
                }),
            );
        }

        if status.is_user_synced_dir && status.translator_count > 0 {
            let st_remove = state.clone();
            action_buttons = action_buttons.child(
                button(
                    "settings-remove-zotero-translators",
                    zn_ui_theme::tr(zn_i18n::MsgId::SecurityRemove),
                    Some("trash-2"),
                    ButtonVariant::Danger,
                    26.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    st_remove.update(cx, |s, cx| s.remove_optional_zotero_translators(cx));
                }),
            );
        }
    }

    #[cfg(target_arch = "wasm32")]
    {
        let _ = (st_sync, sync_busy);
        action_buttons = action_buttons.child(status_badge(zn_ui_theme::tr(zn_i18n::MsgId::SettingsStatusDesktopOnly),
            BadgeTone::Muted,
            theme,
        ));
    }

    // Always offer a direct link to browse the upstream Zotero translators list on GitHub.
    action_buttons = action_buttons.child(
        button(
            "settings-browse-zotero-translators",
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsBrowseList),
            Some("external-link"),
            ButtonVariant::Outline,
            26.,
            theme,
        )
        .on_click(|_ev, _window, cx| {
            open_url_safely(ZOTERO_TRANSLATORS_REPO_URL, cx);
        }),
    );

    card = card.child(
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .min_w(px(220.))
                    .flex_1()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .child(status_badge(pres.badge_label, pres.badge_tone, theme))
                            .child(status_badge(
                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsBadgeOptionalAgpl),
                                BadgeTone::Muted,
                                theme,
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(pres.summary_line),
                    ),
            )
            .child(div().flex_none().max_w_full().child(action_buttons)),
    );

    if let Some(dir) = status.translator_dir.as_deref() {
        card = card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .w_full()
                .min_w_0()
                .rounded(px(theme.radius_md))
                .bg(theme.muted)
                .px(px(10.))
                .py(px(6.))
                .child(
                    div()
                        .flex_none()
                        .child(icon("folder", 12., theme.muted_foreground)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(theme.font_mono.clone())
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(dir.to_owned()),
                ),
        );
    }

    if let Some(err) = status.last_sync_error.as_deref() {
        card = card.child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.))
                .w_full()
                .min_w_0()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border)
                .bg(theme.muted)
                .px(px(10.))
                .py(px(7.))
                .child(
                    div()
                        .flex_none()
                        .pt(px(2.))
                        .child(icon("alert-triangle", 13., theme.foreground)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.foreground)
                        .child(tr_args(MsgId::SettingsExtLastSyncFailed, &[("err", err)])),
                ),
        );
    }

    // Instructions & upstream translator catalog link
    card = card.child(
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .w_full()
            .min_w_0()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.muted)
            .px(px(10.))
            .py(px(8.))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsAvailableTranslators)),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsExtractorsStep1),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsExtractorsStep2),
                    ),
            ),
    );

    // Divider + "Automatically download Zotero translators on demand (AGPL-3.0, opt-in)" toggle
    let st_auto = state.clone();
    let auto_download_now = status.auto_download_zotero_translators;
    let auto_download_toggle = toggle_switch(
        "settings-auto-download-zotero-translators",
        auto_download_now,
        theme,
    )
    .on_click(move |_ev, _window, cx| {
        st_auto.update(cx, |s, cx| {
            s.set_auto_download_zotero_translators(!auto_download_now, cx);
        });
    });

    card = card.child(divider(theme)).child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsAutoDownloadTranslators)),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(
                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsExtractorsAutoDesc),
                            ),
                    ),
            )
            .child(div().flex_none().child(auto_download_toggle)),
    );

    // Divider + "Prefer installed site translators" toggle
    let st_prefer = state.clone();
    let prefer_now = status.prefer_site_translators;
    let prefer_toggle = toggle_switch(
        "settings-prefer-site-translators",
        prefer_now,
        theme,
    )
    .on_click(move |_ev, _window, cx| {
        st_prefer.update(cx, |s, cx| {
            s.set_prefer_site_translators(!prefer_now, cx);
        });
    });

    card = card.child(divider(theme)).child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsPreferZoteroTranslators)),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(
                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsExtractorsPreferDesc),
                            ),
                    ),
            )
            .child(div().flex_none().child(prefer_toggle)),
    );

    setting_row_block(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, card.into_any_element(), theme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_handles_empty_syncing_and_synced_states() {
        let empty = WebExtractorsStatus::default();
        assert!(!empty.auto_download_zotero_translators);
        let p_empty = translator_status_presentation(&empty);
        assert_eq!(p_empty.badge_label, "Not Installed");
        assert_eq!(p_empty.badge_tone, BadgeTone::Muted);
        assert!(p_empty.summary_line.contains("(Apache-2.0)"));
        assert!(!p_empty.summary_line.contains("MIT OR Apache-2.0"));
        assert_eq!(p_empty.primary_button_label, "Download Zotero Translators");

        let syncing = WebExtractorsStatus {
            sync_busy: true,
            ..Default::default()
        };
        let p_syncing = translator_status_presentation(&syncing);
        assert_eq!(p_syncing.badge_label, "Syncing…");
        assert_eq!(p_syncing.badge_tone, BadgeTone::Primary);

        let synced = WebExtractorsStatus {
            translator_count: 753,
            web_translator_count: 705,
            translator_commit: Some("9d04f4b123456789".into()),
            translator_fetched_at: Some("2026-12-09T02:10:00Z".into()),
            is_user_synced_dir: true,
            ..Default::default()
        };
        let p_synced = translator_status_presentation(&synced);
        assert_eq!(p_synced.badge_label, "705 web · 753 total");
        assert_eq!(p_synced.badge_tone, BadgeTone::Success);
        assert_eq!(p_synced.summary_line, "Commit 9d04f4b · Synced 2026-12-09");
        assert_eq!(p_synced.primary_button_label, "Update Translators");
    }

    #[test]
    fn pipeline_order_caption_reflects_preference() {
        let default_cap = pipeline_order_caption(false);
        assert!(default_cap.contains("Built-in Rust HTML extractor → Optional Zotero"));
        let prefer_cap = pipeline_order_caption(true);
        assert!(prefer_cap.contains("Installed Zotero site translators → Built-in Rust"));
    }

    #[test]
    fn upstream_translators_url_passes_validation() {
        assert_eq!(
            zn_ui_theme::platform::validate_external_url(ZOTERO_TRANSLATORS_REPO_URL).ok(),
            Some(ZOTERO_TRANSLATORS_REPO_URL)
        );
    }
}
