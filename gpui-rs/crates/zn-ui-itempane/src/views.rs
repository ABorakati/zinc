use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use gpui::{
    Context, Div, EntityId, Focusable, FontWeight, KeyDownEvent, MouseButton, SharedString, div,
    prelude::*, px,
};
use zn_i18n::{Arg, MsgId};
use zn_ui_state::{
    ActiveDialog, AppState, BulkFieldEditMode, CitationCopy, Collection, ItemDetail, ItemSummary,
    LibraryView, MenuAction, SharedFieldValue,
};
use zn_ui_theme::bidi::{auto_bidi, is_rtl};
use zn_ui_theme::{
    ButtonVariant, ThemeTokens, button, collection_folder_color, format_number, icon, icon_button,
    item_type_icon, item_type_label, parse_hex_color, tf, tr, with_alpha,
};

use crate::note_session::note_html_from_source;
use crate::rich_note::{NoteRenderStyle, render_note_html};
use crate::header::{item_copy_menu_items, note_more_button};
use crate::util::{collection_path, data_str, first_note_title};
use crate::note_toolbar::render_note_toolbar;
use crate::{ItemPaneView, NoteColorPanel, NoteFormatAction, NoteViewMode};

const HIGHLIGHT_SWATCHES: &[(MsgId, &str)] = &[
    (MsgId::ColorYellow, "#ffd400"),
    (MsgId::ColorGreen, "#5fb236"),
    (MsgId::ColorBlue, "#2ea8e5"),
    (MsgId::ColorPink, "#e56eee"),
];

const TEXT_SWATCHES: &[(MsgId, &str)] = &[
    (MsgId::AdvSearchAnnotInk, "#23221F"),
    (MsgId::ColorBlue, "#2B5FA8"),
    (MsgId::ColorTeal, "#1F7A62"),
    (MsgId::ColorCrimson, "#C0532E"),
    (MsgId::ColorViolet, "#6A4FC8"),
];

