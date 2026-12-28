use std::collections::{HashMap, HashSet};

use gpui::{
    Anchor, AnyElement, App, AsyncApp, Context, CursorStyle, Div, ElementId, Entity, Focusable,
    FontWeight, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, PathPromptOptions, Render,
    SharedString, Stateful, WeakEntity, Window, anchored, deferred, div, point, prelude::*, px,
};
use serde_json::Value;
use zn_db::db::tags::TagCount;
use zn_ui_state::backend::item_fields::{
    CreatorSuggestion, FieldValueSuggestion, is_autosuggest_field,
};
use zn_ui_state::locate::{
    LocateItem, extract_pmcid, extract_pmid, normalize_pmcid, normalize_pmid, pmc_url, pmcid_of,
    pmid_of, pubmed_url,
};
use zn_ui_state::{
    AppState, AttachForm, ChildSummary, DragSectionPayload, ItemDetail, ItemSection, ItemTag, LibraryView,
    MenuAction, PluginSectionDef, PopupMenuItem, RelatedItem, SectionDestination, SectionMove,
    ToastKind,
};
use zn_ui_theme::bidi::{
    Dir, auto_bidi, bidi_isolate, field_direction, is_rtl, safe_truncate_chars,
};
use zn_ui_theme::{
    ThemeTokens, collection_folder_color, count_badge, glow_layer_rounded, icon,
    icon_button, item_type_icon, item_type_label, parse_hex_color, scroll_thumb_overlay,
    with_alpha,
};

use crate::note_session::extract_annotation_backlinks;
use crate::plugin_view::render_plugin_section;
use crate::related_discovery::{self, RelatedSubTab};
use crate::util::{
    attachment_icon_and_color, collection_path,
    data_str, file_manager_button_label, file_manager_name, first_note_title, fmt_timestamp,
    open_external_url_in_app, parse_css_color, reader_button_icon, reveal_in_file_manager,
};
use crate::schema_fields::{
    FieldEditor, InfoField, TypeChangePlan, date_parts_hint, field_link, info_fields,
    item_type_changeable, item_type_display, item_type_options,
};
use crate::views::render_note_editor_box;
use crate::{ItemPaneView, NoteViewMode};

const COLLAPSE_CREATORS_AT: usize = 10;
const SHOW_CREATORS_WHEN_COLLAPSED: usize = 5;

#[allow(clippy::too_many_arguments)]
fn render_section_frame(
    view: &ItemPaneView,
    id: &'static str,
    title: &str,
    icon_name: &str,
    count: Option<i64>,
    _first: bool,
    right_action: Option<AnyElement>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
    body: impl FnOnce(&mut Context<ItemPaneView>) -> Div,
) -> Div {
    // The section drawn first has no divider line above it (whichever section that is).
    let first = view.first_section.is_some_and(|f| f.id() == id);
    // While the window layout is being customised, item pane sections get a drag handle,
    // move buttons and a drop indicator. (Sections in panels of their own are moved from the
    // panel's header instead.)
    let edit_sec = ItemSection::parse(id)
        .filter(|_| view.only_section.is_none() && view.state.read(cx).layout_editing);
    let collapsed = view.state.read(cx).collapsed_itempane_sections.contains(id);
    let chevron = if collapsed {
        "chevron-right"
    } else {
        "chevron-down"
    };
    let head_bg = theme.section_header_bg();
    let head_hover = theme.section_header_hover();
    let head_border = theme.section_header_border();
    let glass = theme.glass;

    // The glow, hover fill, and press feedback cover the whole header row, edge to edge.
    let mut head_row = div()
        .id(SharedString::from(format!("ip-sec-head-{id}")))
        .debug_selector(move || format!("ip-sec-head-{id}"))
        .relative()
        .flex()
        .flex_none()
        .h(px(36.))
        .w_full()
        .items_center()
        .gap(px(6.))
        .px(px(20.))
        .bg(head_bg)
        .cursor_pointer()
        .hover(move |s| s.bg(head_hover))
        .active(move |s| {
            s.bg(glass.accordion_pressed_fill(head_bg))
                .shadow(glass.accordion_pressed_shadows())
        })
        .on_click(cx.listener(move |this, _ev, _window, cx| {
            if this.only_section.is_none() {
                this.compact_top_pane(cx);
            }
            this.state.update(cx, |s, cx| {
                if s.collapsed_itempane_sections.contains(id) {
                    s.collapsed_itempane_sections.remove(id);
                } else {
                    s.collapsed_itempane_sections.insert(id.to_owned());
                }
                cx.notify();
            });
        }))
        .border_b_1()
        .border_color(head_border)
        .child(glow_layer_rounded(theme, 0.))
        .when_some(edit_sec, |row, sec| {
            row.child(section_drag_handle(view, sec, theme))
        })
        .child(
            div()
                .id(SharedString::from(format!("ip-sec-toggle-{id}")))
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .gap(px(6.))
                .child(icon(chevron, 12., theme.muted_foreground))
                .child(icon(icon_name, 14., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(title.to_uppercase()),
                )
                .when_some(count.filter(|&c| c > 0), |d, c| {
                    d.child(count_badge(c, theme))
                }),
        );

    if let Some(action) = right_action {
        head_row = head_row.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(action),
        );
    }
    if let Some(sec) = edit_sec {
        head_row = head_row.child(section_move_controls(sec, theme, cx));
    }
    // A section shown as a panel of its own can be closed: it goes back into the item pane.
    if let Some(sec) = view.only_section.filter(|s| s.id() == id) {
        let hover = with_alpha(theme.foreground, 0.08);
        head_row = head_row.child(
            div()
                .id(SharedString::from(format!("ip-sec-return-{id}")))
                .flex()
                .flex_none()
                .size(px(22.))
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_sm))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _ev, _w, cx| {
                    this.state.update(cx, |s, cx| {
                        s.request_section_move(sec, SectionDestination::ItemPane, cx);
                    });
                }))
                .child(icon("x", 13., theme.muted_foreground)),
        );
    }

    let body_el = if collapsed {
        None
    } else {
        Some(
            div()
                .flex()
                .flex_col()
                .w_full()
                .px(px(20.))
                .pt(px(6.))
                .pb(px(14.))
                .gap(px(4.))
                .child(body(cx)),
        )
    };

    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .when(!first, |d| d.border_t_1().border_color(theme.border_soft))
        .when_some(edit_sec, |d, sec| {
            // Drop indicator: a bar above this section while another section is dragged over it.
            let bar = theme.primary;
            d.drag_over::<DragSectionPayload>(move |style, dragged, _w, _cx| {
                if dragged.section == sec {
                    style
                } else {
                    style.border_t_4().border_color(bar)
                }
            })
            .on_drop::<DragSectionPayload>(cx.listener(
                move |this, payload: &DragSectionPayload, _w, cx| {
                    this.drop_section_before(payload.section, Some(sec), cx);
                },
            ))
        })
        .child(head_row)
        .when_some(body_el, |d, el| d.child(el))
}

/// Drop area at the end of the item pane's sections (shown while customising the layout), so a
/// section can be dropped last.
pub fn render_section_end_drop_zone(theme: &ThemeTokens, cx: &mut Context<ItemPaneView>) -> Div {
    let bar = theme.primary;
    div()
        .flex()
        .flex_none()
        .w_full()
        .h(px(34.))
        .items_center()
        .justify_center()
        .border_t_1()
        .border_color(theme.border_soft)
        .text_size(px(11.5 * theme.scale))
        .text_color(theme.muted_foreground)
        .drag_over::<DragSectionPayload>(move |style, _d, _w, _cx| {
            style.border_t_4().border_color(bar)
        })
        .on_drop::<DragSectionPayload>(cx.listener(
            move |this, payload: &DragSectionPayload, _w, cx| {
                this.drop_section_before(payload.section, None, cx);
            },
        ))
        .child("Drop here to place a section last")
}

/// What follows the pointer while a section is dragged.
struct SectionDragGhost(SharedString);

impl Render for SectionDragGhost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>().clone();
        div()
            .px(px(10.))
            .py(px(5.))
            .rounded(px(theme.radius_md))
            .bg(theme.card)
            .border_1()
            .border_color(theme.primary)
            .shadow(theme.sm_shadow())
            .text_size(px(12. * theme.scale))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.foreground)
            .child(self.0.clone())
    }
}

/// The grip on a section's header that starts dragging that section.
fn section_drag_handle(
    view: &ItemPaneView,
    sec: ItemSection,
    theme: &ThemeTokens,
) -> impl IntoElement {
    let state = view.state.clone();
    let hover = with_alpha(theme.primary, 0.14);
    div()
        .id(SharedString::from(format!("ip-sec-grip-{}", sec.id())))
        .flex()
        .flex_none()
        .size(px(22.))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_sm))
        .cursor(CursorStyle::OpenHand)
        .hover(move |s| s.bg(hover))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_drag(
            DragSectionPayload {
                section: sec,
                label: sec.label().into(),
            },
            move |payload: &DragSectionPayload, _pos, _w, cx| {
                let section = payload.section;
                state.update(cx, |s, cx| {
                    s.dragging_section = Some(section);
                    cx.notify();
                });
                cx.new(|_| SectionDragGhost(payload.label.clone()))
            },
        )
        .child(icon("grip-vertical", 14., theme.primary_deep))
}

/// "Move up", "Move down" and a "Move to" menu on a section's header, for people who do not
/// want to drag.
fn section_move_controls(
    sec: ItemSection,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> impl IntoElement {
    let hover = with_alpha(theme.foreground, 0.08);
    let btn = |id: &'static str, icon_name: &'static str| {
        div()
            .id(SharedString::from(format!("ip-sec-{id}-{}", sec.id())))
            .flex()
            .flex_none()
            .size(px(22.))
            .items_center()
            .justify_center()
            .rounded(px(theme.radius_sm))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(icon(icon_name, 13., theme.foreground))
    };
    let menu_item =
        move |label: &str, icon_name: Option<&str>, how: SectionMove, disabled: bool| {
            PopupMenuItem::Action {
                label: label.to_owned(),
                icon: icon_name.map(str::to_owned),
                shortcut: None,
                checked: false,
                danger: false,
                disabled,
                action: MenuAction::MoveItemSection { section: sec, how },
            }
        };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            btn("up", "arrow-up").on_click(cx.listener(move |this, _ev, _w, cx| {
                this.state.update(cx, |s, cx| {
                    s.step_item_section(sec, -1, cx);
                });
            })),
        )
        .child(
            btn("down", "arrow-down").on_click(cx.listener(move |this, _ev, _w, cx| {
                this.state.update(cx, |s, cx| {
                    s.step_item_section(sec, 1, cx);
                });
            })),
        )
        .child(btn("more", "more-horizontal").on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                let order = this.state.read(cx).item_pane_sections();
                let pos = order.iter().position(|s| *s == sec);
                let items = vec![
                    menu_item("Move up", Some("arrow-up"), SectionMove::Up, pos == Some(0)),
                    menu_item(
                        "Move down",
                        Some("arrow-down"),
                        SectionMove::Down,
                        pos.is_none_or(|p| p + 1 >= order.len()),
                    ),
                    PopupMenuItem::Separator,
                    PopupMenuItem::Heading("Show in its own panel".to_owned()),
                    menu_item(
                        "Below the item list",
                        Some("panel-bottom"),
                        SectionMove::To(SectionDestination::BelowItemList),
                        false,
                    ),
                    menu_item(
                        "In a new column on the right",
                        Some("panel-right"),
                        SectionMove::To(SectionDestination::OwnColumn),
                        false,
                    ),
                ];
                let position = ev.position;
                this.state
                    .update(cx, |s, cx| s.open_popup_menu(position, 230.0, items, cx));
            }),
        ))
}

fn render_small_action_btn(
    id: impl Into<ElementId>,
    icon_name: &str,
    label: &str,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover_bg = theme.accent;
    div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(theme.fixed_height(24.)))
        .items_center()
        .gap(px(4.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border)
        .px(px(8.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .child(icon(icon_name, 12., theme.foreground))
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(label.to_owned()),
        )
}

fn render_empty_hint(text: &str, theme: &ThemeTokens) -> Div {
    div()
        .px(px(6.))
        .py(px(4.))
        .text_size(px(12. * theme.scale))
        .text_color(theme.muted_foreground)
        .child(text.to_owned())
}

/// Label column of an Info row (`render_meta_row`), in pixels at scale 1.
const META_LABEL_W: f32 = 104.0;
/// Gap between an Info row's label column and its value.
const META_ROW_GAP: f32 = 12.0;
/// Horizontal padding on each side of a section's body.
const SECTION_BODY_PAD_X: f32 = 20.0;
/// Horizontal padding on each side of the citekey chip row.
const CITEKEY_ROW_PAD_X: f32 = 4.0;
/// Gap between the citekey chip and the Copy / Pin buttons.
const CITEKEY_BUTTON_GAP: f32 = 5.0;

/// Space an Info row's value gets at `pane_width`: the pane minus the section body padding,
/// the label column and the gap before the value.
pub fn meta_value_width(pane_width: f32) -> f32 {
    (pane_width - SECTION_BODY_PAD_X * 2.0 - META_LABEL_W - META_ROW_GAP).max(0.0)
}

/// Estimated width of one citekey chip button: its padding, icon, gap and label.
fn citekey_button_width(label: &str, font_size: f32) -> f32 {
    let label_w = label.chars().count() as f32 * font_size * 0.56;
    (12.0 + 11.0 + 3.0 + label_w + 4.0).ceil()
}

/// Width of a citekey chip button drawn with its icon only (the label is dropped at very
/// narrow panes so the row still fits).
fn citekey_icon_button_width() -> f32 {
    12.0 + 11.0 + 4.0
}

/// Key width below which the buttons drop their labels: about two characters, the least a key
/// can show and still be a key.
const CITEKEY_MIN_KEY_W: f32 = 16.0;

/// Widths of the citekey row's parts at `pane_width`: the key chip (which shrinks with an
/// ellipsis), the Copy and Pin buttons (which keep their size at the right of the row).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CitekeyRowWidths {
    pub key: f32,
    pub copy: f32,
    pub pin: f32,
    /// Whether the buttons keep their text labels; false at very narrow panes, where they show
    /// only their icons so the buttons stay inside the pane.
    pub labels: bool,
}

impl CitekeyRowWidths {
    /// Width the row needs in total: the key chip, Copy, Pin and the gaps around them.
    pub fn total(&self) -> f32 {
        self.key + self.copy + self.pin + CITEKEY_BUTTON_GAP * 2.0
    }
}

