//! Duplicate merge pane: keep one master version, pick which version's value each
//! differing field keeps, then merge the set or mark it "Not Duplicates".
//!
//! The pane reads the loaded set from [`AppState::duplicate_merge`] and only calls
//! `AppState`; merging runs in `zn-ops` (`merge_duplicate_items`), so nothing is erased:
//! the other versions move to the Trash with their own data intact.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, Bounds, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Pixels, Render, StatefulInteractiveElement, Styled, Window,
};
use zn_ui_state::{AppState, DuplicateMergeSession};
use zn_ui_theme::{button, divider, icon, with_alpha, ButtonVariant, ThemeTokens};

/// Visible text of a field value, or `"Empty"` so an empty version can still be picked.
fn value_text(text: &str) -> gpui::SharedString {
    if text.is_empty() {
        zn_ui_theme::tr(zn_i18n::MsgId::BulkEmpty)
    } else {
        gpui::SharedString::from(text.to_owned())
    }
}

/// Short added date (`2026-04-12T10:00:00Z` -> `2026-04-12 10:00`).
fn short_date(iso: &str) -> String {
    if iso.is_empty() {
        return "—".into();
    }
    iso.replace('T', " ").chars().take(16).collect()
}

/// One row of the pane: its visible label (also the test handle) and, from the last
/// draw, where it was laid out so tests can click it.
#[derive(Default)]
struct RowList {
    labels: Vec<String>,
    children: Vec<AnyElement>,
}

impl RowList {
    fn push(&mut self, label: impl Into<String>, element: impl IntoElement) {
        self.labels.push(label.into());
        self.children.push(element.into_any_element());
    }
}

pub struct DuplicatesMergePane {
    state: Entity<AppState>,
    /// Labels of the drawn rows, in draw order.
    rows: Rc<RefCell<Vec<String>>>,
    /// Measured bounds of the drawn rows, in the same order (tests only).
    row_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
}