/// What a section panel shows when there is no single regular item to show it for.
pub fn render_section_panel_hint(
    section: zn_ui_state::ItemSection,
    several_selected: bool,
    theme: &ThemeTokens,
) -> Div {
    let sec_lower = section.label().to_lowercase();
    let text = if several_selected {
        tf(
            MsgId::ItemPaneSelectOneToSee,
            &[("section", Arg::Text(&sec_lower))],
        )
    } else {
        tf(
            MsgId::ItemPaneSelectItemToSee,
            &[("section", Arg::Text(&sec_lower))],
        )
    };
    div()
        .flex()
        .flex_col()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .p(px(20.))
        .child(icon(section.icon(), 20., theme.muted_foreground))
        .child(
            div()
                .text_size(px(12.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child(text),
        )
}

pub fn render_empty_state(theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_col()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .p(px(24.))
        .child(
            div()
                .opacity(0.4)
                .child(icon("file-text", 40., theme.muted_foreground)),
        )
        .child(
            div()
                .text_size(px(13. * theme.scale))
                .text_color(theme.muted_foreground)
                .text_center()
                .child(tr(MsgId::ItemPaneEmptyTitle)),
        )
}

// ---------------------------------------------------------------------------
// Native Zotero-Schema Rich Note Editor Box (Rich / Split / Source + Toolbar)
// ---------------------------------------------------------------------------

pub fn render_note_editor_box(
    view: &ItemPaneView,
    note_key: &str,
    note_html: &str,
    parent_item_key: &str,
    show_close: bool,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let view_mode = view.note_view_mode;
    let is_editing = view.is_note_editing();
    let is_split = view_mode == NoteViewMode::Split;
    let color_panel = view.note_color_panel;
    // "Edit notes natively": two modes only (View / Edit), and the rich editor replaces the source box.
    let native_mode = view.native_setting_on(cx);
    let native_editor = if native_mode && view.native_editing(note_key) {
        view.note_session.editor.clone()
    } else {
        None
    };

    let key_for_rich = note_key.to_owned();
    let key_for_split = note_key.to_owned();
    let key_for_source = note_key.to_owned();
    let html_for_split = note_html.to_owned();
    let html_for_source = note_html.to_owned();

    let cite_token = {
        let st = view.state.read(cx);
        st.selected_detail
            .as_ref()
            .map(|det| st.compute_citekey(det))
            .filter(|key| !key.is_empty())
            .map(|key| format!("[@{key}]"))
    };

    // Rich / Split / Source segmented switcher
    let mode_toggle = div()
        .flex()
        .items_center()
        .rounded(px(theme.radius_md))
        .bg(theme.muted)
        .p(px(2.))
        .gap(px(2.))
        .child(
            div()
                .id(SharedString::from(format!("ip-note-mode-rich-{key_for_rich}")))
                .flex()
                .h(px(theme.fixed_height(20.)))
                .items_center()
                .gap(px(4.))
                .rounded(px(theme.radius_sm))
                .px(px(7.))
                .cursor_pointer()
                .when(view_mode == NoteViewMode::Rich, |d| d.bg(theme.background))
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    if this.is_note_editing() {
                        this.save_active_note(cx);
                    }
                    this.note_view_mode = NoteViewMode::Rich;
                    this.note_color_panel = NoteColorPanel::None;
                    cx.notify();
                }))
                .child(icon(
                    "eye",
                    11.,
                    if view_mode == NoteViewMode::Rich {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(if view_mode == NoteViewMode::Rich {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(if native_mode {
                                zn_ui_theme::tr(zn_i18n::MsgId::ListMenuViewHeading)
                            } else {
                                zn_ui_theme::tr(zn_i18n::MsgId::NoteModeRich)
                            }),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("ip-note-mode-split-{note_key}")))
                .flex()
                .h(px(theme.fixed_height(20.)))
                .items_center()
                .gap(px(4.))
                .rounded(px(theme.radius_sm))
                .px(px(7.))
                .cursor_pointer()
                .when(is_split, |d| d.bg(theme.background))
                .on_click(cx.listener(move |this, _ev, window, cx| {
                    this.open_note_with_mode(
                        &key_for_split,
                        &html_for_split,
                        NoteViewMode::Split,
                        window,
                        cx,
                    );
                }))
                .child(icon(
                    if native_mode { "pencil" } else { "columns-2" },
                    11.,
                    if is_split {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(if is_split {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(if native_mode {
                                zn_ui_theme::tr(zn_i18n::MsgId::CommonEdit)
                            } else {
                                zn_ui_theme::tr(zn_i18n::MsgId::NoteModeSplit)
                            }),
                ),
        )
        .when(!native_mode, |toggle| toggle.child(
            div()
                .id(SharedString::from(format!("ip-note-mode-source-{note_key}")))
                .flex()
                .h(px(theme.fixed_height(20.)))
                .items_center()
                .gap(px(4.))
                .rounded(px(theme.radius_sm))
                .px(px(7.))
                .cursor_pointer()
                .when(view_mode == NoteViewMode::Source, |d| {
                    d.bg(theme.background)
                })
                .on_click(cx.listener(move |this, _ev, window, cx| {
                    this.open_note_with_mode(
                        &key_for_source,
                        &html_for_source,
                        NoteViewMode::Source,
                        window,
                        cx,
                    );
                }))
                .child(icon(
                    "code",
                    11.,
                    if view_mode == NoteViewMode::Source {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(if view_mode == NoteViewMode::Source {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::NoteModeSource)),
                ),
        ));

    let save_btn = if is_editing {
        Some(
            div()
                .id(SharedString::from(format!("ip-note-save-{note_key}")))
                .flex()
                .h(px(theme.fixed_height(22.)))
                .items_center()
                .rounded(px(theme.radius_sm))
                .bg(theme.primary)
                .px(px(8.))
                .cursor_pointer()
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.save_active_note(cx);
                    this.note_view_mode = NoteViewMode::Rich;
                    this.note_color_panel = NoteColorPanel::None;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonSave)),
                ),
        )
    } else {
        None
    };

    let close_btn = if show_close {
        let hover_bg = theme.accent;
        Some(
            div()
                .id(SharedString::from(format!("ip-note-close-{note_key}")))
                .flex()
                .h(px(theme.fixed_height(22.)))
                .items_center()
                .gap(px(3.))
                .rounded(px(theme.radius_sm))
                .px(px(6.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    if this.is_note_editing() {
                        this.save_active_note(cx);
                    }
                    this.open_note_key = None;
                    this.note_view_mode = NoteViewMode::Rich;
                    this.note_color_panel = NoteColorPanel::None;
                    this.state.update(cx, |s, cx| {
                        s.editing_note_key = None;
                        cx.notify();
                    });
                }))
                .child(icon("x", 12., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonClose)),
                ),
        )
    } else {
        None
    };

    let toolbar = div()
        .flex()
        .h(px(32.))
        .w_full()
        .items_center()
        .gap(px(6.))
        .px(px(8.))
        .bg(with_alpha(theme.muted, 0.7))
        .border_b_1()
        .border_color(theme.border)
        .child(mode_toggle)
        .child(div().flex_1())
        .when_some(save_btn, |bar, el| bar.child(el))
        .when_some(close_btn, |bar, el| bar.child(el));

    // Full Quiet Paper rich formatting toolbar (Split & Source modes)
    let fmt_bar = if native_mode && is_editing {
        native_editor
            .as_ref()
            .map(|_| render_note_toolbar(view, note_key, theme, cx))
    } else if is_editing {
        let fmt_btns: &[(&str, SharedString, &str, NoteFormatAction)] = &[
            ("h1", SharedString::from("H1"), "heading-1", NoteFormatAction::H1),
            ("h2", SharedString::from("H2"), "heading-2", NoteFormatAction::H2),
            ("bold", SharedString::from("B"), "bold", NoteFormatAction::Bold),
            ("italic", SharedString::from("I"), "italic", NoteFormatAction::Italic),
            ("underline", SharedString::from("U"), "underline", NoteFormatAction::Underline),
            ("strike", SharedString::from("S"), "strikethrough", NoteFormatAction::Strike),
            ("ul", tr(MsgId::NoteBtnBullets), "list", NoteFormatAction::BulletList),
            ("ol", tr(MsgId::NoteBtnNumbered), "list-ordered", NoteFormatAction::OrderedList),
            ("quote", tr(MsgId::NoteBtnQuote), "quote", NoteFormatAction::Quote),
            ("code", tr(MsgId::PluginViewCode), "code", NoteFormatAction::Code),
            ("table", tr(MsgId::ChatWidgetTabTable), "table", NoteFormatAction::Table),
            ("math", tr(MsgId::NoteStyleMath), "sigma", NoteFormatAction::Math),
            ("link", tr(MsgId::NoteLink), "link", NoteFormatAction::Link),
            ("cite", tr(MsgId::IntChipFallback), "book-open", NoteFormatAction::Citation),
        ];

        let fmt_hover = with_alpha(theme.foreground, 0.06);
        let mut wrap = div()
            .flex()
            .flex_col()
            .w_full()
            .bg(theme.card)
            .border_b_1()
            .border_color(theme.border_soft);

        let mut bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .w_full()
            .gap(px(3.))
            .px(px(8.))
            .py(px(5.));

        for (slug, label, ic, action) in fmt_btns {
            let (slug, ic, action) = (*slug, *ic, *action);
            let label = label.clone();
            let cite = cite_token.clone();
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("ip-note-fmt-{slug}-{note_key}")))
                    .flex()
                    .flex_none()
                    .h(px(theme.fixed_height(22.)))
                    .items_center()
                    .gap(px(3.))
                    .rounded(px(theme.radius_sm))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.background)
                    .px(px(5.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(fmt_hover))
                    .on_click(cx.listener(move |this, _ev, window, cx| {
                        this.apply_note_format(action, cite.clone(), window, cx);
                    }))
                    .child(icon(ic, 11., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        }

        // Highlight Color toggle button
        let hl_active = color_panel == NoteColorPanel::Highlight;
        bar = bar.child(
            div()
                .id(SharedString::from(format!("ip-note-fmt-hl-{note_key}")))
                .flex()
                .flex_none()
                .h(px(theme.fixed_height(22.)))
                .items_center()
                .gap(px(3.))
                .rounded(px(theme.radius_sm))
                .border_1()
                .border_color(if hl_active {
                    theme.primary_line
                } else {
                    theme.border_soft
                })
                .bg(if hl_active {
                    theme.primary_soft
                } else {
                    theme.background
                })
                .px(px(6.))
                .cursor_pointer()
                .hover(move |s| s.bg(fmt_hover))
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.note_color_panel = if this.note_color_panel == NoteColorPanel::Highlight {
                        NoteColorPanel::None
                    } else {
                        NoteColorPanel::Highlight
                    };
                    cx.notify();
                }))
                .child(icon("highlighter", 11., theme.amber))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::NoteHighlight)),
                ),
        );

        // Text Color toggle button
        let tc_active = color_panel == NoteColorPanel::Text;
        bar = bar.child(
            div()
                .id(SharedString::from(format!("ip-note-fmt-tc-{note_key}")))
                .flex()
                .flex_none()
                .h(px(theme.fixed_height(22.)))
                .items_center()
                .gap(px(3.))
                .rounded(px(theme.radius_sm))
                .border_1()
                .border_color(if tc_active {
                    theme.primary_line
                } else {
                    theme.border_soft
                })
                .bg(if tc_active {
                    theme.primary_soft
                } else {
                    theme.background
                })
                .px(px(6.))
                .cursor_pointer()
                .hover(move |s| s.bg(fmt_hover))
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.note_color_panel = if this.note_color_panel == NoteColorPanel::Text {
                        NoteColorPanel::None
                    } else {
                        NoteColorPanel::Text
                    };
                    cx.notify();
                }))
                .child(icon("palette", 11., theme.primary_deep))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::NoteTextColor)),
                ),
        );

        wrap = wrap.child(bar);

        // Expandable color swatch strip
        if color_panel != NoteColorPanel::None {
            let is_hl = color_panel == NoteColorPanel::Highlight;
            let swatches = if is_hl {
                HIGHLIGHT_SWATCHES
            } else {
                TEXT_SWATCHES
            };
            let mut swatch_row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .pb(px(6.))
                .pt(px(2.))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(if is_hl {
                        zn_ui_theme::tr(zn_i18n::MsgId::NoteHighlightColon)
                    } else {
                        zn_ui_theme::tr(zn_i18n::MsgId::NoteTextColorColon)
                    }),
                );

            for &(name_id, hex) in swatches {
                let name = tr(name_id);
                let swatch_color = parse_hex_color(hex).unwrap_or(theme.primary);
                let action = if is_hl {
                    NoteFormatAction::HighlightColor(hex)
                } else {
                    NoteFormatAction::TextColor(hex)
                };
                swatch_row = swatch_row.child(
                    div()
                        .id(SharedString::from(format!(
                            "ip-note-swatch-{}-{}-{note_key}",
                            if is_hl { "hl" } else { "tc" },
                            name_id.key()
                        )))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .rounded_full()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .px(px(6.))
                        .py(px(2.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(fmt_hover))
                        .on_click(cx.listener(move |this, _ev, window, cx| {
                            this.apply_note_format(action, None, window, cx);
                            this.note_color_panel = NoteColorPanel::None;
                        }))
                        .child(
                            div()
                                .size(px(10.))
                                .rounded_full()
                                .bg(swatch_color)
                                .border_1()
                                .border_color(with_alpha(theme.foreground, 0.2)),
                        )
                        .child(
                            div()
                                .text_size(px(10.5 * theme.scale))
                                .text_color(theme.foreground)
                                .child(name),
                        ),
                );
            }

            wrap = wrap.child(swatch_row);
        }

        Some(wrap)
    } else {
        None
    };

    let content = if let Some(editor) = native_editor {
        // The editor scrolls itself, so it gets a fixed-height box rather than a scroller.
        div()
            .w_full()
            .h(px(320.))
            .p(px(10.))
            .child(editor)
    } else if is_editing {
        let live_src = view.note_input.read(cx).text().to_owned();
        let mut edit_col = div()
            .flex()
            .flex_col()
            .w_full()
            .p(px(10.))
            .gap(px(8.))
            .child(
                div()
                    .w_full()
                    .rounded(px(theme.radius_sm))
                    .border_1()
                    .border_color(theme.ring)
                    .bg(theme.background)
                    .px(px(8.))
                    .py(px(6.))
                    .child(view.note_input.clone()),
            );

        if is_split {
            let live_html = note_html_from_source(&live_src, view.note_session.source_is_html);
            edit_col = edit_col.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(6.))
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(theme.border_soft)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(icon("eye", 11., theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(10. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted_foreground)
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::NoteLivePreview)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .rounded(px(theme.radius_sm))
                            .bg(theme.card)
                            .border_1()
                            .border_color(theme.border_soft)
                            .p(px(10.))
                            .child(render_note_html(
                                &live_html,
                                parent_item_key,
                                &view.state,
                                NoteRenderStyle::Compact,
                                false,
                                "rn",
                                theme,
                            )),
                    ),
            );
        } else {
            edit_col = edit_col.child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(
                        zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneRichNoteHint),
                    ),
            );
        }
        edit_col
    } else {
        div()
            .w_full()
            .p(px(12.))
            .child(render_note_html(
                note_html,
                parent_item_key,
                &view.state,
                NoteRenderStyle::Compact,
                false,
                "rn",
                theme,
            ))
    };

    div()
        .flex()
        .flex_col()
        .w_full()
        .overflow_hidden()
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .child(toolbar)
        .when_some(fmt_bar, |box_el, bar| box_el.child(bar))
        .child(content)
}