/// Split the value cell of the Citekey row at `pane_width` into its key chip and its buttons.
/// The key takes what is left after the buttons, so `total()` never exceeds the value cell.
pub fn citekey_row_widths(pane_width: f32) -> CitekeyRowWidths {
    let inner = (meta_value_width(pane_width) - CITEKEY_ROW_PAD_X * 2.0).max(0.0);
    let copy = citekey_button_width("Copy", 11.0);
    let pin = citekey_button_width("Pinned", 11.0);
    let key = inner - copy - pin - CITEKEY_BUTTON_GAP * 2.0;
    if key >= CITEKEY_MIN_KEY_W {
        return CitekeyRowWidths {
            key,
            copy,
            pin,
            labels: true,
        };
    }

    // Too narrow even for a short key beside the labels: keep the buttons as icons and give
    // the key the rest.
    let copy = citekey_icon_button_width();
    let pin = citekey_icon_button_width();
    let key = (inner - copy - pin - CITEKEY_BUTTON_GAP * 2.0).max(0.0);
    CitekeyRowWidths {
        key,
        copy,
        pin,
        labels: false,
    }
}

fn render_meta_row(
    label: &str,
    icon_name: Option<&str>,
    value_el: AnyElement,
    theme: &ThemeTokens,
) -> Div {
    div()
        .flex()
        .items_start()
        .gap_x(px(12.))
        .py(px(2.))
        .w_full()
        .child(
            div()
                .w(px(theme.fixed_height(META_LABEL_W)))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(5.))
                .pt(px(4.))
                .overflow_hidden()
                .when_some(icon_name, |d, ic| {
                    d.child(icon(ic, 12., theme.muted_foreground))
                })
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(label.to_owned()),
                ),
        )
        .child(div().flex_1().min_w_0().child(value_el))
}

/// Drag payload for reordering creator rows in the Info section.
#[derive(Debug, Clone)]
struct DragCreatorPayload {
    item_key: String,
    index: usize,
    label: String,
}

/// Floating pill following the pointer while dragging a creator row.
struct CreatorDragGhost(SharedString);

impl Render for CreatorDragGhost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>().clone();
        div()
            .flex()
            .items_center()
            .gap(px(5.))
            .px(px(10.))
            .py(px(5.))
            .rounded(px(theme.radius_md))
            .bg(theme.card)
            .border_1()
            .border_color(theme.primary)
            .shadow(theme.sm_shadow())
            .font_family(theme.font_sans.clone())
            .child(icon("grip-vertical", 12., theme.primary))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .whitespace_nowrap()
                    .child(self.0.clone()),
            )
    }
}

/// Creator-type drop-down button ("Author ⇕"). Pressing it opens the creator-type menu.
fn creator_role_pill(
    index: usize,
    label: String,
    creator_type: &str,
    item_key: &str,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Stateful<Div> {
    let key = item_key.to_owned();
    let hover = theme.accent;
    div()
        .id(SharedString::from(format!("ip-creator-role-{index}")))
        .flex()
        .min_w_0()
        .items_center()
        .gap(px(3.))
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.background)
        .px(px(5.))
        .py(px(1.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                let position = point(
                    (ev.position.x - px(8.)).max(px(8.)),
                    ev.position.y + px(14.),
                );
                this.open_creator_menu(&key, index, position, cx);
            }),
        )
        .child(icon(creator_role_icon(creator_type), 11., theme.muted_foreground))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(11. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(label),
        )
        .child(icon("chevrons-up-down", 10., theme.muted_foreground))
}

/// One read-only creator name box (click to edit, with the cursor in this box).
#[allow(clippy::too_many_arguments)]
fn creator_name_cell(
    id: SharedString,
    text: &str,
    placeholder: &'static str,
    field_id: String,
    focus_first_name: bool,
    item_lang: Option<&str>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Stateful<Div> {
    let empty = text.is_empty();
    let rtl = !empty && field_direction("creator", None, item_lang).resolve(text) == Dir::Rtl;
    let shown: String = if empty {
        placeholder.to_owned()
    } else if rtl {
        bidi_isolate(text, Dir::Rtl)
    } else {
        text.to_owned()
    };
    let hover = with_alpha(theme.muted, 0.6);
    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .rounded(px(theme.radius_sm))
        .px(px(6.))
        .py(px(3.))
        .cursor(CursorStyle::IBeam)
        .hover(move |s| s.bg(hover))
        .on_click(cx.listener(move |this, _ev, window, cx| {
            this.begin_creator_edit(&field_id, focus_first_name, window, cx);
        }))
        .child(
            div()
                .text_size(px(13. * theme.scale))
                .line_height(px(18. * theme.scale))
                .text_color(if empty {
                    with_alpha(theme.muted_foreground, 0.7)
                } else {
                    theme.foreground
                })
                .when(rtl, |d| d.text_right())
                .child(shown),
        )
}

fn creator_input_box(input: impl IntoElement, theme: &ThemeTokens) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_color(theme.ring)
        .bg(theme.background)
        .px(px(6.))
        .py(px(2.))
        .child(input)
}

/// Inline Quiet Paper list of previously used values for an auto-suggested metadata field
/// (journal, publisher, place, etc.) with right-aligned frequency pills.
fn render_field_suggestions(
    rows: Vec<FieldValueSuggestion>,
    highlighted: Option<usize>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> impl IntoElement + use<> {
    let hover_bg = theme.accent;
    let mut list = div()
        .id("ip-field-suggestions")
        .debug_selector(|| "itempane-field-suggestions".into())
        .flex()
        .flex_col()
        .w_full()
        .gap(px(1.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .p(px(4.));
    for (i, item) in rows.into_iter().enumerate() {
        let pick = item.value.clone();
        list = list.child(
            div()
                .id(SharedString::from(format!("ip-field-suggest-{i}")))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(px(theme.radius_sm))
                .px(px(8.))
                .py(px(4.))
                .cursor_pointer()
                .when(highlighted == Some(i), |d| d.bg(hover_bg))
                .hover(move |s| s.bg(hover_bg))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        cx.stop_propagation();
                        this.apply_field_suggestion(&pick, cx);
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.foreground)
                        .child(item.value),
                )
                .child(
                    div()
                        .flex_none()
                        .rounded_full()
                        .bg(theme.muted)
                        .px(px(5.))
                        .py(px(1.))
                        .text_size(px(10. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(format!("{}×", item.count)),
                ),
        );
    }
    list
}

/// Inline Quiet Paper list of matching creators from the library (`"Last, First"` or `"Last"`
/// for single-field names) with right-aligned frequency pills. Clicking fills both name boxes.
fn render_creator_suggestions(
    rows: Vec<CreatorSuggestion>,
    highlighted: Option<usize>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> impl IntoElement + use<> {
    let hover_bg = theme.accent;
    let mut list = div()
        .id("ip-creator-suggestions")
        .debug_selector(|| "itempane-creator-suggestions".into())
        .flex()
        .flex_col()
        .w_full()
        .gap(px(1.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .p(px(4.));
    for (i, item) in rows.into_iter().enumerate() {
        let last = item.last_name.clone();
        let first = item.first_name.clone();
        let display = match (last.trim().is_empty(), first.trim().is_empty()) {
            (false, false) => format!("{}, {}", last.trim(), first.trim()),
            (false, true) => last.trim().to_owned(),
            (true, false) => first.trim().to_owned(),
            (true, true) => continue,
        };
        list = list.child(
            div()
                .id(SharedString::from(format!("ip-creator-suggest-{i}")))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(px(theme.radius_sm))
                .px(px(8.))
                .py(px(4.))
                .cursor_pointer()
                .when(highlighted == Some(i), |d| d.bg(hover_bg))
                .hover(move |s| s.bg(hover_bg))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        cx.stop_propagation();
                        this.apply_creator_suggestion(&last, &first, cx);
                    }),
                )
                .child(icon("user", 11., theme.muted_foreground))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.foreground)
                        .child(display),
                )
                .child(
                    div()
                        .flex_none()
                        .rounded_full()
                        .bg(theme.muted)
                        .px(px(5.))
                        .py(px(1.))
                        .text_size(px(10. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(format!("{}×", item.count)),
                ),
        );
    }
    list
}

/// The name boxes of one creator: last name then first name (Zotero's order), or one box for a
/// single-field (organisation) name, with the mode switch and, on saved rows, a remove button.
/// `row` is `None` for the new-creator row. While `editing`, the boxes are live text inputs.
#[allow(clippy::too_many_arguments)]
fn creator_fields_row(
    view: &ItemPaneView,
    field_id: &str,
    item_key: &str,
    index: Option<usize>,
    editing: bool,
    two_field: bool,
    row: Option<&crate::util::CreatorRow>,
    item_lang: Option<&str>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let n = index.map_or_else(|| "new".to_owned(), |i| i.to_string());
    let (last, first) = row
        .map(|r| (r.last.as_str(), r.first.as_str()))
        .unwrap_or(("", ""));

    let mut fields = div()
        .flex()
        .items_center()
        .gap(px(4.))
        .w_full()
        .when(!editing, |d| d.border_b_1().border_color(theme.border_soft))
        .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
            if !editing {
                return;
            }
            match ev.keystroke.key.as_str() {
                "down" => {
                    if !this.creator_suggestions(cx).is_empty() {
                        cx.stop_propagation();
                        this.move_creator_suggestion(true, cx);
                    }
                }
                "up" => {
                    if !this.creator_suggestions(cx).is_empty() {
                        cx.stop_propagation();
                        this.move_creator_suggestion(false, cx);
                    }
                }
                "tab" => {
                    cx.stop_propagation();
                    if !ev.keystroke.modifiers.shift && this.accept_creator_suggestion(cx) {
                        return;
                    }
                    this.creator_tab(ev.keystroke.modifiers.shift, window, cx);
                }
                _ => {}
            }
        }));

    if editing {
        fields = fields.child(creator_input_box(view.field_input.clone(), theme));
        if two_field {
            fields = fields.child(creator_input_box(view.creator_first_input.clone(), theme));
        }
    } else if two_field {
        fields = fields
            .child(creator_name_cell(
                SharedString::from(format!("ip-creator-name-{n}")),
                last,
                "Last name",
                field_id.to_owned(),
                false,
                item_lang,
                theme,
                cx,
            ))
            .child(creator_name_cell(
                SharedString::from(format!("ip-creator-first-{n}")),
                first,
                "First name",
                field_id.to_owned(),
                true,
                item_lang,
                theme,
                cx,
            ));
    } else {
        fields = fields.child(creator_name_cell(
            SharedString::from(format!("ip-creator-name-{n}")),
            last,
            "Name",
            field_id.to_owned(),
            false,
            item_lang,
            theme,
            cx,
        ));
    }

    let key_mode = item_key.to_owned();
    fields = fields.child(
        icon_button(
            SharedString::from(format!("ip-creator-mode-{n}")),
            "arrow-left-right",
            24.,
            11.,
            false,
            false,
            theme,
        )
        .tooltip(crate::header::text_tooltip(if two_field {
            "Use a single name field"
        } else {
            "Use first and last name fields"
        }))
        .on_click(cx.listener(move |this, _ev, _window, cx| {
            cx.stop_propagation();
            this.toggle_creator_mode(&key_mode, index, cx);
        })),
    );

    if let Some(i) = index {
        let key_rm = item_key.to_owned();
        fields = fields.child(
            icon_button(
                SharedString::from(format!("ip-creator-rm-{i}")),
                "x",
                24.,
                11.,
                false,
                false,
                theme,
            )
            .tooltip(crate::header::text_tooltip("Remove creator"))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                cx.stop_propagation();
                this.remove_creator(&key_rm, i, cx);
            })),
        );
    }
    if editing {
        let suggestions = view.creator_suggestions(cx);
        if !suggestions.is_empty() {
            return div()
                .flex()
                .flex_col()
                .w_full()
                .gap(px(3.))
                .child(fields)
                .child(render_creator_suggestions(
                    suggestions,
                    view.creator_suggest_index,
                    theme,
                    cx,
                ));
        }
    }
    fields
}

// ---------------------------------------------------------------------------
// 1. Details (Info)
// ---------------------------------------------------------------------------

/// Icon beside an Info row's name. Every field gets one: fields without a specific icon share
/// a plain text icon, so the labels stay aligned. Icons are Lucide, except `ai-doi` (Academicons).
fn info_field_icon(field: &str) -> Option<&'static str> {
    Some(match field {
        "title" | "caseName" | "nameOfAct" | "partTitle" | "sessionTitle" => "type",
        "abstractNote" => "align-left",
        "publicationTitle" | "bookTitle" | "proceedingsTitle" | "encyclopediaTitle" | "dictionaryTitle" | "forumTitle" | "programTitle" | "blogTitle" | "seriesTitle" => "book-open",
        "websiteTitle" | "url" => "globe",
        "date" | "dateEnacted" | "issueDate" | "dateDecided" | "filingDate" | "originalDate" | "priorityDate" => "calendar",
        "accessDate" => "calendar-check",
        "volume" | "numberOfVolumes" | "codeVolume" | "reporterVolume" => "library-big",
        "issue" | "number" | "reportNumber" | "billNumber" | "docketNumber" | "patentNumber" | "applicationNumber" | "priorityNumbers" | "episodeNumber" | "seriesNumber" | "documentNumber" | "publicLawNumber" | "session" | "codeNumber" | "partNumber" => "hash",
        "pages" | "firstPage" | "codePages" => "file-text",
        "numPages" => "file-digit",
        "DOI" => "ai-doi",
        "ISBN" | "ISSN" => "barcode",
        "series" | "seriesText" | "libraryCatalog" => "library",
        "edition" | "versionNumber" => "git-branch",
        "publisher" | "label" | "company" | "distributor" | "network" | "studio" | "originalPublisher" | "repository" => "building-2",
        "place" | "country" | "assignee" | "eventPlace" | "originalPlace" | "repositoryLocation" => "map-pin",
        "language" => "languages",
        "rights" => "scale",
        "extra" => "sticky-note",
        "journalAbbreviation" | "shortTitle" => "case-sensitive",
        "archive" => "archive",
        "archiveLocation" | "callNumber" => "bookmark",
        "university" | "institution" | "issuingAuthority" | "organization" => "landmark",
        "thesisType" | "reportType" | "genre" | "letterType" | "manuscriptType" | "mapType" | "presentationType" | "postType" | "websiteType" | "artworkMedium" | "audioRecordingFormat" | "videoRecordingFormat" | "interviewMedium" | "audioFileType" | "medium" | "format" | "type" => "shapes",
        "runningTime" => "timer",
        "conferenceName" | "meetingName" => "presentation",
        "court" | "legislativeBody" | "committee" | "legalStatus" | "authority" | "code" => "gavel",
        "section" | "codeSection" => "pilcrow",
        "system" | "programmingLanguage" => "monitor",
        "scale" | "artworkSize" => "ruler",
        "citationKey" => "key-round",
        "history" | "references" => "history",
        "dateAdded" => "calendar-plus",
        "dateModified" => "calendar-clock",
        "PMCID" | "PMID" | "identifier" | "archiveID" => "fingerprint",
        "reporter" => "newspaper",
        "status" => "circle-dot",
        "subject" => "tag",
        _ => "text",
    })
}

