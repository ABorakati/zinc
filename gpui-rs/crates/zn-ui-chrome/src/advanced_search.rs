//! The Advanced Search / saved-search window: every Zotero field, the operators each kind
//! accepts, typed value pickers, the four search options, live results and saving.
//!
//! The window keeps its own state (`AdvancedSearchState`) so the overlay host only creates it
//! and renders it. The results come from the compiled SQL engine (`saved_search_full`), not
//! from filtering the loaded page in memory.

#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use gpui::{
    anchored, deferred, div, px, Anchor, AnyElement, AppContext, Context, Entity, FocusHandle,
    Focusable, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window,
};
use zn_ui_state::backend::saved_search_full::{self, SavedSearchPreview};
use zn_ui_state::{
    AppState, Collection, LibraryView, SavedSearchCondition, SavedSearchDef, SavedSearchOptions,
};
use zn_ui_theme::{
    button, icon, item_type_icon, toggle_switch, with_alpha, ButtonVariant, TextInputEvent,
    ThemeTokens, WhenExt, ZnTextInput,
};

use crate::OverlayHostView;

#[cfg(not(target_arch = "wasm32"))]
const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(180);

struct Row {
    field: String,
    operator: String,
    input: Entity<ZnTextInput>,
}

/// State of the Advanced Search window while it is open.
pub struct AdvancedSearchState {
    edit_key: Option<String>,
    save_prompt_open: bool,
    match_all: bool,
    options: SavedSearchOptions,
    rows: Vec<Row>,
    /// Which row has its field (true) or operator (false) picker open.
    expanded_picker: Option<(usize, bool)>,
    more_fields_open: bool,
    preview: SavedSearchPreview,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    preview_generation: u64,
    preview_loading: bool,
}

impl Default for AdvancedSearchState {
    fn default() -> Self {
        Self {
            edit_key: None,
            save_prompt_open: false,
            match_all: true,
            options: SavedSearchOptions::default(),
            rows: Vec::new(),
            expanded_picker: None,
            more_fields_open: false,
            preview: SavedSearchPreview::default(),
            preview_generation: 0,
            preview_loading: false,
        }
    }
}

impl AdvancedSearchState {
    /// Whether the Saved Search name box is currently visible.
    pub fn show_name_field(&self) -> bool {
        self.edit_key.is_some() || self.save_prompt_open
    }

    /// Focus handle for the first condition's value input, used when opening Advanced Search
    /// directly in run-first mode (without a name box).
    pub fn first_value_focus_handle(&self, cx: &Context<OverlayHostView>) -> Option<FocusHandle> {
        self.rows.first().map(|r| r.input.read(cx).focus_handle(cx))
    }
    fn conditions(&self, cx: &Context<OverlayHostView>) -> Vec<SavedSearchCondition> {
        self.rows
            .iter()
            .map(|row| SavedSearchCondition {
                field: row.field.clone(),
                operator: row.operator.clone(),
                value: row.input.read(cx).text().trim().to_owned(),
            })
            .collect()
    }