// ---------------------------------------------------------------------------
// Multi-Select Bulk Editing Dashboard
// ---------------------------------------------------------------------------

const BATCH_EDIT_FIELDS: &[(&str, &str)] = &[
    ("publicationTitle", "Publication"),
    ("date", "Date"),
    ("publisher", "Publisher"),
    ("language", "Language"),
    ("place", "Place"),
    ("rights", "Rights"),
    ("extra", "Extra"),
];

/// Titles listed under **Selected items**: a row for each of thousands would be built at every redraw.
const LISTED_ITEMS: usize = 100;

/// What the pane shows about the selection. `ItemPaneView::multi_select_cache` keeps it between redraws.
pub(crate) struct MultiSelectSummary {
    pub(crate) selected_keys: Rc<[String]>,
    pub(crate) listed_items: Vec<(String, String, String)>,
    pub(crate) type_counts: BTreeMap<String, usize>,
    pub(crate) year_range: Option<String>,
    pub(crate) all_starred: bool,
    pub(crate) all_read: bool,
    pub(crate) in_trash: bool,
    pub(crate) collections: Rc<[Collection]>,
    pub(crate) shared_fields: Vec<(&'static str, &'static str, SharedFieldValue)>,
}

/// Lightweight UI-only state for the inline batch editor, stored per `ItemPaneView` entity id.
/// Holds only plain data (never GPUI `Entity` handles or subscriptions), so it is safe on
/// single-threaded `wasm32-unknown-unknown` and across multiple test `App` lifetimes.
#[derive(Default)]
struct BatchEditState {
    active_field: Option<&'static str>,
    edited_undo_hint: bool,
    selection_sig: Option<Rc<[String]>>,
}