/// Icon in a creator-type pill, by creator type (Zotero's `creatorType`, e.g. "author").
fn creator_role_icon(creator_type: &str) -> &'static str {
    match creator_type {
        "author" | "contributor" => "user",
        "editor" | "seriesEditor" | "bookAuthor" | "reviewedAuthor" => "user-pen",
        "translator" => "languages",
        "director" | "producer" | "castMember" | "scriptwriter" | "guest" | "executiveProducer" | "seriesCreator" => "clapperboard",
        "presenter" | "host" | "podcaster" | "narrator" => "mic",
        "interviewee" | "interviewer" => "messages-square",
        "recipient" => "mail",
        "inventor" | "attorneyAgent" => "lightbulb",
        "artist" | "cartographer" | "composer" | "performer" | "wordsBy" | "programmer" | "creator" | "sponsor" | "commenter" | "cosponsor" | "counsel" | "testimonyBy" | "originalCreator" | "chair" | "organizer" => "user-round",
        _ => "user",
    }
}

/// The year, month and day found in a date, as a muted line under the date field.
fn date_hint_line(hint: String, theme: &ThemeTokens) -> Div {
    div()
        .px(px(6.))
        .text_size(px(10.5 * theme.scale))
        .text_color(theme.muted_foreground)
        .child(hint)
}

/// Compact external-link quick-action chip (used for PubMed / PubMed Central links).
fn render_external_chip(
    id: SharedString,
    debug_id: &'static str,
    label: &'static str,
    url: String,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Stateful<Div> {
    let hover_bg = theme.accent;
    let tip = url.clone();
    div()
        .id(id)
        .debug_selector(move || debug_id.into())
        .flex()
        .flex_none()
        .h(px(theme.fixed_height(22.)))
        .items_center()
        .gap(px(4.))
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.background)
        .px(px(7.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .tooltip(crate::header::text_tooltip(tip))
        .on_click(cx.listener(move |this, _ev, _window, cx| {
            this.open_field_link(&url, cx);
        }))
        .child(icon("external-link", 11., theme.primary_deep))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(label),
        )
}

/// One schema field of the Info section: its name, its value (click to edit) and, for a DOI or a
/// web address, a button that opens it. PMID, PMCID, and Extra lines carrying them also expose
/// compact "View on PubMed" / "View on PMC" chips. A date shows the year, month and day found in it.
#[allow(clippy::too_many_arguments)]
fn render_info_field_row(
    view: &ItemPaneView,
    detail: &ItemDetail,
    def: &InfoField,
    editing_field: Option<&str>,
    item_lang: Option<&str>,
    extra_pubmed_url: Option<String>,
    extra_pmc_url: Option<String>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let field_key = def.field.as_str();
    let raw_val = data_str(detail, field_key).to_owned();
    let is_editing = editing_field == Some(field_key);

    let val_el: AnyElement = if is_editing {
        let hint = (def.editor == FieldEditor::Date)
            .then(|| date_parts_hint(view.field_input.read(cx).text()))
            .flatten();
        let is_autosuggest = is_autosuggest_field(field_key);
        let field_suggest_list = if is_autosuggest {
            let suggestions = view.field_suggestions(field_key, cx);
            (!suggestions.is_empty()).then(|| {
                render_field_suggestions(suggestions, view.field_suggest_index, theme, cx)
            })
        } else {
            None
        };
        let key_field = def.field.clone();
        let input_box = div()
            .w_full()
            .rounded(px(theme.radius_sm))
            .border_1()
            .border_color(theme.ring)
            .bg(theme.background)
            .px(px(6.))
            .py(px(2.))
            .when(is_autosuggest, |d| {
                d.on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _window, cx| {
                    match ev.keystroke.key.as_str() {
                        "down" => {
                            if !this.field_suggestions(&key_field, cx).is_empty() {
                                cx.stop_propagation();
                                this.move_field_suggestion(&key_field, true, cx);
                            }
                        }
                        "up" => {
                            if !this.field_suggestions(&key_field, cx).is_empty() {
                                cx.stop_propagation();
                                this.move_field_suggestion(&key_field, false, cx);
                            }
                        }
                        "tab" => {
                            if this.accept_field_suggestion(&key_field, cx) {
                                cx.stop_propagation();
                            }
                        }
                        _ => {}
                    }
                }))
            })
            .child(view.field_input.clone());
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(3.))
            .child(input_box)
            .when_some(field_suggest_list, |d, list| d.child(list))
            .when_some(hint, |d, h| d.child(date_hint_line(h, theme)))
            .into_any_element()
    } else {
        let is_empty = raw_val.is_empty();
        let f_dir = field_direction(field_key, def.base_field.as_deref(), item_lang).resolve(&raw_val);
        let f_rtl = !is_empty && f_dir == Dir::Rtl;
        let strict_ltr = matches!(
            field_key,
            "DOI"
                | "ISBN"
                | "ISSN"
                | "PMID"
                | "PMCID"
                | "url"
                | "pages"
                | "citationKey"
                | "volume"
                | "issue"
                | "language"
                | "extra"
        );
        let display = if is_empty {
            "—".to_owned()
        } else if f_rtl {
            bidi_isolate(&raw_val, Dir::Rtl)
        } else if strict_ltr {
            bidi_isolate(&raw_val, Dir::Ltr)
        } else {
            raw_val.clone()
        };
        let text_color = if is_empty {
            with_alpha(theme.muted_foreground, 0.55)
        } else {
            theme.foreground
        };
        let hover_bg = with_alpha(theme.muted, 0.6);
        let edit_val = raw_val.clone();
        let edit_key = def.field.clone();

        let value_box = div()
            .id(SharedString::from(format!("ip-field-{field_key}")))
            .flex_1()
            .min_w_0()
            .min_h(px(24.))
            .px(px(6.))
            .py(px(3.))
            .rounded(px(theme.radius_sm))
            .border_b_1()
            .border_color(theme.border_soft)
            .cursor(CursorStyle::IBeam)
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _ev, window, cx| {
                this.begin_field_edit(&edit_key, edit_val.clone(), 13.0, window, cx);
            }))
            .child(
                div()
                    .text_size(px(13. * theme.scale))
                    .line_height(px(18. * theme.scale))
                    .text_color(text_color)
                    .when(f_rtl, |d| d.text_right())
                    .child(display),
            );

        let link = field_link(field_key, &raw_val);
        let pmid_chip_url = match field_key {
            "PMID" | "pmid" => normalize_pmid(&raw_val).and_then(|pmid| {
                pubmed_url(&LocateItem {
                    pmid,
                    ..Default::default()
                })
            }),
            "extra" => extra_pubmed_url,
            _ => None,
        };
        let pmc_chip_url = match field_key {
            "PMCID" | "pmcid" => normalize_pmcid(&raw_val).and_then(|pmcid| {
                pmc_url(&LocateItem {
                    pmcid,
                    ..Default::default()
                })
            }),
            "extra" => extra_pmc_url,
            _ => None,
        };
        let quick_chips = if pmid_chip_url.is_some() || pmc_chip_url.is_some() {
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(5.))
                .px(px(6.))
                .pt(px(2.));
            if let Some(url) = pmid_chip_url {
                let chip_id = if field_key == "extra" {
                    "ip-extra-view-pubmed"
                } else {
                    "ip-field-view-pubmed"
                };
                row = row.child(render_external_chip(
                    SharedString::from(chip_id),
                    "itempane-view-pubmed",
                    "View on PubMed",
                    url,
                    theme,
                    cx,
                ));
            }
            if let Some(url) = pmc_chip_url {
                let chip_id = if field_key == "extra" {
                    "ip-extra-view-pmc"
                } else {
                    "ip-field-view-pmc"
                };
                row = row.child(render_external_chip(
                    SharedString::from(chip_id),
                    "itempane-view-pmc",
                    "View on PMC",
                    url,
                    theme,
                    cx,
                ));
            }
            Some(row)
        } else {
            None
        };
        let hint = (def.editor == FieldEditor::Date)
            .then(|| date_parts_hint(&raw_val))
            .flatten();
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(3.))
            .child(
                div()
                    .flex()
                    .items_start()
                    .w_full()
                    .gap(px(2.))
                    .child(value_box)
                    .when_some(link, |d, url| {
                        d.child(
                            icon_button(
                                SharedString::from(format!("ip-field-open-{field_key}")),
                                "external-link",
                                24.,
                                13.,
                                false,
                                false,
                                theme,
                            )
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.open_field_link(&url, cx);
                            })),
                        )
                    }),
            )
            .when_some(quick_chips, |d, chips| d.child(chips))
            .when_some(hint, |d, h| d.child(date_hint_line(h, theme)))
            .into_any_element()
    };

    render_meta_row(&def.label, info_field_icon(field_key), val_el, theme)
}

/// "Changing to X will remove these fields: ..." with Cancel and Change Item Type buttons.
fn render_type_change_warning(
    plan: &TypeChangePlan,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(6.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.warning_foreground)
        .bg(theme.warning)
        .p(px(8.))
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(6.))
                .child(icon("triangle-alert", 14., theme.warning_foreground))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.warning_foreground)
                        .child(format!(
                            "Changing to {} will remove these fields: {}.",
                            plan.to_label,
                            plan.lost.join(", ")
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(6.))
                .child(
                    render_small_action_btn("ip-type-change-cancel", "x", "Cancel", theme)
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.cancel_item_type_change(cx);
                        })),
                )
                .child(
                    div()
                        .id("ip-type-change-confirm")
                        .flex()
                        .h(px(theme.fixed_height(24.)))
                        .items_center()
                        .rounded(px(theme.radius_md))
                        .bg(theme.primary)
                        .px(px(10.))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.confirm_item_type_change(cx);
                        }))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_foreground)
                                .whitespace_nowrap()
                                .child("Change Item Type"),
                        ),
                ),
        )
        .into_any_element()
}