    fn refresh_preview(
        &mut self,
        state: &Entity<AppState>,
        cx: &mut Context<OverlayHostView>,
    ) {
        self.preview_generation = self.preview_generation.wrapping_add(1);
        let conditions = self.conditions(cx);
        let has_active = conditions.iter().any(|c| !c.value.trim().is_empty());
        if !has_active {
            self.preview = SavedSearchPreview::default();
            self.preview_loading = false;
            return;
        }
        let options = self.options;
        let match_all = self.match_all;

        #[cfg(not(target_arch = "wasm32"))]
        if state.read(cx).db_path_for_readonly().is_some() {
            let generation = self.preview_generation;
            self.preview_loading = true;
            cx.spawn(async move |this: WeakEntity<OverlayHostView>, cx: &mut AsyncApp| {
                cx.background_executor().timer(PREVIEW_DEBOUNCE).await;
                let _ = this.update(cx, |view, cx| {
                    if view.advanced_search.preview_generation != generation {
                        return;
                    }
                    view.advanced_search.preview = view
                        .state
                        .read(cx)
                        .preview_saved_search(match_all, &conditions, options, 100);
                    view.advanced_search.preview_loading = false;
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        self.preview = state
            .read(cx)
            .preview_saved_search(match_all, &conditions, options, 100);
        self.preview_loading = false;
    }

    fn suggested_name(&self, cx: &Context<OverlayHostView>) -> String {
        let Some(first) = self
            .conditions(cx)
            .into_iter()
            .find(|c| !c.value.trim().is_empty())
        else {
            return "Untitled Saved Search".to_owned();
        };
        let label = saved_search_full::field_label(&first.field);
        let operator = saved_search_full::operator_label(&first.operator);
        format!("{label} {operator} {}", first.value.trim())
            .chars()
            .take(60)
            .collect()
    }

    /// Apply the current conditions to the library view without saving a Saved Search.
    pub fn run(
        &mut self,
        state: &Entity<AppState>,
        cx: &mut Context<OverlayHostView>,
    ) {
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.preview_loading = false;
        let conditions = self.conditions(cx);
        let options = self.options;
        let match_all = self.match_all;
        state.update(cx, |st, cx| {
            st.open_dialog = None;
            st.run_saved_search_now(match_all, conditions, options, cx);
        });
        cx.notify();
    }

    /// Save (or update) the current conditions as a persistent Saved Search.
    pub fn save(
        &mut self,
        text: &str,
        state: &Entity<AppState>,
        cx: &mut Context<OverlayHostView>,
    ) {
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.preview_loading = false;
        let conditions = self.conditions(cx);
        let options = self.options;
        let match_all = self.match_all;
        let edit_key = self.edit_key.clone();
        let name = if text.trim().is_empty() {
            self.suggested_name(cx)
        } else {
            text.trim().to_owned()
        };
        state.update(cx, |st, cx| {
            st.open_dialog = None;
            st.save_saved_search_with_options(
                edit_key.as_deref(),
                &name,
                match_all,
                conditions,
                options,
                cx,
            );
        });
        cx.notify();
    }

    /// Submit from the name box or a value box: saves when editing or when the save section is
    /// open; otherwise runs the advanced search immediately without saving.
    pub fn submit(
        &mut self,
        text: &str,
        state: &Entity<AppState>,
        cx: &mut Context<OverlayHostView>,
    ) {
        if self.show_name_field() {
            self.save(text, state, cx);
        } else {
            self.run(state, cx);
        }
    }
}

fn make_row(
    field: &str,
    operator: &str,
    value: &str,
    cx: &mut Context<OverlayHostView>,
) -> Row {
    let canonical = saved_search_full::canonical_operator(operator)
        .or_else(|| saved_search_full::operators_for(field).first().copied())
        .unwrap_or(saved_search_full::Operator::Contains);
    let hint = saved_search_full::value_placeholder(
        saved_search_full::field_kind(field),
        canonical,
    );
    let operator = canonical.as_str().to_owned();
    let val = value.to_owned();
    let input = cx.new(move |cx| {
        let mut inp = ZnTextInput::new(hint, cx).with_bordered().with_font_size(12.5);
        if !val.is_empty() {
            inp.set_text(val, cx);
        }
        inp
    });
    cx.subscribe(&input, |this, _inp, event: &TextInputEvent, cx| {
        zn_ui_theme::hot_call(|| match event {
            TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
            TextInputEvent::Cancel => this.close_dialog(cx),
            TextInputEvent::Changed(_) => {
                this.advanced_search.refresh_preview(&this.state, cx);
                cx.notify();
            }
        })
    })
    .detach();
    Row {
        field: field.to_owned(),
        operator,
        input,
    }
}

/// Open the window for an advanced search, pre-populating any currently active ad-hoc filter.
pub fn open_new(
    st: &mut AdvancedSearchState,
    state: &Entity<AppState>,
    cx: &mut Context<OverlayHostView>,
) {
    let (active_adv, prompt_save) = {
        let app = state.read(cx);
        (
            app.active_advanced_search.clone(),
            app.saved_search_prompt_save,
        )
    };
    st.edit_key = None;
    st.save_prompt_open = prompt_save;
    st.expanded_picker = None;
    st.more_fields_open = false;
    st.preview = SavedSearchPreview::default();
    st.preview_loading = false;
    match active_adv {
        Some(adv) if !adv.conditions.is_empty() => {
            st.match_all = adv.match_all;
            st.options = adv.options;
            st.rows = adv
                .conditions
                .iter()
                .map(|c| make_row(&c.field, &c.operator, &c.value, cx))
                .collect();
        }
        _ => {
            st.match_all = true;
            st.options = SavedSearchOptions::default();
            st.rows = vec![make_row("title", "contains", "", cx)];
        }
    }
    st.refresh_preview(state, cx);
}

/// Open the window for the saved search `key` (a missing definition starts a fresh search).
pub fn open_edit(
    st: &mut AdvancedSearchState,
    key: &str,
    def: Option<SavedSearchDef>,
    state: &Entity<AppState>,
    cx: &mut Context<OverlayHostView>,
) {
    st.edit_key = Some(key.to_owned());
    st.save_prompt_open = true;
    st.expanded_picker = None;
    st.more_fields_open = false;
    st.preview = SavedSearchPreview::default();
    st.preview_loading = false;
    match def {
        Some(def) => {
            st.match_all = def.match_all;
            st.options = def.options;
            st.rows = if def.conditions.is_empty() {
                vec![make_row("title", "contains", "", cx)]
            } else {
                def.conditions
                    .iter()
                    .map(|c| make_row(&c.field, &c.operator, &c.value, cx))
                    .collect()
            };
        }
        None => {
            st.match_all = true;
            st.options = SavedSearchOptions::default();
            st.rows = vec![make_row("title", "contains", "", cx)];
        }
    }
    st.refresh_preview(state, cx);
}

/// The name to put in the name box when the window opens.
pub fn edit_name(def: Option<&SavedSearchDef>) -> String {
    def.map(|d| d.name.clone()).unwrap_or_default()
}

/// Choose a field for a row: keep a valid operator, clear the value and update the hint.
fn pick_field(this: &mut OverlayHostView, idx: usize, field: String, cx: &mut Context<OverlayHostView>) {
    let kind = saved_search_full::field_kind(&field);
    let operator = saved_search_full::operators_for(&field)
        .first()
        .copied()
        .unwrap_or(saved_search_full::Operator::Contains);
    let hint = saved_search_full::value_placeholder(kind, operator);
    if let Some(row) = this.advanced_search.rows.get_mut(idx) {
        row.field = field;
        row.operator = operator.as_str().to_owned();
        row.input.update(cx, |input, cx| {
            input.set_placeholder(hint, cx);
            input.set_text("", cx);
        });
    }
    this.advanced_search.expanded_picker = None;
    this.advanced_search.refresh_preview(&this.state, cx);
    cx.notify();
}

fn pick_operator(
    this: &mut OverlayHostView,
    idx: usize,
    operator: saved_search_full::Operator,
    cx: &mut Context<OverlayHostView>,
) {
    let hint = this
        .advanced_search
        .rows
        .get(idx)
        .map(|row| {
            saved_search_full::value_placeholder(
                saved_search_full::field_kind(&row.field),
                operator,
            )
        })
        .unwrap_or("Match value…");
    if let Some(row) = this.advanced_search.rows.get_mut(idx) {
        row.operator = operator.as_str().to_owned();
        row.input.update(cx, |input, cx| {
            input.set_placeholder(hint, cx);
            input.set_text("", cx);
        });
    }
    this.advanced_search.expanded_picker = None;
    this.advanced_search.refresh_preview(&this.state, cx);
    cx.notify();
}

fn set_row_value(
    this: &mut OverlayHostView,
    idx: usize,
    value: String,
    cx: &mut Context<OverlayHostView>,
) {
    if let Some(row) = this.advanced_search.rows.get(idx) {
        row.input.update(cx, |input, cx| input.set_text(value, cx));
    }
    this.advanced_search.refresh_preview(&this.state, cx);
    cx.notify();
}

fn open_result(this: &mut OverlayHostView, key: String, cx: &mut Context<OverlayHostView>) {
    this.state.update(cx, |st, cx| {
        st.open_dialog = None;
        st.set_view(LibraryView::MyLibrary, cx);
        st.select_item(key, 0, false, false, cx);
    });
}

fn dialog_title(title: &str, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .text_size(px(15. * theme.scale))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.popover_foreground)
        .child(SharedString::from(title.to_owned()))
}

fn name_field(label: &str, theme: &ThemeTokens, input: Entity<ZnTextInput>) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .w_full()
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child(SharedString::from(label.to_owned())),
        )
        .child(input)
}

fn chip(
    id: (&'static str, usize),
    label: String,
    active: bool,
    theme: &ThemeTokens,
    hover_border: Hsla,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex()
        .h(px(24.))
        .items_center()
        .rounded(px(5.))
        .border_1()
        .px(px(8.))
        .cursor_pointer()
        .when(active, |d| {
            d.bg(theme.primary_tint).border_color(theme.primary_line)
        })
        .when(!active, |d| {
            d.bg(theme.background)
                .border_color(theme.border)
                .hover(move |s| s.border_color(hover_border))
        })
        .on_click(on_click)
        .child(
            div()
                .max_w(px(190.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(11.5 * theme.scale))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active {
                    theme.primary_deep
                } else {
                    theme.secondary_foreground
                })
                .child(label),
        )
        .into_any_element()
}

fn toggle_row(
    id: &'static str,
    label: &'static str,
    checked: bool,
    theme: &ThemeTokens,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.popover_foreground)
                .child(label),
        )
        .child(toggle_switch(id, checked, theme).on_click(on_click))
}

fn scroll_box(
    id: &'static str,
    max_height: f32,
    children: Vec<AnyElement>,
) -> impl IntoElement {
    let mut boxed = div()
        .id(id)
        .occlude()
        .flex()
        .flex_wrap()
        .gap(px(4.))
        .w_full()
        .max_h(px(max_height))
        .overflow_y_scroll();
    for child in children {
        boxed = boxed.child(child);
    }
    boxed
}

/// The field picker of one row: the 14 base fields, then every schema field under
/// "More fields" (the list Zotero keeps behind that button).
fn field_picker(
    st: &AdvancedSearchState,
    idx: usize,
    theme: &ThemeTokens,
    hover_border: Hsla,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let current = st.rows[idx].field.clone();
    let mut base = div().flex().flex_wrap().gap(px(4.)).w_full();
    for (fidx, field) in saved_search_full::base_fields().iter().enumerate() {
        let active = current.eq_ignore_ascii_case(&field.id);
        let id = field.id.clone();
        base = base.child(chip(
            ("ss-fpick", idx * 64 + fidx),
            field.label.clone(),
            active,
            theme,
            hover_border,
            cx.listener(move |this, _, _, cx| {
                pick_field(this, idx, id.clone(), cx);
            }),
        ));
    }

    let more_open = st.more_fields_open;
    let mut block = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .w_full()
        .child(base)
        .child(
            div()
                .id(("ss-more-fields", idx))
                .flex()
                .h(px(22.))
                .items_center()
                .rounded(px(5.))
                .px(px(6.))
                .cursor_pointer()
                .hover(move |s| s.bg(with_alpha(theme.foreground, 0.05)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.advanced_search.more_fields_open = !this.advanced_search.more_fields_open;
                    cx.notify();
                }))
                .child(icon("chevron-down", 11., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(if more_open {
                            "Fewer fields"
                        } else {
                            "More fields…"
                        }),
                ),
        );

    if more_open {
        let mut more: Vec<AnyElement> = Vec::new();
        for (fidx, field) in saved_search_full::more_fields().iter().enumerate() {
            let active = current.eq_ignore_ascii_case(&field.id);
            let id = field.id.clone();
            more.push(chip(
                ("ss-mpick", idx * 256 + fidx),
                field.label.clone(),
                active,
                theme,
                hover_border,
                cx.listener(move |this, _, _, cx| {
                    pick_field(this, idx, id.clone(), cx);
                }),
            ));
        }
        block = block.child(scroll_box("ss-more-fields-list", 130., more));
    }
    block.into_any_element()
}

/// The operator picker of one row: only the operators its kind of field accepts.
fn operator_picker(
    st: &AdvancedSearchState,
    idx: usize,
    theme: &ThemeTokens,
    hover_border: Hsla,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let row = &st.rows[idx];
    let mut chips = div().flex().flex_wrap().gap(px(4.)).w_full();
    for (oidx, operator) in saved_search_full::operators_for(&row.field)
        .iter()
        .copied()
        .enumerate()
    {
        let active = row.operator == operator.as_str();
        chips = chips.child(chip(
            ("ss-opick", idx * 16 + oidx),
            saved_search_full::operator_label(operator.as_str()).to_owned(),
            active,
            theme,
            hover_border,
            cx.listener(move |this, _, _, cx| {
                pick_operator(this, idx, operator, cx);
            }),
        ));
    }
    chips.into_any_element()
}

/// Typed value controls for a row (pickers and per-kind hints), below the value box.
fn typed_controls(
    st: &AdvancedSearchState,
    idx: usize,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    hover_border: Hsla,
    cx: &mut Context<OverlayHostView>,
) -> Option<AnyElement> {
    let row = &st.rows[idx];
    let kind = saved_search_full::field_kind(&row.field);
    let operator = saved_search_full::canonical_operator(&row.operator);
    let current = row.input.read(cx).text().to_owned();

    if matches!(
        kind,
        saved_search_full::FieldKind::Date | saved_search_full::FieldKind::Datetime
    ) && operator == Some(saved_search_full::Operator::IsInTheLast)
    {
        // "3" in the box plus a unit chip, stored as "3 months".
        let (n, unit_now) = saved_search_full::parse_period(&current);
        let mut chips = div().flex().flex_wrap().items_center().gap(px(4.)).w_full();
        for (uidx, unit) in saved_search_full::PERIOD_UNITS.iter().copied().enumerate() {
            let active = unit_now == unit;
            let value = if n.is_empty() {
                String::new()
            } else {
                saved_search_full::period_value(&n, unit)
            };
            chips = chips.child(chip(
                ("ss-unit", idx * 8 + uidx),
                unit.to_owned(),
                active,
                theme,
                hover_border,
                cx.listener(move |this, _, _, cx| {
                    set_row_value(this, idx, value.clone(), cx);
                }),
            ));
        }
        return Some(chips.into_any_element());
    }

    let items: Vec<(String, String)> = match kind {
        saved_search_full::FieldKind::ItemType => saved_search_full::item_types(),
        saved_search_full::FieldKind::FileType => saved_search_full::file_types()
            .iter()
            .map(|(id, label)| ((*id).to_owned(), (*label).to_owned()))
            .collect(),
        saved_search_full::FieldKind::Collection => {
            let app = state.read(cx);
            flat_collections(&app.collections)
        }
        saved_search_full::FieldKind::Tag => tag_suggestions(state, cx, &current),
        _ => return None,
    };
    if items.is_empty() {
        return None;
    }
    let mut picked: Vec<AnyElement> = Vec::new();
    for (vindex, (value, label)) in items.into_iter().enumerate() {
        let active = current.eq_ignore_ascii_case(&value);
        picked.push(chip(
            ("ss-value", idx * 512 + vindex),
            label,
            active,
            theme,
            hover_border,
            cx.listener(move |this, _, _, cx| {
                set_row_value(this, idx, value.clone(), cx);
            }),
        ));
    }
    Some(scroll_box("ss-typed-values", 120., picked).into_any_element())
}

/// Collections flattened depth-first with their nesting, for the collection picker.
fn flat_collections(collections: &[Collection]) -> Vec<(String, String)> {
    use std::collections::HashMap as Map;
    let parents: Map<&str, Option<&str>> = collections
        .iter()
        .map(|c| (c.key.as_str(), c.parent_key.as_deref()))
        .collect();
    let depth = |key: &str| {
        let mut level = 0usize;
        let mut cur = parents.get(key).copied().flatten();
        while let Some(p) = cur {
            level += 1;
            if level > 32 {
                break;
            }
            cur = parents.get(p).copied().flatten();
        }
        level
    };
    collections
        .iter()
        .map(|c| {
            let d = depth(&c.key);
            (c.key.clone(), format!("{}{}", "· ".repeat(d), c.name))
        })
        .collect()
}

/// Tags whose name contains the typed text (at most six suggestions).
fn tag_suggestions(
    state: &Entity<AppState>,
    cx: &Context<OverlayHostView>,
    current: &str,
) -> Vec<(String, String)> {
    let needle = current.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    state
        .read(cx)
        .tags
        .iter()
        .map(|t| t.tag.clone())
        .filter(|tag| tag.to_lowercase().contains(&needle) && !tag.eq_ignore_ascii_case(current))
        .take(6)
        .map(|tag| (tag.clone(), tag))
        .collect()
}

fn results_block(
    st: &AdvancedSearchState,
    active_count: usize,
    theme: &ThemeTokens,
    hover_bg: Hsla,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let headline = if st.preview_loading && st.preview.items.is_empty() {
        "Searching…".to_owned()
    } else if let Some(error) = st.preview.error.as_deref() {
        error.to_owned()
    } else if active_count == 0 {
        "Enter a value to search".to_owned()
    } else if st.preview.total == 0 {
        "0 results".to_owned()
    } else if st.preview.total == 1 {
        "1 result".to_owned()
    } else if (st.preview.total as usize) > st.preview.items.len() {
        format!(
            "{} results (showing {})",
            st.preview.total,
            st.preview.items.len()
        )
    } else {
        format!("{} results", st.preview.total)
    };
    let failed = !st.preview_loading && st.preview.error.is_some();

    let mut rows = div()
        .id("ss-results")
        .occlude()
        .flex()
        .flex_col()
        .max_h(px(150.))
        .overflow_y_scroll()
        .when(st.preview_loading && !st.preview.items.is_empty(), |d| {
            d.opacity(0.55)
        });
    if st.preview_loading && st.preview.items.is_empty() {
        rows = rows.child(
            div()
                .p(px(6.))
                .child(zn_ui_theme::skeleton::list_rows(4, true, theme)),
        );
    } else {
        for (index, item) in st.preview.items.iter().enumerate() {
            let key = item.key.clone();
            let title = if item.title.trim().is_empty() {
                "(untitled)".to_owned()
            } else {
                item.title.clone()
            };
            let creators = item.creators_summary.clone();
            let year = item.year.map(|y| y.to_string()).unwrap_or_default();
            let icon_name = item_type_icon(&item.item_type);
            rows = rows.child(
                div()
                    .id(("ss-hit", index))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(5.))
                    .px(px(4.))
                    .py(px(2.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        open_result(this, key.clone(), cx);
                    }))
                    .child(icon(icon_name, 13., theme.muted_foreground))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .max_w(px(160.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(creators),
                    )
                    .child(
                        div()
                            .w(px(36.))
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(year),
                    ),
            );
        }
    }