thread_local! {
    static BATCH_EDIT_STATES: RefCell<Vec<(EntityId, BatchEditState)>> =
        const { RefCell::new(Vec::new()) };
}

fn with_batch_state<R>(view_id: EntityId, f: impl FnOnce(&mut BatchEditState) -> R) -> R {
    BATCH_EDIT_STATES.with(|slot| {
        let mut list = slot.borrow_mut();
        if let Some((_, st)) = list.iter_mut().find(|(id, _)| *id == view_id) {
            f(st)
        } else {
            list.push((view_id, BatchEditState::default()));
            let (_, st) = list.last_mut().expect("just pushed");
            f(st)
        }
    })
}

fn sync_batch_selection(view_id: EntityId, selected_keys: &Rc<[String]>) -> (Option<&'static str>, bool) {
    with_batch_state(view_id, |st| {
        let same = st
            .selection_sig
            .as_ref()
            .is_some_and(|sig| Rc::ptr_eq(sig, selected_keys) || sig.as_ref() == selected_keys.as_ref());
        if !same {
            st.selection_sig = Some(Rc::clone(selected_keys));
            st.active_field = None;
            st.edited_undo_hint = false;
        }
        (st.active_field, st.edited_undo_hint)
    })
}

fn set_batch_active_field(view_id: EntityId, field: Option<&'static str>) {
    with_batch_state(view_id, |st| {
        st.active_field = field;
    });
}

fn clear_batch_active_if(view_id: EntityId, field: &'static str) {
    with_batch_state(view_id, |st| {
        if st.active_field == Some(field) {
            st.active_field = None;
        }
    });
}

fn set_batch_undo_hint(view_id: EntityId, show: bool) {
    with_batch_state(view_id, |st| {
        st.edited_undo_hint = show;
    });
}

fn apply_batch_field_edit(
    view: &mut ItemPaneView,
    view_id: EntityId,
    field: &'static str,
    mode: BulkFieldEditMode,
    cx: &mut Context<ItemPaneView>,
) {
    let text = match mode {
        BulkFieldEditMode::Clear => String::new(),
        BulkFieldEditMode::Set | BulkFieldEditMode::Append => {
            view.field_input.read(cx).text().to_owned()
        }
    };
    if matches!(mode, BulkFieldEditMode::Append) && text.trim().is_empty() {
        set_batch_active_field(view_id, None);
        cx.notify();
        return;
    }
    let changed = view.state.update(cx, |s, cx| {
        s.bulk_edit_field_across_selected(field, mode, &text, cx)
    });
    clear_batch_active_if(view_id, field);
    if changed > 0 {
        set_batch_undo_hint(view_id, true);
    }
    view.field_input.update(cx, |inp, cx| inp.set_text("", cx));
    cx.notify();
}

fn render_mixed_values_pill(theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .rounded_full()
        .bg(with_alpha(theme.amber, 0.14))
        .border_1()
        .border_color(with_alpha(theme.amber, 0.32))
        .px(px(6.))
        .py(px(1.))
        .text_size(px(10.5 * theme.scale))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.warning_foreground)
        .whitespace_nowrap()
        .child(zn_ui_theme::tr(zn_i18n::MsgId::BulkMixedValues))
}