pub fn render_info_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let item_key = data_str(detail, "key").to_owned();
    let (editing_field, citekey, plugin_sections) = {
        let st = view.state.read(cx);
        let ck = st.compute_citekey(detail);
        let secs: Vec<PluginSectionDef> = st
            .plugins
            .sections
            .iter()
            .filter(|sec| {
                st.plugins
                    .plugins
                    .iter()
                    .find(|p| p.id == sec.plugin_id)
                    .map_or(true, |p| p.enabled)
            })
            .cloned()
            .collect();
        (st.editing_field.clone(), ck, secs)
    };
    let is_citekey_pinned = view.state.read(cx).bbt_is_pinned(&item_key);
    let citekey_wait = view.state.read(cx).bbt_key_wait(detail);
    let item_type_str = item_type_label(data_str(detail, "itemType"));
    let item_lang = {
        let l = data_str(detail, "language").trim();
        (!l.is_empty()).then_some(l)
    };
    let item_type_id = data_str(detail, "itemType").to_owned();
    let raw_creators: Vec<(usize, crate::util::CreatorRow)> = detail
        .data
        .get("creators")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .filter_map(|(idx, c)| {
                    let row = crate::util::creator_row_from_json(c);
                    (!row.is_empty()).then_some((idx, row))
                })
                .collect()
        })
        .unwrap_or_default();
    let expanded_creators = view.expanded_creators;
    let type_picker_open = view.type_picker_open;
    let pending_type = view
        .pending_type_change
        .clone()
        .filter(|p| p.item_key == item_key);
    let info_defs = info_fields(&item_type_id);
    let has_pmid_row = info_defs
        .iter()
        .any(|f| f.field == "PMID" || f.field == "pmid");
    let has_pmcid_row = info_defs
        .iter()
        .any(|f| f.field == "PMCID" || f.field == "pmcid");
    let extra_locate = LocateItem {
        extra: data_str(detail, "extra").to_owned(),
        ..Default::default()
    };
    let extra_pubmed_url = if has_pmid_row {
        let dedicated = normalize_pmid(data_str(detail, "PMID"))
            .or_else(|| normalize_pmid(data_str(detail, "pmid")));
        let from_extra = pmid_of(&extra_locate);
        if !from_extra.is_empty() && Some(&from_extra) != dedicated.as_ref() {
            pubmed_url(&extra_locate)
        } else {
            None
        }
    } else {
        extract_pmid(detail).and_then(|pmid| {
            pubmed_url(&LocateItem {
                pmid,
                ..Default::default()
            })
        })
    };
    let extra_pmc_url = if has_pmcid_row {
        let dedicated = normalize_pmcid(data_str(detail, "PMCID"))
            .or_else(|| normalize_pmcid(data_str(detail, "pmcid")));
        let from_extra = pmcid_of(&extra_locate);
        if !from_extra.is_empty() && Some(&from_extra) != dedicated.as_ref() {
            pmc_url(&extra_locate)
        } else {
            None
        }
    } else {
        extract_pmcid(detail).and_then(|pmcid| {
            pmc_url(&LocateItem {
                pmcid,
                ..Default::default()
            })
        })
    };

    let plugin_header_badge = if !plugin_sections.is_empty() {
        let n = plugin_sections.len();
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .bg(theme.primary_soft)
                .border_1()
                .border_color(theme.primary_line)
                .px(px(7.))
                .py(px(1.))
                .child(icon("puzzle", 11., theme.primary_deep))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .whitespace_nowrap()
                        .child(if n == 1 {
                            "1 plugin".to_owned()
                        } else {
                            format!("{n} plugins")
                        }),
                )
                .into_any_element(),
        )
    } else {
        None
    };

    render_section_frame(
        view,
        "info",
        "Info",
        "info",
        None,
        true,
        plugin_header_badge,
        theme,
        cx,
        |cx| {
            let mut col = div().flex().flex_col().w_full().gap(px(2.));
            *view.rendered_info_fields.borrow_mut() =
                info_defs.iter().map(|f| f.field.clone()).collect();

            // Item Type row: the type's name and, unless the item is a note or an attachment, a
            // list of every type to change it to.
            let type_value: AnyElement = if item_type_changeable(&item_type_id) {
                let shown_type = pending_type.as_ref().map_or_else(
                    || item_type_display(&item_type_id),
                    |p| p.plan.to_label.clone(),
                );
                let hover_bg = theme.accent;
                let mut stack = div().relative().w_full().child(
                    div()
                        .id("ip-item-type-btn")
                        .flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .rounded(px(theme.radius_sm))
                        .border_1()
                        .border_color(if type_picker_open {
                            theme.primary_line
                        } else {
                            theme.border_soft
                        })
                        .bg(theme.background)
                        .px(px(6.))
                        .py(px(3.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.toggle_type_picker(cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13. * theme.scale))
                                .line_height(px(18. * theme.scale))
                                .text_color(theme.foreground)
                                .child(shown_type),
                        )
                        .child(icon("chevrons-up-down", 11., theme.muted_foreground)),
                );
                if type_picker_open {
                    let mut list = div()
                        .id("ip-item-type-list")
                        .occlude()
                        .flex()
                        .flex_col()
                        .w(px(theme.fixed_height(220.)))
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .track_scroll(&view.type_picker_scroll)
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .shadow(theme.raised_shadow())
                        .p(px(4.))
                        .pr(px(10.))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
                    for (type_id, label) in item_type_options(&item_type_id) {
                        let is_current = type_id == item_type_id;
                        let key = item_key.clone();
                        let to = type_id.clone();
                        list = list.child(
                            div()
                                .id(SharedString::from(format!("ip-item-type-opt-{type_id}")))
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(6.))
                                .rounded(px(theme.radius_sm))
                                .px(px(6.))
                                .py(px(4.))
                                .cursor_pointer()
                                .when(is_current, |d| d.bg(theme.primary_soft))
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    this.request_item_type_change(&key, &to, cx);
                                }))
                                .child(
                                    div()
                                        .w(px(12.))
                                        .flex_none()
                                        .when(is_current, |d| d.child(icon("check", 12., theme.primary))),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5 * theme.scale))
                                        .text_color(theme.foreground)
                                        .child(label),
                                ),
                        );
                    }
                    let mut list_wrap = div().relative().w(px(theme.fixed_height(220.))).child(list);
                    if let Some(thumb) = scroll_thumb_overlay(&view.type_picker_scroll, theme) {
                        list_wrap = list_wrap.child(thumb);
                    }
                    stack = stack.child(
                        div()
                            .absolute()
                            .top_full()
                            .left_0()
                            .mt(px(4.))
                            .child(deferred(
                                anchored()
                                    .anchor(Anchor::TopLeft)
                                    .snap_to_window_with_margin(px(8.))
                                    .child(list_wrap),
                            )),
                    );
                }
                stack.into_any_element()
            } else {
                div()
                    .px(px(6.))
                    .py(px(3.))
                    .text_size(px(13. * theme.scale))
                    .line_height(px(18. * theme.scale))
                    .text_color(theme.foreground)
                    .child(item_type_str)
                    .into_any_element()
            };
            col = col.child(render_meta_row("Item Type", Some("shapes"), type_value, theme));
            if let Some(pending) = pending_type.as_ref() {
                col = col.child(render_meta_row(
                    "",
                    None,
                    render_type_change_warning(&pending.plan, theme, cx),
                    theme,
                ));
            }

            // Better BibTeX citation key.
            {
                let ck_copy = item_key.clone();
                let menu_key = item_key.clone();
                let hover_bg = theme.accent;
                let group = SharedString::from("ip-citekey-row");
                let chip_row = div()
                    .group(group.clone())
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .w_full()
                    .min_w_0()
                    .px(px(4.))
                    .py(px(2.))
                    .child(
                        div()
                            .id("ip-citekey-chip")
                            .flex_1()
                            .min_w_0()
                            .font_family(theme.font_mono.clone())
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.foreground)
                            .truncate()
                            .tooltip(crate::header::text_tooltip(citekey.clone()))
                            .child(citekey.clone()),
                    )
                    .child(
                        div()
                            .id("ip-citekey-copy")
                            .flex_none()
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(theme.radius_sm))
                            .opacity(0.)
                            .group_hover(group.clone(), |s| s.opacity(1.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .tooltip(crate::header::text_tooltip("Copy citation key"))
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.copy_citation_keys(std::slice::from_ref(&ck_copy), cx);
                                });
                            }))
                            .child(icon("copy", 11., theme.muted_foreground)),
                    )
                    // Pin toggle: always shown while the key is pinned (it doubles as the pinned
                    // mark and unpins on click); shown on hover otherwise, to pin.
                    .child(
                        div()
                            .id("ip-citekey-pin")
                            .debug_selector(move || {
                                let name = if is_citekey_pinned { "ip-citekey-pinned" } else { "ip-citekey-pin" };
                                name.into()
                            })
                            .flex_none()
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(theme.radius_sm))
                            .when(!is_citekey_pinned, |d| {
                                d.opacity(0.).group_hover(group, |s| s.opacity(1.))
                            })
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .tooltip(crate::header::text_tooltip(if is_citekey_pinned {
                                "Pinned: keeps this key when the title or authors change. Click to unpin."
                            } else {
                                "Pin this key so it stays the same when the title or authors change"
                            }))
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.state.update(cx, |s, cx| s.bbt_toggle_citekey_pin(&menu_key, cx));
                            }))
                            .child(icon(
                                "pin",
                                11.,
                                if is_citekey_pinned { theme.foreground } else { theme.muted_foreground },
                            )),
                    );
                let key_row = if let Some(wait) = citekey_wait {
                    div()
                        .debug_selector(|| "ip-citekey-pending".into())
                        .flex()
                        .items_center()
                        .min_h(px(26.))
                        .px(px(4.))
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(wait)
                } else {
                    chip_row
                };
                col = col.child(render_meta_row(
                    "Citekey",
                    Some("key-round"),
                    key_row.into_any_element(),
                    theme,
                ));
            }

            // The title comes first, then the creators, then the item type's other fields.
            if let Some(def) = info_defs.iter().find(|f| f.is_title()) {
                col = col.child(render_info_field_row(
                    view,
                    detail,
                    def,
                    editing_field.as_deref(),
                    item_lang,
                    None,
                    None,
                    theme,
                    cx,
                ));
            }

            // Creators list (inline add, edit name, click-to-cycle role, remove)
            let is_adding_creator = editing_field.as_deref() == Some("creator:new");
            let total_creators = raw_creators.len();
            let limit = if total_creators <= COLLAPSE_CREATORS_AT || expanded_creators {
                total_creators
            } else {
                SHOW_CREATORS_WHEN_COLLAPSED
            };

            for (raw_idx, creator) in raw_creators.iter().take(limit) {
                let raw_idx = *raw_idx;
                let role_label =
                    crate::util::creator_label_for(&item_type_id, &creator.creator_type);
                let edit_field_id = format!("creator:{raw_idx}");
                let is_editing_creator = editing_field.as_deref() == Some(edit_field_id.as_str());
                let two_field = if is_editing_creator {
                    view.creator_two_field
                } else {
                    creator.two_field
                };

                let drag_label = {
                    let name = if creator.two_field {
                        crate::util::join_creator_name(&creator.first, &creator.last)
                    } else {
                        creator.last.clone()
                    };
                    if name.is_empty() {
                        role_label.clone()
                    } else {
                        name
                    }
                };
                let row_group = SharedString::from(format!("ip-creator-grp-{raw_idx}"));
                let grip_hover = with_alpha(theme.foreground, 0.08);
                let grip = div()
                    .id(SharedString::from(format!("ip-creator-grip-{raw_idx}")))
                    .flex()
                    .flex_none()
                    .w(px(16.))
                    .h(px(20.))
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_sm))
                    .cursor(CursorStyle::OpenHand)
                    .opacity(0.45)
                    .group_hover(row_group.clone(), |s| s.opacity(1.0))
                    .hover(move |s| s.bg(grip_hover))
                    .tooltip(crate::header::text_tooltip("Drag to reorder"))
                    .on_drag(
                        DragCreatorPayload {
                            item_key: item_key.clone(),
                            index: raw_idx,
                            label: drag_label,
                        },
                        |payload: &DragCreatorPayload, _pos, _w, cx| {
                            cx.new(|_| CreatorDragGhost(SharedString::from(payload.label.clone())))
                        },
                    )
                    .child(icon("grip-vertical", 12., theme.muted_foreground));

                let role_pill = creator_role_pill(raw_idx, role_label, &creator.creator_type, &item_key, theme, cx);
                let fields = creator_fields_row(
                    view,
                    &edit_field_id,
                    &item_key,
                    Some(raw_idx),
                    is_editing_creator,
                    two_field,
                    Some(creator),
                    item_lang,
                    theme,
                    cx,
                );

                let bar = theme.primary;
                let drag_key = item_key.clone();
                let drop_key = item_key.clone();

                col = col.child(
                    div()
                        .id(SharedString::from(format!("ip-creator-row-{raw_idx}")))
                        .group(row_group)
                        .flex()
                        .items_start()
                        .gap_x(px(12.))
                        .py(px(2.))
                        .w_full()
                        .drag_over::<DragCreatorPayload>(move |style, dragged, _w, _cx| {
                            if dragged.item_key != drag_key || dragged.index == raw_idx {
                                style
                            } else if dragged.index < raw_idx {
                                style.border_b_2().border_color(bar)
                            } else {
                                style.border_t_2().border_color(bar)
                            }
                        })
                        .on_drop::<DragCreatorPayload>(cx.listener(
                            move |this, payload: &DragCreatorPayload, _w, cx| {
                                if payload.item_key == drop_key && payload.index != raw_idx {
                                    this.move_creator_row(&drop_key, payload.index, raw_idx, cx);
                                }
                            },
                        ))
                        .child(
                            div()
                                .w(px(theme.fixed_height(META_LABEL_W)))
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(2.))
                                .pt(px(2.))
                                .overflow_hidden()
                                .child(grip)
                                .child(role_pill),
                        )
                        .child(div().flex_1().min_w_0().child(fields)),
                );
            }

            if total_creators > COLLAPSE_CREATORS_AT {
                let hidden = total_creators.saturating_sub(limit);
                let primary = theme.primary;
                let toggle_label = if hidden > 0 {
                    format!("Show {hidden} more…")
                } else {
                    "Show fewer".to_owned()
                };
                col = col.child(render_meta_row(
                    "",
                    None,
                    div()
                        .id("ip-creators-toggle")
                        .px(px(6.))
                        .py(px(2.))
                        .cursor_pointer()
                        .text_size(px(12. * theme.scale))
                        .text_color(primary)
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.expanded_creators = !this.expanded_creators;
                            cx.notify();
                        }))
                        .child(toggle_label)
                        .into_any_element(),
                    theme,
                ));
            }

            if is_adding_creator {
                let new_role = crate::util::creator_label_for(
                    &item_type_id,
                    &raw_creators
                        .last()
                        .map(|(_, r)| r.creator_type.clone())
                        .unwrap_or_else(|| crate::util::primary_creator_type(&item_type_id)),
                );
                let fields = creator_fields_row(
                    view,
                    "creator:new",
                    &item_key,
                    None,
                    true,
                    view.creator_two_field,
                    None,
                    item_lang,
                    theme,
                    cx,
                );
                col = col.child(render_meta_row(
                    &new_role,
                    None,
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .w_full()
                        .child(fields)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .id("ip-creator-add-save")
                                        .flex()
                                        .h(px(theme.fixed_height(22.)))
                                        .items_center()
                                        .rounded(px(theme.radius_sm))
                                        .bg(theme.primary)
                                        .px(px(8.))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _ev, _window, cx| {
                                            this.commit_field_edit(cx);
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(11. * theme.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.primary_foreground)
                                                .child("Add"),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("ip-creator-add-cancel")
                                        .flex()
                                        .h(px(theme.fixed_height(22.)))
                                        .items_center()
                                        .rounded(px(theme.radius_sm))
                                        .border_1()
                                        .border_color(theme.border)
                                        .px(px(7.))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _ev, _window, cx| {
                                            this.cancel_field_edit(cx);
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(11. * theme.scale))
                                                .text_color(theme.muted_foreground)
                                                .child("Cancel"),
                                        ),
                                ),
                        )
                        .into_any_element(),
                    theme,
                ));
            } else {
                let add_label = if total_creators == 0 { "Author" } else { "" };
                let hover_add = theme.accent;
                col = col.child(render_meta_row(
                    add_label,
                    None,
                    div()
                        .id("ip-creator-add")
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .w(px(theme.fixed_height(110.)))
                        .rounded(px(theme.radius_sm))
                        .px(px(6.))
                        .py(px(3.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_add))
                        .on_click(cx.listener(|this, _ev, window, cx| {
                            this.begin_creator_edit("creator:new", false, window, cx);
                        }))
                        .child(icon("plus", 12., theme.primary))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary)
                                .whitespace_nowrap()
                                .child("Add creator"),
                        )
                        .into_any_element(),
                    theme,
                ));
            }

            // Every other field of the item type, in Zotero's order (click to edit)
            for def in info_defs.iter().filter(|f| !f.is_title()) {
                let is_extra = def.field == "extra";
                col = col.child(render_info_field_row(
                    view,
                    detail,
                    def,
                    editing_field.as_deref(),
                    item_lang,
                    if is_extra {
                        extra_pubmed_url.clone()
                    } else {
                        None
                    },
                    if is_extra {
                        extra_pmc_url.clone()
                    } else {
                        None
                    },
                    theme,
                    cx,
                ));
            }

            // Read-only timestamps: Date Added & Date Modified (strictly LTR)
            let date_added = fmt_timestamp(data_str(detail, "dateAdded"));
            let date_modified = fmt_timestamp(data_str(detail, "dateModified"));

            col = col.child(render_meta_row(
                "Date Added",
                Some("calendar-plus"),
                div()
                    .px(px(6.))
                    .py(px(3.))
                    .text_size(px(12.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(if date_added.is_empty() {
                        "—".to_owned()
                    } else {
                        bidi_isolate(&date_added, Dir::Ltr)
                    })
                    .into_any_element(),
                theme,
            ));
            col = col.child(render_meta_row(
                "Date Modified",
                Some("calendar-clock"),
                div()
                    .px(px(6.))
                    .py(px(3.))
                    .text_size(px(12.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(if date_modified.is_empty() {
                        "—".to_owned()
                    } else {
                        bidi_isolate(&date_modified, Dir::Ltr)
                    })
                    .into_any_element(),
                theme,
            ));

            col
        },
    )
}

// ---------------------------------------------------------------------------
// 2. Abstract
// ---------------------------------------------------------------------------

pub fn render_abstract_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let abstract_text = data_str(detail, "abstractNote").to_owned();
    let item_lang = {
        let l = data_str(detail, "language").trim();
        (!l.is_empty()).then_some(l)
    };
    let is_editing = view.state.read(cx).editing_field.as_deref() == Some("abstractNote");

    render_section_frame(
        view,
        "abstract",
        "Abstract",
        "align-left",
        None,
        false,
        None,
        theme,
        cx,
        |cx| {
            if is_editing {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .w_full()
                    .child(
                        div()
                            .w_full()
                            .rounded(px(theme.radius_md))
                            .border_1()
                            .border_color(theme.ring)
                            .bg(theme.background)
                            .px(px(8.))
                            .py(px(6.))
                            .child(view.field_input.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id("ip-abs-save")
                                    .flex()
                                    .h(px(theme.fixed_height(24.)))
                                    .items_center()
                                    .rounded(px(theme.radius_sm))
                                    .bg(theme.primary)
                                    .px(px(10.))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _ev, _window, cx| {
                                        this.commit_field_edit(cx);
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(11.5 * theme.scale))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.primary_foreground)
                                            .child("Save"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("ip-abs-cancel")
                                    .flex()
                                    .h(px(theme.fixed_height(24.)))
                                    .items_center()
                                    .rounded(px(theme.radius_sm))
                                    .border_1()
                                    .border_color(theme.border)
                                    .px(px(8.))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _ev, _window, cx| {
                                        this.cancel_field_edit(cx);
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(11.5 * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child("Cancel"),
                                    ),
                            ),
                    )
            } else {
                let is_empty = abstract_text.is_empty();
                let abs_dir =
                    field_direction("abstractNote", None, item_lang).resolve(&abstract_text);
                let abs_rtl = !is_empty && abs_dir == Dir::Rtl;
                let display = if is_empty {
                    "Add abstract…".to_owned()
                } else if abs_rtl {
                    bidi_isolate(&abstract_text, Dir::Rtl)
                } else {
                    abstract_text.clone()
                };
                let fg = if is_empty {
                    with_alpha(theme.muted_foreground, 0.7)
                } else {
                    theme.foreground
                };
                let hover_bg = with_alpha(theme.muted, 0.6);
                let val_for_edit = abstract_text.clone();

                div().w_full().child(
                    div()
                        .id("ip-abstract-block")
                        .w_full()
                        .min_h(px(28.))
                        .rounded(px(theme.radius_sm))
                        .px(px(6.))
                        .py(px(4.))
                        .cursor(CursorStyle::IBeam)
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _ev, window, cx| {
                            this.begin_field_edit(
                                "abstractNote",
                                val_for_edit.clone(),
                                13.0,
                                window,
                                cx,
                            );
                        }))
                        .child(
                            div()
                                .text_size(px(13. * theme.scale))
                                .line_height(px(19. * theme.scale))
                                .text_color(fg)
                                .when(abs_rtl, |d| d.text_right())
                                .child(display),
                        ),
                )
            }
        },
    )
}

