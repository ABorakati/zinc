//! Quiet Paper modal dialog for "Find Reference Updates & Preprint → Published Upgrade".
//!
//! Displays live lookup progress, contributing scholarly source badges, a highlighted
//! Preprint → Journal Article upgrade banner when a published Version-of-Record is found,
//! interactive field-level diff checkboxes (`Current` → `Updated`), and batch review controls.

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px, relative,
};
use zn_ui_state::{
    ReferenceUpdateChangeKind, ReferenceUpdateEntry, ReferenceUpdateSession, UpdateCheckStatus,
};
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, icon, with_alpha};

use super::{OverlayHostView, dialog_description, dialog_title};

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        trimmed.to_owned()
    } else {
        let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn source_pill(label: &str, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .px(px(7.))
        .py(px(2.))
        .rounded_full()
        .border_1()
        .border_color(theme.border)
        .bg(theme.muted)
        .text_size(px(11. * theme.scale))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.muted_foreground)
        .child(SharedString::from(label.to_owned()))
}

fn change_badge(kind: ReferenceUpdateChangeKind, theme: &ThemeTokens) -> impl IntoElement {
    let (label, bg, border, fg) = match kind {
        ReferenceUpdateChangeKind::PreprintUpgrade => (
            zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpBadgeUpgrade),
            theme.primary_soft,
            theme.primary_line,
            theme.primary_deep,
        ),
        ReferenceUpdateChangeKind::Added => (
            zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneBadgeMissing),
            with_alpha(theme.success, 0.14),
            with_alpha(theme.success, 0.35),
            theme.success,
        ),
        ReferenceUpdateChangeKind::Updated => (
            zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpBadgeChanged),
            with_alpha(theme.amber, 0.14),
            with_alpha(theme.amber, 0.35),
            theme.amber,
        ),
    };
    div()
        .px(px(6.))
        .py(px(1.))
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(10.5 * theme.scale))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(label)
}