impl DuplicatesMergePane {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |this, _, cx| {
            zn_ui_theme::hot_call(|| {
                this.row_bounds.borrow_mut().clear();
                cx.notify();
            });
        })
        .detach();
        Self {
            state,
            rows: Rc::new(RefCell::new(Vec::new())),
            row_bounds: Rc::new(RefCell::new(Vec::new())),
        }
    }

    /// The set currently loaded in the pane, if any (the pane draws its snapshot).
    pub fn session(&self, cx: &gpui::App) -> Option<DuplicateMergeSession> {
        self.state.read(cx).duplicate_merge.clone()
    }

    /// Visible labels of the rows drawn last, in draw order (tests only).
    pub fn test_rendered_rows(&self) -> Vec<String> {
        self.rows.borrow().clone()
    }

    /// Bounds of the row whose label is `label` from the last draw (tests only).
    pub fn test_row_bounds(&self, label: &str) -> Option<Bounds<Pixels>> {
        let index = self.rows.borrow().iter().position(|r| r == label)?;
        self.row_bounds.borrow().get(index).copied()
    }

    fn heading(text: impl Into<String>, theme: &ThemeTokens) -> AnyElement {
        div()
            .mt(px(6.))
            .w_full()
            .text_size(px(11. * theme.scale))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.muted_foreground)
            .child(text.into())
            .into_any_element()
    }

    fn meta(text: impl Into<String>, theme: &ThemeTokens) -> AnyElement {
        div()
            .w_full()
            .px(px(2.))
            .text_size(px(11. * theme.scale))
            .text_color(theme.muted_foreground)
            .child(text.into())
            .into_any_element()
    }

    fn empty_state(&self, theme: &ThemeTokens, rows: &mut RowList, cx: &mut Context<Self>) {
        rows.push(
            zn_ui_theme::tr(zn_i18n::MsgId::DupPaneEmptyHint),
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .w_full()
                .rounded(px(theme.radius_lg))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.muted)
                .py(px(20.))
                .px(px(16.))
                .child(icon("git-merge", 22., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeDupNoSetSelected)),
                )
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeDupPickLeft)),
                ),
        );
        rows.push(
            "Close",
            button(
                "dialog-dup-pane-close",
                zn_ui_theme::tr(zn_i18n::MsgId::CommonClose),
                None,
                ButtonVariant::Primary,
                30.,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| st.close_duplicate_merge(cx));
            })),
        );
    }

    fn version_row(
        &self,
        index: usize,
        item: &zn_ui_state::DuplicateMergeItem,
        is_master: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = item.key.clone();
        let click_key = key.clone();
        let title = item.title.clone();
        let date = short_date(&item.date_added);
        let counts = zn_ui_theme::tf(
            zn_i18n::MsgId::DupPaneCounts,
            &[
                ("attachments", zn_i18n::Arg::Int(item.attachments as i64)),
                ("notes", zn_i18n::Arg::Int(item.notes as i64)),
            ],
        );
        let hover_bg = with_alpha(theme.foreground, 0.04);
        let row = div()
            .id(("dup-pane-version", index))
            .flex()
            .items_center()
            .gap(px(10.))
            .w_full()
            .rounded(px(theme.radius_md))
            .border_1()
            .px(px(10.))
            .py(px(8.))
            .cursor_pointer()
            .when(is_master, |d| {
                d.bg(theme.primary_tint).border_color(theme.primary_line)
            })
            .when(!is_master, |d| {
                d.bg(theme.background)
                    .border_color(theme.border)
                    .hover(move |s| s.bg(hover_bg))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.state
                    .update(cx, |st, cx| st.pick_duplicate_master(&click_key, cx));
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tf(
                                zn_i18n::MsgId::DupPaneItemMeta,
                                &[
                                    ("counts", zn_i18n::Arg::Text(counts.as_ref())),
                                    ("date", zn_i18n::Arg::Ltr(&date)),
                                    ("key", zn_i18n::Arg::Ltr(&key)),
                                ],
                            )),
                    ),
            )
            .child(if is_master {
                div()
                    .flex_none()
                    .rounded_full()
                    .bg(theme.primary)
                    .px(px(8.))
                    .py(px(2.))
                    .text_size(px(10.5 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.primary_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeDupMaster))
                    .into_any_element()
            } else {
                div()
                    .flex_none()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeDupKeep))
                    .into_any_element()
            });
        row.into_any_element()
    }

    fn value_row(
        &self,
        index: usize,
        field: &str,
        label: &str,
        value_key: &str,
        text: &str,
        is_master: bool,
        chosen: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let field_owned = field.to_owned();
        let key = value_key.to_owned();
        let hover_bg = with_alpha(theme.foreground, 0.04);
        div()
            .id(("dup-pane-value", index))
            .flex()
            .items_center()
            .gap(px(8.))
            .w_full()
            .rounded(px(theme.radius_md))
            .px(px(10.))
            .py(px(6.))
            .cursor_pointer()
            .when(chosen, |d| {
                d.bg(theme.primary_tint)
                    .border_1()
                    .border_color(theme.primary_line)
            })
            .when(!chosen, |d| {
                d.bg(theme.background)
                    .border_1()
                    .border_color(theme.border_soft)
                    .hover(move |s| s.bg(hover_bg))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                let field = field_owned.clone();
                let key = key.clone();
                this.state
                    .update(cx, |st, cx| st.pick_duplicate_value(&field, &key, cx));
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_size(px(11.5 * theme.scale))
                    .when(chosen, |d| {
                        d.font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                    })
                    .when(!chosen, |d| d.text_color(theme.foreground))
                    .child(value_text(text).to_owned()),
            )
            .child(if is_master {
                div()
                    .flex_none()
                    .text_size(px(10.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tf(
                        zn_i18n::MsgId::DupPaneMasterSuffix,
                        &[("label", zn_i18n::Arg::Text(label))],
                    ))
                    .into_any_element()
            } else {
                div()
                    .flex_none()
                    .text_size(px(10.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(label.to_owned())
                    .into_any_element()
            })
            .child(if chosen {
                icon("check", 14., theme.primary).into_any_element()
            } else {
                div().w(px(14.)).into_any_element()
            })
            .into_any_element()
    }
}

impl Render for DuplicatesMergePane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>().clone();
        let session = {
            let st = self.state.read(cx);
            st.duplicate_merge.clone()
        };
        let mut rows = RowList::default();

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .w_full()
            .child(
                div()
                    .text_size(px(15. * theme.scale))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeMergeItemsTitle)),
            )
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeDupKeepVersionHelp)),
            );

        let Some(session) = session else {
            self.empty_state(&theme, &mut rows, cx);
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .w_full()
                    .children(rows.children)
                    .on_children_prepainted({
                        let bounds = Rc::clone(&self.row_bounds);
                        move |measured, _window, _cx| {
                            *bounds.borrow_mut() = measured;
                        }
                    }),
            );
            *self.rows.borrow_mut() = rows.labels;
            return col;
        };

        let master = session.master_item().cloned();
        let mut details = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .w_full()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(13. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(session.title()),
            )
            .child(
                div()
                    .flex_none()
                    .rounded_full()
                    .bg(theme.muted)
                    .px(px(7.))
                    .py(px(2.))
                    .text_size(px(10.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tp(
                        zn_i18n::MsgId::ChromeDupVersions,
                        session.items.len() as i64,
                        &[("count", zn_i18n::Arg::Int(session.items.len() as i64))],
                    )),
            );
        if session.items.len() > 1
            && session
                .items
                .first()
                .is_some_and(|i| i.key == session.master_key)
        {
            details = details.child(
                div()
                    .flex_none()
                    .rounded_full()
                    .bg(theme.muted)
                    .px(px(7.))
                    .py(px(2.))
                    .text_size(px(10.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeDupOldestDefault)),
            );
        }
        col = col.child(details);

        rows.push(
            zn_ui_theme::tr(zn_i18n::MsgId::DupPaneMasterHeading),
            Self::heading(zn_ui_theme::tr(zn_i18n::MsgId::DupPaneMasterHeading), &theme),
        );
        for (index, item) in session.items.iter().enumerate() {
            let label = zn_ui_theme::tf(
                zn_i18n::MsgId::DupPaneKeepVersion,
                &[("title", zn_i18n::Arg::Text(&item.title))],
            );
            let is_master = item.key == session.master_key;
            let element = self.version_row(index, item, is_master, &theme, cx);
            rows.push(label, element);
        }
        if let Some(master) = master.as_ref() {
            let kept = zn_ui_theme::tf(
                zn_i18n::MsgId::DupPaneKeptVersion,
                &[("title", zn_i18n::Arg::Text(&master.title))],
            );
            rows.push(kept.clone(), Self::meta(kept, &theme));
        }

        if session.fields.is_empty() {
            let ident = zn_ui_theme::tr(zn_i18n::MsgId::DupPaneAllIdentical);
            rows.push(ident.clone(), Self::meta(ident, &theme));
        } else {
            let diff_hdr = zn_ui_theme::tf(
                zn_i18n::MsgId::DupPaneDifferingHeading,
                &[("count", zn_i18n::Arg::Int(session.fields.len() as i64))],
            );
            rows.push(diff_hdr.clone(), Self::heading(diff_hdr, &theme));
            for field in &session.fields {
                let fld_hdr = zn_ui_theme::tf(
                    zn_i18n::MsgId::DupPaneFieldHeading,
                    &[("label", zn_i18n::Arg::Text(&field.label))],
                );
                rows.push(fld_hdr.clone(), Self::heading(fld_hdr, &theme));
                let chosen_key = session
                    .choice_for(&field.field)
                    .unwrap_or(session.master_key.as_str())
                    .to_owned();
                for value in &field.values {
                    let item = session.items.iter().find(|i| i.key == value.key);
                    let label = item
                        .map(|i| i.title.clone())
                        .unwrap_or_else(|| value.key.clone());
                    let row_label = format!(
                        "{}: {}",
                        field.label,
                        if value.text.is_empty() {
                            zn_ui_theme::tr(zn_i18n::MsgId::BulkEmpty).to_string()
                        } else {
                            value.text.clone()
                        }
                    );
                    let chosen = value.key == chosen_key;
                    let is_master = value.key == session.master_key;
                    let element = self.value_row(
                        rows.labels.len(),
                        &field.field,
                        &label,
                        &value.key,
                        &value.text,
                        is_master,
                        chosen,
                        &theme,
                        cx,
                    );
                    rows.push(row_label, element);
                }
            }
        }

        let union = &session.union;
        let combined_hdr = zn_ui_theme::tr(zn_i18n::MsgId::DupPaneCombinedHeading);
        rows.push(combined_hdr.clone(), Self::heading(combined_hdr, &theme));
        let none_lbl = zn_ui_theme::tr(zn_i18n::MsgId::GroupNone);
        let tags_joined = if union.tags.is_empty() {
            none_lbl.to_string()
        } else {
            union.tags.join(", ")
        };
        let tags_text = zn_ui_theme::tf(
            zn_i18n::MsgId::DupPaneTagsList,
            &[
                ("count", zn_i18n::Arg::Int(union.tags.len() as i64)),
                ("list", zn_i18n::Arg::Text(&tags_joined)),
            ],
        );
        rows.push(tags_text.clone(), Self::meta(tags_text, &theme));
        let cols_joined = if union.collections.is_empty() {
            none_lbl.to_string()
        } else {
            union.collections.join(", ")
        };
        let cols_text = zn_ui_theme::tf(
            zn_i18n::MsgId::DupPaneCollectionsList,
            &[
                ("count", zn_i18n::Arg::Int(union.collections.len() as i64)),
                ("list", zn_i18n::Arg::Text(&cols_joined)),
            ],
        );
        rows.push(cols_text.clone(), Self::meta(cols_text, &theme));
        let children_text = zn_ui_theme::tf(
            zn_i18n::MsgId::DupPaneChildrenMove,
            &[("count", zn_i18n::Arg::Int(union.children as i64))],
        );
        rows.push(children_text.clone(), Self::meta(children_text, &theme));
        let related_text = zn_ui_theme::tf(
            zn_i18n::MsgId::DupPaneRelatedMove,
            &[("count", zn_i18n::Arg::Int(union.related as i64))],
        );
        rows.push(related_text.clone(), Self::meta(related_text, &theme));

        if !session.identical.is_empty() {
            let ident_hdr = zn_ui_theme::tf(
                zn_i18n::MsgId::DupPaneIdenticalHeading,
                &[("count", zn_i18n::Arg::Int(session.identical.len() as i64))],
            );
            rows.push(ident_hdr.clone(), Self::heading(ident_hdr, &theme));
            for (label, value) in &session.identical {
                rows.push(
                    format!("{label}: {value}"),
                    Self::meta(format!("{label}: {value}"), &theme),
                );
            }
        }

        rows.push(
            zn_ui_theme::tr(zn_i18n::MsgId::CommonClose),
            button(
                "dialog-dup-pane-cancel",
                zn_ui_theme::tr(zn_i18n::MsgId::CommonClose),
                None,
                ButtonVariant::Outline,
                30.,
                &theme,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| st.close_duplicate_merge(cx));
            })),
        );
        rows.push(
            zn_ui_theme::tr(zn_i18n::MsgId::ChromeNotDuplicates),
            button(
                "dialog-dup-pane-not-duplicates",
                zn_ui_theme::tr(zn_i18n::MsgId::ChromeNotDuplicates),
                None,
                ButtonVariant::Outline,
                30.,
                &theme,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    st.mark_duplicate_set_not_duplicates(cx);
                });
            })),
        );
        let merge_lbl = zn_ui_theme::tf(
            zn_i18n::MsgId::DupPaneMergeBtn,
            &[("count", zn_i18n::Arg::Int(session.items.len() as i64))],
        );
        rows.push(
            merge_lbl.clone(),
            button(
                "dialog-dup-pane-merge",
                merge_lbl,
                Some("git-merge"),
                ButtonVariant::Primary,
                30.,
                &theme,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.state
                    .update(cx, |st, cx| st.merge_duplicate_items_now(cx));
            })),
        );

        rows.push("Divider", div().w_full().py(px(2.)).child(divider(&theme)));

        col = col.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .children(rows.children)
                .on_children_prepainted({
                    let bounds = Rc::clone(&self.row_bounds);
                    move |measured, _window, _cx| {
                        *bounds.borrow_mut() = measured;
                    }
                }),
        );
        *self.rows.borrow_mut() = rows.labels;
        col
    }
}