// ---------------------------------------------------------------------------
// 3. Notes (Zotero-Schema Rich Notes)
// ---------------------------------------------------------------------------

pub fn render_notes_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let parent_key = data_str(detail, "key").to_owned();
    let notes: Vec<&ChildSummary> = detail
        .children
        .iter()
        .filter(|c| c.item_type == "note")
        .collect();
    let notes_count = notes.len() as i64;
    let open_note_key = view.open_note_key.clone();

    let add_btn = render_small_action_btn("ip-notes-add-head", "plus", "Add Note", theme)
        .on_click(cx.listener({
            let pk = parent_key.clone();
            move |this, _ev, _window, cx| {
                this.state.update(cx, |s, cx| {
                    s.create_child_note(&pk, cx);
                });
            }
        }))
        .into_any_element();

    render_section_frame(
        view,
        "notes",
        "Notes",
        "sticky-note",
        Some(notes_count),
        false,
        Some(add_btn),
        theme,
        cx,
        |cx| {
            if notes.is_empty() {
                let pk = parent_key.clone();
                return div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(render_empty_hint("No notes", theme))
                    .child(
                        render_small_action_btn("ip-notes-add-empty", "plus", "Add Note", theme)
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.create_child_note(&pk, cx);
                                });
                            })),
                    );
            }

            let mut list = div().flex().flex_col().w_full().gap(px(4.));
            for note in notes {
                let nk = note.key.clone();
                let is_open = open_note_key.as_deref() == Some(nk.as_str());
                let note_html = view.load_note_html_cached(&nk, "", cx);
                let preview = view.load_note_preview_cached(&nk, "", &note_html, cx);
                let display_title = if !note.title.trim().is_empty() {
                    note.title.clone()
                } else {
                    preview.fallback_title
                };
                let hover_bg = theme.accent;
                let row_bg = if is_open {
                    theme.accent
                } else {
                    Hsla::transparent_black()
                };

                let editor_box = if is_open {
                    Some(
                        div()
                            .debug_selector(|| "ip-open-note-editor".into())
                            .mt(px(4.))
                            .mb(px(6.))
                            .w_full()
                            .child(render_note_editor_box(
                                view,
                                &nk,
                                &note_html,
                                &parent_key,
                                true,
                                theme,
                                cx,
                            )),
                    )
                } else {
                    None
                };

                let backlinks = preview.backlinks;
                let backlink_strip = if backlinks.is_empty() {
                    None
                } else {
                    let mut strip = div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.))
                        .pl(px(24.))
                        .pr(px(4.))
                        .pt(px(2.))
                        .pb(px(4.));
                    for (bl_idx, bl) in backlinks.into_iter().enumerate() {
                        let accent = bl
                            .color
                            .as_deref()
                            .and_then(parse_css_color)
                            .unwrap_or(theme.amber);
                        let pill = theme.tinted_pill(accent);
                        let pill_hover = pill.hover_bg;
                        let snippet_display = safe_truncate_chars(&bl.text, 38);
                        let page_tag = bl
                            .page_label
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(|p| format!("p. {p}"))
                            .unwrap_or_else(|| format!("p. {}", bl.page_index + 1));

                        let pk = parent_key.clone();
                        let att_key = bl.attachment_key.clone();
                        let p_idx = bl.page_index;
                        let p_lbl = bl.page_label.clone();
                        let quote_snip = bl.text.clone();

                        strip = strip.child(
                            div()
                                .id(SharedString::from(format!("ip-note-bl-{nk}-{bl_idx}")))
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(4.))
                                .rounded(px(theme.radius_sm))
                                .bg(pill.bg)
                                .border_1()
                                .border_color(pill.border)
                                .px(px(6.))
                                .py(px(2.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(pill_hover))
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    cx.stop_propagation();
                                    this.jump_to_annotation_backlink(
                                        &pk,
                                        att_key.as_deref(),
                                        p_idx,
                                        p_lbl.as_deref(),
                                        Some(quote_snip.clone()),
                                        cx,
                                    );
                                }))
                                .child(div().size(px(6.)).flex_none().rounded_full().bg(accent))
                                .child(
                                    div()
                                        .text_size(px(11. * theme.scale))
                                        .text_color(theme.foreground)
                                        .whitespace_nowrap()
                                        .child(snippet_display),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .rounded(px(theme.radius_sm))
                                        .bg(with_alpha(theme.background, 0.72))
                                        .px(px(4.))
                                        .py(px(1.))
                                        .text_size(px(9.5 * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.muted_foreground)
                                        .whitespace_nowrap()
                                        .child(page_tag),
                                ),
                        );
                    }
                    Some(strip)
                };

                let row = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .child(
                        div()
                            .id(SharedString::from(format!("ip-note-row-{nk}")))
                            .flex()
                            .w_full()
                            .items_center()
                            .gap(px(6.))
                            .rounded(px(theme.radius_sm))
                            .px(px(6.))
                            .py(px(4.))
                            .bg(row_bg)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener({
                                let nk = nk.clone();
                                let html = note_html.clone();
                                move |this, _ev, _window, cx| {
                                    if this.open_note_key.as_deref() == Some(nk.as_str()) {
                                        if this.is_note_editing() {
                                            this.save_active_note(cx);
                                        }
                                        this.open_note_key = None;
                                        this.note_view_mode = NoteViewMode::Rich;
                                    } else {
                                        this.open_note_key = Some(nk.clone());
                                        this.note_view_mode = NoteViewMode::Rich;
                                        this.fill_note_input(&nk, &html, cx);
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(icon("sticky-note", 15., theme.amber))
                            .child({
                                let note_rtl = is_rtl(&display_title);
                                let note_title_display = auto_bidi(&display_title);
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(13. * theme.scale))
                                    .text_color(theme.foreground)
                                    .when(note_rtl, |d| d.text_right())
                                    .child(note_title_display)
                            })
                            .child(
                                icon_button(
                                    SharedString::from(format!("ip-note-tab-btn-{nk}")),
                                    "maximize-2",
                                    22.,
                                    12.,
                                    false,
                                    false,
                                    theme,
                                )
                                .on_click(cx.listener({
                                    let nk = nk.clone();
                                    let pk = parent_key.clone();
                                    let title = display_title.clone();
                                    move |this, _ev, _window, cx| {
                                        cx.stop_propagation();
                                        this.state.update(cx, |s, cx| {
                                            s.open_note_tab(
                                                &nk,
                                                &title,
                                                Some(pk.clone()),
                                                None,
                                                cx,
                                            );
                                        });
                                    }
                                })),
                            )
                            .child(
                                icon_button(
                                    SharedString::from(format!("ip-note-edit-btn-{nk}")),
                                    "pencil",
                                    22.,
                                    13.,
                                    false,
                                    false,
                                    theme,
                                )
                                .on_click(cx.listener({
                                    let nk = nk.clone();
                                    let html = note_html.clone();
                                    move |this, _ev, window, cx| {
                                        cx.stop_propagation();
                                        this.open_note_for_editing(&nk, &html, window, cx);
                                    }
                                })),
                            )
                            .child(
                                icon_button(
                                    SharedString::from(format!("ip-note-trash-btn-{nk}")),
                                    "trash-2",
                                    22.,
                                    13.,
                                    false,
                                    false,
                                    theme,
                                )
                                .on_click(cx.listener({
                                    let nk = nk.clone();
                                    move |this, _ev, _window, cx| {
                                        cx.stop_propagation();
                                        if this.open_note_key.as_deref() == Some(nk.as_str()) {
                                            this.open_note_key = None;
                                            this.note_view_mode = NoteViewMode::Rich;
                                        }
                                        this.invalidate_note_cache(&nk);
                                        this.state.update(cx, |s, cx| {
                                            s.set_items_deleted(&[nk.clone()], true, cx);
                                        });
                                    }
                                })),
                            ),
                    )
                    .when_some(backlink_strip, |container, strip| container.child(strip))
                    .when_some(editor_box, |container, box_el| container.child(box_el));

                list = list.child(row);
            }
            list
        },
    )
}

// ---------------------------------------------------------------------------
// 4. Attachments (Full Workflow + Inline Preview Card)
// ---------------------------------------------------------------------------

/// Resolved attachment paths and addresses. Looking one up queries the library and checks the
/// disk, so it is kept until the library or the selected item changes.
#[derive(Default)]
pub(crate) struct AttachmentTargets {
    stamp: (u64, u64),
    by_key: HashMap<String, (Option<String>, Option<String>)>,
}

pub(crate) fn resolve_attachment_path_in_cache(
    targets: &std::cell::RefCell<AttachmentTargets>,
    stamp: (u64, u64),
    state: &Entity<AppState>,
    att_key: &str,
    cx: &App,
) -> (Option<String>, Option<String>) {
    let mut targets = targets.borrow_mut();
    if targets.stamp != stamp {
        targets.stamp = stamp;
        targets.by_key.clear();
    }
    if let Some(found) = targets.by_key.get(att_key) {
        return found.clone();
    }
    let found = state.read(cx).resolve_attachment_path_and_url(att_key);
    targets.by_key.insert(att_key.to_owned(), found.clone());
    found
}

pub(crate) fn resolve_attachment_path_and_url(
    view: &ItemPaneView,
    att_key: &str,
    cx: &Context<ItemPaneView>,
) -> (Option<String>, Option<String>) {
    let seen = &view.last_observe_snapshot;
    let stamp = (seen.items_revision, seen.selected_detail_hash);
    resolve_attachment_path_in_cache(&view.attachment_targets, stamp, &view.state, att_key, cx)
}