impl OverlayHostView {
    pub(crate) fn render_reference_update_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session = self.state.read(cx).reference_updates.clone();
        let Some(sess) = session else {
            return div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .w_full()
                .child(dialog_title(zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpdateTitle).as_ref(), theme))
                .child(dialog_description(zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpdateNoActive).as_ref(), theme))
                .child(
                    div().flex().flex_wrap().justify_end().child(
                        button(
                            "ref-updates-empty-close",
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonClose),
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
                )
                .into_any_element();
        };

        let mut root = div().flex().flex_col().gap(px(12.)).w_full();

        // Header row: title + batch pagination when > 1 item.
        let mut header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon("refresh-cw", 16., theme.primary))
                    .child(dialog_title(zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpdateTitle).as_ref(), theme)),
            );

        if sess.total > 1 {
            let counter = if sess.entries.is_empty() {
                zn_ui_theme::tf(
                    zn_i18n::MsgId::ChromeRefUpCheckingZero,
                    &[("total", zn_i18n::Arg::Int(sess.total as i64))],
                )
            } else {
                zn_ui_theme::tf(
                    zn_i18n::MsgId::ChromeRefUpItemOfTotal,
                    &[
                        ("current", zn_i18n::Arg::Int((sess.cursor + 1) as i64)),
                        ("total", zn_i18n::Arg::Int(sess.total as i64)),
                    ],
                )
            };
            let mut nav = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(counter)),
                );
            if sess.entries.len() > 1 {
                let has_prev = sess.has_prev();
                let has_next = sess.has_next();
                nav = nav
                    .child(
                        button(
                            "ref-updates-prev",
                            zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpdatePrev),
                            None,
                            ButtonVariant::Outline,
                            24.,
                            theme,
                        )
                        .when(!has_prev, |d| d.opacity(0.45).cursor_default())
                        .when(has_prev, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| {
                                this.state
                                    .update(cx, |st, cx| st.prev_reference_update_item(cx));
                            }))
                        }),
                    )
                    .child(
                        button(
                            "ref-updates-next-top",
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonNext),
                            None,
                            ButtonVariant::Outline,
                            24.,
                            theme,
                        )
                        .when(!has_next, |d| d.opacity(0.45).cursor_default())
                        .when(has_next, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| {
                                this.state
                                    .update(cx, |st, cx| st.next_reference_update_item(cx));
                            }))
                        }),
                    );
            }
            header = header.child(nav);
        }
        root = root.child(header);

        // Active lookup progress bar (shown while checking single or remaining batch items).
        if sess.active {
            let pct = if sess.total > 0 {
                (sess.completed as f32 / sess.total as f32).clamp(0.05, 1.0)
            } else {
                0.2
            };
            let status_line = if sess.total == 1 {
                zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpCheckingSources)
            } else {
                zn_ui_theme::tf(
                    zn_i18n::MsgId::ChromeRefUpCheckingItem,
                    &[
                        (
                            "current",
                            zn_i18n::Arg::Int((sess.completed + 1).min(sess.total) as i64),
                        ),
                        ("total", zn_i18n::Arg::Int(sess.total as i64)),
                    ],
                )
            };
            let mut progress_box = div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .p(px(10.))
                .rounded(px(theme.radius_lg))
                .border_1()
                .border_color(theme.border)
                .bg(theme.muted)
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(SharedString::from(status_line)),
                );
            if !sess.current_title.is_empty() {
                progress_box = progress_box.child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(truncate_preview(
                            &sess.current_title,
                            90,
                        ))),
                );
            }
            progress_box = progress_box.child(
                div()
                    .w_full()
                    .h(px(5.))
                    .rounded_full()
                    .bg(with_alpha(theme.border, 0.8))
                    .overflow_hidden()
                    .child(div().h_full().w(relative(pct)).bg(theme.primary)),
            );
            root = root.child(progress_box);
        }

        if let Some(entry) = sess.current_entry() {
            root = root.child(self.render_reference_update_entry(&sess, entry, theme, cx));
        } else if !sess.active {
            root = root.child(dialog_description(zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpdateNoItems).as_ref(), theme));
        }

        // Footer actions
        root = root.child(self.render_reference_update_footer(&sess, theme, cx));

        root.into_any_element()
    }

    fn render_reference_update_entry(
        &self,
        _sess: &ReferenceUpdateSession,
        entry: &ReferenceUpdateEntry,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut col = div().flex().flex_col().gap(px(10.)).w_full();

        // Item title + source badges row.
        let title_text = if entry.proposal.item_title.is_empty() {
            zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpUntitled).to_string()
        } else {
            truncate_preview(&entry.proposal.item_title, 110)
        };
        let mut meta_header = div().flex().flex_col().gap(px(6.)).child(
            div()
                .text_size(px(13. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(SharedString::from(title_text)),
        );
        if !entry.proposal.sources.is_empty() {
            let mut pills = div().flex().flex_wrap().items_center().gap(px(5.)).child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpdateSources)),
            );
            for src in &entry.proposal.sources {
                pills = pills.child(source_pill(src, theme));
            }
            meta_header = meta_header.child(pills);
        }
        col = col.child(meta_header);

        // Highlighted Preprint → Journal Article upgrade banner.
        if let Some(up) = entry.preprint_upgrade() {
            let from_desc = match up.preprint_id.as_deref() {
                Some(id) if !id.is_empty() => format!("{} ({id})", up.preprint_source),
                _ => up.preprint_source.clone(),
            };
            let detail = zn_ui_theme::tf(
                zn_i18n::MsgId::ChromeRefUpResolvedVia,
                &[
                    ("from_desc", zn_i18n::Arg::Text(&from_desc)),
                    ("doi", zn_i18n::Arg::Ltr(&up.published_doi)),
                    ("source", zn_i18n::Arg::Text(&up.resolved_via)),
                ],
            );
            col = col.child(
                div()
                    .id("ref-updates-preprint-banner")
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .p(px(10.))
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.primary_soft)
                    .child(div().mt(px(1.)).child(icon("sparkles", 16., theme.primary_deep)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .flex_1()
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.primary_deep)
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpdatePublishedFound)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(SharedString::from(detail)),
                            )
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpdatePreprintPreserved)),
                            ),
                    ),
            );
        }

        // Error / applied / up-to-date / not-found states.
        if let Some(ref err) = entry.error {
            col = col.child(
                div()
                    .p(px(10.))
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(with_alpha(theme.error, 0.35))
                    .bg(with_alpha(theme.error, 0.08))
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.error)
                    .child(SharedString::from(err.clone())),
            );
            return col.into_any_element();
        }

        if entry.applied {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .p(px(10.))
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(with_alpha(theme.success, 0.35))
                    .bg(with_alpha(theme.success, 0.1))
                    .child(icon("check-circle-2", 15., theme.success))
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.success)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpdateApplied)),
                    ),
            );
            return col.into_any_element();
        }

        if entry.diffs().is_empty() {
            let (icon_name, icon_color, msg) = match entry.proposal.status {
                UpdateCheckStatus::UpToDate => (
                    "check-circle-2",
                    theme.success,
                    zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpAlreadyCurrent),
                ),
                _ => (
                    "alert-circle",
                    theme.muted_foreground,
                    zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpNotFound),
                ),
            };
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .p(px(12.))
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .child(icon(icon_name, 15., icon_color))
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(msg),
                    ),
            );
            return col.into_any_element();
        }

        // Selection quick-controls bar.
        let selected_count = entry.selected_count();
        let total_diffs = entry.diffs().len();
        col = col.child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            button(
                                "ref-updates-select-all",
                                zn_ui_theme::tr(zn_i18n::MsgId::MenuSelectAll),
                                None,
                                ButtonVariant::Outline,
                                24.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state
                                    .update(cx, |st, cx| st.select_all_reference_update_fields(cx));
                            })),
                        )
                        .child(
                            button(
                                "ref-updates-fill-missing",
                                zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpdateFillMissing),
                                None,
                                ButtonVariant::Outline,
                                24.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |st, cx| {
                                    st.select_missing_only_reference_update_fields(cx)
                                });
                            })),
                        )
                        .child(
                            button(
                                "ref-updates-clear",
                                zn_ui_theme::tr(zn_i18n::MsgId::CommonClear),
                                None,
                                ButtonVariant::Ghost,
                                24.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state
                                    .update(cx, |st, cx| st.deselect_all_reference_update_fields(cx));
                            })),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tf(
                            zn_i18n::MsgId::ChromeRefUpFieldsSelected,
                            &[
                                ("selected", zn_i18n::Arg::Int(selected_count as i64)),
                                ("total", zn_i18n::Arg::Int(total_diffs as i64)),
                            ],
                        )),
                ),
        );

        // Scrollable field-by-field diff rows.
        let hover_bg = with_alpha(theme.primary, 0.05);
        let mut list = div()
            .id("ref-updates-diff-list")
            .occlude()
            .flex()
            .flex_col()
            .gap(px(4.))
            .max_h(px(340.))
            .overflow_y_scroll()
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .p(px(6.));

        for (idx, diff) in entry.diffs().iter().enumerate() {
            let checked = entry.is_field_selected(&diff.field);
            let field_key = diff.field.clone();

            let mut checkbox = div()
                .flex()
                .flex_none()
                .mt(px(2.))
                .size(px(16.))
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_sm))
                .border_1()
                .border_color(if checked { theme.primary } else { theme.input })
                .bg(if checked {
                    theme.primary
                } else {
                    theme.card
                });
            if checked {
                checkbox = checkbox.child(icon("check", 11., theme.primary_foreground));
            }

            let cur_display = if diff.current.is_empty() {
                zn_ui_theme::tr(zn_i18n::MsgId::BulkEmpty).to_string()
            } else {
                truncate_preview(&diff.current, 140)
            };
            let prop_display = truncate_preview(&diff.proposed, 180);

            let row_bg = if checked {
                with_alpha(theme.primary, 0.04)
            } else {
                theme.card
            };

            let row = div()
                .id(("ref-update-diff", idx))
                .flex()
                .items_start()
                .gap(px(10.))
                .px(px(8.))
                .py(px(7.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(if checked {
                    theme.primary_line
                } else {
                    theme.border_soft
                })
                .bg(row_bg)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let fk = field_key.clone();
                    this.state
                        .update(cx, |st, cx| st.toggle_reference_update_field(&fk, cx));
                }))
                .child(checkbox)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(12. * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(SharedString::from(diff.label.clone())),
                                )
                                .child(change_badge(diff.change_kind, theme)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .gap(px(8.))
                                .w_full()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .px(px(6.))
                                        .py(px(4.))
                                        .rounded(px(theme.radius_sm))
                                        .bg(theme.muted)
                                        .text_size(px(11.5 * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child(SharedString::from(cur_display)),
                                )
                                .child(
                                    div()
                                        .mt(px(4.))
                                        .flex_none()
                                        .child(icon("arrow-right", 12., theme.muted_foreground)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .px(px(6.))
                                        .py(px(4.))
                                        .rounded(px(theme.radius_sm))
                                        .bg(with_alpha(theme.success, 0.07))
                                        .border_1()
                                        .border_color(with_alpha(theme.success, 0.22))
                                        .text_size(px(11.5 * theme.scale))
                                        .text_color(theme.foreground)
                                        .child(SharedString::from(prop_display)),
                                ),
                        ),
                );
            list = list.child(row);
        }

        col = col.child(list);
        col.into_any_element()
    }

    fn render_reference_update_footer(
        &self,
        sess: &ReferenceUpdateSession,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current = sess.current_entry();
        let selected_count = current.map(ReferenceUpdateEntry::selected_count).unwrap_or(0);
        let can_apply_current = current
            .is_some_and(|e| !e.applied && e.error.is_none() && selected_count > 0);
        let pending_count = sess.pending_count();

        let mut left = div().flex().items_center().gap(px(6.));
        if sess.total > 1 {
            if current.is_some_and(ReferenceUpdateEntry::is_pending_review) {
                left = left.child(
                    button(
                        "ref-updates-skip",
                        if sess.has_next() {
                            zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpdateNextItem)
                        } else {
                            zn_ui_theme::tr(zn_i18n::MsgId::ChromeSkipBtn)
                        },
                        None,
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state
                            .update(cx, |st, cx| st.skip_current_reference_update(cx));
                    })),
                );
            } else if sess.has_next() {
                left = left.child(
                    button(
                        "ref-updates-next-footer",
                        zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpdateNextItem),
                        None,
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state
                            .update(cx, |st, cx| st.next_reference_update_item(cx));
                    })),
                );
            }
            if !sess.active && pending_count > 1 {
                left = left.child(
                    button(
                        "ref-updates-apply-all",
                        zn_ui_theme::tf(
                            zn_i18n::MsgId::ChromeRefUpApplyAll,
                            &[("count", zn_i18n::Arg::Int(pending_count as i64))],
                        ),
                        None,
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state
                            .update(cx, |st, cx| {
                                st.apply_all_reference_updates(cx);
                            });
                    })),
                );
            }
        }

        let apply_label = if selected_count > 0 {
            zn_ui_theme::tf(
                zn_i18n::MsgId::ChromeRefUpApplySelectedCount,
                &[("count", zn_i18n::Arg::Int(selected_count as i64))],
            )
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::ChromeRefUpApplySelected)
        };

        let mut right = div().flex().items_center().gap(px(8.)).child(
            button(
                "ref-updates-close",
                if sess.active {
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel)
                } else {
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonClose)
                },
                None,
                ButtonVariant::Outline,
                30.,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.state
                    .update(cx, |st, cx| st.close_reference_updates(cx));
            })),
        );

        if current.is_some_and(|e| e.has_changes() && !e.applied) {
            right = right.child(
                button(
                    "ref-updates-apply",
                    apply_label,
                    None,
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .when(!can_apply_current, |d| d.opacity(0.45).cursor_default())
                .when(can_apply_current, |d| {
                    d.on_click(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.apply_reference_updates(None, cx);
                        });
                    }))
                }),
            );
        }

        div()
            .mt(px(4.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(left)
            .child(right)
    }
}