fn render_shared_value_badge(val: &SharedFieldValue, theme: &ThemeTokens) -> Div {
    match val {
        SharedFieldValue::Uniform(v) => {
            let single_line = v
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            let shown = auto_bidi(&single_line);
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12. * theme.scale))
                .text_color(theme.foreground)
                .child(shown)
        }
        SharedFieldValue::Mixed(_) => div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .child(render_mixed_values_pill(theme)),
        SharedFieldValue::Empty => div()
            .flex_1()
            .min_w_0()
            .italic()
            .text_size(px(11.5 * theme.scale))
            .text_color(with_alpha(theme.muted_foreground, 0.78))
            .child(zn_ui_theme::tr(zn_i18n::MsgId::BulkEmpty)),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_batch_edit_section(
    view: &ItemPaneView,
    view_id: EntityId,
    item_type_summary: SharedFieldValue,
    shared_fields: &[(&'static str, &'static str, SharedFieldValue)],
    active_field: Option<&'static str>,
    show_undo_hint: bool,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> impl IntoElement + use<> {
    let hover_bg = theme.accent;
    let mut card = div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card)
        .overflow_hidden()
        .child(
            div()
                .flex()
                .items_center()
                .w_full()
                .gap(px(8.))
                .px(px(9.))
                .py(px(6.))
                .border_b_1()
                .border_color(theme.border_soft)
                .bg(with_alpha(theme.muted, 0.4))
                .child(
                    div()
                        .w(px(theme.fixed_height(78.)))
                        .flex_none()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ColItemType)),
                )
                .child(render_shared_value_badge(&item_type_summary, theme)),
        );

    let total_rows = shared_fields.len();
    for (idx, (field_key, label, value_state)) in shared_fields.iter().enumerate() {
        let field_key = *field_key;
        let is_last = idx + 1 == total_rows;
        let is_active = active_field == Some(field_key);
        let can_clear = !matches!(value_state, SharedFieldValue::Empty);
        let initial_value = match value_state {
            SharedFieldValue::Uniform(v) => v.clone(),
            SharedFieldValue::Mixed(_) | SharedFieldValue::Empty => String::new(),
        };

        let row = div()
            .id(SharedString::from(format!("ip-batch-row-{field_key}")))
            .flex()
            .items_center()
            .w_full()
            .gap(px(8.))
            .px(px(9.))
            .py(px(6.))
            .when(is_active, |d| d.bg(with_alpha(theme.primary_soft, 0.55)))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _ev, window, cx| {
                let initial = initial_value.clone();
                let is_multiline = field_key == "extra";
                // Never set `AppState::editing_field` during multi-select so single-item autosave
                // and `commit_field_edit` never misfire.
                set_batch_active_field(view_id, Some(field_key));
                this.field_input.update(cx, |inp, cx| {
                    inp.set_multiline(is_multiline, cx);
                    inp.font_size = 12.0;
                    inp.set_placeholder(zn_ui_theme::tr(zn_i18n::MsgId::BulkEnterValue), cx);
                    inp.set_text(initial, cx);
                });
                let fh = this.field_input.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
                cx.notify();
            }))
            .child(
                div()
                    .w(px(theme.fixed_height(78.)))
                    .flex_none()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(*label),
            )
            .child(render_shared_value_badge(value_state, theme))
            .when(can_clear, |d| {
                d.child(
                    icon_button(
                        SharedString::from(format!("ip-batch-clear-{field_key}")),
                        "x",
                        20.,
                        11.,
                        false,
                        false,
                        theme,
                    )
                    .tooltip(crate::header::text_tooltip(tf(
                        MsgId::ItemPaneBulkClearField,
                        &[("label", Arg::Text(label))],
                    )))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        let changed = this.state.update(cx, |s, cx| {
                            s.bulk_edit_field_across_selected(
                                field_key,
                                BulkFieldEditMode::Clear,
                                "",
                                cx,
                            )
                        });
                        clear_batch_active_if(view_id, field_key);
                        if changed > 0 {
                            set_batch_undo_hint(view_id, true);
                        }
                        cx.notify();
                    })),
                )
            });

        let mut item_wrap = div()
            .flex()
            .flex_col()
            .w_full()
            .when(!is_last, |d| d.border_b_1().border_color(theme.border_soft))
            .child(row);

        if is_active {
            item_wrap = item_wrap.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(6.))
                    .px(px(9.))
                    .pt(px(2.))
                    .pb(px(8.))
                    .bg(with_alpha(theme.primary_soft, 0.3))
                    .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _window, cx| {
                        if ev.keystroke.key == "enter" && !ev.keystroke.modifiers.shift {
                            cx.stop_propagation();
                            apply_batch_field_edit(
                                this,
                                view_id,
                                field_key,
                                BulkFieldEditMode::Set,
                                cx,
                            );
                        } else if ev.keystroke.key == "escape" {
                            cx.stop_propagation();
                            set_batch_active_field(view_id, None);
                            this.field_input.update(cx, |inp, cx| inp.set_text("", cx));
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .w_full()
                            .rounded(px(theme.radius_sm))
                            .border_1()
                            .border_color(theme.ring)
                            .bg(theme.background)
                            .px(px(7.))
                            .py(px(4.))
                            .child(view.field_input.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                button(
                                    SharedString::from(format!("ip-batch-set-{field_key}")),
                                    zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneBulkSet),
                                    Some("check"),
                                    ButtonVariant::Primary,
                                    24.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    apply_batch_field_edit(
                                        this,
                                        view_id,
                                        field_key,
                                        BulkFieldEditMode::Set,
                                        cx,
                                    );
                                })),
                            )
                            .child(
                                button(
                                    SharedString::from(format!("ip-batch-append-{field_key}")),
                                    zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneBulkAppend),
                                    Some("plus"),
                                    ButtonVariant::Outline,
                                    24.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    apply_batch_field_edit(
                                        this,
                                        view_id,
                                        field_key,
                                        BulkFieldEditMode::Append,
                                        cx,
                                    );
                                })),
                            )
                            .child(
                                button(
                                    SharedString::from(format!("ip-batch-clear-btn-{field_key}")),
                                    zn_ui_theme::tr(zn_i18n::MsgId::CommonClear),
                                    Some("x"),
                                    ButtonVariant::Outline,
                                    24.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    apply_batch_field_edit(
                                        this,
                                        view_id,
                                        field_key,
                                        BulkFieldEditMode::Clear,
                                        cx,
                                    );
                                })),
                            )
                            .child(div().flex_1())
                            .child(
                                button(
                                    SharedString::from(format!("ip-batch-cancel-{field_key}")),
                                    zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
                                    None,
                                    ButtonVariant::Ghost,
                                    24.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    set_batch_active_field(view_id, None);
                                    this.field_input.update(cx, |inp, cx| inp.set_text("", cx));
                                    cx.notify();
                                })),
                            ),
                    ),
            );
        }

        card = card.child(item_wrap);
    }

    div()
        .id("ip-multi-batch-edit")
        .debug_selector(|| "itempane-batch-edit".into())
        .flex()
        .flex_col()
        .w_full()
        .gap(px(5.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::BulkEditMetadata)),
                )
                .when(show_undo_hint, |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(4.))
                            .text_size(px(10.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(icon("rotate-ccw", 10., theme.muted_foreground))
                            .child(zn_ui_theme::tf(
                        zn_i18n::MsgId::BulkUndoHint,
                        &[("shortcut", zn_i18n::Arg::Ltr(&zn_ui_state::platform_keys("Ctrl+Z")))],
                    )),
                    )
                }),
        )
        .child(card)
}