pub fn render_attachments_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let parent_key = data_str(detail, "key").to_owned();
    let parent_title = data_str(detail, "title").to_owned();
    let is_standalone_att = data_str(detail, "itemType") == "attachment";
    let atts: Vec<ChildSummary> = detail
        .children
        .iter()
        .filter(|c| c.item_type == "attachment")
        .cloned()
        .collect();
    let count = atts.len() as i64;
    let attach_form = view.attach_form;
    let is_demo = view.state.read(cx).is_demo;

    let find_btn = render_small_action_btn("ip-att-find", "file-search", "Find Full Text", theme)
        .on_click(cx.listener({
            let pk = parent_key.clone();
            move |this, _ev, _window, cx| {
                this.state.update(cx, |s, cx| {
                    s.find_full_text_for_item(&pk, cx);
                });
            }
        }))
        .into_any_element();

    render_section_frame(
        view,
        "attachments",
        "Attachments",
        "paperclip",
        Some(count),
        false,
        Some(find_btn),
        theme,
        cx,
        |cx| {
            let mut body = div().flex().flex_col().w_full().gap(px(8.));

            // Attachments Toolbar: Attach Local File / Attach Link to URI / Retrieve Metadata
            let mut toolbar = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(5.))
                .w_full()
                .child(
                    render_small_action_btn(
                        "ip-att-toolbar-file",
                        "file-plus",
                        "Attach File…",
                        theme,
                    )
                    .when(attach_form == Some(AttachForm::StoredFile), |d| {
                        d.bg(theme.primary_soft).border_color(theme.primary_line)
                    })
                    .on_click(cx.listener(|this, _ev, window, cx| {
                        this.open_attach_form(AttachForm::StoredFile, window, cx);
                    })),
                )
                .child(
                    render_small_action_btn(
                        "ip-att-toolbar-link-file",
                        "file-input",
                        "Link to File…",
                        theme,
                    )
                    .when(attach_form == Some(AttachForm::LinkedFile), |d| {
                        d.bg(theme.primary_soft).border_color(theme.primary_line)
                    })
                    .on_click(cx.listener(|this, _ev, window, cx| {
                        this.open_attach_form(AttachForm::LinkedFile, window, cx);
                    })),
                )
                .child(
                    render_small_action_btn(
                        "ip-att-toolbar-uri",
                        "link",
                        "Attach Web Link…",
                        theme,
                    )
                    .when(attach_form == Some(AttachForm::WebLink), |d| {
                        d.bg(theme.primary_soft).border_color(theme.primary_line)
                    })
                    .on_click(cx.listener(|this, _ev, window, cx| {
                        this.open_attach_form(AttachForm::WebLink, window, cx);
                    })),
                );

            #[cfg(not(target_arch = "wasm32"))]
            if view.state.read(cx).can_find_pdf_via_library(&parent_key) {
                let key = parent_key.clone();
                toolbar = toolbar.child(
                    render_small_action_btn(
                        "ip-att-toolbar-library-pdf",
                        "shield",
                        "Find PDF via library sign-in",
                        theme,
                    )
                    .debug_selector(|| "ip-att-toolbar-library-pdf".into())
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.state
                            .update(cx, |s, cx| s.find_pdf_via_library(&key, cx));
                    })),
                );
            }

            let (is_retrievable_pdf, sparse_parent_pdf) = {
                let st = view.state.read(cx);
                let standalone = is_standalone_att && st.is_retrievable_pdf_attachment(&parent_key);
                let child_pdf = if standalone {
                    None
                } else {
                    st.retrievable_pdf_for_sparse_parent(&parent_key)
                };
                (standalone, child_pdf)
            };
            if is_retrievable_pdf {
                let pk_meta = parent_key.clone();
                toolbar = toolbar.child(
                    render_small_action_btn(
                        "ip-att-toolbar-meta",
                        "wand-sparkles",
                        "Retrieve Metadata for PDF",
                        theme,
                    )
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.state.update(cx, |s, cx| {
                            s.retrieve_metadata_for_pdfs(vec![pk_meta.clone()], cx);
                        });
                    })),
                );
            } else if let Some(att_key) = sparse_parent_pdf {
                let pk_meta = parent_key.clone();
                toolbar = toolbar.child(
                    render_small_action_btn(
                        "ip-att-toolbar-meta-child",
                        "wand-sparkles",
                        "Retrieve Metadata from PDF",
                        theme,
                    )
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.state.update(cx, |s, cx| {
                            s.retrieve_metadata_from_child_pdf(
                                pk_meta.clone(),
                                att_key.clone(),
                                cx,
                            );
                        });
                    })),
                );
            }

            body = body.child(toolbar);

            // Inline Quick-Attach Form (Local File or Linked URI)
            if let Some(form) = attach_form {
                let is_file = form != AttachForm::WebLink;
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .gap(px(6.))
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .border_color(theme.primary_line)
                        .bg(theme.card)
                        .p(px(8.))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.primary_deep)
                                .child(match form {
                                    AttachForm::StoredFile => "ATTACH FILE",
                                    AttachForm::LinkedFile => "LINK TO FILE",
                                    AttachForm::WebLink => "ATTACH WEB LINK",
                                }),
                        )
                        .when(is_file, |d| {
                            d.child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(if form == AttachForm::StoredFile && !is_demo {
                                        "Zinc copies the file into the library. The original stays where it is."
                                    } else if form == AttachForm::StoredFile {
                                        "The demo library has no folder for files, so the file stays where it is."
                                    } else {
                                        "The file stays where it is, and Zinc does not sync it."
                                    }),
                            )
                        })
                        .child(if is_file {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .w_full()
                                .child(div().flex_1().min_w_0().child(view.attach_path_input.clone()))
                                .child(
                                    render_small_action_btn(
                                        "ip-att-form-browse",
                                        "folder-open",
                                        "Browse…",
                                        theme,
                                    )
                                    .on_click(cx.listener(|_this, _ev, _window, cx| {
                                        let rx = cx.prompt_for_paths(PathPromptOptions {
                                            files: true,
                                            directories: false,
                                            multiple: false,
                                            prompt: Some("Select a file to attach".into()),
                                        });
                                        cx.spawn(async move |this: WeakEntity<ItemPaneView>, cx: &mut AsyncApp| {
                                            if let Ok(Ok(Some(paths))) = rx.await {
                                                if let Some(first) = paths.into_iter().next() {
                                                    let path_str =
                                                        first.to_string_lossy().into_owned();
                                                    let filename = first
                                                        .file_name()
                                                        .and_then(|n| n.to_str())
                                                        .map(str::to_owned);
                                                    let _ = this.update(cx, |view, cx| {
                                                        view.attach_path_input.update(
                                                            cx,
                                                            |inp, cx| {
                                                                inp.set_text(path_str, cx);
                                                            },
                                                        );
                                                        if view
                                                            .attach_title_input
                                                            .read(cx)
                                                            .text()
                                                            .trim()
                                                            .is_empty()
                                                        {
                                                            if let Some(name) = filename {
                                                                view.attach_title_input.update(
                                                                    cx,
                                                                    |inp, cx| {
                                                                        inp.set_text(name, cx);
                                                                    },
                                                                );
                                                            }
                                                        }
                                                        cx.notify();
                                                    });
                                                }
                                            }
                                        })
                                        .detach();
                                    })),
                                )
                        } else {
                            div().w_full().child(view.attach_path_input.clone())
                        })
                        .child(div().w_full().child(view.attach_title_input.clone()))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .id("ip-att-form-submit")
                                        .debug_selector(|| "ip-att-form-submit".into())
                                        .flex()
                                        .h(px(theme.fixed_height(24.)))
                                        .items_center()
                                        .rounded(px(theme.radius_sm))
                                        .bg(theme.primary)
                                        .px(px(10.))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _ev, _window, cx| {
                                            this.submit_attach_form(cx);
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(11.5 * theme.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.primary_foreground)
                                                .child(match form {
                                                    AttachForm::StoredFile => "Attach File",
                                                    AttachForm::LinkedFile => "Link to File",
                                                    AttachForm::WebLink => "Attach Link",
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("ip-att-form-cancel")
                                        .flex()
                                        .h(px(theme.fixed_height(24.)))
                                        .items_center()
                                        .rounded(px(theme.radius_sm))
                                        .border_1()
                                        .border_color(theme.border)
                                        .px(px(8.))
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _ev, _window, cx| {
                                            this.attach_form = None;
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(11.5 * theme.scale))
                                                .text_color(theme.muted_foreground)
                                                .child("Cancel"),
                                        ),
                                ),
                        ),
                );
            }

            // A preview of each file attachment (a page image for PDFs, the picture for images,
            // a file card for everything else). Only the first few are drawn.
            for att in atts
                .iter()
                .filter(|a| a.link_mode.as_deref() != Some("linked_url"))
                .take(crate::previews::MAX_PREVIEWS)
            {
                body = body.child(crate::previews::render_preview_card(
                    view,
                    att,
                    &parent_key,
                    &parent_title,
                    theme,
                    cx,
                ));
            }

            if atts.is_empty() {
                body = body.child(render_empty_hint("No attachments", theme));
                return body;
            }

            // Attachment Rows with compact action buttons
            let mut list = div().flex().flex_col().w_full().gap(px(4.));
            for att in &atts {
                let (ic_name, ic_color) = attachment_icon_and_color(att, theme.muted_foreground);
                let is_url = att.link_mode.as_deref() == Some("linked_url");
                let is_linked_file = att.link_mode.as_deref() == Some("linked_file");
                let (resolved_path, resolved_url) =
                    resolve_attachment_path_and_url(view, &att.key, cx);
                let has_local_target = att.has_file || resolved_path.is_some();
                let missing = !is_url && !has_local_target;

                let att_key = att.key.clone();
                let att_title = if att.title.trim().is_empty() {
                    "Attachment".to_owned()
                } else {
                    att.title.clone()
                };
                let tab_title = if !parent_title.is_empty() {
                    parent_title.clone()
                } else {
                    att_title.clone()
                };
                let hover_bg = theme.accent;
                let annot_count = att.annotation_count;

                let open_key = att_key.clone();
                let open_title = tab_title.clone();
                let open_pk = parent_key.clone();
                let open_url = resolved_url.clone();

                let open_btn_key = att_key.clone();
                let open_btn_title = tab_title.clone();
                let open_btn_pk = parent_key.clone();
                let open_btn_url = resolved_url.clone();

                let rename_key = att_key.clone();

                let reveal_path = resolved_path.clone();

                let store_key = att_key.clone();
                let is_snapshot = att.link_mode.as_deref() == Some("imported_url")
                    && att
                        .content_type
                        .as_deref()
                        .map(|ct| {
                            let lower = ct.to_ascii_lowercase();
                            lower.starts_with("text/html")
                                || lower.starts_with("application/xhtml")
                        })
                        .unwrap_or(false);
                let mode_badge = if is_url {
                    "Web Link"
                } else if is_linked_file {
                    "Linked File"
                } else if is_snapshot {
                    "Snapshot"
                } else {
                    "Stored Copy"
                };

                list = list.child(
                    div()
                        .id(SharedString::from(format!("ip-att-{att_key}")))
                        .flex()
                        .flex_col()
                        .w_full()
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .border_color(theme.border_soft)
                        .bg(theme.background)
                        .px(px(8.))
                        .py(px(6.))
                        .gap(px(4.))
                        .hover(move |s| s.bg(hover_bg))
                        .child(
                            div()
                                .id(SharedString::from(format!("ip-att-main-{att_key}")))
                                .flex()
                                .w_full()
                                .items_center()
                                .gap(px(6.))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    if is_url {
                                        if let Some(ref u) = open_url {
                                            let _ = open_external_url_in_app(u, cx);
                                            this.state.update(cx, |s, cx| {
                                                s.toast(
                                                    "Opened URL",
                                                    Some(u.clone()),
                                                    ToastKind::Info,
                                                    cx,
                                                );
                                            });
                                        }
                                    } else if !missing {
                                        this.state.update(cx, |s, cx| {
                                            s.open_attachment_tab(
                                                &open_key,
                                                &open_title,
                                                &open_pk,
                                                cx,
                                            );
                                        });
                                    }
                                }))
                                .child(
                                    div()
                                        .flex_none()
                                        .when(missing, |d| d.opacity(0.4))
                                        .child(icon(ic_name, 15., ic_color)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_size(px(12.5 * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if missing {
                                            theme.muted_foreground
                                        } else {
                                            theme.foreground
                                        })
                                        .when(missing, |d| d.line_through())
                                        .child(att_title),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .rounded(px(theme.radius_sm))
                                        .bg(theme.muted)
                                        .px(px(5.))
                                        .py(px(1.))
                                        .text_size(px(10. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .whitespace_nowrap()
                                        .child(mode_badge),
                                )
                                .when(missing, |row| {
                                    row.child(
                                        div()
                                            .flex_none()
                                            .rounded(px(theme.radius_sm))
                                            .bg(theme.warning)
                                            .px(px(5.))
                                            .py(px(1.))
                                            .text_size(px(10. * theme.scale))
                                            .text_color(theme.warning_foreground)
                                            .whitespace_nowrap()
                                            .child("Missing"),
                                    )
                                })
                                .when(annot_count > 0, |row| {
                                    row.child(
                                        div()
                                            .flex()
                                            .flex_none()
                                            .items_center()
                                            .gap(px(2.))
                                            .child(icon(
                                                "message-square-text",
                                                11.,
                                                theme.muted_foreground,
                                            ))
                                            .child(
                                                div()
                                                    .text_size(px(10.5 * theme.scale))
                                                    .text_color(theme.muted_foreground)
                                                    .child(annot_count.to_string()),
                                            ),
                                    )
                                }),
                        )
                        .child(
                            // Compact action strip: Open · Rename from Metadata · Show in Explorer · Stored Copy
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(4.))
                                .pl(px(20.))
                                .child(
                                    render_compact_att_action(
                                        SharedString::from(format!("ip-att-act-open-{att_key}")),
                                        if is_url {
                                            "external-link"
                                        } else {
                                            reader_button_icon(att)
                                        },
                                        "Open",
                                        theme,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _ev, _window, cx| {
                                            cx.stop_propagation();
                                            if is_url {
                                                if let Some(ref u) = open_btn_url {
                                                    match open_external_url_in_app(u, cx) {
                                                        Ok(()) => {
                                                            this.state.update(cx, |s, cx| {
                                                                s.toast(
                                                                    "Opened link in browser",
                                                                    Some(u.clone()),
                                                                    ToastKind::Info,
                                                                    cx,
                                                                );
                                                            });
                                                        }
                                                        Err(e) => {
                                                            this.state.update(cx, |s, cx| {
                                                                s.toast(
                                                                    "Could not open URL",
                                                                    Some(e),
                                                                    ToastKind::Error,
                                                                    cx,
                                                                );
                                                            });
                                                        }
                                                    }
                                                }
                                            } else {
                                                this.state.update(cx, |s, cx| {
                                                    s.open_attachment_tab(
                                                        &open_btn_key,
                                                        &open_btn_title,
                                                        &open_btn_pk,
                                                        cx,
                                                    );
                                                });
                                            }
                                        },
                                    )),
                                )
                                .when(!is_url, |strip| {
                                    strip
                                        .child(
                                            render_compact_att_action(
                                                SharedString::from(format!("ip-att-act-rename-{att_key}")),
                                                "file-pen",
                                                "Rename from Metadata",
                                                theme,
                                            )
                                            .on_click(cx.listener(
                                                move |this, _ev, _window, cx| {
                                                    cx.stop_propagation();
                                                    this.state.update(cx, |s, cx| {
                                                        s.rename_attachments_from_metadata(
                                                            vec![rename_key.clone()],
                                                            cx,
                                                        );
                                                    });
                                                },
                                            )),
                                        )
                                        .child(
                                            render_compact_att_action(
                                                SharedString::from(format!(
                                                    "ip-att-act-reveal-{att_key}"
                                                )),
                                                "folder-open",
                                                file_manager_button_label(),
                                                theme,
                                            )
                                            .on_click(
                                                cx.listener(move |this, _ev, _window, cx| {
                                                    cx.stop_propagation();
                                                    let fm = file_manager_name();
                                                    match reveal_path.as_deref() {
                                                        Some(p) => {
                                                            match reveal_in_file_manager(p) {
                                                                Ok(()) => {
                                                                    this.state.update(
                                                                        cx,
                                                                        |s, cx| {
                                                                            s.toast(
                                                                    format!("Revealed in {fm}"),
                                                                    Some(p.to_owned()),
                                                                    ToastKind::Info,
                                                                    cx,
                                                                );
                                                                        },
                                                                    );
                                                                }
                                                                Err(e) => {
                                                                    this.state.update(
                                                                        cx,
                                                                        |s, cx| {
                                                                            s.toast(
                                                                    format!("Could not open {fm}"),
                                                                    Some(e),
                                                                    ToastKind::Error,
                                                                    cx,
                                                                );
                                                                        },
                                                                    );
                                                                }
                                                            }
                                                        }
                                                        None => {
                                                            this.state.update(cx, |s, cx| {
                                                                s.toast(
                                                                    "No local file path on disk",
                                                                    None,
                                                                    ToastKind::Info,
                                                                    cx,
                                                                );
                                                            });
                                                        }
                                                    }
                                                }),
                                            ),
                                        )
                                        .when(is_linked_file, |strip| {
                                            strip.child(
                                                render_compact_att_action(
                                                    SharedString::from(format!(
                                                        "ip-att-act-mode-{att_key}"
                                                    )),
                                                    "arrow-left-right",
                                                    "→ Stored Copy",
                                                    theme,
                                                )
                                                .debug_selector(|| "ip-att-act-store".to_owned())
                                                .on_click(cx.listener(
                                                    move |this, _ev, _window, cx| {
                                                        cx.stop_propagation();
                                                        this.state.update(cx, |s, cx| {
                                                            s.convert_attachments_to_stored(
                                                                vec![store_key.clone()],
                                                                cx,
                                                            );
                                                        });
                                                    },
                                                )),
                                            )
                                        })
                                }),
                        ),
                );
            }

            body.child(list)
        },
    )
}

