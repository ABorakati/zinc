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
fn value_text(text: &str) -> &str {
    if text.is_empty() { "Empty" } else { text }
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
            "Choose a duplicate set above, or select two or more items and choose Merge Items…",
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
                        .child("No duplicate set selected"),
                )
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("Pick a set on the left to review its versions and merge them."),
                ),
        );
        rows.push(
            "Close",
            button(
                "dialog-dup-pane-close",
                "Close",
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
        let counts = format!("{} attachments · {} notes", item.attachments, item.notes);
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
                            .child(format!("{counts} · Added: {date} · {key}")),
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
                    .child("Master")
                    .into_any_element()
            } else {
                div()
                    .flex_none()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child("Keep")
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
                    .child(format!("{label} · master"))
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
                    .child("Merge Items"),
            )
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(
                        "Pick the version to keep. The other versions move to the Trash and pass \
                         their children, tags and collections to the kept version.",
                    ),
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
                    .child(format!("{} versions", session.items.len())),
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
                    .child("Oldest is kept by default"),
            );
        }
        col = col.child(details);

        rows.push(
            "MASTER ITEM (KEPT)",
            Self::heading("MASTER ITEM (KEPT)", &theme),
        );
        for (index, item) in session.items.iter().enumerate() {
            let label = format!("Keep {}", item.title);
            let is_master = item.key == session.master_key;
            let element = self.version_row(index, item, is_master, &theme, cx);
            rows.push(label, element);
        }
        if let Some(master) = master.as_ref() {
            rows.push(
                format!("Kept version: {}", master.title),
                Self::meta(format!("Kept version: {}", master.title), &theme),
            );
        }

        if session.fields.is_empty() {
            rows.push(
                "All metadata fields are identical",
                Self::meta("All metadata fields are identical", &theme),
            );
        } else {
            rows.push(
                format!(
                    "DIFFERING FIELDS ({}): CLICK A VALUE TO KEEP",
                    session.fields.len()
                ),
                Self::heading(
                    format!(
                        "DIFFERING FIELDS ({}): CLICK A VALUE TO KEEP",
                        session.fields.len()
                    ),
                    &theme,
                ),
            );
            for field in &session.fields {
                rows.push(
                    format!("Field {}", field.label),
                    Self::heading(format!("Field {}", field.label), &theme),
                );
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
                            "Empty".to_owned()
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
        rows.push(
            "Combined on merge",
            Self::heading("COMBINED ON MERGE", &theme),
        );
        rows.push(
            format!("Tags: {}", union.tags.len()),
            Self::meta(
                format!(
                    "Tags ({}): {}",
                    union.tags.len(),
                    if union.tags.is_empty() {
                        "None".to_owned()
                    } else {
                        union.tags.join(", ")
                    }
                ),
                &theme,
            ),
        );
        rows.push(
            format!("Collections: {}", union.collections.len()),
            Self::meta(
                format!(
                    "Collections ({}): {}",
                    union.collections.len(),
                    if union.collections.is_empty() {
                        "None".to_owned()
                    } else {
                        union.collections.join(", ")
                    }
                ),
                &theme,
            ),
        );
        rows.push(
            format!("Children: {}", union.children),
            Self::meta(
                format!(
                    "Notes and attachments ({}) move to the kept version",
                    union.children
                ),
                &theme,
            ),
        );
        rows.push(
            format!("Related: {}", union.related),
            Self::meta(
                format!("Related items: {} plus “replaces” links", union.related),
                &theme,
            ),
        );

        if !session.identical.is_empty() {
            rows.push(
                format!("Identical fields ({})", session.identical.len()),
                Self::heading(
                    format!("IDENTICAL FIELDS ({})", session.identical.len()),
                    &theme,
                ),
            );
            for (label, value) in &session.identical {
                rows.push(
                    format!("{label}: {value}"),
                    Self::meta(format!("{label}: {value}"), &theme),
                );
            }
        }

        rows.push(
            "Close",
            button(
                "dialog-dup-pane-cancel",
                "Close",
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
            "Not Duplicates",
            button(
                "dialog-dup-pane-not-duplicates",
                "Not Duplicates",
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
        rows.push(
            format!("Merge {} items", session.items.len()),
            button(
                "dialog-dup-pane-merge",
                format!("Merge {} items", session.items.len()),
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