fn compute_multi_select_summary(state: &AppState) -> Rc<MultiSelectSummary> {
    let selected_keys: Rc<[String]> = Rc::from(state.selected_keys.as_slice());
    // One lookup per selected key: searching the list for each froze Zinc after "select all".
    let by_key: HashMap<&str, &ItemSummary> =
        state.items.iter().map(|i| (i.key.as_str(), i)).collect();
    let mut type_map: BTreeMap<String, usize> = BTreeMap::new();
    let mut min_y: Option<i64> = None;
    let mut max_y: Option<i64> = None;
    let mut starred_cnt = 0usize;
    let mut read_cnt = 0usize;

    let listed_items: Vec<(String, String, String)> = selected_keys
        .iter()
        .enumerate()
        .filter_map(|(at, k)| {
            let item = by_key.get(k.as_str());
            if !state.key_is_unread(k, item.map_or("", |i| &i.date_added)) {
                read_cnt += 1;
            }
            if let Some(item) = item {
                *type_map.entry(item.item_type.clone()).or_insert(0) += 1;
                if let Some(y) = item.year {
                    min_y = Some(min_y.map_or(y, |m| m.min(y)));
                    max_y = Some(max_y.map_or(y, |m| m.max(y)));
                }
                if item
                    .tags
                    .as_ref()
                    .is_some_and(|ts| ts.iter().any(|t| t.tag == "Starred"))
                {
                    starred_cnt += 1;
                }
                (at < LISTED_ITEMS).then(|| {
                    let title = if item.title.trim().is_empty() {
                        tr(MsgId::ItemPaneUntitled).to_string()
                    } else {
                        item.title.clone()
                    };
                    (k.clone(), item.item_type.clone(), title)
                })
            } else {
                *type_map.entry("document".into()).or_insert(0) += 1;
                (at < LISTED_ITEMS).then(|| (k.clone(), "document".to_owned(), k.clone()))
            }
        })
        .collect();

    let year_range = match (min_y, max_y) {
        (Some(a), Some(b)) if a == b => Some(a.to_string()),
        (Some(a), Some(b)) => Some(format!("{a}–{b}")),
        _ => None,
    };
    let field_keys: Vec<&str> = BATCH_EDIT_FIELDS.iter().map(|(k, _)| *k).collect();
    let summaries = state.inspect_shared_fields(&field_keys);
    let shared_fields: Vec<(&'static str, &'static str, SharedFieldValue)> = BATCH_EDIT_FIELDS
        .iter()
        .map(|(k, lbl)| {
            let st = summaries
                .iter()
                .find(|s| s.field == *k)
                .map(|s| s.state.clone())
                .unwrap_or(SharedFieldValue::Empty);
            (*k, *lbl, st)
        })
        .collect();
    let total = selected_keys.len();
    Rc::new(MultiSelectSummary {
        selected_keys,
        listed_items,
        type_counts: type_map,
        year_range,
        all_starred: total > 0 && starred_cnt == total,
        all_read: total > 0 && read_cnt == total,
        in_trash: state.view == LibraryView::Trash,
        collections: Rc::from(state.collections.as_slice()),
        shared_fields,
    })
}