fn render_compact_att_action(
    id: impl Into<ElementId>,
    icon_name: &str,
    label: &str,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover_bg = with_alpha(theme.foreground, 0.07);
    div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(theme.fixed_height(20.)))
        .items_center()
        .gap(px(3.))
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card)
        .px(px(5.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .child(icon(icon_name, 10.5, theme.muted_foreground))
        .child(
            div()
                .text_size(px(10.5 * theme.scale))
                .text_color(theme.secondary_foreground)
                .whitespace_nowrap()
                .child(label.to_owned()),
        )
}

// ---------------------------------------------------------------------------
// 5. Collections
// ---------------------------------------------------------------------------

pub fn render_collections_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let (lib_name, all_cols) = {
        let state = view.state.read(cx);
        let name = state
            .libraries
            .iter()
            .find(|l| l.id == state.library_id)
            .map(|l| l.name.clone())
            .unwrap_or_else(|| "My Library".to_owned());
        (name, state.collections.clone())
    };
    let mine = detail.collections.clone();
    let count = mine.len() as i64;
    let item_key = data_str(detail, "key").to_owned();
    let adding = view.adding_collection;

    let add_btn = render_small_action_btn("ip-col-add-btn", "plus", "Add", theme)
        .when(adding, |d| {
            d.bg(theme.primary_soft).border_color(theme.primary_line)
        })
        .on_click(cx.listener(|this, _ev, window, cx| {
            this.toggle_collection_picker(window, cx);
        }))
        .into_any_element();

    render_section_frame(
        view,
        "collections",
        "Libraries and Collections",
        "library",
        Some(count),
        false,
        Some(add_btn),
        theme,
        cx,
        |cx| {
            let mut col = div().flex().flex_col().w_full().gap(px(2.));

            // Current library root row
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(6.))
                    .py(px(3.))
                    .child(icon("library", 15., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .text_color(theme.foreground)
                            .child(lib_name),
                    ),
            );

            // Inline picker: the collections the item is not in yet, filtered by what is typed
            if adding {
                let choices = view.collection_choices_now(cx);
                *view.rendered_collection_choices.borrow_mut() =
                    choices.iter().map(|c| c.key.clone()).collect();
                let hover_bg = theme.accent;
                let mut picker = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(4.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.card)
                    .p(px(8.))
                    .child(div().w_full().child(view.collection_search_input.clone()));
                if choices.is_empty() {
                    picker = picker.child(render_empty_hint("No matching collections", theme));
                } else {
                    let mut results = div()
                        .id("ip-col-pick-list")
                        .occlude()
                        .flex()
                        .flex_col()
                        .w_full()
                        .gap(px(2.))
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .track_scroll(&view.col_picker_scroll)
                        .pr(px(8.));
                    for choice in choices {
                        let pick_item = item_key.clone();
                        let pick_key = choice.key.clone();
                        let folder_color = collection_folder_color(&choice.key, theme.dark);
                        results = results.child(
                            div()
                                .id(SharedString::from(format!("ip-col-pick-{}", choice.key)))
                                .flex()
                                .flex_none()
                                .items_center()
                                .w_full()
                                .gap(px(6.))
                                .rounded(px(theme.radius_sm))
                                .px(px(6.))
                                .py(px(4.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    this.add_collection_choice(&pick_item, &pick_key, cx);
                                }))
                                .child(icon("folder-filled", 14., folder_color))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(12. * theme.scale))
                                        .text_color(theme.foreground)
                                        .child(choice.label()),
                                )
                                .child(icon("plus", 12., theme.primary_deep)),
                        );
                    }
                    let mut results_wrap = div().relative().w_full().child(results);
                    if let Some(thumb) = scroll_thumb_overlay(&view.col_picker_scroll, theme) {
                        results_wrap = results_wrap.child(thumb);
                    }
                    picker = picker.child(results_wrap);
                }
                col = col.child(picker);
            } else {
                view.rendered_collection_choices.borrow_mut().clear();
            }

            for ck in mine {
                let path = collection_path(&ck, &all_cols);
                let folder_color = collection_folder_color(&ck, theme.dark);
                let hover_bg = theme.accent;
                let path_len = path.len();
                let ck_click = ck.clone();
                let ck_remove = ck.clone();
                let item_remove = item_key.clone();

                col = col.child(
                    div()
                        .id(SharedString::from(format!("ip-col-{ck}")))
                        .flex()
                        .w_full()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(theme.radius_sm))
                        .pl(px(20.))
                        .pr(px(6.))
                        .py(px(3.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            this.state.update(cx, |s, cx| {
                                s.set_view(LibraryView::Collection(ck_click.clone()), cx);
                            });
                        }))
                        .child(icon("folder-filled", 15., folder_color))
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .overflow_hidden()
                                .children(path.into_iter().enumerate().map(|(i, seg)| {
                                    let is_last = i + 1 == path_len;
                                    div()
                                        .flex()
                                        .items_center()
                                        .when(i > 0, |d| {
                                            d.child(
                                                div()
                                                    .px(px(3.))
                                                    .text_size(px(13. * theme.scale))
                                                    .text_color(theme.muted_foreground)
                                                    .child("›"),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_size(px(13. * theme.scale))
                                                .text_color(if is_last {
                                                    theme.foreground
                                                } else {
                                                    theme.muted_foreground
                                                })
                                                .whitespace_nowrap()
                                                .child(seg),
                                        )
                                })),
                        )
                        .child(
                            icon_button(
                                SharedString::from(format!("ip-col-rm-{ck}")),
                                "x",
                                20.,
                                11.,
                                false,
                                false,
                                theme,
                            )
                            .tooltip(crate::header::text_tooltip("Remove from collection"))
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                cx.stop_propagation();
                                this.remove_from_collection(&item_remove, &ck_remove, cx);
                            })),
                        ),
                );
            }

            col
        },
    )
}

// ---------------------------------------------------------------------------
// 6. Tags
// ---------------------------------------------------------------------------

fn render_tag_chip(
    item_key: &str,
    tag: &ItemTag,
    hex_color: Option<&str>,
    item_lang: Option<&str>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let parsed_color = hex_color.and_then(parse_hex_color);
    let is_auto = tag.tag_type == 1;

    let fg = if parsed_color.is_some() {
        theme.foreground
    } else if is_auto {
        theme.muted_foreground
    } else {
        theme.secondary_foreground
    };

    let bg = if let Some(c) = parsed_color {
        with_alpha(c, 0.18)
    } else if is_auto {
        Hsla::transparent_black()
    } else {
        theme.secondary
    };

    let border_color = parsed_color
        .map(|c| with_alpha(c, 0.5))
        .or_else(|| is_auto.then_some(theme.input));

    let key_owned = item_key.to_owned();
    let tag_owned = tag.tag.clone();
    let tag_dir = field_direction("tags", None, item_lang).resolve(&tag.tag);
    let tag_rtl = tag_dir == Dir::Rtl;
    let tag_display = if tag_rtl {
        bidi_isolate(&tag.tag, Dir::Rtl)
    } else {
        tag.tag.clone()
    };

    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded_full()
        .bg(bg)
        .pl(px(8.))
        .pr(px(3.))
        .py(px(2.))
        .when_some(border_color, |d, bc| d.border_1().border_color(bc))
        .when_some(parsed_color, |d, c| {
            d.child(div().size(px(7.)).flex_none().rounded_full().bg(c))
        })
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(fg)
                .whitespace_nowrap()
                .when(tag_rtl, |d| d.text_right())
                .child(tag_display),
        )
        .child(
            icon_button(
                SharedString::from(format!("ip-tag-rm-{}", tag.tag)),
                "x",
                16.,
                11.,
                false,
                false,
                theme,
            )
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.state.update(cx, |s, cx| {
                    s.remove_tag_from_item(&key_owned, &tag_owned, cx);
                });
            })),
        )
}

/// The library tags that match what is being typed, under the tag box: a color dot for tags that
/// have a color, the tag, how many items carry it. `highlighted` is the row the arrow keys are on.
fn render_tag_suggestions(
    rows: Vec<(TagCount, Option<Hsla>)>,
    highlighted: Option<usize>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let hover_bg = theme.accent;
    let mut list = div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(1.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .p(px(4.));
    for (i, (tag, color)) in rows.into_iter().enumerate() {
        let pick = tag.tag.clone();
        list = list.child(
            div()
                .id(SharedString::from(format!("ip-tag-suggest-{i}")))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(px(theme.radius_sm))
                .px(px(8.))
                .py(px(4.))
                .cursor_pointer()
                .when(highlighted == Some(i), |d| d.bg(hover_bg))
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.add_tag_to_open_item(&pick, cx);
                }))
                .child(
                    div()
                        .size(px(7.))
                        .flex_none()
                        .rounded_full()
                        .when_some(color, |d, c| d.bg(c)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.foreground)
                        .child(tag.tag),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(tag.count.to_string()),
                ),
        );
    }
    list
}

pub fn render_tags_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let item_key = data_str(detail, "key").to_owned();
    let item_lang = {
        let l = data_str(detail, "language").trim();
        (!l.is_empty()).then_some(l)
    };
    let tag_colors = view.state.read(cx).tag_colors.clone();
    let mut tags = detail.tags.clone();
    tags.sort_by(|a, b| a.tag.to_ascii_lowercase().cmp(&b.tag.to_ascii_lowercase()));
    let count = tags.len() as i64;

    render_section_frame(
        view,
        "tags",
        "Tags",
        "tag",
        Some(count),
        false,
        None,
        theme,
        cx,
        |cx| {
            let mut chips = Vec::with_capacity(tags.len());
            for t in &tags {
                let hex = tag_colors.get(&t.tag).map(|tc| tc.color.as_str());
                chips.push(render_tag_chip(&item_key, t, hex, item_lang, theme, cx));
            }

            // Library tags that match what is typed, with their colors
            let suggestions: Vec<(TagCount, Option<Hsla>)> = view
                .tag_suggestions(cx)
                .into_iter()
                .map(|t| {
                    let color = tag_colors
                        .get(&t.tag)
                        .and_then(|tc| parse_hex_color(&tc.color));
                    (t, color)
                })
                .collect();
            *view.rendered_tag_suggestions.borrow_mut() = suggestions
                .iter()
                .map(|(t, color)| (t.tag.clone(), color.is_some()))
                .collect();
            let suggest_list = (!suggestions.is_empty())
                .then(|| render_tag_suggestions(suggestions, view.tag_suggest_index, theme, cx));

            div()
                .flex()
                .flex_col()
                .w_full()
                .gap(px(8.))
                .when(!chips.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(5.))
                            .w_full()
                            .children(chips),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                            match ev.keystroke.key.as_str() {
                                "down" => {
                                    cx.stop_propagation();
                                    this.move_tag_suggestion(true, cx);
                                }
                                "up" => {
                                    cx.stop_propagation();
                                    this.move_tag_suggestion(false, cx);
                                }
                                "tab" => {
                                    if this.accept_tag_suggestion(cx) {
                                        cx.stop_propagation();
                                    }
                                }
                                _ => {}
                            }
                        }))
                        .child(view.tag_input.clone()),
                )
                .when_some(suggest_list, |col, list| col.child(list))
        },
    )
}

// ---------------------------------------------------------------------------
// 7. Related (Real Library Search Picker + Jump & Unlink)
// ---------------------------------------------------------------------------

/// A row of the "Add Related" picker: key, item type, title, "creators · year".
fn related_candidate(
    key: &str,
    item_type: &str,
    title: &str,
    creators_summary: &str,
    year: Option<i64>,
) -> (String, String, String, String) {
    let title = if title.trim().is_empty() {
        "Untitled".to_owned()
    } else {
        title.to_owned()
    };
    let creators = creators_summary.trim();
    let sub = match (creators.is_empty(), year) {
        (false, Some(y)) => format!("{creators} · {y}"),
        (false, None) => creators.to_owned(),
        (true, Some(y)) => y.to_string(),
        (true, None) => String::new(),
    };
    (key.to_owned(), item_type.to_owned(), title, sub)
}