    div()
        .flex()
        .flex_col()
        .rounded(px(8.))
        .border_1()
        .border_color(theme.border)
        .w_full()
        .overflow_hidden()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .border_b_1()
                .border_color(theme.border)
                .px(px(8.))
                .py(px(4.))
                .child(icon(
                    "search",
                    12.,
                    if failed {
                        theme.destructive
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(if failed {
                            theme.destructive
                        } else {
                            theme.muted_foreground
                        })
                        .child(headline),
                ),
        )
        .child(rows)
        .into_any_element()
}

/// Render the window. The overlay host calls this from its dialog arm.
pub fn render(
    st: &AdvancedSearchState,
    name_input: &Entity<ZnTextInput>,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let hover_bg = with_alpha(theme.foreground, 0.05);
    let hover_border = with_alpha(theme.primary, 0.5);
    let is_edit = st.edit_key.is_some();
    let active_count = st
        .conditions(cx)
        .iter()
        .filter(|c| !c.value.trim().is_empty())
        .count();

    let match_row = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .text_color(theme.popover_foreground)
                        .child("Match"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .rounded(px(7.))
                        .bg(theme.muted)
                        .p(px(2.))
                        .child(
                            div()
                                .id("ss-match-all")
                                .flex()
                                .h(px(24.))
                                .items_center()
                                .rounded(px(5.))
                                .px(px(10.))
                                .cursor_pointer()
                                .when(st.match_all, |d| {
                                    d.bg(theme.background).shadow(theme.sm_shadow())
                                })
                                .when(!st.match_all, |d| d.hover(move |s| s.bg(hover_bg)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.advanced_search.match_all = true;
                                    this.advanced_search.refresh_preview(&this.state, cx);
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .text_size(px(12. * theme.scale))
                                        .font_weight(if st.match_all {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(theme.foreground)
                                        .child("ALL"),
                                ),
                        )
                        .child(
                            div()
                                .id("ss-match-any")
                                .flex()
                                .h(px(24.))
                                .items_center()
                                .rounded(px(5.))
                                .px(px(10.))
                                .cursor_pointer()
                                .when(!st.match_all, |d| {
                                    d.bg(theme.background).shadow(theme.sm_shadow())
                                })
                                .when(st.match_all, |d| d.hover(move |s| s.bg(hover_bg)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.advanced_search.match_all = false;
                                    this.advanced_search.refresh_preview(&this.state, cx);
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .text_size(px(12. * theme.scale))
                                        .font_weight(if !st.match_all {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(theme.foreground)
                                        .child("ANY"),
                                ),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("of the following conditions:"),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .rounded_full()
                .border_1()
                .border_color(if active_count > 0 {
                    theme.primary_line
                } else {
                    theme.border_soft
                })
                .bg(if active_count > 0 {
                    theme.primary_tint
                } else {
                    theme.muted
                })
                .px(px(9.))
                .py(px(2.))
                .child(icon(
                    "search",
                    11.,
                    if active_count > 0 {
                        theme.primary
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if active_count > 0 {
                            theme.primary_deep
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(if active_count == 0 {
                            "Enter a value to preview".to_owned()
                        } else if st.preview_loading && st.preview.items.is_empty() {
                            "Searching…".to_owned()
                        } else if st.preview.total == 1 {
                            "1 matching item".to_owned()
                        } else {
                            format!("{} matching items", st.preview.total)
                        }),
                ),
        );

    let mut rows_list = div()
        .id("ss-rows-scroll")
        .occlude()
        .flex()
        .flex_col()
        .gap(px(6.))
        .max_h(px(240.))
        .overflow_y_scroll();

    let row_count = st.rows.len();
    for (idx, row) in st.rows.iter().enumerate() {
        let field_open = st.expanded_picker == Some((idx, true));
        let op_open = st.expanded_picker == Some((idx, false));
        let mut row_block = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .p(px(8.));

        let mut field_wrap = div().relative().flex_none().child(
            div()
                .id(("ss-row-field-btn", idx))
                .flex()
                .h(px(30.))
                .w(px(116.))
                .flex_none()
                .items_center()
                .justify_between()
                .gap(px(4.))
                .rounded(px(6.))
                .border_1()
                .px(px(8.))
                .cursor_pointer()
                .when(field_open, |d| {
                    d.bg(theme.primary_tint).border_color(theme.primary_line)
                })
                .when(!field_open, |d| {
                    d.bg(theme.background)
                        .border_color(theme.input)
                        .hover(move |s| s.border_color(hover_border))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.advanced_search.expanded_picker =
                        if this.advanced_search.expanded_picker == Some((idx, true)) {
                            None
                        } else {
                            Some((idx, true))
                        };
                    cx.notify();
                }))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(saved_search_full::field_label(&row.field)),
                )
                .child(icon("chevron-down", 12., theme.muted_foreground)),
        );
        if field_open {
            let picker = field_picker(st, idx, theme, hover_border, cx);
            let popover = div()
                .occlude()
                .w(px(300.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow(theme.raised_shadow())
                .p(px(8.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(picker);
            field_wrap = field_wrap.child(
                div().absolute().top_full().left_0().mt(px(4.)).child(
                    deferred(
                        anchored()
                            .anchor(Anchor::TopLeft)
                            .snap_to_window_with_margin(px(8.))
                            .child(popover),
                    )
                    .with_priority(1),
                ),
            );
        }

        let mut op_wrap = div().relative().flex_none().child(
            div()
                .id(("ss-row-op-btn", idx))
                .flex()
                .h(px(30.))
                .w(px(126.))
                .flex_none()
                .items_center()
                .justify_between()
                .gap(px(4.))
                .rounded(px(6.))
                .border_1()
                .px(px(8.))
                .cursor_pointer()
                .when(op_open, |d| {
                    d.bg(theme.primary_tint).border_color(theme.primary_line)
                })
                .when(!op_open, |d| {
                    d.bg(theme.background)
                        .border_color(theme.input)
                        .hover(move |s| s.border_color(hover_border))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.advanced_search.expanded_picker =
                        if this.advanced_search.expanded_picker == Some((idx, false)) {
                            None
                        } else {
                            Some((idx, false))
                        };
                    cx.notify();
                }))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.foreground)
                        .child(saved_search_full::operator_label(&row.operator).to_owned()),
                )
                .child(icon("chevron-down", 12., theme.muted_foreground)),
        );
        if op_open {
            let picker = operator_picker(st, idx, theme, hover_border, cx);
            let popover = div()
                .occlude()
                .w(px(220.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow(theme.raised_shadow())
                .p(px(8.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(picker);
            op_wrap = op_wrap.child(
                div().absolute().top_full().left_0().mt(px(4.)).child(
                    deferred(
                        anchored()
                            .anchor(Anchor::TopLeft)
                            .snap_to_window_with_margin(px(8.))
                            .child(popover),
                    )
                    .with_priority(1),
                ),
            );
        }

        let controls = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .w_full()
            // Field selector pill
            .child(field_wrap)
            // Operator selector pill
            .child(op_wrap)
            // Value text input
            .child(div().flex_1().min_w_0().child(row.input.clone()))
            // Remove row button
            .child(
                div()
                    .id(("ss-row-rm", idx))
                    .flex()
                    .size(px(28.))
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.input)
                    .bg(theme.background)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.advanced_search.expanded_picker = None;
                        if this.advanced_search.rows.len() > 1 {
                            this.advanced_search.rows.remove(idx);
                        } else if let Some(first) = this.advanced_search.rows.first_mut() {
                            first.field = "title".into();
                            first.operator = "contains".into();
                            first.input.update(cx, |input, cx| input.set_text("", cx));
                        }
                        this.advanced_search.refresh_preview(&this.state, cx);
                        cx.notify();
                    }))
                    .child(icon(
                        "minus",
                        13.,
                        if row_count > 1 {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        },
                    )),
            );

        row_block = row_block.child(controls);

        if let Some(extra) = typed_controls(st, idx, state, theme, hover_border, cx) {
            row_block = row_block.child(extra);
        }

        rows_list = rows_list.child(row_block);
    }

    let options_block = div()
        .flex()
        .gap(px(18.))
        .w_full()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .flex_1()
                .min_w_0()
                .child(toggle_row(
                    "ss-opt-parents",
                    "Include parent and child items of matches",
                    st.options.include_parents_and_children,
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.advanced_search.options.include_parents_and_children =
                            !this.advanced_search.options.include_parents_and_children;
                        this.advanced_search.refresh_preview(&this.state, cx);
                        cx.notify();
                    }),
                ))
                .child(toggle_row(
                    "ss-opt-top",
                    "Show only top-level items",
                    st.options.top_level_only,
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.advanced_search.options.top_level_only =
                            !this.advanced_search.options.top_level_only;
                        this.advanced_search.refresh_preview(&this.state, cx);
                        cx.notify();
                    }),
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .flex_1()
                .min_w_0()
                .child(toggle_row(
                    "ss-opt-subcollections",
                    "Search subcollections",
                    st.options.search_subcollections,
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.advanced_search.options.search_subcollections =
                            !this.advanced_search.options.search_subcollections;
                        this.advanced_search.refresh_preview(&this.state, cx);
                        cx.notify();
                    }),
                ))
                .child(toggle_row(
                    "ss-opt-trash",
                    "Include items in the trash",
                    st.options.include_trash,
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.advanced_search.options.include_trash =
                            !this.advanced_search.options.include_trash;
                        this.advanced_search.refresh_preview(&this.state, cx);
                        cx.notify();
                    }),
                )),
        );

    let results = results_block(st, active_count, theme, hover_bg, cx);
    let show_name = st.show_name_field();
    let has_active_adv = state.read(cx).active_advanced_search.is_some();

    let mut left_btns = div().flex().items_center().gap(px(6.)).child(
        button(
            "dialog-ss-add-cond",
            "Add condition",
            Some("plus"),
            ButtonVariant::Outline,
            28.,
            theme,
        )
        .debug_selector(|| "dialog-ss-add-cond".into())
        .on_click(cx.listener(|this, _, _, cx| {
            let row = make_row("title", "contains", "", cx);
            this.advanced_search.rows.push(row);
            this.advanced_search.expanded_picker = None;
            this.advanced_search.refresh_preview(&this.state, cx);
            cx.notify();
        })),
    );

    if is_edit {
        left_btns = left_btns.child(
            button(
                "dialog-ss-run",
                "Search",
                Some("search"),
                ButtonVariant::Outline,
                28.,
                theme,
            )
            .debug_selector(|| "dialog-ss-run".into())
            .on_click(cx.listener(|this, _, _, cx| {
                this.advanced_search.run(&this.state, cx);
            })),
        );
    } else if has_active_adv {
        left_btns = left_btns.child(
            button(
                "dialog-ss-reset",
                "Reset",
                Some("rotate-ccw"),
                ButtonVariant::Outline,
                28.,
                theme,
            )
            .debug_selector(|| "dialog-ss-reset".into())
            .on_click(cx.listener(|this, _, _, cx| {
                this.advanced_search.match_all = true;
                this.advanced_search.options = SavedSearchOptions::default();
                this.advanced_search.expanded_picker = None;
                this.advanced_search.more_fields_open = false;
                this.advanced_search.rows = vec![make_row("title", "contains", "", cx)];
                this.advanced_search.refresh_preview(&this.state, cx);
                cx.notify();
            })),
        );
    }

    let mut footer = div()
        .mt(px(4.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(left_btns);

    let mut right_btns = div().flex().items_center().gap(px(8.)).child(
        button(
            "dialog-ss-cancel",
            "Cancel",
            None,
            ButtonVariant::Outline,
            30.,
            theme,
        )
        .debug_selector(|| "dialog-ss-cancel".into())
        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
    );

    if is_edit {
        right_btns = right_btns
            .child(
                button(
                    "dialog-ss-save-new",
                    "Save as New",
                    Some("save"),
                    ButtonVariant::Outline,
                    30.,
                    theme,
                )
                .debug_selector(|| "dialog-ss-save-new".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    let conditions = this.advanced_search.conditions(cx);
                    let match_all = this.advanced_search.match_all;
                    let options = this.advanced_search.options;
                    let text = this.dialog_input.read(cx).text().trim().to_owned();
                    let name = if text.is_empty() {
                        this.advanced_search.suggested_name(cx)
                    } else {
                        text
                    };
                    this.state.update(cx, |st, cx| {
                        st.open_dialog = None;
                        st.save_saved_search_with_options(
                            None, &name, match_all, conditions, options, cx,
                        );
                    });
                })),
            )
            .child(
                button(
                    "dialog-ss-create",
                    "Save Changes",
                    Some("save"),
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .debug_selector(|| "dialog-ss-create".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    let text = this.dialog_input.read(cx).text().trim().to_owned();
                    this.advanced_search.save(&text, &this.state, cx);
                })),
            );
    } else if st.save_prompt_open {
        right_btns = right_btns
            .child(
                button(
                    "dialog-ss-run",
                    "Search",
                    Some("search"),
                    ButtonVariant::Outline,
                    30.,
                    theme,
                )
                .debug_selector(|| "dialog-ss-run".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.advanced_search.run(&this.state, cx);
                })),
            )
            .child(
                button(
                    "dialog-ss-create",
                    "Save Search",
                    Some("save"),
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .debug_selector(|| "dialog-ss-create".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    let text = this.dialog_input.read(cx).text().trim().to_owned();
                    this.advanced_search.save(&text, &this.state, cx);
                })),
            );
    } else {
        right_btns = right_btns
            .child(
                button(
                    "dialog-ss-save-toggle",
                    "Save Search…",
                    Some("save"),
                    ButtonVariant::Outline,
                    30.,
                    theme,
                )
                .debug_selector(|| "dialog-ss-save-toggle".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.advanced_search.save_prompt_open = true;
                    this.needs_input_focus = true;
                    cx.notify();
                })),
            )
            .child(
                button(
                    "dialog-ss-run",
                    "Search",
                    Some("search"),
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .debug_selector(|| "dialog-ss-run".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.advanced_search.run(&this.state, cx);
                })),
            );
    }

    footer = footer.child(right_btns);

    let mut content = div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .w_full()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                if this.advanced_search.expanded_picker.take().is_some() {
                    cx.notify();
                }
            }),
        )
        .child(dialog_title(
            if is_edit {
                "Edit Saved Search"
            } else {
                "Advanced Search"
            },
            theme,
        ));

    if show_name {
        content = content.child(name_field("Name", theme, name_input.clone()));
    }

    content
        .child(match_row)
        .child(rows_list)
        .child(options_block)
        .child(results)
        .child(footer)
        .into_any_element()
}