pub fn render_multi_select(
    view: &ItemPaneView,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let view_id = cx.entity_id();
    let summary = Rc::clone(
        view.multi_select_cache
            .borrow_mut()
            .get_or_insert_with(|| compute_multi_select_summary(view.state.read(cx))),
    );
    let selected_keys = &summary.selected_keys;
    let selected_items = &summary.listed_items;
    let type_counts = &summary.type_counts;
    let year_range = &summary.year_range;
    let all_starred = summary.all_starred;
    let all_read = summary.all_read;
    let in_trash = summary.in_trash;
    let collections = &summary.collections;
    let shared_fields = &summary.shared_fields;

    let (active_batch_field, show_undo_hint) = sync_batch_selection(view_id, selected_keys);
    let item_type_summary = if type_counts.len() == 1 {
        let (ty, _) = type_counts.iter().next().expect("len == 1");
        SharedFieldValue::Uniform(item_type_label(ty).to_owned())
    } else if type_counts.len() > 1 {
        SharedFieldValue::Mixed(type_counts.len())
    } else {
        SharedFieldValue::Empty
    };

    let count = selected_keys.len();
    let col_picker_open = view.bulk_collection_picker_open;

    // Batch Edit Metadata card
    let batch_edit_section = render_batch_edit_section(
        view,
        view_id,
        item_type_summary,
        shared_fields,
        active_batch_field,
        show_undo_hint,
        theme,
        cx,
    );

    // Type breakdown pills + year range pill
    let mut summary_pills = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .w_full();

    for (ty, n) in type_counts {
        let lbl = item_type_label(ty);
        summary_pills = summary_pills.child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .bg(theme.primary_soft)
                .border_1()
                .border_color(theme.primary_line)
                .px(px(8.))
                .py(px(2.))
                .child(icon(item_type_icon(ty), 11., theme.primary_deep))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .whitespace_nowrap()
                        .child(format!("{n} {lbl}")),
                ),
        );
    }

    if let Some(yr) = year_range.as_ref() {
        summary_pills = summary_pills.child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .bg(theme.muted)
                .border_1()
                .border_color(theme.border)
                .px(px(8.))
                .py(px(2.))
                .child(icon("calendar", 11., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.secondary_foreground)
                        .whitespace_nowrap()
                        .child(yr.clone()),
                ),
        );
    }

    // Bulk Add Tag row
    let bulk_tag_section = div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(5.))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::BulkAddTag)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .w_full()
                .child(div().flex_1().min_w_0().child(view.bulk_tag_input.clone()))
                .child(
                    button(
                        "ip-multi-tag-submit",
                        zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneBulkTagAll),
                        Some("tag"),
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.submit_bulk_tag(cx);
                    })),
                ),
        );

    // Bulk Add to Collection quick picker
    let hover_bg = theme.accent;
    let bulk_collection_section = {
        let mut wrap = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(5.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::BulkAddAllToCollection)),
                    )
                    .child(
                        div()
                            .id("ip-multi-col-toggle")
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(theme.radius_sm))
                            .px(px(6.))
                            .py(px(2.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.bulk_collection_picker_open =
                                    !this.bulk_collection_picker_open;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.primary_deep)
                                    .child(if col_picker_open {
                                zn_ui_theme::tr(zn_i18n::MsgId::BulkHide)
                            } else {
                                zn_ui_theme::tr(zn_i18n::MsgId::BulkBrowse)
                            }),
                            )
                            .child(icon(
                                if col_picker_open {
                                    "chevron-up"
                                } else {
                                    "chevron-down"
                                },
                                11.,
                                theme.primary_deep,
                            )),
                    ),
            );

        if collections.is_empty() {
            wrap = wrap.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::BulkNoCollections)),
            );
        } else {
            let limit = if col_picker_open {
                collections.len()
            } else {
                4.min(collections.len())
            };
            let mut list = div()
                .flex()
                .flex_col()
                .w_full()
                .gap(px(2.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.card)
                .p(px(4.));

            for col in collections.iter().take(limit) {
                let col_key = col.key.clone();
                let path = collection_path(&col.key, collections).join(" › ");
                let folder_color = collection_folder_color(&col.key, theme.dark);
                let keys_for_col = Rc::clone(selected_keys);

                list = list.child(
                    div()
                        .id(SharedString::from(format!("ip-multi-col-{col_key}")))
                        .flex()
                        .items_center()
                        .w_full()
                        .gap(px(6.))
                        .rounded(px(theme.radius_sm))
                        .px(px(7.))
                        .py(px(4.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            this.state.update(cx, |s, cx| {
                                s.add_items_to_collection(&keys_for_col, &col_key, cx);
                            });
                        }))
                        .child(icon("folder-filled", 13., folder_color))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.foreground)
                                .child(path),
                        )
                        .child(icon("plus", 12., theme.muted_foreground)),
                );
            }
            wrap = wrap.child(list);
        }
        wrap
    };

    // Bulk Actions 2-column grid
    let keys_cite = Rc::clone(selected_keys);
    let keys_bib = Rc::clone(selected_keys);
    let keys_star = Rc::clone(selected_keys);
    let keys_read = Rc::clone(selected_keys);
    let keys_trash = Rc::clone(selected_keys);

    let actions_grid = div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(6.))
        .pt(px(10.))
        .border_t_1()
        .border_color(theme.border_soft)
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::BulkActions)),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .w_full()
                .gap(px(6.))
                .child(
                    button(
                        "ip-multi-copy-citations",
                        zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneBulkCopyCitations),
                        Some("quote"),
                        ButtonVariant::Outline,
                        32.,
                        theme,
                    )
                    .flex_1()
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        let keys = keys_cite.to_vec();
                        this.state.update(cx, |s, cx| {
                            s.copy_citations(
                                CitationCopy {
                                    toast_title: zn_ui_theme::tp(
                        zn_i18n::MsgId::ListCopiedCitations,
                        keys.len() as i64,
                        &[("count", zn_i18n::Arg::Int(keys.len() as i64))],
                    )
                    .to_string(),
                                    keys,
                                    bibliography: false,
                                    numbers: false,
                                    start_drag: false,
                                },
                                cx,
                            );
                        });
                    })),
                )
                .child(
                    button(
                        "ip-multi-copy-bib",
                        zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneBulkCopyBib),
                        Some("list"),
                        ButtonVariant::Outline,
                        32.,
                        theme,
                    )
                    .flex_1()
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        let keys = keys_bib.to_vec();
                        this.state.update(cx, |s, cx| {
                            s.copy_citations(
                                CitationCopy {
                                    toast_title: zn_ui_theme::tp(
                        zn_i18n::MsgId::BulkCopiedBibItems,
                        keys.len() as i64,
                        &[("count", zn_i18n::Arg::Int(keys.len() as i64))],
                    )
                    .to_string(),
                                    keys,
                                    bibliography: true,
                                    numbers: false,
                                    start_drag: false,
                                },
                                cx,
                            );
                        });
                    })),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .w_full()
                .gap(px(6.))
                .child(
                    button(
                        "ip-multi-star-toggle",
                        if all_starred {
                            tr(MsgId::ItemPaneBulkUnstarAll)
                        } else {
                            tr(MsgId::ItemPaneBulkStarAll)
                        },
                        Some("star"),
                        ButtonVariant::Outline,
                        32.,
                        theme,
                    )
                    .flex_1()
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.state.update(cx, |s, cx| {
                            if all_starred {
                                s.remove_tag_from_items(&keys_star, "Starred", cx);
                            } else {
                                s.add_tag_to_items(&keys_star, "Starred", cx);
                            }
                        });
                    })),
                )
                .child(
                    button(
                        "ip-multi-read-toggle",
                        if all_read {
                            tr(MsgId::ItemPaneBulkMarkUnread)
                        } else {
                            tr(MsgId::ItemPaneBulkMarkRead)
                        },
                        Some(if all_read { "mail" } else { "check-circle-2" }),
                        ButtonVariant::Outline,
                        32.,
                        theme,
                    )
                    .flex_1()
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.state.update(cx, |s, cx| {
                            s.set_keys_read(&keys_read, !all_read);
                            s.save_read_state_now();
                            cx.notify();
                        });
                    })),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .w_full()
                .gap(px(6.))
                .child(
                    button(
                        "ip-multi-relate",
                        zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneBulkRelateSelected),
                        Some("link"),
                        ButtonVariant::Outline,
                        32.,
                        theme,
                    )
                    .debug_selector(|| "itempane-relate-selected".into())
                    .flex_1()
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.state.update(cx, |s, cx| {
                            s.run_menu_action(MenuAction::RelateSelectedItems, cx);
                        });
                    })),
                )
                .child(
                    button(
                        "ip-multi-unrelate",
                        zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneBulkUnrelate),
                        Some("x"),
                        ButtonVariant::Outline,
                        32.,
                        theme,
                    )
                    .debug_selector(|| "itempane-unrelate-selected".into())
                    .flex_1()
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.state.update(cx, |s, cx| {
                            s.run_menu_action(MenuAction::UnrelateSelectedItems, cx);
                        });
                    })),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .w_full()
                .gap(px(6.))
                .child(
                    button(
                        "ip-multi-export",
                        zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneBulkExportSelected),
                        Some("download"),
                        ButtonVariant::Outline,
                        32.,
                        theme,
                    )
                    .flex_1()
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.state.update(cx, |s, cx| {
                            s.open_dialog = Some(ActiveDialog::ExportLibrary {
                                scope: format!("{count} selected items"),
                            });
                            cx.notify();
                        });
                    })),
                )
                .child(
                    button(
                        "ip-multi-trash",
                        if in_trash {
                            tr(MsgId::ItemPaneBulkRestoreAll)
                        } else {
                            tr(MsgId::ItemMenuMoveToTrash)
                        },
                        Some(if in_trash { "rotate-ccw" } else { "trash-2" }),
                        if in_trash {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Danger
                        },
                        32.,
                        theme,
                    )
                    .flex_1()
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.state.update(cx, |s, cx| {
                            if !in_trash {
                                s.confirm_move_to_trash(keys_trash.to_vec(), cx);
                                return;
                            }
                            s.set_items_deleted(&keys_trash, false, cx);
                            s.selected_keys.clear();
                            s.primary_selected = None;
                            s.selected_detail = None;
                            cx.notify();
                        });
                    })),
                ),
        )
        .child(
            button(
                "ip-multi-clear",
                zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneBulkClearSelection),
                Some("x"),
                ButtonVariant::Ghost,
                28.,
                theme,
            )
            .w_full()
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.state.update(cx, |s, cx| {
                    s.selected_keys.clear();
                    s.primary_selected = None;
                    s.selected_detail = None;
                    cx.notify();
                });
            })),
        );

    div()
        .flex()
        .flex_col()
        .size_full()
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .px(px(20.))
                .pt(px(20.))
                .pb(px(14.))
                .bg(theme.header_tint)
                .rounded_t(px(theme.radius_panel_inner()))
                .border_b_1()
                .border_color(theme.border_soft)
                .child(
                    div()
                        .opacity(0.6)
                        .child(icon("files", 32., theme.primary_deep)),
                )
                .child(
                    div()
                        .text_size(px(15. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(zn_ui_theme::tp(
                        zn_i18n::MsgId::BulkItemsSelected,
                        count as i64,
                        &[("count", zn_i18n::Arg::Int(count as i64))],
                    )),
                )
                .child(summary_pills),
        )
        .child(
            div()
                .id("ip-multi-body")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .px(px(18.))
                .py(px(14.))
                .gap(px(12.))
                .child(batch_edit_section)
                .child(bulk_tag_section)
                .child(bulk_collection_section)
                .child(actions_grid)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .gap(px(4.))
                        .pt(px(8.))
                        .border_t_1()
                        .border_color(theme.border_soft)
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::BulkSelectedItemsHeading)),
                        )
                        .children(selected_items.iter().map(|(k, ty, title)| {
                            let rtl = is_rtl(title);
                            let display_title = auto_bidi(title);
                            div()
                                .id(SharedString::from(format!("ip-multi-item-{k}")))
                                .flex()
                                .w_full()
                                .items_center()
                                .gap(px(8.))
                                .rounded(px(theme.radius_md))
                                .px(px(8.))
                                .py(px(5.))
                                .bg(theme.card)
                                .border_1()
                                .border_color(theme.border_soft)
                                .child(icon(item_type_icon(ty), 14., theme.muted_foreground))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_size(px(12.5 * theme.scale))
                                        .text_color(theme.foreground)
                                        .when(rtl, |d| d.text_right())
                                        .child(display_title),
                                )
                        }))
                        .when(count > LISTED_ITEMS, |d| {
                            d.child(
                                div()
                                    .px(px(8.))
                                    .py(px(5.))
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(tf(
                                        MsgId::ItemPaneBulkAndMore,
                                        &[(
                                            "count",
                                            Arg::Text(&format_number((count - LISTED_ITEMS) as i64)),
                                        )],
                                    )),
                            )
                        }),
                ),
        )
}