fn render_related_sub_tab(
    id: &'static str,
    icon_name: &'static str,
    tab: RelatedSubTab,
    active: bool,
    badge_count: Option<usize>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Stateful<Div> {
    let hover_bg = if active {
        theme.card
    } else {
        with_alpha(theme.foreground, 0.05)
    };
    let fg = if active {
        theme.foreground
    } else {
        theme.muted_foreground
    };
    div()
        .id(SharedString::from(id))
        .debug_selector(move || id.into())
        .flex()
        .flex_none()
        .h(px(theme.fixed_height(24.)))
        .items_center()
        .gap(px(4.))
        .rounded(px(theme.radius_sm))
        .px(px(7.))
        .cursor_pointer()
        .when(active, |d| {
            d.bg(theme.card)
                .border_1()
                .border_color(theme.border_soft)
                .shadow(theme.sm_shadow())
        })
        .hover(move |s| s.bg(hover_bg))
        .on_click(cx.listener(move |this, _ev, _window, cx| {
            this.set_related_tab(tab, cx);
        }))
        .child(icon(icon_name, 11., fg))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(fg)
                .whitespace_nowrap()
                .child(tab.label()),
        )
        .when_some(badge_count.filter(|&c| c > 0), |d, c| {
            d.child(
                div()
                    .flex_none()
                    .rounded_full()
                    .bg(if active {
                        theme.primary_soft
                    } else {
                        theme.muted
                    })
                    .px(px(4.5))
                    .py(px(0.5))
                    .text_size(px(9.5 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if active {
                        theme.primary_deep
                    } else {
                        theme.muted_foreground
                    })
                    .whitespace_nowrap()
                    .child(c.to_string()),
            )
        })
}

pub fn render_related_section(
    view: &ItemPaneView,
    detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let parent_key = data_str(detail, "key").to_owned();
    let parent_doi = data_str(detail, "DOI").to_owned();
    let parent_title = data_str(detail, "title").to_owned();
    let related: Vec<RelatedItem> = detail.related.clone().unwrap_or_default();
    let count = related.len() as i64;
    let adding = view.adding_related;
    let active_tab = view.related_tab;
    let cited_count = view
        .discovery_cache
        .count(&parent_key, &parent_doi, RelatedSubTab::CitedBy);
    let related_rec_count =
        view.discovery_cache
            .count(&parent_key, &parent_doi, RelatedSubTab::RelatedRecords);

    let add_btn = render_small_action_btn("ip-rel-add-btn", "plus", "Add Related", theme)
        .when(adding, |d| {
            d.bg(theme.primary_soft).border_color(theme.primary_line)
        })
        .on_click(cx.listener(|this, _ev, window, cx| {
            this.related_tab = RelatedSubTab::Linked;
            this.adding_related = !this.adding_related;
            if this.adding_related {
                this.related_search_input
                    .update(cx, |inp, cx| inp.set_text("", cx));
                let fh = this.related_search_input.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
            }
            cx.notify();
        }))
        .into_any_element();

    render_section_frame(
        view,
        "related",
        "Related",
        "link-2",
        Some(count),
        false,
        Some(add_btn),
        theme,
        cx,
        |cx| {
            let similar_count = {
                let st = view.state.read(cx);
                let indexed = st.semantic.indexed_items;
                let enabled = st.semantic.enabled;
                if indexed == 0 || !enabled {
                    *view.similar_count_cache.borrow_mut() = None;
                    None
                } else {
                    let rev = st.items_revision;
                    let cached = view
                        .similar_count_cache
                        .borrow()
                        .as_ref()
                        .filter(|(k, r, idx, en, _)| {
                            k == &parent_key && *r == rev && *idx == indexed && *en == enabled
                        })
                        .map(|(_, _, _, _, c)| *c);
                    let len = match cached {
                        Some(c) => c,
                        None => {
                            let c = st.similar_items_in_library(&parent_key, 8).len();
                            *view.similar_count_cache.borrow_mut() =
                                Some((parent_key.clone(), rev, indexed, enabled, c));
                            c
                        }
                    };
                    Some(len)
                }
            };
            let mut wrap = div().flex().flex_col().w_full().gap(px(6.));

            let sub_tabs = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(2.))
                .w_full()
                .rounded(px(theme.radius_md))
                .bg(theme.muted)
                .p(px(2.))
                .child(render_related_sub_tab(
                    "ip-rel-tab-linked",
                    "link-2",
                    RelatedSubTab::Linked,
                    active_tab == RelatedSubTab::Linked,
                    Some(related.len()),
                    theme,
                    cx,
                ))
                .child(render_related_sub_tab(
                    "ip-rel-tab-similar",
                    "sparkles",
                    RelatedSubTab::Similar,
                    active_tab == RelatedSubTab::Similar,
                    similar_count,
                    theme,
                    cx,
                ))
                .child(render_related_sub_tab(
                    "ip-rel-tab-cited-by",
                    "quote",
                    RelatedSubTab::CitedBy,
                    active_tab == RelatedSubTab::CitedBy,
                    cited_count,
                    theme,
                    cx,
                ))
                .child(render_related_sub_tab(
                    "ip-rel-tab-related-records",
                    "sparkles",
                    RelatedSubTab::RelatedRecords,
                    active_tab == RelatedSubTab::RelatedRecords,
                    related_rec_count,
                    theme,
                    cx,
                ));
            wrap = wrap.child(sub_tabs);

            if active_tab == RelatedSubTab::Similar {
                return wrap.child(related_discovery::render_similar_in_library(
                    view,
                    &parent_key,
                    theme,
                    cx,
                ));
            }

            if active_tab != RelatedSubTab::Linked {
                return wrap.child(related_discovery::render_discovery_list(
                    view,
                    active_tab,
                    &parent_key,
                    &parent_doi,
                    &parent_title,
                    theme,
                    cx,
                ));
            }

            // Inline live-filtered library search picker
            if adding {
                let query = view
                    .related_search_input
                    .read(cx)
                    .text()
                    .trim()
                    .to_ascii_lowercase();
                let mut exclude: HashSet<String> = related.iter().map(|r| r.key.clone()).collect();
                exclude.insert(parent_key.clone());

                // What is typed searches the whole library; before that, the list on screen.
                let candidates: Vec<(String, String, String, String)> = if query.is_empty() {
                    let st = view.state.read(cx);
                    st.items
                        .iter()
                        .filter(|it| !exclude.contains(&it.key))
                        .take(8)
                        .map(|it| {
                            related_candidate(
                                &it.key,
                                &it.item_type,
                                &it.title,
                                &it.creators_summary,
                                it.year,
                            )
                        })
                        .collect()
                } else {
                    view.related_results_now()
                        .iter()
                        .filter(|r| !exclude.contains(&r.key))
                        .take(8)
                        .map(|r| {
                            related_candidate(
                                &r.key,
                                &r.item_type,
                                &r.title,
                                &r.creators_summary,
                                r.year,
                            )
                        })
                        .collect()
                };

                let hover_bg = theme.accent;
                let mut picker = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(4.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.card)
                    .p(px(8.))
                    .child(div().w_full().child(view.related_search_input.clone()));

                if candidates.is_empty() {
                    picker = picker.child(render_empty_hint("No matching library items", theme));
                } else {
                    let mut results = div().flex().flex_col().w_full().gap(px(2.));
                    for (cand_key, cand_ty, cand_title, cand_sub) in candidates {
                        let pk = parent_key.clone();
                        let ck = cand_key.clone();
                        let ct = cand_title.clone();
                        results = results.child(
                            div()
                                .id(SharedString::from(format!("ip-rel-pick-{cand_key}")))
                                .flex()
                                .items_center()
                                .w_full()
                                .gap(px(6.))
                                .rounded(px(theme.radius_sm))
                                .px(px(6.))
                                .py(px(4.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    this.add_related_item(&pk, &ck, &ct, cx);
                                }))
                                .child(icon(item_type_icon(&cand_ty), 13., theme.muted_foreground))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_size(px(12. * theme.scale))
                                        .text_color(theme.foreground)
                                        .child(cand_title),
                                )
                                .when(!cand_sub.is_empty(), |r| {
                                    r.child(
                                        div()
                                            .flex_none()
                                            .max_w(px(100.))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_size(px(10.5 * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child(cand_sub),
                                    )
                                })
                                .child(icon("plus", 12., theme.primary_deep)),
                        );
                    }
                    picker = picker.child(results);
                }

                wrap = wrap.child(picker);
            }

            if related.is_empty() {
                if !adding {
                    wrap = wrap.child(render_empty_hint("No related items", theme));
                }
                return wrap;
            }

            let mut list = div().flex().flex_col().w_full().gap(px(2.));
            for rel in related {
                let rel_key = rel.key.clone();
                let rel_key_rm = rel.key.clone();
                let pk_rm = parent_key.clone();
                let title = if rel.title.trim().is_empty() {
                    "Untitled".to_owned()
                } else {
                    rel.title.clone()
                };
                let subtitle = match (rel.creators_summary.trim().is_empty(), rel.year) {
                    (false, Some(y)) => format!("{} · {y}", rel.creators_summary.trim()),
                    (false, None) => rel.creators_summary.trim().to_owned(),
                    (true, Some(y)) => y.to_string(),
                    (true, None) => String::new(),
                };
                let hover_bg = theme.accent;

                list = list.child(
                    div()
                        .id(SharedString::from(format!("ip-rel-{rel_key}")))
                        .flex()
                        .w_full()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(theme.radius_sm))
                        .px(px(6.))
                        .py(px(4.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            this.state.update(cx, |s, cx| {
                                let idx =
                                    s.items.iter().position(|i| i.key == rel_key).unwrap_or(0);
                                s.select_item(rel_key.clone(), idx, false, false, cx);
                            });
                        }))
                        .child(icon(
                            item_type_icon(&rel.item_type),
                            15.,
                            theme.muted_foreground,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(13. * theme.scale))
                                .text_color(theme.foreground)
                                .child(title),
                        )
                        .when(!subtitle.is_empty(), |row| {
                            row.child(
                                div()
                                    .flex_none()
                                    .max_w(px(105.))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(subtitle),
                            )
                        })
                        .child(
                            icon_button(
                                SharedString::from(format!("ip-rel-rm-{rel_key_rm}")),
                                "x",
                                20.,
                                11.,
                                false,
                                false,
                                theme,
                            )
                            .on_click(cx.listener(
                                move |this, _ev, _window, cx| {
                                    cx.stop_propagation();
                                    this.remove_related_item(&pk_rm, &rel_key_rm, cx);
                                },
                            )),
                        ),
                );
            }
            wrap.child(list)
        },
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AnnotationBackLinkInfo {
    pub text: String,
    pub color: Option<String>,
    pub page_label: Option<String>,
    pub attachment_key: Option<String>,
    pub page_index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CachedNotePreview {
    pub fallback_title: String,
    pub backlinks: Vec<AnnotationBackLinkInfo>,
}

pub(crate) fn compute_note_preview(note_html: &str) -> CachedNotePreview {
    let backlinks = zn_richtext::html::parse_note(note_html)
        .map(|(doc, _)| {
            extract_annotation_backlinks(&doc)
                .into_iter()
                .map(|ann| {
                    let page_index = ann.page_index.unwrap_or_else(|| {
                        ann.page_label
                            .as_deref()
                            .and_then(|s| s.trim().parse::<usize>().ok())
                            .and_then(|n| n.checked_sub(1))
                            .unwrap_or(0)
                    });
                    AnnotationBackLinkInfo {
                        text: ann.text,
                        color: ann.color,
                        page_label: ann.page_label,
                        attachment_key: ann.attachment_key,
                        page_index,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    CachedNotePreview {
        fallback_title: first_note_title(note_html),
        backlinks,
    }
}

// ---------------------------------------------------------------------------
// 8. WASM Plugin Sections (Declarative `zinc:plugin@0.1.0` + Fallback Lines)
// ---------------------------------------------------------------------------

pub fn render_plugin_sections(
    view: &ItemPaneView,
    _detail: &ItemDetail,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let plugin_sections: Vec<PluginSectionDef> = {
        let st = view.state.read(cx);
        st.plugins
            .sections
            .iter()
            .filter(|sec| {
                st.plugins
                    .plugins
                    .iter()
                    .find(|p| p.id == sec.plugin_id)
                    .map_or(true, |p| p.enabled)
            })
            .cloned()
            .collect()
    };

    if plugin_sections.is_empty() {
        return div();
    }

    let count = plugin_sections.len() as i64;
    render_section_frame(
        view,
        "plugins",
        "Plugins",
        "puzzle",
        Some(count),
        false,
        None,
        theme,
        cx,
        |cx| {
            let mut wrap = div().flex().flex_col().w_full().gap(px(8.));
            for (idx, psec) in plugin_sections.iter().enumerate() {
                wrap = wrap.child(render_plugin_section(view, psec, idx, theme, cx));
            }
            wrap
        },
    )
}

#[cfg(test)]
mod field_icon_tests {
    use super::{creator_role_icon, info_field_icon};

    fn icon_exists(name: &str) -> bool {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/icons")
            .join(format!("{name}.svg"))
            .is_file()
    }

    #[test]
    fn every_field_and_creator_type_has_a_bundled_icon() {
        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../core/native/crates/zn-base/schema/schema.json"
        ))
        .expect("schema");
        let mut fields = std::collections::BTreeSet::new();
        let mut roles = std::collections::BTreeSet::new();
        for t in schema["itemTypes"].as_array().expect("itemTypes") {
            for f in t["fields"].as_array().into_iter().flatten() {
                fields.insert(f["field"].as_str().unwrap_or_default().to_owned());
            }
            for c in t["creatorTypes"].as_array().into_iter().flatten() {
                roles.insert(c["creatorType"].as_str().unwrap_or_default().to_owned());
            }
        }
        assert!(fields.len() > 50 && roles.len() > 10, "schema looks empty");
        for f in &fields {
            let name = info_field_icon(f).expect("every field has an icon");
            assert!(icon_exists(name), "{f} -> {name}.svg is missing");
        }
        for r in &roles {
            let name = creator_role_icon(r);
            assert!(icon_exists(name), "{r} -> {name}.svg is missing");
        }
        assert_eq!(info_field_icon("DOI"), Some("ai-doi"));
        assert_eq!(info_field_icon("someFutureField"), Some("text"));
        assert_eq!(creator_role_icon("translator"), "languages");
    }
}