// ---------------------------------------------------------------------------
// Standalone Note Pane
// ---------------------------------------------------------------------------

pub fn render_note_pane(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let note_key = data_str(detail, "key").to_owned();
    let parent_key = data_str(detail, "parentItem").to_owned();
    let note_html = data_str(detail, "note");
    let title = first_note_title(note_html);
    // Duplicate Item, Copy to… and Create Parent Item for a standalone note (a note under an item has none).
    let note_menu = item_copy_menu_items(view.state.read(cx), detail);

    div()
        .flex()
        .flex_col()
        .size_full()
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(px(10.))
                .px(px(20.))
                .pt(px(20.))
                .pb(px(16.))
                .bg(theme.header_tint)
                .rounded_t(px(theme.radius_panel_inner()))
                .border_b_1()
                .border_color(theme.border_soft)
                .child(
                    div()
                        .flex()
                        .items_start()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(6.))
                                .rounded_full()
                                .bg(theme.primary_tint)
                                .px(px(10.))
                                .py(px(4.))
                                .child(icon("sticky-note", 14., theme.primary_deep))
                                .child(
                                    div()
                                        .text_size(px(11. * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.primary_deep)
                                        .whitespace_nowrap()
                                        .child(zn_ui_theme::tr(zn_i18n::MsgId::NoteBadgeUpper)),
                                ),
                        )
                        .when(!note_menu.is_empty(), |d| {
                            d.child(note_more_button(note_menu.clone(), theme, cx))
                        }),
                )
                .child({
                    let title_rtl = is_rtl(&title);
                    let title_display = auto_bidi(&title);
                    div()
                        .pl(px(6.))
                        .font_family(theme.font_title.clone())
                        .text_size(px(21. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(px(27. * theme.scale))
                        .text_color(theme.foreground)
                        .when(title_rtl, |d| d.text_right())
                        .child(title_display)
                }),
        )
        .child(
            div()
                .id("ip-note-pane-body")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .p(px(16.))
                .child(render_note_editor_box(
                    view,
                    &note_key,
                    note_html,
                    if parent_key.is_empty() {
                        &note_key
                    } else {
                        &parent_key
                    },
                    false,
                    theme,
                    cx,
                )),
        )
}
