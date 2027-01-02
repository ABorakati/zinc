mod date_field;
mod header;
mod info_actions;
mod native_note;
mod note_session;
pub mod note_tab;
mod note_toolbar;
mod pdf_pages;
pub mod plugin_view;
#[cfg(not(target_arch = "wasm32"))]
mod prepared;
mod previews;
pub(crate) mod related_discovery;
pub mod rich_note;
pub mod schema_fields;
mod sections;
mod suggestions;
#[cfg(any(test, feature = "test-support"))]
mod test_support;
mod util;
mod views;

pub use header::item_copy_menu_items;
pub use note_session::NoteSaveOutcome;
pub use note_tab::NoteTabView;
pub use previews::{
    HEADER_DEFAULT_COMPACT_H, HEADER_DEFAULT_EXPANDED_H, HEADER_MIN_H,
    HEADER_MINIMAL_THRESHOLD_H, HEADER_STAGE_THRESHOLD_H, TAB_LABELS_MIN_WIDTH,
};
pub use related_discovery::RelatedSubTab;
pub use sections::{CitekeyRowWidths, citekey_row_widths, meta_value_width};

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::mem::discriminant;
use std::path::Path;
use gpui::SharedString;
use zn_i18n::{Arg, MsgId};
use zn_ui_theme::{tf, tr};
use std::rc::Rc;

use gpui::{
    Bounds, Context, Entity, Focusable, IntoElement, MouseButton, Pixels, Point, Render,
    ScrollHandle, Subscription, Window, canvas, div, prelude::*, px,
};
use serde_json::{Map, Value, json};
use zn_db::db::items::{CreateItemOptions, add_related, create_item, remove_related};
use zn_ui_state::backend::item_fields::{CreatorSuggestion, FieldValueSuggestion};
use zn_ui_state::{
    AppState, AttachForm, ItemPaneHeaderMode, ItemSection, LibraryView, MenuAction, PopupMenuItem,
    SectionDestination, ToastKind,
};
use zn_ui_theme::{
    ElasticScroll, ScrollEdges, ScrollInertia, TextInputEvent, ThemeTokens, ZnTextInput,
    card_surface, elastic_viewport, hot_call,
};

use crate::note_toolbar::NotePanel;
use crate::header::{
    pane_vertical_scrollbar, render_header, render_header_splitter, render_section_tabs,
};
use crate::sections::{
    render_abstract_section, render_agent_files_section, render_attachments_section, render_collections_section,
    render_info_section, render_notes_section, render_plugin_sections, render_related_section,
    render_tags_section,
};
use crate::util::{
    creator_label_for, creator_row_from_json, creator_to_json, data_str,
    infer_content_type_from_path, join_creator_name, primary_creator_type, split_creator_name,
    valid_creator_types,
};
use crate::views::{
    render_empty_state, render_multi_select, render_note_pane, render_section_panel_hint,
};

const NOTE_CACHE_CAP: usize = 256;

/// The pauses before each look for a site icon that is being fetched, in milliseconds. Slow sites
/// ahead of it in the queue can hold it up for minutes.
#[cfg(not(target_arch = "wasm32"))]
const SITE_ICON_CHECKS: [u64; 8] = [900, 2_000, 4_000, 8_000, 16_000, 32_000, 64_000, 128_000];

/// No other item was selected for this time: draw the pane. Longer than a held key takes to repeat,
/// which is up to about 90 ms with the usual settings.
const SELECTION_STOPPED: std::time::Duration = std::time::Duration::from_millis(120);
/// And none for this much longer: draw the pane at once for the next item.
const NEXT_IS_A_NEW_MOVE: std::time::Duration = std::time::Duration::from_millis(60);
/// The preview at the top is not there yet: the pane shows the earlier item for at most this long, so that it changes
/// in one step.
#[cfg(not(target_arch = "wasm32"))]
const WAIT_FOR_PREVIEW: std::time::Duration = std::time::Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteViewMode {
    Rich,
    Split,
    Source,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteColorPanel {
    None,
    Highlight,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteFormatAction {
    H1,
    H2,
    Bold,
    Italic,
    Underline,
    Strike,
    HighlightColor(&'static str),
    TextColor(&'static str),
    BulletList,
    OrderedList,
    Quote,
    Code,
    Table,
    Math,
    Link,
    Citation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CachedHeaderFavicon {
    pub(crate) url: String,
    pub(crate) doi: String,
    pub(crate) fetch_enabled: bool,
    pub(crate) host: Option<String>,
    pub(crate) path: Option<std::path::PathBuf>,
}

/// The size of the item pane's top part that the reader chose with a click or with the splitter.
#[derive(Clone, Copy)]
pub(crate) struct KeptHeader {
    height: f32,
    expanded: bool,
    /// The same height for every item, also for one without a preview: made small, so that the section below
    /// stays at one place on the screen. A large top part is for the preview, so an item without one takes only
    /// the height it needs.
    fixed: bool,
    /// Set with the splitter, or with the buttons on the preview. Nothing else changes it.
    chosen: bool,
}

pub struct ItemPaneView {
    pub(crate) state: Entity<AppState>,
    pub(crate) field_input: Entity<ZnTextInput>,
    pub(crate) tag_input: Entity<ZnTextInput>,
    pub(crate) note_input: Entity<ZnTextInput>,
    pub(crate) attach_path_input: Entity<ZnTextInput>,
    pub(crate) attach_title_input: Entity<ZnTextInput>,
    pub(crate) related_search_input: Entity<ZnTextInput>,
    pub(crate) bulk_tag_input: Entity<ZnTextInput>,
    pub(crate) body_scroll: ScrollHandle,
    pub(crate) body_scrollbar_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub(crate) panel_scroll: ScrollHandle,
    /// Rubber-band stretch when the item pane's body is scrolled past its top or bottom.
    pub(crate) elastic: ElasticScroll,
    pub(crate) open_note_key: Option<String>,
    /// The open note and the title it had when it was opened. By title, the note stays there while its text changes.
    pub(crate) open_note_place: RefCell<Option<(String, String)>>,
    pub(crate) note_view_mode: NoteViewMode,
    pub(crate) note_color_panel: NoteColorPanel,
    pub(crate) expanded_creators: bool,
    pub(crate) header_authors_expanded: bool,
    pub(crate) header_height: f32,
    pub(crate) header_expanded_height: f32,
    pub(crate) header_height_custom: bool,
    /// The next items keep this size. `None` uses the default from `Settings > Layout`.
    pub(crate) kept_header: Option<KeptHeader>,
    /// How many more draws may adjust the top part to show the whole first page. The room for the page is known
    /// only once the top part was drawn large, and the title can then take another line.
    pub(crate) header_fit_page: u8,
    /// The row of pages that `header_fit_page` is about.
    pub(crate) header_fit_row: usize,
    /// The mouse is over the preview, or the last tap was on it: its buttons are drawn.
    pub(crate) pointer_on_preview: Rc<Cell<bool>>,
    pub(crate) rendered_header_h: Rc<Cell<f32>>,
    pub(crate) last_header_mode: ItemPaneHeaderMode,
    pub(crate) header_scroll: ScrollHandle,
    pub(crate) header_scrollbar_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub(crate) pane_size: Rc<Cell<(f32, f32)>>,
    /// How many files from the desktop are being dragged over the pane, which attaches them to its paper.
    file_drag_count: Rc<Cell<usize>>,
    pub(crate) header_splitter_drag: Rc<Cell<Option<(f32, f32)>>>,
    /// The pointer has moved by 2 px or more since the press on the splitter. A mere click changes nothing.
    pub(crate) header_splitter_moved: Rc<Cell<bool>>,
    /// The row of pages in view: one page, or two side by side.
    pub(crate) header_preview_row: usize,
    /// Pages in a row when `header_preview_row` was set.
    header_preview_row_columns: usize,
    pub(crate) header_preview_expanded: bool,
    pub(crate) header_preview_scroll: ScrollHandle,
    pub(crate) header_preview_inertia: ScrollInertia,
    pub(crate) header_preview_jump_pending: Rc<Cell<bool>>,
    pub(crate) header_preview_scrollbar_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    #[cfg(not(target_arch = "wasm32"))]
    header_site_icon_wait: Option<(String, gpui::Task<()>)>,
    pub(crate) attach_form: Option<AttachForm>,
    pub(crate) adding_related: bool,
    /// Library items found for what is typed in the "Add Related" picker.
    pub(crate) related_results: Vec<zn_ui_state::RelatedItem>,
    /// The list of item types under the Item Type row is open.
    pub(crate) type_picker_open: bool,
    pub(crate) type_picker_scroll: ScrollHandle,
    /// An item type change that loses text and waits for the user to confirm.
    pub(crate) pending_type_change: Option<info_actions::PendingTypeChange>,
    /// The "Add to collection" picker is open.
    pub(crate) adding_collection: bool,
    pub(crate) col_picker_scroll: ScrollHandle,
    pub(crate) collection_search_input: Entity<ZnTextInput>,
    /// The tag suggestion the arrow keys moved to.
    pub(crate) tag_suggest_index: Option<usize>,
    /// The metadata field suggestion (journal, publisher, place, etc.) the arrow keys moved to.
    pub(crate) field_suggest_index: Option<usize>,
    /// The creator suggestion the arrow keys moved to.
    pub(crate) creator_suggest_index: Option<usize>,
    pub(crate) field_suggestions: suggestions::Suggestions<FieldValueSuggestion>,
    pub(crate) creator_suggestions: suggestions::Suggestions<CreatorSuggestion>,
    /// Active sub-tab inside the Related section (`Linked`, `Cited By`, or `Related Records`).
    pub(crate) related_tab: related_discovery::RelatedSubTab,
    /// Bounded cache of Citing Articles and Related Records per `(item_key, doi)`.
    pub(crate) discovery_cache: related_discovery::DiscoveryCache,
    pub(crate) bulk_collection_picker_open: bool,
    /// Unified note editing session (shared with `NoteTabView`, handles both rich and source modes).
    pub(crate) note_session: note_session::NoteSession,
    pub(crate) native_panel: NotePanel,
    pub(crate) link_input: Entity<ZnTextInput>,
    /// First-name box of the creator row being edited (`field_input` holds the last name, or the
    /// whole name for a single-field creator).
    pub(crate) creator_first_input: Entity<ZnTextInput>,
    /// Whether the creator row being edited has separate last/first name boxes.
    pub(crate) creator_two_field: bool,
    active_edit: Option<(String, String, String)>,
    /// The fields of the date row that is being edited.
    pub(crate) dates: date_field::DateRows,
    /// `Some` when this view is a panel for one section moved out of the item pane.
    pub(crate) only_section: Option<ItemSection>,
    /// The section drawn first in this view (it gets no divider line above it).
    pub(crate) first_section: Option<ItemSection>,
    /// What the last draw showed, for the headless tests.
    pub(crate) rendered_sections: Vec<ItemSection>,
    pub(crate) rendered_abstract: Option<String>,
    pub(crate) rendered_header_authors: RefCell<Option<String>>,
    pub(crate) rendered_header_more_label: RefCell<Option<String>>,
    pub(crate) rendered_tab_labels: RefCell<Vec<(String, Option<String>)>>,
    /// The Info rows (field names, top to bottom), the tag suggestions (with whether each got a
    /// color dot) and the collection choices the last draw showed.
    pub(crate) rendered_info_fields: RefCell<Vec<String>>,
    pub(crate) rendered_tag_suggestions: RefCell<Vec<(String, bool)>>,
    pub(crate) rendered_collection_choices: RefCell<Vec<String>>,
    pub(crate) action_row_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    /// Last scroll offset processed by section-tab scroll-spy.
    pub(crate) scroll_spy_last_y: Rc<Cell<Option<f32>>>,
    /// The section held at the top of the body until the reader scrolls or selects another item.
    pub(crate) section_anchor: Rc<RefCell<Option<String>>>,
    /// The order of the sections when `section_anchor` was first drawn. A new order ends the anchor.
    pub(crate) section_anchor_order: Option<Vec<ItemSection>>,
    /// The attachment held at the top instead of the beginning of its section.
    pub(crate) held_attachment: Rc<RefCell<Option<String>>>,
    /// Where its card was drawn last, as if the body was not scrolled.
    pub(crate) held_attachment_top: Rc<Cell<Option<f32>>>,
    /// Empty space under the last section, so that a short last section can reach the top too.
    pub(crate) body_tail_space: Rc<Cell<f32>>,
    /// While the reader drags the scrollbar, `body_tail_space` stays. Otherwise the thumb would move away from the pointer.
    pub(crate) body_tail_frozen: Rc<Cell<bool>>,
    /// Previews of the selected item's attachments (drawn lazily, see `previews.rs`).
    pub(crate) attachment_previews: previews::AttachmentPreviews,
    /// Per-pane cache of note HTML (`note_key -> (cache_stamp, html)`), capped at `NOTE_CACHE_CAP`.
    pub(crate) note_html_cache: RefCell<HashMap<String, (String, String)>>,
    /// Per-pane cache of parsed note title/backlinks (`note_key -> (cache_stamp, preview)`).
    pub(crate) note_preview_cache: RefCell<HashMap<String, (String, sections::CachedNotePreview)>>,
    /// File path and web address of the selected item's attachments, looked up once per change.
    pub(crate) attachment_targets: RefCell<sections::AttachmentTargets>,
    /// Cached `similar_items_in_library(&parent_key, 8).len()` result keyed by
    /// `(parent_key, items_revision, semantic_indexed_items, semantic_enabled)`.
    pub(crate) similar_count_cache: RefCell<Option<(String, u64, usize, bool, usize)>>,
    /// Cached result of `AppState::item_header_favicon(url, doi)` so repeated frames avoid
    /// synchronous `path.is_file()` stats on the UI thread.
    pub(crate) header_favicon_cache: RefCell<Option<CachedHeaderFavicon>>,
    /// What `render_multi_select` shows, kept until `on_state_changed` sees a change, so that
    /// hover, press and typing do not read the whole selection again.
    pub(crate) multi_select_cache: RefCell<Option<Rc<views::MultiSelectSummary>>>,
    last_item_key: Option<String>,
    /// Whether `selected_keys.len() > 1` on the last state notification.
    was_multi_select: bool,
    /// Runs while the selection may still be moving, see [`Self::draw_new_item`].
    selection_moves: Option<gpui::Task<()>>,
    /// Whether the `SELECTION_STOPPED` timer has elapsed for the current item.
    pub(crate) selection_settled: bool,
    /// Set when `ensure_header_preview` skipped background work until `selection_settled`.
    pub(crate) header_preview_deferred: bool,
    /// The pane still shows an item that was selected earlier.
    behind_selection: bool,
    /// Runs while the pane waits for the preview at the top, see [`Self::draw_with_preview`].
    #[cfg(not(target_arch = "wasm32"))]
    preview_wait: Option<gpui::Task<()>>,
    /// The pane was drawn since it last waited for a preview. A closed pane never is.
    #[cfg(not(target_arch = "wasm32"))]
    drawn_since_wait: bool,
    /// The left mouse button went down on the pane and is not released yet.
    pressed: bool,
    last_observe_snapshot: ItemPaneObserveSnapshot,
    _subscriptions: Vec<Subscription>,
}

impl ItemPaneView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        Self::build(state, None, cx)
    }

    /// A panel that shows a single section of the selected item (a section moved out of the item
    /// pane into the window layout). It follows the same selection and edits as the item pane.
    pub fn new_section(state: Entity<AppState>, section: ItemSection, cx: &mut Context<Self>) -> Self {
        Self::build(state, Some(section), cx)
    }

    fn build(state: Entity<AppState>, only_section: Option<ItemSection>, cx: &mut Context<Self>) -> Self {
        let field_input = cx.new(|cx| ZnTextInput::new("", cx).with_transparent_bg());
        let tag_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderAddTag), cx)
                .with_bordered()
                .with_font_size(12.0)
        });
        let note_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderNote), cx)
                .with_transparent_bg()
                .with_font_size(13.0)
        });
        let attach_path_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderPathOrUrl), cx)
                .with_bordered()
                .with_font_size(12.0)
        });
        let attach_title_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderOptionalTitle), cx)
                .with_bordered()
                .with_font_size(12.0)
        });
        let related_search_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderRelateSearch), cx)
                .with_bordered()
                .with_font_size(12.0)
        });
        let collection_search_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderAddToCollection), cx)
                .with_bordered()
                .with_font_size(12.0)
        });
        let sub_collection = cx.subscribe(&collection_search_input, |this, input, event: &TextInputEvent, cx| {
            hot_call(|| this.on_collection_input_event(input.clone(), event, cx))
        });
        let bulk_tag_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderBulkTag), cx)
                .with_bordered()
                .with_font_size(12.0)
        });

        let link_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderWebAddress), cx)
                .with_transparent_bg()
                .with_font_size(12.0)
        });
        let sub_link = cx.subscribe(&link_input, |this, input, event: &TextInputEvent, cx| {
            hot_call(|| this.on_link_input_event(input.clone(), event, cx))
        });
        let creator_first_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderFirstName), cx)
                .with_transparent_bg()
                .with_font_size(13.0)
        });
        let sub_creator_first = cx.subscribe(&creator_first_input, |this, input, event: &TextInputEvent, cx| {
            hot_call(|| this.on_field_input_event(input.clone(), event, cx))
        });

        let sub_state = cx.observe(&state, |this, st, cx| hot_call(|| this.on_state_changed(st.clone(), cx)));
        let sub_field = cx.subscribe(&field_input, |this, input, event: &TextInputEvent, cx| {
            hot_call(|| this.on_field_input_event(input.clone(), event, cx))
        });
        let sub_tag = cx.subscribe(&tag_input, |this, input, event: &TextInputEvent, cx| {
            hot_call(|| this.on_tag_input_event(input.clone(), event, cx))
        });
        let sub_note = cx.subscribe(&note_input, |this, input, event: &TextInputEvent, cx| {
            hot_call(|| this.on_note_input_event(input.clone(), event, cx))
        });
        let sub_att_path = cx.subscribe(&attach_path_input, |this, input, event: &TextInputEvent, cx| {
            hot_call(|| this.on_attach_input_event(input.clone(), event, cx))
        });
        let sub_att_title = cx.subscribe(&attach_title_input, |this, input, event: &TextInputEvent, cx| {
            hot_call(|| this.on_attach_input_event(input.clone(), event, cx))
        });
        let sub_rel = cx.subscribe(&related_search_input, |this, input, event: &TextInputEvent, cx| {
            hot_call(|| this.on_related_input_event(input.clone(), event, cx))
        });
        let sub_bulk_tag = cx.subscribe(&bulk_tag_input, |this, input, event: &TextInputEvent, cx| {
            hot_call(|| this.on_bulk_tag_input_event(input.clone(), event, cx))
        });

        let (initial_key, initial_multi_select, init_mode, init_pane_w, initial_observe_snapshot) = {
            let s = state.read(cx);
            let snap = ItemPaneObserveSnapshot::from_state(
                s,
                cx.try_global::<ThemeTokens>(),
                only_section.is_some(),
            );
            let w = if only_section.is_none()
                && s.itempane_width.is_finite()
                && s.itempane_width >= 1.0
            {
                s.itempane_width
            } else {
                390.0
            };
            (
                s.primary_selected.clone(),
                s.selected_keys.len() > 1,
                s.itempane_header_mode,
                w,
                snap,
            )
        };
        let chosen_h = state.read(cx).itempane_header_height.map(|h| h.max(previews::HEADER_MIN_H));
        let (init_header_h, init_header_expanded) = match (chosen_h, init_mode) {
            (Some(h), _) => (h, h >= previews::HEADER_STAGE_THRESHOLD_H),
            (None, ItemPaneHeaderMode::Expanded) => (previews::HEADER_DEFAULT_EXPANDED_H, true),
            (None, ItemPaneHeaderMode::Compact) => (previews::HEADER_DEFAULT_COMPACT_H, false),
        };
        // Edits made within the save delay are written before Zinc quits.
        let sub_quit = cx.on_app_quit(|this: &mut Self, cx| {
            hot_call(|| {
                this.flush_pending_edits(cx);
            });
            async {}
        });

        Self {
            state,
            field_input,
            tag_input,
            note_input,
            attach_path_input,
            attach_title_input,
            related_search_input,
            bulk_tag_input,
            body_scroll: ScrollHandle::new(),
            body_scrollbar_bounds: Rc::new(RefCell::new(None)),
            panel_scroll: ScrollHandle::new(),
            elastic: ElasticScroll::new(),
            open_note_key: None,
            open_note_place: RefCell::new(None),
            note_view_mode: NoteViewMode::Rich,
            note_color_panel: NoteColorPanel::None,
            expanded_creators: false,
            header_authors_expanded: false,
            header_height: init_header_h,
            header_expanded_height: chosen_h
                .filter(|h| *h >= previews::HEADER_STAGE_THRESHOLD_H)
                .unwrap_or(previews::HEADER_DEFAULT_EXPANDED_H),
            header_height_custom: chosen_h.is_some() && !init_header_expanded,
            kept_header: chosen_h.map(|height| KeptHeader {
                height,
                expanded: init_header_expanded,
                fixed: !init_header_expanded,
                chosen: true,
            }),
            header_fit_page: 0,
            header_fit_row: 0,
            pointer_on_preview: Rc::new(Cell::new(false)),
            rendered_header_h: Rc::new(Cell::new(init_header_h)),
            last_header_mode: init_mode,
            header_scroll: ScrollHandle::new(),
            header_scrollbar_bounds: Rc::new(RefCell::new(None)),
            pane_size: Rc::new(Cell::new((init_pane_w, 760.0))),
            file_drag_count: Rc::default(),
            header_splitter_drag: Rc::new(Cell::new(None)),
            header_splitter_moved: Rc::new(Cell::new(false)),
            header_preview_row: 0,
            header_preview_row_columns: 1,
            header_preview_expanded: init_header_expanded,
            header_preview_scroll: ScrollHandle::new(),
            header_preview_inertia: ScrollInertia::new(),
            header_preview_jump_pending: Rc::new(Cell::new(false)),
            header_preview_scrollbar_bounds: Rc::new(RefCell::new(None)),
            #[cfg(not(target_arch = "wasm32"))]
            header_site_icon_wait: None,
            attach_form: None,
            adding_related: false,
            related_results: Vec::new(),
            type_picker_open: false,
            type_picker_scroll: ScrollHandle::new(),
            pending_type_change: None,
            adding_collection: false,
            col_picker_scroll: ScrollHandle::new(),
            collection_search_input,
            tag_suggest_index: None,
            field_suggest_index: None,
            creator_suggest_index: None,
            field_suggestions: Default::default(),
            creator_suggestions: Default::default(),
            related_tab: related_discovery::RelatedSubTab::default(),
            discovery_cache: related_discovery::DiscoveryCache::default(),
            bulk_collection_picker_open: false,
            note_session: note_session::NoteSession::default(),
            native_panel: NotePanel::None,
            link_input,
            creator_first_input,
            creator_two_field: true,
            active_edit: None,
            dates: date_field::DateRows::new(cx),
            only_section,
            first_section: None,
            rendered_sections: Vec::new(),
            rendered_abstract: None,
            rendered_header_authors: RefCell::new(None),
            rendered_header_more_label: RefCell::new(None),
            rendered_tab_labels: RefCell::new(Vec::new()),
            rendered_info_fields: RefCell::new(Vec::new()),
            rendered_tag_suggestions: RefCell::new(Vec::new()),
            rendered_collection_choices: RefCell::new(Vec::new()),
            action_row_bounds: Rc::new(RefCell::new(Vec::new())),
            scroll_spy_last_y: Rc::new(Cell::new(None)),
            section_anchor: Rc::new(RefCell::new(None)),
            section_anchor_order: None,
            held_attachment: Rc::default(),
            held_attachment_top: Rc::default(),
            body_tail_space: Rc::new(Cell::new(0.)),
            body_tail_frozen: Rc::new(Cell::new(false)),
            attachment_previews: previews::AttachmentPreviews::default(),
            note_html_cache: RefCell::new(HashMap::new()),
            note_preview_cache: RefCell::new(HashMap::new()),
            attachment_targets: RefCell::default(),
            similar_count_cache: RefCell::new(None),
            header_favicon_cache: RefCell::new(None),
            multi_select_cache: RefCell::new(None),
            last_item_key: initial_key,
            was_multi_select: initial_multi_select,
            selection_moves: None,
            selection_settled: true,
            header_preview_deferred: false,
            behind_selection: false,
            #[cfg(not(target_arch = "wasm32"))]
            preview_wait: None,
            #[cfg(not(target_arch = "wasm32"))]
            drawn_since_wait: false,
            pressed: false,
            last_observe_snapshot: initial_observe_snapshot,
            _subscriptions: vec![
                sub_creator_first,
                sub_state,
                sub_field,
                sub_tag,
                sub_note,
                sub_att_path,
                sub_att_title,
                sub_rel,
                sub_bulk_tag,
                sub_link,
                sub_collection,
                sub_quit,
            ],
        }
    }

    pub(crate) fn is_note_editing(&self) -> bool {
        !matches!(self.note_view_mode, NoteViewMode::Rich)
    }

    fn on_state_changed(&mut self, state: Entity<AppState>, cx: &mut Context<Self>) {
        let (cur_key, cur_editing_field, editing_note, multi_select, cur_mode, cur_itempane_w) = {
            let s = state.read(cx);
            (
                s.primary_selected.clone(),
                s.editing_field.clone(),
                s.editing_note_key.clone(),
                s.selected_keys.len() > 1,
                s.itempane_header_mode,
                s.itempane_width,
            )
        };

        let new_item = cur_key != self.last_item_key;
        let multi_changed = multi_select != self.was_multi_select;
        let switching_item = new_item || multi_changed;
        let files_moved = self.attachment_previews.follow_files(state.read(cx).attachment_files_revision);
        let mut should_notify = switching_item || files_moved;
        if switching_item {
            let prev_key = self.last_item_key.clone();
            // Auto-save any pending field or creator edit for `self.last_item_key` BEFORE switching items.
            let pending = self.active_edit.take().or_else(|| {
                match (prev_key.clone(), cur_editing_field.clone()) {
                    (Some(k), Some(f)) => Some((k, f, String::new())),
                    _ => None,
                }
            });
            // Save any pending note edits (rich editor or source box) before moving to another item.
            self.drop_note_session(cx);
            self.last_item_key = cur_key;
            self.was_multi_select = multi_select;
            self.attachment_previews.on_item_switch();
            self.clear_note_caches();
            *self.similar_count_cache.borrow_mut() = None;
            *self.header_favicon_cache.borrow_mut() = None;
            self.open_note_key = None;
            self.note_view_mode = NoteViewMode::Rich;
            self.note_color_panel = NoteColorPanel::None;
            self.expanded_creators = false;
            self.header_authors_expanded = false;
            if cur_mode != self.last_header_mode {
                self.last_header_mode = cur_mode;
                self.kept_header = None;
            }
            self.header_fit_page = 0;
            self.pointer_on_preview.set(false);
            self.apply_header_size_to_next_item(cx);
            self.header_scroll.set_offset(gpui::point(px(0.), px(0.)));
            self.panel_scroll.set_offset(gpui::point(px(0.), px(0.)));
            *self.header_scrollbar_bounds.borrow_mut() = None;
            *self.body_scrollbar_bounds.borrow_mut() = None;
            self.header_splitter_drag.set(None);
            self.header_preview_row = 0;
            self.header_preview_scroll
                .set_offset(gpui::point(px(0.), px(0.)));
            self.header_preview_inertia.cancel();
            self.header_preview_jump_pending.set(false);
            *self.header_preview_scrollbar_bounds.borrow_mut() = None;
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.header_site_icon_wait = None;
            }
            self.scroll_spy_last_y.set(None);
            // The next item starts with the section whose tab is highlighted.
            let highlighted = state.read(cx).active_itempane_section.clone();
            self.hold_section(&highlighted, cx);
            self.attach_form = None;
            self.adding_related = false;
            self.related_results.clear();
            self.type_picker_open = false;
            self.pending_type_change = None;
            self.adding_collection = false;
            self.tag_suggest_index = None;
            self.field_suggest_index = None;
            self.creator_suggest_index = None;
            self.related_tab = related_discovery::RelatedSubTab::Linked;

            if let Some(edit) = pending {
                if prev_key.as_deref() == Some(edit.0.as_str()) {
                    self.save_edit(edit, cx);
                }
            }
        } else {
            if cur_editing_field.is_none() && self.active_edit.is_some() {
                should_notify = true;
                self.field_suggest_index = None;
                self.creator_suggest_index = None;
                if let Some(edit) = self.active_edit.take() {
                    self.save_edit(edit, cx);
                }
            }
            // "Reset layout" and the default size in Settings also give up a chosen height.
            let height_reset = self.has_chosen_height()
                && self.header_splitter_drag.get().is_none()
                && state.read(cx).itempane_header_height.is_none();
            if cur_mode != self.last_header_mode || height_reset {
                should_notify = true;
                self.last_header_mode = cur_mode;
                let (def_h, def_exp) = self.default_header_state(cx);
                self.header_height = def_h;
                self.header_preview_expanded = def_exp;
                self.header_height_custom = false;
                self.header_expanded_height = previews::HEADER_DEFAULT_EXPANDED_H;
                self.header_fit_page = 0;
                self.kept_header = None;
                self.rendered_header_h.set(def_h);
                self.header_scroll.set_offset(gpui::point(px(0.), px(0.)));
            }
        }

        // Open the requested note in the view that actually contains the Notes section.
        let shows_notes = match self.only_section {
            Some(section) => section == ItemSection::Notes,
            None => !state.read(cx).detached_sections.contains(&ItemSection::Notes),
        };
        if let Some(nk) = editing_note.filter(|_| shows_notes && !multi_select) {
            if self.open_note_key.as_deref() != Some(nk.as_str()) {
                should_notify = true;
                let dm = self.note_date_modified_for(&nk, cx);
                let html = self.load_note_html_cached(&nk, &dm, cx);
                self.open_note_key = Some(nk.clone());
                self.note_view_mode = NoteViewMode::Split;
                self.fill_note_input(&nk, &html, cx);
                if self.only_section.is_none() {
                    self.jump_to_section(ItemSection::Notes.id(), cx);
                } else {
                    self.state.update(cx, |s, cx| {
                        s.set_itempane_section_collapsed(ItemSection::Notes.id(), false);
                        cx.notify();
                    });
                }
            }
        }

        let next_snapshot = ItemPaneObserveSnapshot::from_state(
            state.read(cx),
            cx.try_global::<ThemeTokens>(),
            self.only_section.is_some(),
        );
        // Keep `pane_size.0` in sync with `st.itempane_width` whenever the configured width
        // changes, so Frame 1 uses the exact width without waiting for `size_probe` to defer a
        // second-frame reflow.
        if self.only_section.is_none()
            && next_snapshot.itempane_width_px != self.last_observe_snapshot.itempane_width_px
            && cur_itempane_w.is_finite()
            && cur_itempane_w >= 1.0
        {
            self.pane_size
                .set((cur_itempane_w, self.pane_size.get().1));
        }
        let snapshot_changed = next_snapshot != self.last_observe_snapshot;
        let revision_changed = next_snapshot.items_revision != self.last_observe_snapshot.items_revision;
        if !multi_select || snapshot_changed {
            *self.multi_select_cache.borrow_mut() = None;
        }
        self.last_observe_snapshot = next_snapshot;
        if revision_changed {
            self.attachment_previews.recheck_cards();
        }

        if revision_changed && self.related_tab != related_discovery::RelatedSubTab::Linked {
            let (item_key, doi, items) = {
                let s = state.read(cx);
                match s.selected_detail.as_ref() {
                    Some(det) => (
                        data_str(det, "key").to_owned(),
                        data_str(det, "DOI").to_owned(),
                        s.items.clone(),
                    ),
                    None => (String::new(), String::new(), Vec::new()),
                }
            };
            if !item_key.is_empty() {
                self.discovery_cache
                    .rematch_library(&item_key, &doi, &items);
            }
        }

        if new_item && !multi_select {
            self.draw_new_item(cx);
        } else if (should_notify || snapshot_changed) && !self.behind_selection {
            // Not only while `right_open` is set: a narrow window shows the pane without it.
            cx.notify();
        }
    }

    /// Draw the pane for the item that was just selected. While the selection moves on quickly, as
    /// with an arrow key held down, wait until it stops: drawing the pane takes longer than drawing
    /// the list, and nobody can read it in between.
    ///
    /// Never wait after an empty selection: opening a collection clears it and then selects the first
    /// item. Nor during a mouse press on the pane: its release must not click a button of an earlier
    /// item.
    fn draw_new_item(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.attachment_previews.prepared.stop();
            self.preview_wait = None;
        }
        if self.last_item_key.is_none() || self.pressed {
            self.selection_moves = None;
            self.selection_settled = true;
            self.header_preview_deferred = false;
            cx.notify();
            return;
        }
        // A single step also starts to draw the preview at once. Only quick steps wait.
        self.selection_settled = self.selection_moves.is_none();
        if self.selection_moves.is_some() {
            self.behind_selection = true;
        } else {
            self.draw_with_preview(cx);
        }
        self.selection_moves = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SELECTION_STOPPED).await;
            let _ = this.update(cx, |view, cx| {
                view.selection_settled = true;
                let deferred = std::mem::take(&mut view.header_preview_deferred);
                if view.behind_selection {
                    view.draw_with_preview(cx);
                } else if deferred {
                    cx.notify();
                }
                #[cfg(not(target_arch = "wasm32"))]
                if view.attachment_previews.prepared.wanted {
                    view.prepare_papers_around(cx);
                }
            });
            cx.background_executor().timer(NEXT_IS_A_NEW_MOVE).await;
            let _ = this.update(cx, |view, _| view.selection_moves = None);
        }));
    }

    /// Draw the pane once the preview at the top is there, or after `WAIT_FOR_PREVIEW`. When the next selection cut
    /// the last wait short, draw at once: the pane would stay on an earlier item for as long as the selection moves.
    fn draw_with_preview(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.only_section.is_none()
            && std::mem::take(&mut self.drawn_since_wait)
            && !self.start_header_preview(cx)
        {
            self.behind_selection = true;
            self.preview_wait = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(WAIT_FOR_PREVIEW).await;
                let _ = this.update(cx, |view, cx| {
                    if view.behind_selection {
                        cx.notify();
                    }
                });
            }));
            return;
        }
        cx.notify();
    }

    /// Whether the pane was drawn with this item and the preview of its PDF at the top.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn shows_preview_of(&self, item_key: &str, cx: &gpui::App) -> bool {
        self.last_item_key.as_deref() == Some(item_key)
            && !self.behind_selection
            && self.drawn_since_wait
            && self.state.read(cx).selected_detail.as_ref().is_some_and(|detail| {
                previews::header_preview_attachment(detail)
                    .is_some_and(|att| self.attachment_previews.page_image(&att.key, 0).is_some())
                    && self.header_preview_is_there(detail, cx)
            })
    }

    /// A part of the preview arrived: draw the pane, unless it waits for the rest. While the selection moves on
    /// quickly, it can be the preview of an earlier item: the pane is drawn when the selection stops.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn preview_arrived(&mut self, cx: &mut Context<Self>) {
        if self.behind_selection && self.preview_wait.is_none() {
            return;
        }
        if self.preview_wait.is_none() || self.start_header_preview(cx) {
            cx.notify();
        }
    }

    /// Starts what is missing of the preview at the top. Returns whether everything in view is there.
    #[cfg(not(target_arch = "wasm32"))]
    fn start_header_preview(&mut self, cx: &mut Context<Self>) -> bool {
        let state = self.state.read(cx);
        if state.selected_keys.len() > 1 || self.header_height < HEADER_MINIMAL_THRESHOLD_H {
            // The pane shows no preview.
            return true;
        }
        let Some(detail) = state.selected_detail.clone() else {
            return true;
        };
        self.attachment_previews.show_prepared(&detail);
        self.ensure_header_preview(&detail, cx);
        self.header_preview_is_there(&detail, cx)
    }

    fn on_field_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Submit(_) => {
                if let Some((_, field, _)) = self.active_edit.clone() {
                    if field.starts_with("creator:") && self.creator_suggest_index.is_some() {
                        self.accept_creator_suggestion(cx);
                    } else if !field.starts_with("creator:") && self.field_suggest_index.is_some() {
                        let api_field = field.strip_prefix("header:").unwrap_or(&field);
                        self.accept_field_suggestion(api_field, cx);
                    }
                }
                self.commit_field_edit(cx);
            }
            TextInputEvent::Cancel => self.cancel_field_edit(cx),
            TextInputEvent::Changed(_) => {
                // A date that can be read in two ways says so as it is typed.
                let mut should_notify = self.date_text_changed(cx);
                if let Some((_, field, _)) = self.active_edit.as_ref() {
                    if field.starts_with("creator:") {
                        self.creator_suggest_index = None;
                        should_notify = true;
                    } else {
                        self.field_suggest_index = None;
                        let api_field = field.strip_prefix("header:").unwrap_or(field);
                        if zn_ui_state::backend::item_fields::is_autosuggest_field(api_field) {
                            should_notify = true;
                        }
                    }
                } else {
                    self.field_suggest_index = None;
                    self.creator_suggest_index = None;
                }
                if should_notify {
                    cx.notify();
                }
            }
        }
    }

    fn on_tag_input_event(
        &mut self,
        input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Submit(raw) => {
                // Enter takes the suggestion the arrow keys moved to, else what was typed.
                let highlighted = self
                    .tag_suggest_index
                    .and_then(|i| self.tag_suggestions(cx).into_iter().nth(i))
                    .map(|t| t.tag);
                let tag = highlighted.unwrap_or_else(|| raw.trim().to_owned());
                if tag.is_empty() {
                    return;
                }
                self.add_tag_to_open_item(&tag, cx);
            }
            TextInputEvent::Cancel => {
                self.tag_suggest_index = None;
            self.field_suggest_index = None;
            self.creator_suggest_index = None;
            self.related_tab = related_discovery::RelatedSubTab::Linked;
                input.update(cx, |inp, cx| inp.set_text("", cx));
                cx.notify();
            }
            TextInputEvent::Changed(_) => {
                self.tag_suggest_index = None;
            self.field_suggest_index = None;
            self.creator_suggest_index = None;
            self.related_tab = related_discovery::RelatedSubTab::Linked;
                cx.notify();
            }
        }
    }

    fn on_collection_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Changed(_) => cx.notify(),
            TextInputEvent::Submit(_) => self.add_first_collection_choice(cx),
            TextInputEvent::Cancel => {
                self.adding_collection = false;
                cx.notify();
            }
        }
    }

    fn on_note_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Submit(_) => {
                self.save_active_note(cx);
                self.note_view_mode = NoteViewMode::Rich;
                self.note_color_panel = NoteColorPanel::None;
                cx.notify();
            }
            TextInputEvent::Cancel => {
                // Escape discards what was typed.
                if self.note_session.editor.is_none() {
                    self.note_session.clear();
                }
                self.note_view_mode = NoteViewMode::Rich;
                self.note_color_panel = NoteColorPanel::None;
                cx.notify();
            }
            TextInputEvent::Changed(_) => {
                if self.note_session.editor.is_none() {
                    self.note_session.dirty = true;
                    self.note_session.dirty_from_source = true;
                }
                if self.note_view_mode == NoteViewMode::Split {
                    cx.notify();
                }
            }
        }
    }

    fn on_attach_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Submit(_) => self.submit_attach_form(cx),
            TextInputEvent::Cancel => {
                self.attach_form = None;
                cx.notify();
            }
            TextInputEvent::Changed(_) => {}
        }
    }

    fn on_related_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Changed(query) => self.search_related_candidates(query, cx),
            TextInputEvent::Cancel => {
                self.adding_related = false;
                cx.notify();
            }
            TextInputEvent::Submit(_) => cx.notify(),
        }
    }

    fn on_bulk_tag_input_event(
        &mut self,
        _input: Entity<ZnTextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextInputEvent::Submit(_) => self.submit_bulk_tag(cx),
            TextInputEvent::Cancel => {
                self.bulk_tag_input.update(cx, |inp, cx| inp.set_text("", cx));
            }
            TextInputEvent::Changed(_) => {}
        }
    }

    pub(crate) fn begin_field_edit(
        &mut self,
        field: &str,
        initial: String,
        font_size: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Auto-save any previously open inline edit before switching to another field.
        if let Some(previous) = self.active_edit.take() {
            if previous.1 != field {
                self.save_edit(previous, cx);
            }
        }

        let placeholder = match field {
            f if schema_fields::FieldEditor::of(f) == schema_fields::FieldEditor::Date => tr(MsgId::ItemPanePhDate),
            "creator:new" => tr(MsgId::ItemPanePhCreatorNew),
            f if f.starts_with("creator:") => tr(MsgId::ItemPanePhCreatorName),
            _ => SharedString::from(""),
        };

        if field.starts_with("header:") {
            if !self.has_chosen_height() {
                self.expand_top_pane(cx);
            }
        } else if self.only_section.is_none() {
            self.compact_top_pane(cx);
        }

        let item_key = self
            .last_item_key
            .clone()
            .or_else(|| self.state.read(cx).primary_selected.clone());
        self.field_suggest_index = None;
        self.creator_suggest_index = None;
        self.active_edit = item_key.map(|k| (k, field.to_owned(), initial.clone()));
        self.read_suggestions(field, cx);

        let multiline = schema_fields::FieldEditor::of(field) == schema_fields::FieldEditor::Multiline;
        self.field_input.update(cx, |inp, cx| {
            inp.set_multiline(multiline, cx);
            inp.font_size = font_size;
            inp.set_placeholder(placeholder, cx);
            inp.set_text(initial, cx);
        });
        self.date_text_opened(field, window, cx);
        let fh = self.field_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        self.state.update(cx, |s, cx| {
            s.editing_field = Some(field.to_owned());
            cx.notify();
        });
    }

    /// Write an inline edit (`item key, field, text it started with`) that is being closed, if
    /// its text was changed. Text of spaces and line breaks counts as empty.
    fn save_edit(&mut self, (item_key, field, initial): (String, String, String), cx: &mut Context<Self>) {
        let mut typed = match self.take_date_edit(cx) {
            Some(Some(date)) => date,
            Some(None) => return,
            None => self.edit_snapshot(&field, cx),
        };
        if typed.trim().is_empty() {
            typed.clear();
        }
        if should_autosave_snapshot(&field, &typed, &initial) {
            self.apply_field_or_creator_patch(&item_key, &field, typed, cx);
        }
    }

    /// Write everything typed but not yet confirmed: an open field edit, the note's text box and
    /// the note editor. Called when the window closes, when Zinc quits and before this view moves.
    pub fn flush_pending_edits(&mut self, cx: &mut Context<Self>) {
        self.close_field_edit(cx);
        self.flush_note_session(true, cx);
    }

    /// Save and close the open field edit, if there is one.
    pub(crate) fn close_field_edit(&mut self, cx: &mut Context<Self>) {
        if let Some(edit) = self.active_edit.take() {
            self.save_edit(edit, cx);
            self.state.update(cx, |s, cx| {
                s.editing_field = None;
                cx.notify();
            });
        }
    }

    pub(crate) fn commit_field_edit(&mut self, cx: &mut Context<Self>) {
        if self.commit_date_edit(true, cx) {
            return;
        }
        self.field_suggest_index = None;
        self.creator_suggest_index = None;
        let active = self.active_edit.take();
        let (item_key, field) = {
            let s = self.state.read(cx);
            (
                active
                    .as_ref()
                    .map(|(k, _, _)| k.clone())
                    .or_else(|| s.primary_selected.clone()),
                active
                    .as_ref()
                    .map(|(_, f, _)| f.clone())
                    .or_else(|| s.editing_field.clone()),
            )
        };
        let value = self.field_input.read(cx).text().to_owned();
        self.state.update(cx, |s, cx| {
            s.editing_field = None;
            cx.notify();
        });
        if let (Some(key), Some(field_name)) = (item_key, field) {
            self.apply_field_or_creator_patch(&key, &field_name, value, cx);
        }
    }

    pub(crate) fn cancel_field_edit(&mut self, cx: &mut Context<Self>) {
        self.field_suggest_index = None;
        self.creator_suggest_index = None;
        self.active_edit = None;
        self.dates.stop_edit();
        self.state.update(cx, |s, cx| {
            s.editing_field = None;
            cx.notify();
        });
    }

    fn load_creators_array(&self, item_key: &str, cx: &Context<Self>) -> Vec<Value> {
        let s = self.state.read(cx);
        if let Some(det) = s.selected_detail.as_ref() {
            if data_str(det, "key") == item_key {
                if let Some(arr) = det.data.get("creators").and_then(Value::as_array) {
                    return arr.clone();
                }
            }
        }
        zn_db::db::items::get_item_detail(s.db(), item_key)
            .ok()
            .flatten()
            .and_then(|d| d.data.get("creators").and_then(Value::as_array).cloned())
            .unwrap_or_default()
    }

    fn apply_field_or_creator_patch(
        &mut self,
        item_key: &str,
        field_name: &str,
        value: String,
        cx: &mut Context<Self>,
    ) {
        if field_name.starts_with("creator:") {
            // Creator rows are saved from the last-name and first-name boxes, not from `value`.
            self.apply_creator_edit(item_key, field_name, cx);
            return;
        }

        let api_field = field_name.strip_prefix("header:").unwrap_or(field_name);
        // Free-text scholarly dates ("Spring 2020", "c. 1890", "Feb 2026", "2024-05") and all
        // metadata fields are persisted verbatim as plain strings.
        self.state.update(cx, |s, cx| {
            s.patch_item_field(item_key, api_field, Value::String(value), cx);
        });
    }

    /// Text that identifies the in-progress edit of `field`, used to tell whether it changed.
    /// A creator row has two boxes (last and first name) plus a mode, so all three are included.
    fn edit_snapshot(&self, field: &str, cx: &Context<Self>) -> String {
        if field.starts_with("creator:") {
            format!(
                "{}\u{1}{}\u{1}{}",
                self.field_input.read(cx).text(),
                self.creator_first_input.read(cx).text(),
                u8::from(self.creator_two_field)
            )
        } else {
            self.field_input.read(cx).text().to_owned()
        }
    }

    fn item_type_of(&self, item_key: &str, cx: &Context<Self>) -> String {
        let s = self.state.read(cx);
        if let Some(det) = s.selected_detail.as_ref() {
            if data_str(det, "key") == item_key {
                return data_str(det, "itemType").to_owned();
            }
        }
        zn_db::db::items::get_item_detail(s.db(), item_key)
            .ok()
            .flatten()
            .and_then(|d| {
                d.data
                    .get("itemType")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default()
    }

    fn focus_creator_input(&mut self, first_name: bool, window: &mut Window, cx: &mut Context<Self>) {
        let fh = if first_name {
            self.creator_first_input.read(cx).focus_handle(cx)
        } else {
            self.field_input.read(cx).focus_handle(cx)
        };
        window.focus(&fh, cx);
    }

    fn set_creator_inputs(&mut self, two_field: bool, last: String, first: String, cx: &mut Context<Self>) {
        self.creator_two_field = two_field;
        self.field_input.update(cx, |inp, cx| {
            inp.set_multiline(false, cx);
            inp.font_size = 13.0;
            inp.set_placeholder(
                if two_field {
                    zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderLastName)
                } else {
                    zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderName)
                },
                cx,
            );
            inp.set_text(last, cx);
        });
        self.creator_first_input.update(cx, |inp, cx| {
            inp.font_size = 13.0;
            inp.set_text(first, cx);
        });
    }

    /// Start editing a creator row (`creator:N`) or the new-creator row (`creator:new`), with the
    /// cursor in the last-name box (or the first-name box when `focus_first_name`).
    pub(crate) fn begin_creator_edit(
        &mut self,
        field: &str,
        focus_first_name: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let item_key = self
            .last_item_key
            .clone()
            .or_else(|| self.state.read(cx).primary_selected.clone());
        let Some(item_key) = item_key else {
            return;
        };
        if self.only_section.is_none() {
            self.compact_top_pane(cx);
        }
        let already_editing = self
            .active_edit
            .as_ref()
            .is_some_and(|(_, f, _)| f == field);
        if !already_editing {
            // Save a different row that is still open before switching to this one.
            if let Some(previous) = self.active_edit.take() {
                self.save_edit(previous, cx);
            }
            let creators = self.load_creators_array(&item_key, cx);
            let row = match field
                .strip_prefix("creator:")
                .and_then(|s| s.parse::<usize>().ok())
            {
                Some(idx) => match creators.get(idx) {
                    Some(c) => creator_row_from_json(c),
                    None => return,
                },
                None => {
                    // New creators start in the same mode as the row above them.
                    let two_field = creators
                        .last()
                        .map(|c| creator_row_from_json(c).two_field)
                        .unwrap_or(true);
                    util::CreatorRow {
                        creator_type: String::new(),
                        two_field,
                        last: String::new(),
                        first: String::new(),
                    }
                }
            };
            self.field_suggest_index = None;
            self.creator_suggest_index = None;
            self.set_creator_inputs(row.two_field, row.last, row.first, cx);
            let snapshot = self.edit_snapshot(field, cx);
            self.active_edit = Some((item_key, field.to_owned(), snapshot));
            self.read_suggestions(field, cx);
            self.state.update(cx, |s, cx| {
                s.editing_field = Some(field.to_owned());
                cx.notify();
            });
        }
        let to_first = focus_first_name && self.creator_two_field;
        self.focus_creator_input(to_first, window, cx);
    }

    /// Save the creator row being edited from its last-name and first-name boxes. Empty rows are
    /// dropped. Returns `true` when an existing row was removed.
    fn apply_creator_edit(&mut self, item_key: &str, field_name: &str, cx: &mut Context<Self>) -> bool {
        let last = self.field_input.read(cx).text().to_owned();
        let first = self.creator_first_input.read(cx).text().to_owned();
        let two_field = self.creator_two_field;
        let mut creators = self.load_creators_array(item_key, cx);
        if field_name == "creator:new" {
            let role = match creators
                .last()
                .and_then(|c| c.get("creatorType"))
                .and_then(Value::as_str)
            {
                Some(r) => r.to_owned(),
                None => primary_creator_type(&self.item_type_of(item_key, cx)),
            };
            let Some(creator) = creator_to_json(&role, two_field, &last, &first) else {
                return false;
            };
            creators.push(creator);
            self.state.update(cx, |s, cx| {
                s.patch_item_field(item_key, "creators", Value::Array(creators), cx);
            });
            return false;
        }
        let Some(idx) = field_name
            .strip_prefix("creator:")
            .and_then(|s| s.parse::<usize>().ok())
        else {
            return false;
        };
        if idx >= creators.len() {
            return false;
        }
        let role = creators[idx]
            .get("creatorType")
            .and_then(Value::as_str)
            .unwrap_or("author")
            .to_owned();
        let removed = match creator_to_json(&role, two_field, &last, &first) {
            Some(creator) => {
                creators[idx] = creator;
                false
            }
            None => {
                creators.remove(idx);
                true
            }
        };
        self.state.update(cx, |s, cx| {
            s.patch_item_field(item_key, "creators", Value::Array(creators), cx);
        });
        removed
    }

    /// Switch a creator between two boxes (last/first) and one box (full or organisation name).
    /// Two to one joins "First Last"; one to two splits at the last space. `index` is `None` for
    /// the new-creator row.
    pub(crate) fn toggle_creator_mode(
        &mut self,
        item_key: &str,
        index: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let field = index.map_or_else(|| "creator:new".to_owned(), |i| format!("creator:{i}"));
        let editing_this = self
            .active_edit
            .as_ref()
            .is_some_and(|(k, f, _)| k == item_key && *f == field);
        if editing_this {
            let last = self.field_input.read(cx).text().to_owned();
            let first = self.creator_first_input.read(cx).text().to_owned();
            let (two_field, new_last, new_first) = if self.creator_two_field {
                (false, join_creator_name(&first, &last), String::new())
            } else {
                let (f, l) = split_creator_name(&last);
                (true, l, f)
            };
            let has_text = !new_last.is_empty() || !new_first.is_empty();
            self.set_creator_inputs(two_field, new_last, new_first, cx);
            if index.is_some() && has_text {
                self.apply_creator_edit(item_key, &field, cx);
                let snapshot = self.edit_snapshot(&field, cx);
                self.active_edit = Some((item_key.to_owned(), field, snapshot));
            }
            cx.notify();
            return;
        }
        let Some(idx) = index else {
            return;
        };
        let mut creators = self.load_creators_array(item_key, cx);
        let Some(current) = creators.get(idx) else {
            return;
        };
        let row = creator_row_from_json(current);
        let (two_field, last, first) = if row.two_field {
            (false, join_creator_name(&row.first, &row.last), String::new())
        } else {
            let (f, l) = split_creator_name(&row.last);
            (true, l, f)
        };
        if let Some(creator) = creator_to_json(&row.creator_type, two_field, &last, &first) {
            creators[idx] = creator;
            self.state.update(cx, |s, cx| {
                s.patch_item_field(item_key, "creators", Value::Array(creators), cx);
            });
        }
    }

    /// Tab / Shift-Tab inside a creator row: last name -> first name -> next row.
    pub(crate) fn creator_tab(&mut self, shift: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((item_key, field, _)) = self.active_edit.clone() else {
            return;
        };
        if !field.starts_with("creator:") {
            return;
        }
        let in_first = self
            .creator_first_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        if self.creator_two_field {
            if !shift && !in_first {
                self.focus_creator_input(true, window, cx);
                return;
            }
            if shift && in_first {
                self.focus_creator_input(false, window, cx);
                return;
            }
        }
        let idx = field
            .strip_prefix("creator:")
            .and_then(|s| s.parse::<usize>().ok());
        if shift && idx == Some(0) {
            return;
        }
        // Leave this row: save it, then open the neighbouring one.
        self.creator_suggest_index = None;
        self.active_edit = None;
        let removed = self.apply_creator_edit(&item_key, &field, cx);
        self.state.update(cx, |s, cx| {
            s.editing_field = None;
            cx.notify();
        });
        let count = self.load_creators_array(&item_key, cx).len();
        let target = match (idx, shift) {
            (Some(i), false) => Some(if removed { i } else { i + 1 }),
            (Some(i), true) => Some(i - 1),
            (None, true) => count.checked_sub(1),
            (None, false) => None,
        };
        if let Some(t) = target.filter(|t| *t < count) {
            self.begin_creator_edit(&format!("creator:{t}"), shift, window, cx);
        }
    }

    /// Open the creator-type menu (types valid for this item type, with the current one ticked,
    /// plus Move up / Move down / Move to top) as the app's shared pop-up menu.
    pub(crate) fn open_creator_menu(
        &mut self,
        item_key: &str,
        index: usize,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        // Save an open creator edit first so the menu acts on what is stored.
        if self
            .active_edit
            .as_ref()
            .is_some_and(|(_, f, _)| f.starts_with("creator:"))
        {
            self.commit_field_edit(cx);
        }
        let creators = self.load_creators_array(item_key, cx);
        let Some(current) = creators.get(index) else {
            return;
        };
        let current_type = creator_row_from_json(current).creator_type;
        let item_type = self.item_type_of(item_key, cx);
        let mut types = valid_creator_types(&item_type);
        if !types.iter().any(|(t, _)| *t == current_type) {
            let label = creator_label_for(&item_type, &current_type);
            types.insert(0, (current_type.clone(), label));
        }
        let mut items: Vec<PopupMenuItem> = types
            .into_iter()
            .map(|(creator_type, label)| PopupMenuItem::Action {
                label,
                icon: None,
                shortcut: None,
                checked: creator_type == current_type,
                danger: false,
                disabled: false,
                action: MenuAction::SetCreatorType {
                    item_key: item_key.to_owned(),
                    index,
                    creator_type,
                },
            })
            .collect();
        items.push(PopupMenuItem::Separator);
        let last_index = creators.len().saturating_sub(1);
        for (label_id, icon, target, disabled) in [
            (MsgId::ItemPaneMoveUp, "arrow-up", index.saturating_sub(1), index == 0),
            (MsgId::ItemPaneMoveDown, "arrow-down", index + 1, index >= last_index),
            (MsgId::ItemPaneMoveToTop, "chevron-up", 0, index == 0),
        ] {
            items.push(PopupMenuItem::Action {
                label: tr(label_id).to_string(),
                icon: Some(icon.to_owned()),
                shortcut: None,
                checked: false,
                danger: false,
                disabled,
                action: MenuAction::MoveCreator {
                    item_key: item_key.to_owned(),
                    index,
                    target,
                },
            });
        }
        self.state.update(cx, |s, cx| {
            s.open_popup_menu(position, 200.0, items, cx);
        });
    }

    pub(crate) fn remove_creator(
        &mut self,
        item_key: &str,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let mut creators = self.load_creators_array(item_key, cx);
        if index >= creators.len() {
            return;
        }
        creators.remove(index);
        if self
            .active_edit
            .as_ref()
            .is_some_and(|(_, f, _)| f.starts_with("creator:"))
        {
            self.creator_suggest_index = None;
            self.active_edit = None;
        }
        self.state.update(cx, |s, cx| {
            if s.editing_field
                .as_deref()
                .is_some_and(|f| f.starts_with("creator:"))
            {
                s.editing_field = None;
            }
            s.patch_item_field(item_key, "creators", Value::Array(creators), cx);
        });
    }

    /// Move a creator row from `from` to `to` (drag-and-drop reorder), saving any open creator edit first.
    pub(crate) fn move_creator_row(
        &mut self,
        item_key: &str,
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) {
        if from == to {
            return;
        }
        if self
            .active_edit
            .as_ref()
            .is_some_and(|(_, f, _)| f.starts_with("creator:"))
        {
            self.commit_field_edit(cx);
        }
        self.state.update(cx, |s, cx| {
            s.move_creator(item_key, from, to, cx);
        });
    }

    /// Switch the active sub-tab inside the Related section (`Linked`, `Cited By`, or
    /// `Related Records`) and lazily load discovery entries when needed.
    pub fn set_related_tab(&mut self, tab: RelatedSubTab, cx: &mut Context<Self>) {
        self.related_tab = tab;
        if tab != RelatedSubTab::Linked {
            let (item_key, doi, title) = {
                let s = self.state.read(cx);
                match s.selected_detail.as_ref() {
                    Some(det) => (
                        data_str(det, "key").to_owned(),
                        data_str(det, "DOI").to_owned(),
                        data_str(det, "title").to_owned(),
                    ),
                    None => (String::new(), String::new(), String::new()),
                }
            };
            if !item_key.is_empty() {
                related_discovery::ensure_discovery_loaded(self, tab, &item_key, &doi, &title, cx);
            }
        }
        cx.notify();
    }

    /// A click on a section tab brings the section to the top and keeps the top part at one height for the next
    /// items, so that the section stays at one place on the screen.
    pub(crate) fn click_section_tab(&mut self, id: &str, cx: &mut Context<Self>) {
        self.jump_to_section(id, cx);
        // An item without a preview keeps its own height until the next item, so that the tabs do not move away
        // from the pointer.
        if !self.has_chosen_height() {
            self.keep_header_size(true, false);
        }
    }

    /// Hold a section at the top from the next draw on. Every section but the first may need empty space below the
    /// last one for that. The next draw reduces the space to what the section needs.
    fn hold_section(&mut self, id: &str, cx: &gpui::App) {
        self.section_anchor_order = None;
        self.held_attachment.borrow_mut().take();
        self.held_attachment_top.set(None);
        self.body_tail_frozen.set(false);
        let pos = self
            .state
            .read(cx)
            .item_pane_sections()
            .iter()
            .position(|s| s.id() == id);
        match pos {
            Some(0) => {
                *self.section_anchor.borrow_mut() = Some(id.to_owned());
                self.body_tail_space.set(0.);
            }
            Some(_) => {
                *self.section_anchor.borrow_mut() = Some(id.to_owned());
                self.body_tail_space.set(self.pane_size.get().1);
            }
            None => {
                self.section_anchor.borrow_mut().take();
                self.body_tail_space.set(0.);
                self.body_scroll.set_offset(gpui::point(px(0.), px(0.)));
            }
        }
    }

    /// Hold the card of an attachment at the top, after its section was brought there. For the first attachment the
    /// section stays at the top, with its heading and buttons.
    fn hold_attachment(&mut self, key: String, cx: &gpui::App) {
        let detail = self.state.read(cx).selected_detail.as_ref();
        let later = [ItemSection::Attachments, ItemSection::AgentFiles].iter().any(|section| {
            let files = detail.map(|d| sections::files_of(self, d, *section, cx)).unwrap_or_default();
            files.iter().skip(1).any(|a| a.key == key)
        });
        if later {
            self.body_tail_space.set(self.pane_size.get().1);
        }
        *self.held_attachment.borrow_mut() = later.then_some(key);
        self.held_attachment_top.set(None);
        if !later && self.only_section.is_some() {
            self.panel_scroll.set_offset(gpui::point(px(0.), px(0.)));
        }
    }

    /// Stop holding an attachment that is no longer below the item, for example because it was moved to the trash. The
    /// pane stays where it is.
    fn release_removed_attachment(&mut self, cx: &gpui::App) {
        let gone = match (&*self.held_attachment.borrow(), &self.state.read(cx).selected_detail) {
            (Some(key), Some(detail)) => !detail.children.iter().any(|c| c.key == *key),
            _ => false,
        };
        if gone {
            self.held_attachment.borrow_mut().take();
            self.held_attachment_top.set(None);
            self.section_anchor.borrow_mut().take();
        }
    }

    /// Bring a section to the top for this item.
    pub(crate) fn jump_to_section(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.only_section.is_none() {
            self.compact_top_pane(cx);
        }
        self.hold_section(id, cx);
        self.state.update(cx, |s, cx| {
            s.active_itempane_section = id.to_owned();
            s.set_itempane_section_collapsed(id, false);
            cx.notify();
        });
    }

    /// "Add Attachment" in the item menu: once the pane shows that item, it opens the attach form (a local file or a
    /// web address). A request for an item that is no longer the selected one is dropped. The pane that shows the
    /// Attachments section answers.
    fn open_pending_attach_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (key, form, shown, selected) = {
            let s = self.state.read(cx);
            let Some((key, form)) = s.pending_attach_form.clone() else {
                return;
            };
            let here = match self.only_section {
                Some(only) => only == ItemSection::Attachments,
                None => !s.detached_sections.contains(&ItemSection::Attachments),
            };
            if !here {
                return;
            }
            let shown = s
                .selected_detail
                .as_ref()
                .is_some_and(|d| s.selected_keys.len() <= 1 && data_str(d, "key") == key);
            (key, form, shown, s.primary_selected.clone())
        };
        if !shown {
            if selected.as_deref() != Some(key.as_str()) {
                self.state.update(cx, |s, _| s.pending_attach_form = None);
            }
            return;
        }
        self.state.update(cx, |s, _| s.pending_attach_form = None);
        if self.only_section.is_none() {
            self.jump_to_section(ItemSection::Attachments.id(), cx);
        }
        if self.attach_form != Some(form) {
            self.open_attach_form(form, window, cx);
        }
    }

    /// Scroll to a requested section (for example `"notes"` when clicking a card's note pill) once
    /// the pane shows that item. A request for an item that is no longer selected is dropped.
    fn open_pending_section_jump(&mut self, cx: &mut Context<Self>) {
        let (key, section_id, shown, selected) = {
            let s = self.state.read(cx);
            let Some((key, mut section_id)) = s.pending_section_jump.clone() else {
                return;
            };
            let file = s.selected_detail.as_ref().zip(s.pending_attachment_jump.as_ref());
            let file = file.and_then(|(d, file)| d.children.iter().find(|c| c.key == *file));
            if section_id == ItemSection::Attachments.id() && file.is_some_and(|file| s.is_shown_as_agent_file(file)) {
                section_id = ItemSection::AgentFiles.id().to_owned();
            }
            let target_section = ItemSection::parse(&section_id);
            let here = match (self.only_section, target_section) {
                (Some(only), Some(target)) => only == target,
                (Some(_), None) => false,
                (None, Some(target)) => !s.detached_sections.contains(&target),
                (None, None) => true,
            };
            if !here {
                return;
            }
            let shown = s
                .selected_detail
                .as_ref()
                .is_some_and(|d| s.selected_keys.len() <= 1 && data_str(d, "key") == key);
            (key, section_id, shown, s.primary_selected.clone())
        };
        if !shown {
            if selected.as_deref() != Some(key.as_str()) {
                self.state.update(cx, |s, _| {
                    s.pending_section_jump = None;
                    s.pending_attachment_jump = None;
                });
            }
            return;
        }
        let attachment = self.state.update(cx, |s, _| {
            s.pending_section_jump = None;
            s.pending_attachment_jump.take().filter(|_| {
                [ItemSection::Attachments, ItemSection::AgentFiles].iter().any(|s| s.id() == section_id)
            })
        });
        if self.only_section.is_none() {
            self.jump_to_section(&section_id, cx);
        }
        if let Some(key) = attachment {
            self.hold_attachment(key, cx);
        }
        if self.only_section.is_some() {
            self.state.update(cx, |s, cx| {
                s.set_itempane_section_collapsed(&section_id, false);
                cx.notify();
            });
        }
    }

    /// After Duplicate Item or Create Parent Item the pane opens the new item's title for editing, once it shows
    /// that item. A request for an item that is no longer the selected one is dropped.
    fn open_pending_title_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.only_section.is_some() {
            return;
        }
        let (pending, selected, title, is_note) = {
            let s = self.state.read(cx);
            let Some(pending) = s.pending_title_edit.clone() else {
                return;
            };
            let shown = s
                .selected_detail
                .as_ref()
                .filter(|d| s.selected_keys.len() <= 1 && data_str(d, "key") == pending);
            (
                pending,
                s.primary_selected.clone(),
                shown.map(|d| data_str(d, "title").to_owned()),
                shown.is_some_and(|d| data_str(d, "itemType") == "note"),
            )
        };
        match title {
            Some(title) => {
                self.state.update(cx, |s, _| s.pending_title_edit = None);
                if !is_note {
                    cx.defer_in(window, move |this, window, cx| {
                        this.begin_field_edit("header:title", title, 17.0, window, cx);
                    });
                }
            }
            None if selected.as_deref() != Some(pending.as_str()) => {
                self.state.update(cx, |s, _| s.pending_title_edit = None);
            }
            None => {}
        }
    }

    pub(crate) fn load_note_html(&self, note_key: &str, cx: &gpui::App) -> String {
        let s = self.state.read(cx);
        zn_db::db::items::get_item_detail(s.db(), note_key)
            .ok()
            .flatten()
            .and_then(|d| {
                d.data
                    .get("note")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default()
    }

    pub(crate) fn note_date_modified_for(&self, note_key: &str, cx: &gpui::App) -> String {
        let s = self.state.read(cx);
        if let Some(det) = s.selected_detail.as_ref() {
            if data_str(det, "key") == note_key {
                return data_str(det, "dateModified").to_owned();
            }
        }
        String::new()
    }

    pub(crate) fn load_note_html_cached(
        &self,
        note_key: &str,
        date_modified: &str,
        cx: &gpui::App,
    ) -> String {
        let items_revision = self.state.read(cx).items_revision;
        let stamp = note_cache_stamp(date_modified, items_revision);
        load_note_html_from_cache(&self.note_html_cache, note_key, &stamp, || {
            self.load_note_html(note_key, cx)
        })
    }

    pub(crate) fn load_note_preview_cached(
        &self,
        note_key: &str,
        date_modified: &str,
        note_html: &str,
        cx: &gpui::App,
    ) -> sections::CachedNotePreview {
        let items_revision = self.state.read(cx).items_revision;
        let stamp = note_cache_stamp(date_modified, items_revision);
        load_note_preview_from_cache(&self.note_preview_cache, note_key, &stamp, || {
            sections::compute_note_preview(note_html)
        })
    }

    pub(crate) fn invalidate_note_cache(&self, note_key: &str) {
        self.note_html_cache.borrow_mut().remove(note_key);
        self.note_preview_cache.borrow_mut().remove(note_key);
    }

    pub(crate) fn clear_note_caches(&self) {
        self.note_html_cache.borrow_mut().clear();
        self.note_preview_cache.borrow_mut().clear();
    }

    /// Fill the note's text box from `stored_html` when editing in source mode (rich editor off or
    /// parse fallback). Text typed for the previous note is written first; text typed for this note
    /// and not yet written stays.
    pub(crate) fn fill_note_input(
        &mut self,
        note_key: &str,
        stored_html: &str,
        cx: &mut Context<Self>,
    ) {
        if self.note_session.has_rich_editor_for(note_key)
            || (self.native_setting_on(cx) && !self.note_session.is_parse_failed_for(note_key))
        {
            return;
        }
        if self
            .note_session
            .has_unsaved_source_for(note_key, &self.note_input, cx)
        {
            return;
        }
        self.flush_note_session(false, cx);
        self.note_session.load_source(
            note_key.to_owned(),
            stored_html.to_owned(),
            &self.note_input,
            cx,
        );
    }

    pub(crate) fn open_note_with_mode(
        &mut self,
        note_key: &str,
        raw_html: &str,
        mode: NoteViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let use_source =
            !self.native_setting_on(cx) || self.note_session.is_parse_failed_for(note_key);
        let entering = !self.is_note_editing()
            || self.note_session.note_key.as_deref() != Some(note_key);
        self.open_note_key = Some(note_key.to_owned());
        self.note_view_mode = mode;
        if use_source && entering {
            self.fill_note_input(note_key, raw_html, cx);
        }
        if mode != NoteViewMode::Rich {
            if self.only_section.is_none() {
                self.compact_top_pane(cx);
            }
            if use_source {
                let fh = self.note_input.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn open_note_for_editing(
        &mut self,
        note_key: &str,
        raw_html: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_note_with_mode(note_key, raw_html, NoteViewMode::Split, window, cx);
    }

    pub(crate) fn apply_note_format(
        &mut self,
        action: NoteFormatAction,
        cite_token: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(action, NoteFormatAction::Citation) && cite_token.is_none() {
            let waits = {
                let st = self.state.read(cx);
                st.selected_detail
                    .as_ref()
                    .is_some_and(|det| st.bbt_key_wait(det).is_some())
            };
            if waits {
                self.state.update(cx, |st, cx| st.explain_key_wait(cx));
                return;
            }
        }
        let current = self.note_input.read(cx).text().to_owned();
        let updated = match action {
            NoteFormatAction::H1 => toggle_line_prefix(&current, "# ", "Heading"),
            NoteFormatAction::H2 => toggle_line_prefix(&current, "## ", "Subheading"),
            NoteFormatAction::BulletList => toggle_line_prefix(&current, "- ", "List item"),
            NoteFormatAction::OrderedList => toggle_line_prefix(&current, "1. ", "Step one"),
            NoteFormatAction::Quote => toggle_line_prefix(&current, "> ", "Quoted text"),
            NoteFormatAction::Bold => wrap_last_segment(&current, "**", "**", "bold"),
            NoteFormatAction::Italic => wrap_last_segment(&current, "*", "*", "italic"),
            NoteFormatAction::Underline => wrap_last_segment(&current, "<u>", "</u>", "underlined"),
            NoteFormatAction::Strike => wrap_last_segment(&current, "~~", "~~", "strikethrough"),
            NoteFormatAction::Code => wrap_last_segment(&current, "`", "`", "code"),
            NoteFormatAction::Math => wrap_last_segment(&current, "$", "$", "E = mc^2"),
            NoteFormatAction::HighlightColor(hex) => {
                let open = format!("<span style=\"background-color: {hex}\">");
                wrap_last_segment(&current, &open, "</span>", "highlighted")
            }
            NoteFormatAction::TextColor(hex) => {
                let open = format!("<span style=\"color: {hex}\">");
                wrap_last_segment(&current, &open, "</span>", "colored")
            }
            NoteFormatAction::Table => {
                let tbl = "| Column A | Column B |\n| --- | --- |\n| Value 1 | Value 2 |";
                append_block(&current, tbl)
            }
            NoteFormatAction::Link => {
                append_inline(&current, "[Link text](https://example.org)")
            }
            NoteFormatAction::Citation => {
                let token = cite_token.unwrap_or_else(|| "[@citekey]".to_owned());
                append_inline(&current, &token)
            }
        };
        self.note_input.update(cx, |inp, cx| inp.replace_text(updated, cx));
        let fh = self.note_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    pub(crate) fn save_active_note(&mut self, cx: &mut Context<Self>) {
        let target_key = self.open_note_key.clone().or_else(|| {
            let s = self.state.read(cx);
            s.selected_detail.as_ref().and_then(|d| {
                if data_str(d, "itemType") == "note" {
                    Some(data_str(d, "key").to_owned())
                } else {
                    None
                }
            })
        });
        let Some(nk) = target_key else {
            return;
        };
        let native = self.native_editing(&nk);
        let outcome = self.flush_note_session(false, cx);
        match outcome {
            // The edits stay in the editor, and the failure has been reported.
            note_session::NoteSaveOutcome::Failed => {}
            // Already explained by its own message.
            note_session::NoteSaveOutcome::SavedAsCopy => {
                self.state.update(cx, |s, _| s.editing_note_key = None);
            }
            // A note that can only be viewed: nothing to save, so say nothing.
            note_session::NoteSaveOutcome::Nothing if native && self.note_session.newer_schema => {
                self.state.update(cx, |s, _| s.editing_note_key = None);
            }
            note_session::NoteSaveOutcome::Nothing | note_session::NoteSaveOutcome::Saved => {
                self.state.update(cx, |s, cx| {
                    s.editing_note_key = None;
                    cx.notify();
                });
            }
        }
    }

    pub(crate) fn open_attach_form(
        &mut self,
        form: AttachForm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.attach_form == Some(form) {
            self.attach_form = None;
            cx.notify();
            return;
        }
        // A path stays when the user changes between a copy and a link.
        let is_file = |form| matches!(form, AttachForm::StoredFile | AttachForm::LinkedFile);
        let keep_text = is_file(form) && self.attach_form.is_some_and(is_file);
        self.attach_form = Some(form);
        let path_ph = match form {
            AttachForm::StoredFile | AttachForm::LinkedFile => tr(MsgId::ItemPanePhLocalFile),
            AttachForm::WebLink => SharedString::from("https://example.org/paper.pdf"),
        };
        self.attach_path_input.update(cx, |inp, cx| {
            inp.set_placeholder(path_ph, cx);
            if !keep_text {
                inp.set_text("", cx);
            }
        });
        if !keep_text {
            self.attach_title_input.update(cx, |inp, cx| {
                inp.set_text("", cx);
            });
        }
        let fh = self.attach_path_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    pub(crate) fn submit_attach_form(&mut self, cx: &mut Context<Self>) {
        let Some(mut form) = self.attach_form else {
            return;
        };
        if form == AttachForm::StoredFile && self.state.read(cx).is_demo {
            // The demo library has no folder for files.
            form = AttachForm::LinkedFile;
        }
        let raw_target = self.attach_path_input.read(cx).text().trim().to_owned();
        let raw_title = self.attach_title_input.read(cx).text().trim().to_owned();
        if raw_target.is_empty() {
            self.state.update(cx, |s, cx| {
                s.toast(
                    tr(MsgId::ItemPaneErrEnterPath),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        }
        let Some(parent_key) = self.state.read(cx).primary_selected.clone() else {
            return;
        };

        match form {
            AttachForm::StoredFile => {
                let title = (!raw_title.is_empty()).then_some(raw_title);
                let started =
                    self.state.update(cx, |s, cx| s.attach_stored_file(parent_key, raw_target, title, cx));
                if !started {
                    // The form stays, so that the path can be corrected.
                    return;
                }
            }
            AttachForm::LinkedFile => {
                let p = Path::new(&raw_target);
                #[cfg(not(target_arch = "wasm32"))]
                let exists = p.is_file();
                #[cfg(target_arch = "wasm32")]
                let exists = false;
                let title = if !raw_title.is_empty() {
                    raw_title
                } else {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&raw_target)
                        .to_owned()
                };
                let ct = infer_content_type_from_path(&raw_target);
                let mut map = Map::new();
                map.insert("itemType".into(), json!("attachment"));
                map.insert("parentItem".into(), json!(parent_key));
                map.insert("linkMode".into(), json!("linked_file"));
                map.insert("title".into(), json!(title.clone()));
                map.insert("contentType".into(), json!(ct));
                map.insert("path".into(), json!(raw_target.clone()));

                self.state.update(cx, |s, cx| {
                    let is_demo = s.is_demo;
                    match create_item(
                        s.db(),
                        &map,
                        Some(s.library_id),
                        CreateItemOptions::default(),
                    ) {
                        Ok(_) => {
                            s.reload_items_sync();
                            s.load_selected_detail_sync();
                            let desc = if exists {
                                raw_target.clone()
                            } else if is_demo {
                                tf(
                                    MsgId::ItemPaneToastDemoAttach,
                                    &[("target", Arg::Ltr(&raw_target))],
                                )
                                .to_string()
                            } else {
                                tf(
                                    MsgId::ItemPaneToastLinkedMissing,
                                    &[("target", Arg::Ltr(&raw_target))],
                                )
                                .to_string()
                            };
                            s.toast(
                                tf(
                                    MsgId::ItemPaneToastAttached,
                                    &[("title", Arg::Text(&title))],
                                ),
                                Some(desc),
                                ToastKind::Success,
                                cx,
                            );
                        }
                        Err(e) => {
                            s.toast(
                                tr(MsgId::ItemPaneErrAttachFile),
                                Some(e.to_string()),
                                ToastKind::Error,
                                cx,
                            );
                        }
                    }
                });
            }
            AttachForm::WebLink => {
                let url = if raw_target.starts_with("http://") || raw_target.starts_with("https://")
                {
                    raw_target
                } else {
                    format!("https://{raw_target}")
                };
                let title = if !raw_title.is_empty() {
                    raw_title
                } else {
                    url.clone()
                };
                let mut map = Map::new();
                map.insert("itemType".into(), json!("attachment"));
                map.insert("parentItem".into(), json!(parent_key));
                map.insert("linkMode".into(), json!("linked_url"));
                map.insert("title".into(), json!(title.clone()));
                map.insert("url".into(), json!(url.clone()));

                self.state.update(cx, |s, cx| {
                    match create_item(
                        s.db(),
                        &map,
                        Some(s.library_id),
                        CreateItemOptions::default(),
                    ) {
                        Ok(_) => {
                            s.reload_items_sync();
                            s.load_selected_detail_sync();
                            cx.notify();
                        }
                        Err(e) => {
                            s.toast(
                                tr(MsgId::ItemPaneErrAttachLink),
                                Some(e.to_string()),
                                ToastKind::Error,
                                cx,
                            );
                        }
                    }
                });
            }
        }

        self.attach_form = None;
        self.attach_path_input
            .update(cx, |inp, cx| inp.set_text("", cx));
        self.attach_title_input
            .update(cx, |inp, cx| inp.set_text("", cx));
        cx.notify();
    }

    pub(crate) fn add_related_item(
        &mut self,
        parent_key: &str,
        target_key: &str,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |s, cx| {
            match add_related(s.db(), parent_key, &[target_key.to_owned()]) {
                Ok(_) => {
                    s.load_selected_detail_sync();
                    cx.notify();
                }
                Err(e) => {
                    s.toast(
                        tr(MsgId::ItemPaneErrLinkRelated),
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
        });
        self.adding_related = false;
        self.related_results.clear();
        self.related_search_input
            .update(cx, |inp, cx| inp.set_text("", cx));
        cx.notify();
    }

    pub(crate) fn remove_related_item(
        &mut self,
        parent_key: &str,
        rel_key: &str,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |s, cx| {
            match remove_related(s.db(), parent_key, &[rel_key.to_owned()]) {
                Ok(_) => {
                    s.load_selected_detail_sync();
                    cx.notify();
                }
                Err(e) => {
                    s.toast(
                        tr(MsgId::ItemPaneErrUnlinkRelated),
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                }
            }
        });
    }

    pub(crate) fn jump_to_annotation_backlink(
        &mut self,
        item_key: &str,
        attachment_key: Option<&str>,
        page_index: usize,
        quote_snippet: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let target_item = item_key.to_owned();
        let explicit_att = attachment_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        self.state.update(cx, |st, cx| {
            st.pending_reader_jump = Some((target_item.clone(), page_index, quote_snippet));
            let resolved_att = explicit_att.or_else(|| {
                st.selected_detail.as_ref().and_then(|d| {
                    d.children
                        .iter()
                        .find(|c| {
                            c.item_type == "attachment"
                                && c.link_mode.as_deref() != Some("linked_url")
                        })
                        .map(|c| c.key.clone())
                })
            });
            if let Some(ak) = resolved_att {
                let tab_title = st
                    .selected_detail
                    .as_ref()
                    .and_then(|d| d.data.get("title").and_then(Value::as_str))
                    .filter(|t| !t.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| tr(MsgId::ItemPanePdfReader).to_string());
                st.open_attachment_tab(&ak, &tab_title, &target_item, cx);
            } else {
                st.run_menu_action(MenuAction::OpenItemPrimary(target_item.clone()), cx);
            }
        });
    }

    pub(crate) fn submit_bulk_tag(&mut self, cx: &mut Context<Self>) {
        let tag = self.bulk_tag_input.read(cx).text().trim().to_owned();
        if tag.is_empty() {
            return;
        }
        let keys = self.state.read(cx).selected_keys.clone();
        if keys.is_empty() {
            return;
        }
        self.state.update(cx, |s, cx| {
            s.add_tag_to_items(&keys, &tag, cx);
        });
        self.bulk_tag_input
            .update(cx, |inp, cx| inp.set_text("", cx));
    }

    /// A section was dropped on another section of the item pane (or the end zone when `before`
    /// is `None`): put it there, and take it back from its own panel if it was in one.
    pub(crate) fn drop_section_before(
        &mut self,
        dragged: ItemSection,
        before: Option<ItemSection>,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |s, cx| {
            s.dragging_section = None;
            s.move_item_section_before(dragged, before, cx);
            if s.detached_sections.contains(&dragged) {
                s.request_section_move(dragged, SectionDestination::ItemPane, cx);
            }
            cx.notify();
        });
    }

    /// Return the cached `(host, favicon_path)` for `(url, doi)`, calling
    /// `AppState::item_header_favicon` (which stats disk via `path.is_file()`) at most once per
    /// `(url, doi, card_fetch_site_icons)` until an item switch or the background icon waiter
    /// observes a newly downloaded icon.
    pub(crate) fn cached_header_favicon(
        &self,
        url: Option<&str>,
        doi: Option<&str>,
        cx: &gpui::App,
    ) -> (Option<String>, Option<std::path::PathBuf>) {
        let u = url.unwrap_or("");
        let d = doi.unwrap_or("");
        let st = self.state.read(cx);
        let fetch_enabled = st.card_fetch_site_icons;
        let cached = self
            .header_favicon_cache
            .borrow()
            .as_ref()
            .filter(|e| e.url == u && e.doi == d && e.fetch_enabled == fetch_enabled)
            .map(|e| (e.host.clone(), e.path.clone()));
        if let Some(hit) = cached {
            return hit;
        }
        let (host, path) = st.item_header_favicon(url, doi);
        *self.header_favicon_cache.borrow_mut() = Some(CachedHeaderFavicon {
            url: u.to_owned(),
            doi: d.to_owned(),
            fetch_enabled,
            host: host.clone(),
            path: path.clone(),
        });
        (host, path)
    }

    /// When an item without a PDF/image triggers a background site favicon pre-warm, look for the
    /// icon a few times and draw the pane again once it is there. Choosing another item stops this.
    fn schedule_header_favicon_refresh(
        &mut self,
        detail: &zn_ui_state::ItemDetail,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (detail, cx);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(att) = previews::header_preview_attachment(detail)
                && matches!(
                    att.kind,
                    zn_ui_state::AttachmentKind::Pdf | zn_ui_state::AttachmentKind::Image
                )
            {
                return;
            }
            let url = {
                let u = data_str(detail, "url").trim();
                (!u.is_empty()).then_some(u)
            };
            let doi = {
                let d = data_str(detail, "DOI").trim();
                (!d.is_empty()).then_some(d)
            };
            let (host_opt, cached) = self.cached_header_favicon(url, doi, cx);
            let fetch_enabled = self.state.read(cx).card_fetch_site_icons;
            let Some(host) = host_opt.filter(|_| cached.is_none() && fetch_enabled)
            else {
                self.header_site_icon_wait = None;
                return;
            };
            if self.header_site_icon_wait.as_ref().is_some_and(|(waiting, _)| *waiting == host) {
                return;
            }
            let (url, doi) = (url.map(str::to_owned), doi.map(str::to_owned));
            let task = cx.spawn(async move |this: gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                let (url, doi) = (url.as_deref(), doi.as_deref());
                for pause in SITE_ICON_CHECKS {
                    cx.background_executor().timer(std::time::Duration::from_millis(pause)).await;
                    let done = this.update(cx, |view, cx| {
                        let (over, host_opt, icon, fetch_enabled) = {
                            let state = view.state.read(cx);
                            // Ask this first: the fetch saves the icon before it ends.
                            let over = state.item_header_favicon_is_final(url, doi);
                            let (host_opt, icon) = state.item_header_favicon(url, doi);
                            (over, host_opt, icon, state.card_fetch_site_icons)
                        };
                        if let Some(ref p) = icon {
                            *view.header_favicon_cache.borrow_mut() = Some(CachedHeaderFavicon {
                                url: url.unwrap_or("").to_owned(),
                                doi: doi.unwrap_or("").to_owned(),
                                fetch_enabled,
                                host: host_opt,
                                path: Some(p.clone()),
                            });
                            cx.notify();
                        }
                        over || icon.is_some()
                    });
                    if !matches!(done, Ok(false)) {
                        return;
                    }
                }
            });
            self.header_site_icon_wait = Some((host, task));
        }
    }

    /// Effective maximum height of the top header given the current pane height.
    pub(crate) fn max_header_height(&self) -> f32 {
        let pane_h = self.pane_size.get().1;
        if pane_h < 520.0 {
            (pane_h - 140.0).max(previews::HEADER_DEFAULT_COMPACT_H)
        } else {
            // Room for the section tabs and the start of a section below them.
            (pane_h - 96.0).max(previews::HEADER_STAGE_THRESHOLD_H)
        }
    }

    /// Whether the currently selected item has a PDF or Image attachment (tall preview stage).
    pub(crate) fn selected_has_tall_preview(&self, cx: &gpui::App) -> bool {
        self.state
            .read(cx)
            .selected_detail
            .as_ref()
            .and_then(previews::header_preview_attachment)
            .is_some_and(|att| {
                matches!(
                    att.kind,
                    zn_ui_state::AttachmentKind::Pdf | zn_ui_state::AttachmentKind::Image
                )
            })
    }

    /// Default `(header_height, header_preview_expanded)` from `Settings > Layout`.
    pub(crate) fn default_header_state(&self, cx: &gpui::App) -> (f32, bool) {
        match self.state.read(cx).itempane_header_mode {
            ItemPaneHeaderMode::Expanded => {
                let max_h = self.max_header_height();
                let min_stage = previews::HEADER_STAGE_THRESHOLD_H.min(max_h);
                let h = previews::HEADER_DEFAULT_EXPANDED_H.clamp(min_stage, max_h);
                (h, h >= previews::HEADER_STAGE_THRESHOLD_H)
            }
            ItemPaneHeaderMode::Compact => (previews::HEADER_DEFAULT_COMPACT_H, false),
        }
    }

    /// The size of the top part for a newly selected item: the one the reader chose last, or the default.
    fn apply_header_size_to_next_item(&mut self, cx: &gpui::App) {
        if let Some(kept) = self.kept_header {
            self.apply_kept_height(kept);
            self.header_height_custom = kept.fixed;
        } else {
            let (def_h, def_exp) = self.default_header_state(cx);
            self.header_height = def_h;
            self.header_preview_expanded = def_exp;
            self.header_expanded_height = previews::HEADER_DEFAULT_EXPANDED_H;
            self.header_height_custom = false;
        }
        self.rendered_header_h.set(self.header_height);
    }

    /// The kept height, as far as the window allows.
    fn apply_kept_height(&mut self, kept: KeptHeader) {
        self.header_height = kept.height;
        self.header_preview_expanded = kept.expanded;
        if kept.expanded {
            let max_h = self.max_header_height();
            let min_stage = previews::HEADER_STAGE_THRESHOLD_H.min(max_h);
            self.header_height = kept.height.clamp(min_stage, max_h);
            self.header_preview_expanded = self.header_height >= previews::HEADER_STAGE_THRESHOLD_H;
        }
    }

    /// Whether the reader set the height with the splitter or on the preview.
    fn has_chosen_height(&self) -> bool {
        self.kept_header.is_some_and(|k| k.chosen)
    }

    /// The next items keep the present size.
    fn keep_header_size(&mut self, fixed: bool, chosen: bool) {
        let expanded = self.header_preview_expanded;
        self.kept_header = Some(KeptHeader {
            height: if expanded { self.header_expanded_height } else { self.header_height },
            expanded,
            fixed,
            chosen,
        });
    }

    /// A click in the top part makes it large, also for the next items, unless the reader chose a height.
    pub(crate) fn click_top_pane(&mut self, cx: &mut Context<Self>) {
        if !self.has_chosen_height() {
            self.expand_top_pane(cx);
            self.keep_header_size(false, false);
        }
    }

    /// A click below the top part makes it small, also for the next items, unless the reader chose a height.
    pub(crate) fn click_compact_top_pane(&mut self, cx: &mut Context<Self>) {
        if !self.has_chosen_height() {
            self.compact_top_pane(cx);
            let fixed = self.kept_header.is_some_and(|k| k.fixed && !k.expanded);
            self.keep_header_size(fixed, false);
        }
    }

    /// The expand button on the preview: show the whole first page of a PDF.
    pub(crate) fn expand_preview(&mut self, cx: &mut Context<Self>) {
        if self.selected_has_tall_preview(cx)
            && self.max_header_height() < previews::HEADER_STAGE_THRESHOLD_H
        {
            // Too low for the whole page: use the room there is, but do not keep that as the chosen height.
            self.header_fit_page = 0;
            self.expand_top_pane(cx);
            return;
        }
        self.header_expanded_height = previews::HEADER_DEFAULT_EXPANDED_H;
        self.expand_top_pane(cx);
        self.keep_header_size(false, true);
        let has_page = {
            let s = self.state.read(cx);
            s.selected_detail.as_ref().is_some_and(|d| self.header_preview_pdf_layout(d, cx).is_some())
        };
        self.header_fit_page = if self.header_preview_expanded && has_page { 4 } else { 0 };
        self.header_fit_row = 0;
        self.save_chosen_header_height(cx);
    }

    /// The height at which a row of pages of the PDF fits, without the limits of the window. `None` while the title is edited
    /// or all authors are shown: the top part then has the height of its content, and says nothing about the page.
    fn header_height_for_row(&self, row: usize, cx: &gpui::App) -> Option<f32> {
        let s = self.state.read(cx);
        if !self.header_preview_expanded
            || self.header_authors_expanded
            || s.editing_field.as_deref() == Some("header:title")
        {
            return None;
        }
        let (_, layout) = self.header_preview_pdf_layout(s.selected_detail.as_ref()?, cx)?;
        let page_h = layout.heights.get(row).copied()?;
        let around_page = self.rendered_header_h.get() - self.header_preview_viewport_h();
        let needed = around_page + page_h + 2. * pdf_pages::PAGE_GAP;
        Some(needed.round().max(previews::HEADER_STAGE_THRESHOLD_H))
    }

    /// Whether `fit_height_to_page` would move the line below the preview by more than 6 px.
    pub(crate) fn row_does_not_fit(&self, row: usize, cx: &gpui::App) -> bool {
        self.header_preview_expanded
            && self
                .header_height_for_row(row, cx)
                .is_some_and(|h| (h.min(self.max_header_height()) - self.header_height).abs() > 6.)
    }

    /// The fit button on the preview: as much height as the page in view needs, and not more.
    pub(crate) fn fit_height_to_page(&mut self, cx: &mut Context<Self>) {
        self.step_header_preview_page(0, cx);
        self.header_fit_page = 4;
        self.header_fit_row = self.header_preview_row;
        self.header_expanded_height = self.header_height;
        self.keep_header_size(false, true);
        self.save_chosen_header_height(cx);
    }

    /// The collapse button on the preview.
    pub(crate) fn collapse_preview(&mut self, cx: &mut Context<Self>) {
        self.header_fit_page = 0;
        self.kept_header = None;
        self.compact_top_pane(cx);
        self.keep_header_size(true, true);
        self.save_chosen_header_height(cx);
    }

    /// Keep the height the reader chose for the next start of Zinc too.
    pub(crate) fn save_chosen_header_height(&mut self, cx: &mut Context<Self>) {
        if let Some(height) = self.kept_header.filter(|k| k.chosen).map(|k| k.height) {
            self.state.update(cx, |s, _| {
                if s.itempane_header_height != Some(height) {
                    s.itempane_header_height = Some(height);
                    s.save_prefs_now();
                }
            });
        }
        cx.notify();
    }

    /// Before each draw: the chosen height follows the window. After `expand_preview` and `fit_height_to_page` it
    /// becomes the height at which the page fits.
    fn update_chosen_height(&mut self, cx: &mut Context<Self>) {
        if self.header_splitter_drag.get().is_some() {
            return;
        }
        let needed = if self.header_fit_page > 0 {
            self.header_height_for_row(self.header_fit_row, cx)
        } else {
            None
        };
        // `None` also while the PDF is loading; the pane is drawn again when it is there.
        if let Some(needed) = needed {
            self.header_fit_page -= 1;
            self.header_expanded_height = needed;
            self.header_preview_expanded = true;
            self.keep_header_size(false, true);
            if self.header_fit_page == 0 {
                self.save_chosen_header_height(cx);
            }
            let weak = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |_, cx| cx.notify());
            });
        }
        if let Some(kept) = self.kept_header.filter(|k| k.chosen) {
            self.apply_kept_height(kept);
        }
    }

    /// Expand the top header pane (triggered by clicking/editing the top pane or clicking expand).
    pub(crate) fn expand_top_pane(&mut self, cx: &mut Context<Self>) {
        if self.selected_has_tall_preview(cx) {
            let max_h = self.max_header_height();
            let min_stage = previews::HEADER_STAGE_THRESHOLD_H.min(max_h);
            let target = self.header_expanded_height.clamp(min_stage, max_h);
            let expanded = target >= previews::HEADER_STAGE_THRESHOLD_H;
            let (def_h, _) = self.default_header_state(cx);
            let custom = self.state.read(cx).itempane_header_mode != ItemPaneHeaderMode::Expanded
                || (target - def_h).abs() > 0.5;
            let changed = (self.header_height - target).abs() > 0.5
                || self.header_preview_expanded != expanded
                || self.header_height_custom != custom;
            self.header_height = target;
            self.header_preview_expanded = expanded;
            self.header_height_custom = custom;
            if changed {
                self.header_scroll.set_offset(gpui::point(px(0.), px(0.)));
                cx.notify();
            }
        } else {
            let changed = !self.header_preview_expanded || self.header_height_custom;
            self.header_preview_expanded = true;
            self.header_height_custom = false;
            if changed {
                self.header_scroll.set_offset(gpui::point(px(0.), px(0.)));
                cx.notify();
            }
        }
    }

    /// Return the top header pane to compact height (`240px`), triggered by clicking/editing below
    /// or clicking collapse on the preview.
    pub(crate) fn compact_top_pane(&mut self, cx: &mut Context<Self>) {
        if self.has_chosen_height() {
            return;
        }
        let is_compact = (self.header_height - previews::HEADER_DEFAULT_COMPACT_H).abs() <= 0.5
            && !self.header_preview_expanded;
        if is_compact && self.kept_header.is_some_and(|k| k.fixed) {
            return;
        }
        let custom = self.selected_has_tall_preview(cx)
            && self.state.read(cx).itempane_header_mode != ItemPaneHeaderMode::Compact;
        let changed = (self.header_height - previews::HEADER_DEFAULT_COMPACT_H).abs() > 0.5
            || self.header_preview_expanded
            || self.header_height_custom != custom;
        self.header_height = previews::HEADER_DEFAULT_COMPACT_H;
        self.header_preview_expanded = false;
        self.header_height_custom = custom;
        if changed {
            self.header_scroll.set_offset(gpui::point(px(0.), px(0.)));
            cx.notify();
        }
    }

    /// Double-click reset on the vertical header splitter: restores the configured default mode.
    pub(crate) fn reset_header_height(&mut self, cx: &mut Context<Self>) {
        let (def_h, def_exp) = self.default_header_state(cx);
        let changed = (self.header_height - def_h).abs() > 0.5
            || (self.header_expanded_height - previews::HEADER_DEFAULT_EXPANDED_H).abs() > 0.5
            || self.header_preview_expanded != def_exp
            || self.header_height_custom;
        self.header_height = def_h;
        self.header_expanded_height = previews::HEADER_DEFAULT_EXPANDED_H;
        self.header_preview_expanded = def_exp;
        self.header_height_custom = false;
        self.kept_header = None;
        self.header_fit_page = 0;
        self.state.update(cx, |s, _| {
            if s.itempane_header_height.take().is_some() {
                s.save_prefs_now();
            }
        });
        self.header_scroll.set_offset(gpui::point(px(0.), px(0.)));
        if changed {
            cx.notify();
        }
    }

    /// Update the header height while dragging the vertical header splitter.
    pub(crate) fn set_header_height_from_drag(&mut self, raw_h: f32, cx: &mut Context<Self>) {
        let max_h = self.max_header_height().max(previews::HEADER_MIN_H);
        let clamped = raw_h.round().clamp(previews::HEADER_MIN_H, max_h);
        let expanded = clamped >= previews::HEADER_STAGE_THRESHOLD_H;
        if expanded {
            self.header_expanded_height = clamped;
        }
        let changed = (self.header_height - clamped).abs() > 0.5
            || self.header_preview_expanded != expanded
            || !self.header_height_custom;
        self.header_height = clamped;
        self.header_preview_expanded = expanded;
        self.header_height_custom = true;
        self.header_fit_page = 0;
        self.keep_header_size(!expanded, true);
        if changed {
            cx.notify();
        }
    }

    /// Current painted viewport height of the top header preview stage.
    pub(crate) fn header_preview_viewport_h(&self) -> f32 {
        self.attachment_previews.header_stage_h()
    }

    /// Layout geometry for the top header PDF preview when the selected item has a loaded PDF.
    pub(crate) fn header_preview_pdf_layout(
        &self,
        detail: &zn_ui_state::ItemDetail,
        cx: &gpui::App,
    ) -> Option<(String, pdf_pages::PdfPages)> {
        let att = previews::header_preview_attachment(detail)?;
        if att.kind != zn_ui_state::AttachmentKind::Pdf {
            return None;
        }
        let previews::PreviewState::Pdf { doc, .. } = self.attachment_previews.state(&att.key)?
        else {
            return None;
        };
        if doc.sizes.is_empty() {
            return None;
        }
        let lay = pdf_pages::PdfPages::new(
            &doc.sizes,
            self.header_preview_columns(cx),
            self.attachment_previews.header_stage_w(),
            self.header_preview_viewport_h(),
        );
        Some((att.key, lay))
    }

    /// Keep `header_preview_row` synced with the scrollable header preview offset unless a recent
    /// prev/next arrow click is holding the chosen page against bottom-clamping. That page stays in view when the
    /// preview changes its size, and so does the first page in view when a row gets another number of pages.
    pub(crate) fn sync_header_preview_row(&mut self, detail: &zn_ui_state::ItemDetail, cx: &gpui::App) {
        let Some((_, lay)) = self.header_preview_pdf_layout(detail, cx) else {
            return;
        };
        let total = lay.row_count();
        if total == 0 {
            self.header_preview_row = 0;
            return;
        }
        if self.header_preview_row_columns != lay.columns {
            self.header_preview_row = self.header_preview_row * self.header_preview_row_columns / lay.columns;
            self.header_preview_row_columns = lay.columns;
            self.header_preview_jump_pending.set(true);
        }
        if self.header_preview_jump_pending.get() {
            self.header_preview_row = self.header_preview_row.min(total - 1);
            let top = lay.row_top(self.header_preview_row);
            self.header_preview_scroll.set_offset(gpui::point(px(0.), px(-top)));
            return;
        }
        let scroll_y = previews::scroll_top(&self.header_preview_scroll);
        self.header_preview_row = lay.current_row(scroll_y);
    }

    /// Step the top header PDF preview by `delta` pages (`-1` for previous, `+1` for next),
    /// scrolling directly to the top of the target page. Partway down a page, `-1` goes to the top of that page.
    pub(crate) fn step_header_preview_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(detail) = self.state.read(cx).selected_detail.clone() else {
            return;
        };
        let Some((_, lay)) = self.header_preview_pdf_layout(&detail, cx) else {
            return;
        };
        let total = lay.row_count();
        if total == 0 {
            return;
        }
        let cur = if self.header_preview_jump_pending.get() {
            self.header_preview_row.min(total - 1)
        } else {
            let scroll_y = previews::scroll_top(&self.header_preview_scroll);
            lay.current_row(scroll_y)
        };
        let next = if delta == -1 && previews::scroll_top(&self.header_preview_scroll) > lay.row_top(cur) + 0.5 {
            cur
        } else if delta < 0 {
            cur.saturating_sub(delta.unsigned_abs())
        } else {
            cur.saturating_add(delta as usize).min(total - 1)
        };
        let next = if delta < 0 {
            lay.row_above(next, previews::scroll_top(&self.header_preview_scroll))
        } else {
            next
        };
        let target_y = lay.row_top(next);
        self.header_preview_inertia.cancel();
        self.header_preview_scroll
            .set_offset(gpui::point(px(0.), px(-target_y)));
        self.header_preview_row = next;
        self.header_preview_jump_pending.set(true);
        cx.notify();
    }

    /// Draw one movable section of the selected item.
    fn render_one_section(
        &mut self,
        section: ItemSection,
        detail: &zn_ui_state::ItemDetail,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        match section {
            ItemSection::Info => render_info_section(self, detail, theme, cx).into_any_element(),
            ItemSection::Abstract => {
                self.rendered_abstract = Some(data_str(detail, "abstractNote").to_owned());
                render_abstract_section(self, detail, theme, cx).into_any_element()
            }
            ItemSection::Notes => render_notes_section(self, detail, theme, cx).into_any_element(),
            ItemSection::Attachments | ItemSection::AgentFiles => {
                if !self.state.read(cx).collapsed_itempane_sections.contains(section.id()) {
                    self.ensure_attachment_previews(detail, section, cx);
                }
                if section == ItemSection::AgentFiles {
                    render_agent_files_section(self, detail, theme, cx).into_any_element()
                } else {
                    render_attachments_section(self, detail, theme, cx).into_any_element()
                }
            }
            ItemSection::Collections => {
                render_collections_section(self, detail, theme, cx).into_any_element()
            }
            ItemSection::Tags => render_tags_section(self, detail, theme, cx).into_any_element(),
            ItemSection::Related => render_related_section(self, detail, theme, cx).into_any_element(),
        }
    }

    fn render_inner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.behind_selection = false;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.preview_wait = None;
            self.drawn_since_wait = true;
        }
        self.update_chosen_height(cx);
        #[cfg(not(target_arch = "wasm32"))]
        self.note_preview_size(window, cx);
        self.ensure_native_editor(window, cx);
        self.attachment_previews.drain_pending_gpu_drops(window);
        self.attachment_previews.clear_visible_pages();
        self.open_pending_title_edit(window, cx);
        self.open_pending_attach_form(window, cx);
        self.open_pending_section_jump(cx);
        self.release_removed_attachment(cx);
        let theme = cx.global::<ThemeTokens>().clone();
        let elastic = self.elastic.clone();
        let stretch = elastic.frame(self.state.read(cx).elastic_scrolling, window, cx);
        let header_inertia_dy = self
            .header_preview_inertia
            .frame_handle(&self.header_preview_scroll, None, window, cx);
        if header_inertia_dy.abs() > 0.01 {
            self.header_preview_jump_pending.set(false);
        }
        let (multi_count, detail_opt) = {
            let s = self.state.read(cx);
            (s.selected_keys.len(), s.selected_detail.clone())
        };

        self.rendered_sections.clear();
        self.rendered_abstract = None;
        *self.rendered_header_authors.borrow_mut() = None;
        *self.rendered_header_more_label.borrow_mut() = None;
        self.rendered_tab_labels.borrow_mut().clear();
        *self.header_preview_scrollbar_bounds.borrow_mut() = None;
        *self.header_scrollbar_bounds.borrow_mut() = None;
        *self.body_scrollbar_bounds.borrow_mut() = None;

        // The paper that takes dropped files. Notes and attachments cannot have attachments.
        #[cfg(not(target_arch = "wasm32"))]
        let drop_paper = detail_opt
            .as_ref()
            .filter(|detail| multi_count <= 1 && !matches!(data_str(detail, "itemType"), "note" | "attachment"))
            .map(|detail| (data_str(detail, "key").to_owned(), data_str(detail, "title").to_owned()))
            .filter(|(key, _)| !key.is_empty());
        if !cx.has_active_drag() {
            self.file_drag_count.set(0);
        }

        let content = if let Some(only) = self.only_section {
            // A panel for one section moved out of the item pane.
            match detail_opt {
                Some(detail) if multi_count <= 1 && data_str(&detail, "itemType") != "note" => {
                    self.first_section = Some(only);
                    self.rendered_sections.push(only);
                    let section = self.render_one_section(only, &detail, &theme, cx);
                    let held_top = self.held_attachment_top.get();
                    if let Some(top) = held_top {
                        scroll_to_card(&self.panel_scroll, top);
                    }
                    let drawn_top = Rc::clone(&self.held_attachment_top);
                    let weak_view = cx.entity().downgrade();
                    let release = {
                        let (key, top) = (Rc::clone(&self.held_attachment), Rc::clone(&self.held_attachment_top));
                        move || {
                            key.borrow_mut().take();
                            top.set(None);
                        }
                    };
                    let release_by_bar = release.clone();
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .size_full()
                        .min_h_0()
                        .overflow_hidden()
                        .child(
                            div()
                                .on_children_prepainted(move |_, _, cx| {
                                    if card_moved(held_top, drawn_top.get()) {
                                        let weak_view = weak_view.clone();
                                        cx.defer(move |cx| {
                                            let _ = weak_view.update(cx, |_, cx| cx.notify());
                                        });
                                    }
                                })
                                .on_scroll(move |_, _, _| release())
                                .id("ip-panel-body")
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_y_scroll()
                                .track_scroll(&self.panel_scroll)
                                .child(section),
                        )
                        .child(pane_vertical_scrollbar(
                            "ip-panel-scrollbar-grab",
                            &self.panel_scroll,
                            None,
                            theme.muted_foreground,
                            move |_, _| release_by_bar(),
                            || {},
                        ))
                }
                _ => render_section_panel_hint(only, multi_count > 1, &theme),
            }
        } else if multi_count > 1 {
            render_multi_select(self, &theme, cx)
        } else if let Some(detail) = detail_opt {
            if data_str(&detail, "itemType") == "note" {
                render_note_pane(self, &detail, &theme, cx)
            } else {
                let (order, editing_layout) = {
                    let s = self.state.read(cx);
                    (s.item_pane_sections(), s.layout_editing)
                };
                self.first_section = order.first().copied();
                self.rendered_sections = order.clone();

                if self.section_anchor_order.as_ref().is_some_and(|before| *before != order) {
                    self.section_anchor.borrow_mut().take();
                    self.scroll_spy_last_y.set(None);
                }
                self.section_anchor_order = Some(order.clone());
                // Again in every frame, because what is above the section can change its height.
                let anchor_idx = self
                    .section_anchor
                    .borrow()
                    .as_ref()
                    .and_then(|id| order.iter().position(|s| s.id() == id));
                let held_top = self.held_attachment_top.get().filter(|_| anchor_idx.is_some());
                if let Some(top) = held_top {
                    scroll_to_card(&self.body_scroll, top);
                } else if let Some(idx) = anchor_idx {
                    self.body_scroll.scroll_to_top_of_item(idx);
                }

                // Scroll-spy: keep the active section tab synced to whichever section is at
                // (or just below) the top of the scroll body, without overriding a tab click.
                if anchor_idx.is_none() {
                    let cur_y = clamped_scroll_y(&self.body_scroll);
                    let moved = self
                        .scroll_spy_last_y
                        .get()
                        .is_none_or(|prev| (prev - cur_y).abs() > 0.5);
                    if moved {
                        if let Some(spied) = section_at_scroll_top(&self.body_scroll, &order) {
                            self.scroll_spy_last_y.set(Some(cur_y));
                            let needs_update =
                                self.state.read(cx).active_itempane_section != spied.id();
                            if needs_update {
                                let next_id = spied.id().to_owned();
                                self.state.update(cx, |s, _| {
                                    s.active_itempane_section = next_id;
                                });
                            }
                        }
                    }
                }

                let spy_handle = self.body_scroll.clone();
                let spy_last_y = Rc::clone(&self.scroll_spy_last_y);
                let tail_space = Rc::clone(&self.body_tail_space);
                let tail_frozen = Rc::clone(&self.body_tail_frozen);
                let drawn_top = Rc::clone(&self.held_attachment_top);
                let weak_view = cx.entity().downgrade();

                // Before the Files section, which would read the file again and drop the prepared pages.
                #[cfg(not(target_arch = "wasm32"))]
                self.attachment_previews.show_prepared(&detail);
                let sections: Vec<gpui::AnyElement> = order
                    .iter()
                    .map(|&s| self.render_one_section(s, &detail, &theme, cx))
                    .collect();
                self.sync_header_preview_row(&detail, cx);
                self.ensure_header_preview(&detail, cx);
                #[cfg(not(target_arch = "wasm32"))]
                self.prepare_papers_around(cx);
                self.schedule_header_favicon_refresh(&detail, cx);
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .min_h_0()
                    .overflow_hidden()
                    .child(render_header(self, &detail, &theme, cx))
                    .child(render_header_splitter(self, &theme, cx))
                    .child(render_section_tabs(self, &detail, &order, &theme, cx))
                    .child(elastic_viewport(
                        &elastic,
                        stretch,
                        {
                            let handle = self.body_scroll.clone();
                            let on_strip = Rc::clone(&self.attachment_previews.pointer_on_strip);
                            // Over a PDF preview the pane does not stretch, which would keep the PDF from scrolling.
                            move || {
                                if on_strip.borrow().is_some() {
                                    ScrollEdges::default()
                                } else {
                                    ScrollEdges::of_handle(&handle)
                                }
                            }
                        },
                        div()
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _ev, _window, cx| {
                                    this.click_compact_top_pane(cx);
                                }),
                            )
                            .on_children_prepainted(move |_bounds, _window, cx| {
                                // A held section keeps its tab active until the reader scrolls the
                                // body themselves.
                                if anchor_idx.is_some() {
                                    spy_last_y.set(Some(clamped_scroll_y(&spy_handle)));
                                }
                                if anchor_idx.is_none() && tail_frozen.get() {
                                    return;
                                }
                                let card_top = drawn_top.get().filter(|_| anchor_idx.is_some());
                                let needed = needed_tail_space(&spy_handle, anchor_idx, card_top, tail_space.get());
                                if (needed - tail_space.get()).abs() > 0.5 || card_moved(held_top, card_top) {
                                    tail_space.set(needed);
                                    let weak_view = weak_view.clone();
                                    cx.defer(move |cx| {
                                        let _ = weak_view.update(cx, |_, cx| cx.notify());
                                    });
                                }
                            })
                            .on_scroll({
                                let anchor = Rc::clone(&self.section_anchor);
                                let handle = self.body_scroll.clone();
                                let held_y = Rc::clone(&self.scroll_spy_last_y);
                                let tail_frozen = Rc::clone(&self.body_tail_frozen);
                                move |ev, _window, _cx| {
                                    tail_frozen.set(false);
                                    let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
                                    if scroll_moves_body(&handle, dy, held_y.get()) {
                                        anchor.borrow_mut().take();
                                    }
                                }
                            })
                            .id("ip-scroll-body")
                            .debug_selector(|| "ip-scroll-body".into())
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.body_scroll)
                            .children(sections)
                            .when(editing_layout, |d| {
                                d.child(sections::render_section_end_drop_zone(&theme, cx))
                            })
                            .child(render_plugin_sections(self, &detail, &theme, cx))
                            .child(div().h(px(48.)).w_full().flex_none())
                            // `needed_tail_space` expects this to be the last child.
                            .child(div().h(px(self.body_tail_space.get())).w_full().flex_none()),
                    )
                    .child(pane_vertical_scrollbar(
                        "ip-body-scrollbar-grab",
                        &self.body_scroll,
                        Some(Rc::clone(&self.body_scrollbar_bounds)),
                        theme.muted_foreground,
                        {
                            let anchor = Rc::clone(&self.section_anchor);
                            let tail_frozen = Rc::clone(&self.body_tail_frozen);
                            let elastic = self.elastic.clone();
                            move |_, _| {
                                anchor.borrow_mut().take();
                                tail_frozen.set(true);
                                elastic.reset();
                            }
                        },
                        {
                            let tail_frozen = Rc::clone(&self.body_tail_frozen);
                            move || tail_frozen.set(false)
                        },
                    )))
            }
        } else {
            render_empty_state(&theme)
        };

        let pane_size = Rc::clone(&self.pane_size);
        let weak_pane = cx.entity().downgrade();
        let (weak_view, tail_frozen) = (weak_pane.clone(), Rc::clone(&self.body_tail_frozen));
        let size_probe = canvas(
            move |bounds, _window, app| {
                let new_w = f32::from(bounds.size.width);
                let new_h = f32::from(bounds.size.height);
                let (old_w, old_h) = pane_size.get();
                if new_w >= 1.0
                    && new_h >= 1.0
                    && ((new_w - old_w).abs() >= 1.0 || (new_h - old_h).abs() >= 1.0)
                {
                    pane_size.set((new_w, new_h));
                    app.defer(move |app| {
                        let _ = weak_pane.update(app, |_, cx| cx.notify());
                    });
                }
            },
            // The scrollbar gets no event when the mouse button is released outside the pane.
            move |_, _, window, _| {
                window.on_mouse_event(move |ev: &gpui::MouseUpEvent, phase, _, cx| {
                    if phase == gpui::DispatchPhase::Capture && ev.button == MouseButton::Left && tail_frozen.take() {
                        let _ = weak_view.update(cx, |_, cx| cx.notify());
                    }
                });
            },
        )
        .absolute()
        .size_full();

        let pane = card_surface(&theme)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .font_family(theme.font_sans.clone())
            .text_color(theme.foreground)
            // A press on an earlier item's pane only draws the pane for the item selected now.
            .capture_any_mouse_down(cx.listener(|this, ev: &gpui::MouseDownEvent, _window, cx| {
                if this.behind_selection {
                    cx.stop_propagation();
                    cx.notify();
                } else if ev.button == MouseButton::Left {
                    this.pressed = true;
                }
            }))
            .capture_any_mouse_up(cx.listener(|this, _ev, _window, _cx| this.pressed = false))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _ev, _window, _cx| this.pressed = false),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    if this.type_picker_open {
                        this.type_picker_open = false;
                        cx.notify();
                    }
                }),
            )
            .child(size_probe)
            .child(content);

        #[cfg(not(target_arch = "wasm32"))]
        let pane = pane.when_some(drop_paper, |pane, (paper_key, title)| {
            let over = Rc::clone(&self.file_drag_count);
            let label = Some(over.get())
                .filter(|count| *count > 0)
                .map(|count| self.state.read(cx).attach_files_label(&title, count));
            let (drop_bg, drop_border) = (zn_ui_theme::with_alpha(theme.primary, 0.10), theme.primary);
            pane.on_drag_move::<gpui::ExternalPaths>(move |ev, _window, cx| {
                let inside = ev.bounds.contains(&ev.event.position);
                over.set(if inside { ev.drag(cx).paths().len() } else { 0 });
            })
            .on_drop::<gpui::ExternalPaths>(cx.listener(move |this, paths: &gpui::ExternalPaths, _window, cx| {
                let files = paths.paths().to_vec();
                this.state.update(cx, |s, cx| s.attach_dropped_files(paper_key.clone(), files, cx));
            }))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(theme.radius_panel_inner()))
                    .drag_over::<gpui::ExternalPaths>(move |style, _paths, _window, _cx| {
                        style.bg(drop_bg).border_2().border_color(drop_border)
                    }),
            )
            .children(label.map(|text| zn_ui_theme::file_drop_label(text, &theme)))
        });
        pane
    }

    /// How many files from the desktop are being dragged over the pane. The window around the pane sets it to
    /// 0 at each move, before the pane notes it again.
    pub fn file_drag_count(&self) -> Rc<Cell<usize>> {
        Rc::clone(&self.file_drag_count)
    }
}

impl Render for ItemPaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}

fn toggle_line_prefix(src: &str, prefix: &str, placeholder: &str) -> String {
    if src.trim().is_empty() {
        return format!("{prefix}{placeholder}");
    }
    let (head, tail) = match src.rfind('\n') {
        Some(pos) => (&src[..=pos], &src[pos + 1..]),
        None => ("", src),
    };
    if let Some(stripped) = tail.strip_prefix(prefix) {
        format!("{head}{stripped}")
    } else if tail.trim().is_empty() {
        format!("{head}{prefix}{placeholder}")
    } else {
        format!("{head}{prefix}{tail}")
    }
}

fn wrap_last_segment(src: &str, open: &str, close: &str, placeholder: &str) -> String {
    if src.trim().is_empty() {
        return format!("{open}{placeholder}{close}");
    }
    if src.ends_with(char::is_whitespace) {
        return format!("{src}{open}{placeholder}{close}");
    }
    let split_idx = src
        .rfind(|c: char| c.is_whitespace())
        .map(|i| i + 1)
        .unwrap_or(0);
    let (before, token) = src.split_at(split_idx);
    if token.starts_with(open)
        && token.ends_with(close)
        && token.len() > open.len() + close.len()
    {
        let inner = &token[open.len()..token.len() - close.len()];
        format!("{before}{inner}")
    } else {
        format!("{before}{open}{token}{close}")
    }
}

fn append_inline(src: &str, snippet: &str) -> String {
    if src.trim().is_empty() {
        snippet.to_owned()
    } else if src.ends_with(char::is_whitespace) {
        format!("{src}{snippet}")
    } else {
        format!("{src} {snippet}")
    }
}

fn append_block(src: &str, block: &str) -> String {
    if src.trim().is_empty() {
        block.to_owned()
    } else {
        format!("{}\n\n{block}", src.trim_end())
    }
}

/// Whether an edit that is closed without Enter is saved. `typed` and `initial` come from `edit_snapshot`. A creator
/// row's snapshot covers both name boxes and the mode, so a change to any of them counts, and an edit that was never
/// opened (empty starting snapshot) is never saved. An emptied field is saved too, but a title keeps its text.
pub(crate) fn should_autosave_snapshot(field: &str, typed: &str, initial: &str) -> bool {
    if field.starts_with("creator:") {
        return !initial.is_empty() && typed != initial;
    }
    let is_title = matches!(field, "header:title" | "title" | "caseName" | "nameOfAct" | "subject");
    typed != initial && !(is_title && typed.trim().is_empty())
}

/// The space above an attachment held at the top.
const HELD_CARD_GAP: f32 = 8.;

/// Scroll so that a card drawn at `top` (without scrolling) is at the top.
fn scroll_to_card(handle: &ScrollHandle, top: f32) {
    let y = (top - HELD_CARD_GAP - f32::from(handle.bounds().top())).max(0.);
    handle.set_offset(gpui::point(px(0.), px(-y)));
}

/// Whether the held attachment is not where the last draw expected it, so that the body has to scroll again.
fn card_moved(expected: Option<f32>, drawn: Option<f32>) -> bool {
    drawn.is_some_and(|y| expected.is_none_or(|before| (before - y).abs() > 0.5))
}

/// How much empty space the end of the body needs, so that the held section can reach the top. Without a held
/// section the space only shrinks, by what the reader has scrolled away from, so the body does not jump.
/// `card_top` is where the held attachment is, if there is one.
fn needed_tail_space(handle: &ScrollHandle, anchor_idx: Option<usize>, card_top: Option<f32>, current: f32) -> f32 {
    let viewport = handle.bounds();
    let Some(tail) = handle.children_count().checked_sub(1).and_then(|ix| handle.bounds_for_item(ix)) else {
        return current;
    };
    let top_of = |y: f32| (f32::from(viewport.size.height) - (f32::from(tail.top()) - y)).max(0.);
    if let Some(top) = card_top {
        return top_of(top - HELD_CARD_GAP);
    }
    // The first section is at the top without any scrolling.
    if anchor_idx == Some(0) {
        return 0.;
    }
    match anchor_idx.and_then(|ix| handle.bounds_for_item(ix)) {
        Some(section) => top_of(f32::from(section.top())),
        None => top_of(f32::from(viewport.top()) + clamped_scroll_y(handle)).min(current),
    }
}

/// Whether a scroll event moves the body away from `held_y`. The listener can run before or after the body has
/// moved. A finger resting on a touchpad sends events that move nothing.
fn scroll_moves_body(handle: &ScrollHandle, dy: f32, held_y: Option<f32>) -> bool {
    let y = clamped_scroll_y(handle);
    let max_y = f32::from(handle.max_offset().y);
    held_y.is_some_and(|held| (y - held).abs() > 0.5)
        || (dy > 0. && y > 0.5)
        || (dy < 0. && y < max_y - 0.5)
}

fn clamped_scroll_y(handle: &ScrollHandle) -> f32 {
    let max_y = f32::from(handle.max_offset().y).max(0.0);
    let raw_y = f32::from(-handle.offset().y);
    if max_y > 0.0 {
        raw_y.clamp(0.0, max_y)
    } else {
        0.0
    }
}

/// Which section in `order` sits at (or just below) the top edge of the scrolling body.
fn section_at_scroll_top(handle: &ScrollHandle, order: &[ItemSection]) -> Option<ItemSection> {
    if order.is_empty() || handle.children_count() < order.len() {
        return None;
    }
    let viewport = handle.bounds();
    if f32::from(viewport.size.height) <= 0.0 {
        return None;
    }
    let scroll_y = clamped_scroll_y(handle);
    // 12px tolerance catches a section sitting just below the top edge or after sub-pixel rounding.
    let probe = f32::from(viewport.top()) + scroll_y + 12.0;
    let mut active = order[0];
    for (i, &sec) in order.iter().enumerate() {
        if let Some(b) = handle.bounds_for_item(i) {
            if f32::from(b.top()) <= probe {
                active = sec;
            } else {
                break;
            }
        }
    }
    Some(active)
}

pub(crate) fn note_cache_stamp(date_modified: &str, items_revision: u64) -> String {
    let trimmed = date_modified.trim();
    if trimmed.is_empty() {
        format!("rev:{items_revision}")
    } else {
        format!("{trimmed}#{items_revision}")
    }
}

fn load_note_html_from_cache(
    cache: &RefCell<HashMap<String, (String, String)>>,
    note_key: &str,
    stamp: &str,
    load: impl FnOnce() -> String,
) -> String {
    if let Some((cached_stamp, html)) = cache.borrow().get(note_key) {
        if cached_stamp == stamp {
            return html.clone();
        }
    }
    let html = load();
    let mut map = cache.borrow_mut();
    if !map.contains_key(note_key) && map.len() >= NOTE_CACHE_CAP {
        map.clear();
    }
    map.insert(note_key.to_owned(), (stamp.to_owned(), html.clone()));
    html
}

fn load_note_preview_from_cache(
    cache: &RefCell<HashMap<String, (String, sections::CachedNotePreview)>>,
    note_key: &str,
    stamp: &str,
    compute: impl FnOnce() -> sections::CachedNotePreview,
) -> sections::CachedNotePreview {
    if let Some((cached_stamp, preview)) = cache.borrow().get(note_key) {
        if cached_stamp == stamp {
            return preview.clone();
        }
    }
    let preview = compute();
    let mut map = cache.borrow_mut();
    if !map.contains_key(note_key) && map.len() >= NOTE_CACHE_CAP {
        map.clear();
    }
    map.insert(note_key.to_owned(), (stamp.to_owned(), preview.clone()));
    preview
}

/// Compact equality snapshot of every `AppState` and `ThemeTokens` field rendered by
/// `ItemPaneView` (across `lib.rs`, `header.rs`, `sections.rs`, `views.rs`, `previews.rs`,
/// `plugin_view.rs`, and `native_note.rs`). Used in `on_state_changed` to skip repaints when
/// unrelated state changes (such as toggling or resizing the left sidebar, list scroll, or toasts).
#[derive(Clone, Debug, PartialEq, Eq)]
struct ItemPaneObserveSnapshot {
    right_open: bool,
    itempane_width_px: i32,
    elastic_scrolling: bool,
    layout_editing: bool,
    dragging_section: Option<ItemSection>,
    detached_sections: Vec<ItemSection>,
    item_section_order: Vec<ItemSection>,
    agent_files_section: bool,
    itempane_header_mode: ItemPaneHeaderMode,
    active_itempane_section: String,
    collapsed_sections_len: usize,
    collapsed_sections_hash: u64,
    primary_selected: Option<String>,
    selected_keys_len: usize,
    selected_keys_ptr: usize,
    selected_keys_hash: u64,
    selected_detail_present: bool,
    selected_detail_hash: u64,
    items_revision: u64,
    item_pane_revision: u64,
    is_trash: bool,
    read_keys_len: usize,
    selected_unread_mask: u16,
    multi_select_read_count: usize,
    editing_field: Option<String>,
    editing_note_key: Option<String>,
    pending_title_edit: Option<String>,
    pending_attach_form: Option<(String, AttachForm)>,
    pending_section_jump: Option<(String, String)>,
    native_note_editor: bool,
    library_id: i64,
    active_library_name: Option<String>,
    collections_len: usize,
    collections_ptr: usize,
    collections_hash: u64,
    tag_colors_len: usize,
    tag_colors_hash: u64,
    plugins_hash: u64,
    semantic_enabled: bool,
    semantic_indexing: bool,
    semantic_indexed_items: usize,
    has_institutional_access: bool,
    card_fetch_site_icons: bool,
    cite_style: String,
    is_demo: bool,
    db_path: String,
    theme_sig: u64,
}

impl ItemPaneObserveSnapshot {
    fn from_state(st: &AppState, theme: Option<&ThemeTokens>, is_detached_panel: bool) -> Self {
        let selected_keys_hash = {
            let mut h = DefaultHasher::new();
            let len = st.selected_keys.len();
            len.hash(&mut h);
            for k in &st.selected_keys {
                k.hash(&mut h);
            }
            h.finish()
        };

        let multi_keys = st.selected_keys.len() > 1 && st.selected_keys.len() <= 256;
        let scan_len = if multi_keys {
            st.selected_keys.len()
        } else {
            st.selected_keys.len().min(15)
        };
        let mut remaining: HashSet<&str> = HashSet::with_capacity(
            scan_len + usize::from(st.primary_selected.is_some()),
        );
        if let Some(pk) = st.primary_selected.as_deref() {
            remaining.insert(pk);
        }
        for key in st.selected_keys.iter().take(scan_len) {
            remaining.insert(key.as_str());
        }
        let mut unread_set: HashSet<&str> = HashSet::new();
        if !remaining.is_empty() {
            for item in &st.items {
                if let Some(k) = remaining.take(item.key.as_str()) {
                    if st.key_is_unread(k, &item.date_added) {
                        unread_set.insert(k);
                    }
                    if remaining.is_empty() {
                        break;
                    }
                }
            }
            for k in remaining {
                if st.key_is_unread(k, "") {
                    unread_set.insert(k);
                }
            }
        }
        let mut selected_unread_mask = 0u16;
        if let Some(pk) = st.primary_selected.as_deref()
            && unread_set.contains(pk)
        {
            selected_unread_mask |= 1;
        }
        for (idx, key) in st.selected_keys.iter().take(15).enumerate() {
            if unread_set.contains(key.as_str()) {
                selected_unread_mask |= 1u16 << (idx + 1);
            }
        }
        let multi_select_read_count = if multi_keys {
            st.selected_keys
                .iter()
                .filter(|k| !unread_set.contains(k.as_str()))
                .count()
        } else {
            0
        };

        let collections_hash = {
            let mut h = DefaultHasher::new();
            st.collections.len().hash(&mut h);
            for c in &st.collections {
                c.key.hash(&mut h);
                c.name.hash(&mut h);
                c.parent_key.hash(&mut h);
                c.item_count.hash(&mut h);
                c.library_id.hash(&mut h);
            }
            h.finish()
        };

        let tag_colors_hash = {
            let mut acc = 0u64;
            for (k, tc) in &st.tag_colors {
                let mut h = DefaultHasher::new();
                k.hash(&mut h);
                tc.name.hash(&mut h);
                tc.color.hash(&mut h);
                tc.position.hash(&mut h);
                acc ^= h.finish();
            }
            acc
        };

        let plugins_hash = {
            let mut h = DefaultHasher::new();
            st.plugins.sections.len().hash(&mut h);
            for sec in &st.plugins.sections {
                sec.plugin_id.hash(&mut h);
                sec.id.hash(&mut h);
                sec.title.hash(&mut h);
                sec.body.hash(&mut h);
            }
            st.plugins.plugins.len().hash(&mut h);
            for p in &st.plugins.plugins {
                p.id.hash(&mut h);
                p.enabled.hash(&mut h);
            }
            h.finish()
        };

        let active_library_name = st
            .libraries
            .iter()
            .find(|l| l.id == st.library_id)
            .map(|l| l.name.clone());

        Self {
            right_open: st.right_open,
            itempane_width_px: if is_detached_panel {
                0
            } else {
                st.itempane_width.round() as i32
            },
            elastic_scrolling: st.elastic_scrolling,
            layout_editing: st.layout_editing,
            dragging_section: st.dragging_section,
            detached_sections: st.detached_sections.clone(),
            item_section_order: st.item_section_order.clone(),
            agent_files_section: st.agent_files_section,
            itempane_header_mode: st.itempane_header_mode,
            active_itempane_section: st.active_itempane_section.clone(),
            collapsed_sections_len: st.collapsed_itempane_sections.len(),
            collapsed_sections_hash: hash_str_set_xor(&st.collapsed_itempane_sections),
            primary_selected: st.primary_selected.clone(),
            selected_keys_len: st.selected_keys.len(),
            selected_keys_ptr: st.selected_keys.as_ptr() as usize,
            selected_keys_hash,
            selected_detail_present: st.selected_detail.is_some(),
            selected_detail_hash: st
                .selected_detail
                .as_ref()
                .map_or(0, hash_item_detail),
            items_revision: st.items_revision,
            item_pane_revision: st.item_pane_revision,
            is_trash: st.view == LibraryView::Trash,
            read_keys_len: st.read_keys.len(),
            selected_unread_mask,
            multi_select_read_count,
            editing_field: st.editing_field.clone(),
            editing_note_key: st.editing_note_key.clone(),
            pending_title_edit: st.pending_title_edit.clone(),
            pending_attach_form: st.pending_attach_form.clone(),
            pending_section_jump: st.pending_section_jump.clone(),
            native_note_editor: st.native_note_editor,
            library_id: st.library_id,
            active_library_name,
            collections_len: st.collections.len(),
            collections_ptr: st.collections.as_ptr() as usize,
            collections_hash,
            tag_colors_len: st.tag_colors.len(),
            tag_colors_hash,
            plugins_hash,
            semantic_enabled: st.semantic.enabled,
            semantic_indexing: st.semantic.indexing,
            semantic_indexed_items: st.semantic.indexed_items,
            has_institutional_access: st.has_institutional_access(),
            card_fetch_site_icons: st.card_fetch_site_icons,
            cite_style: st.cite_style.clone(),
            is_demo: st.is_demo,
            db_path: st.db_path.clone(),
            theme_sig: hash_theme_sig(st, theme),
        }
    }
}

fn hash_str_set_xor(set: &HashSet<String>) -> u64 {
    let mut acc = 0u64;
    for s in set {
        let mut h = DefaultHasher::new();
        s.hash(&mut h);
        acc ^= h.finish();
    }
    acc
}

fn hash_json_value(v: &Value, h: &mut DefaultHasher) {
    discriminant(v).hash(h);
    match v {
        Value::Null => {}
        Value::Bool(b) => b.hash(h),
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                0u8.hash(h);
                u.hash(h);
            } else if let Some(i) = n.as_i64() {
                1u8.hash(h);
                i.hash(h);
            } else if let Some(f) = n.as_f64() {
                2u8.hash(h);
                f.to_bits().hash(h);
            }
        }
        Value::String(s) => s.hash(h),
        Value::Array(arr) => {
            arr.len().hash(h);
            for item in arr {
                hash_json_value(item, h);
            }
        }
        Value::Object(map) => {
            map.len().hash(h);
            for (k, val) in map {
                k.hash(h);
                hash_json_value(val, h);
            }
        }
    }
}

fn hash_item_detail(det: &zn_ui_state::ItemDetail) -> u64 {
    let mut h = DefaultHasher::new();
    det.data.len().hash(&mut h);
    for (k, v) in &det.data {
        k.hash(&mut h);
        hash_json_value(v, &mut h);
    }
    det.children.len().hash(&mut h);
    for c in &det.children {
        c.key.hash(&mut h);
        c.item_type.hash(&mut h);
        c.title.hash(&mut h);
        c.content_type.hash(&mut h);
        c.link_mode.hash(&mut h);
        c.has_file.hash(&mut h);
        c.annotation_count.hash(&mut h);
        c.agent_file.hash(&mut h);
    }
    det.collections.hash(&mut h);
    det.tags.len().hash(&mut h);
    for t in &det.tags {
        t.tag.hash(&mut h);
        t.tag_type.hash(&mut h);
    }
    det.related.as_ref().map_or(0, |r| r.len()).hash(&mut h);
    if let Some(related) = det.related.as_ref() {
        for r in related {
            r.key.hash(&mut h);
            r.item_type.hash(&mut h);
            r.title.hash(&mut h);
            r.creators_summary.hash(&mut h);
            r.year.hash(&mut h);
        }
    }
    h.finish()
}

fn hash_theme_sig(st: &AppState, theme: Option<&ThemeTokens>) -> u64 {
    let mut h = DefaultHasher::new();
    discriminant(&st.theme_mode).hash(&mut h);
    st.system_dark.hash(&mut h);
    discriminant(&st.color_scheme).hash(&mut h);
    st.custom_accent.hash(&mut h);
    discriminant(&st.font_choice).hash(&mut h);
    st.base_font_size.to_bits().hash(&mut h);
    discriminant(&st.title_font).hash(&mut h);
    discriminant(&st.card_surface).hash(&mut h);
    discriminant(&st.section_header).hash(&mut h);
    discriminant(&st.base_palette).hash(&mut h);
    discriminant(&st.contrast_level).hash(&mut h);
    discriminant(&st.corner_style).hash(&mut h);
    discriminant(&st.item_header_style).hash(&mut h);
    discriminant(&st.journal_color_style).hash(&mut h);
    st.custom_journal.hash(&mut h);
    st.custom_theme.is_some().hash(&mut h);
    if let Some(t) = theme {
        t.dark.hash(&mut h);
        t.scale.to_bits().hash(&mut h);
        t.base_size.to_bits().hash(&mut h);
        t.primary.h.to_bits().hash(&mut h);
        t.primary.s.to_bits().hash(&mut h);
        t.primary.l.to_bits().hash(&mut h);
        t.background.l.to_bits().hash(&mut h);
        t.card.l.to_bits().hash(&mut h);
        t.foreground.l.to_bits().hash(&mut h);
        t.border.l.to_bits().hash(&mut h);
        t.accent.l.to_bits().hash(&mut h);
        t.muted_foreground.l.to_bits().hash(&mut h);
        t.radius_lg.to_bits().hash(&mut h);
        t.font_sans.hash(&mut h);
        t.font_title.hash(&mut h);
        t.locale_generation.hash(&mut h);
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autosave_guard_skips_unchanged_fields_and_empty_titles_and_saves_edits() {
        for title in ["header:title", "title", "caseName", "nameOfAct", "subject"] {
            assert!(!should_autosave_snapshot(title, "", "Old Title"), "{title}");
            assert!(!should_autosave_snapshot(title, "   ", "Old Title"), "{title}");
            assert!(!should_autosave_snapshot(title, "Old Title", "Old Title"), "{title}");
            assert!(should_autosave_snapshot(title, "New Title", "Old Title"), "{title}");
        }
        assert!(should_autosave_snapshot("date", "Spring 2020", ""));
        assert!(should_autosave_snapshot("date", "c. 1890", "1890"));
        assert!(should_autosave_snapshot("date", "", "2026"));
        assert!(!should_autosave_snapshot("date", "", ""));
    }

    #[test]
    fn creator_snapshot_guard_notices_any_box_or_mode_change() {
        let before = "Smith\u{1}Jane\u{1}1";
        assert!(!should_autosave_snapshot("creator:0", before, before));
        assert!(should_autosave_snapshot("creator:0", "Smith\u{1}Janet\u{1}1", before));
        assert!(should_autosave_snapshot("creator:0", "Jane Smith\u{1}\u{1}0", before));
        // A creator edit with no recorded starting point is never auto-saved.
        assert!(!should_autosave_snapshot("creator:0", before, ""));
        assert!(should_autosave_snapshot("title", "New", "Old"));
    }

    #[test]
    fn note_html_cache_hits_invalidates_and_caps() {
        let cache = RefCell::new(HashMap::new());
        let mut loads = 0usize;

        let stamp1 = note_cache_stamp("2026-01-01T00:00:00Z", 1);
        let first = load_note_html_from_cache(&cache, "NOTE1", &stamp1, || {
            loads += 1;
            "<p>v1</p>".to_owned()
        });
        assert_eq!(first, "<p>v1</p>");
        assert_eq!(loads, 1);

        // Steady frame with the same stamp hits the cache without calling the loader.
        let second = load_note_html_from_cache(&cache, "NOTE1", &stamp1, || {
            loads += 1;
            "<p>should not load</p>".to_owned()
        });
        assert_eq!(second, "<p>v1</p>");
        assert_eq!(loads, 1);

        // Changing date_modified or items_revision reloads once.
        let stamp2 = note_cache_stamp("2026-01-02T00:00:00Z", 1);
        let third = load_note_html_from_cache(&cache, "NOTE1", &stamp2, || {
            loads += 1;
            "<p>v2</p>".to_owned()
        });
        assert_eq!(third, "<p>v2</p>");
        assert_eq!(loads, 2);

        // Explicit key invalidation forces a reload even with the same stamp.
        cache.borrow_mut().remove("NOTE1");
        let fourth = load_note_html_from_cache(&cache, "NOTE1", &stamp2, || {
            loads += 1;
            "<p>v3</p>".to_owned()
        });
        assert_eq!(fourth, "<p>v3</p>");
        assert_eq!(loads, 3);

        // Empty date_modified falls back to items_revision.
        let rev_a = note_cache_stamp("", 7);
        let rev_b = note_cache_stamp("", 8);
        assert_ne!(rev_a, rev_b);

        // Cache stays bounded at NOTE_CACHE_CAP entries.
        for i in 0..(NOTE_CACHE_CAP + 10) {
            let key = format!("K{i:04}");
            let _ = load_note_html_from_cache(&cache, &key, &rev_a, || format!("<p>{i}</p>"));
        }
        assert!(cache.borrow().len() <= NOTE_CACHE_CAP);
    }

    #[test]
    fn note_preview_cache_avoids_reparsing_on_steady_frames() {
        let cache = RefCell::new(HashMap::new());
        let mut parses = 0usize;
        let stamp = note_cache_stamp("", 3);
        let html = "<p>First line title</p><p>Body</p>";

        let p1 = load_note_preview_from_cache(&cache, "NOTE1", &stamp, || {
            parses += 1;
            sections::compute_note_preview(html)
        });
        assert_eq!(p1.fallback_title, "First line title");
        assert_eq!(parses, 1);

        let p2 = load_note_preview_from_cache(&cache, "NOTE1", &stamp, || {
            parses += 1;
            sections::compute_note_preview("<p>Other</p>")
        });
        assert_eq!(p2, p1);
        assert_eq!(parses, 1);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod pane_tests {
    use gpui::{
        AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, px, size,
    };
    use serde_json::{Value, json};
    use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
    use zn_ui_state::{AppState, ItemSection};

    use super::ItemPaneView;

    fn demo_state(cx: &mut TestAppContext) -> Entity<AppState> {
        cx.update(|cx| {
            cx.set_global(zn_ui_theme::ThemeTokens::default());
            let mut state = AppState::open(None, true).expect("demo state");
            state.native_note_editor = false;
            cx.new(|_| state)
        })
    }

    fn add_item(state: &Entity<AppState>, cx: &mut TestAppContext, data: Value) -> String {
        state.update(cx, |s, _| {
            let data = data.as_object().expect("item data");
            let key = create_item(s.db(), data, Some(s.library_id), CreateItemOptions::default())
                .expect("create item")
                .data["key"]
                .as_str()
                .expect("key")
                .to_owned();
            s.reload_items_sync();
            key
        })
    }

    fn select(state: &Entity<AppState>, cx: &mut VisualTestContext, key: &str) {
        state.update(cx, |s, cx| {
            let index = s.items.iter().position(|i| i.key == key).unwrap_or(0);
            s.select_item(key.to_owned(), index, false, false, cx);
        });
        cx.run_until_parked();
    }

    fn field(state: &Entity<AppState>, cx: &VisualTestContext, key: &str, name: &str) -> String {
        cx.read(|cx| {
            get_item_detail(state.read(cx).db(), key)
                .expect("read item")
                .expect("item exists")
                .data
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        })
    }

    #[gpui::test]
    fn flush_writes_a_field_typed_but_not_confirmed(cx: &mut TestAppContext) {
        let state = demo_state(cx);
        let key = add_item(
            &state,
            cx,
            json!({"itemType": "journalArticle", "title": "T", "abstractNote": "old"}),
        );
        let st = state.clone();
        let (view, cx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));
        select(&state, cx, &key);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.begin_field_edit("abstractNote", "old".to_owned(), 13.0, window, cx);
                v.field_input
                    .update(cx, |input, cx| input.set_text("new abstract", cx));
                v.flush_pending_edits(cx);
            })
        });
        assert_eq!(field(&state, cx, &key, "abstractNote"), "new abstract");
    }

    #[gpui::test]
    fn selecting_another_item_saves_the_typed_note_text(cx: &mut TestAppContext) {
        let state = demo_state(cx);
        let html = "<div data-schema-version=\"9\"><p>before</p></div>";
        let note = add_item(&state, cx, json!({"itemType": "note", "note": html}));
        let other = add_item(&state, cx, json!({"itemType": "book", "title": "Other"}));
        let st = state.clone();
        let (view, cx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));
        select(&state, cx, &note);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.open_note_for_editing(&note, html, window, cx);
                v.note_input
                    .update(cx, |input, cx| input.set_text("before and typed", cx));
            })
        });
        select(&state, cx, &other);
        let saved = field(&state, cx, &note, "note");
        assert!(saved.contains("before and typed"), "{saved}");
    }

    #[gpui::test]
    fn move_into_zinc_runs_the_file_conversion_and_not_a_relabel(cx: &mut TestAppContext) {
        let state = demo_state(cx);
        let parent = add_item(&state, cx, json!({"itemType": "book", "title": "Parent"}));
        let attachment = add_item(
            &state,
            cx,
            json!({
                "itemType": "attachment",
                "parentItem": parent.clone(),
                "linkMode": "linked_file",
                "title": "paper.pdf",
                "path": "/nowhere/paper.pdf",
                "contentType": "application/pdf",
            }),
        );
        let st = state.clone();
        let (_view, cx) = cx.add_window_view(move |_, cx| {
            ItemPaneView::new_section(st, ItemSection::Attachments, cx)
        });
        select(&state, cx, &parent);
        cx.simulate_resize(size(px(700.), px(2000.)));
        cx.run_until_parked();
        let more: &'static str = format!("ip-att-more-{attachment}").leak();
        let button = cx.debug_bounds(more).expect("the menu button");
        cx.simulate_click(button.center(), Modifiers::default());
        state.update(cx, |s, cx| {
            let items = s.open_menu.take().expect("the menu").items;
            let action = items.into_iter().find_map(|item| match item {
                zn_ui_state::PopupMenuItem::Action { label, action, .. } if label == "Move into Zinc" => Some(action),
                _ => None,
            });
            s.run_menu_action(action.expect("the entry"), cx);
        });
        cx.run_until_parked();

        assert_eq!(field(&state, cx, &attachment, "linkMode"), "linked_file");
        cx.read(|cx| {
            let s = state.read(cx);
            assert!(
                s.open_dialog.is_some()
                    || s.toasts.iter().any(|t| t.title.to_lowercase().contains("convert")),
                "the conversion did not run"
            );
        });
    }

    #[gpui::test]
    fn multi_select_cache_skips_db_reads_on_unchanged_redraws_and_updates_on_every_change(
        cx: &mut TestAppContext,
    ) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use zn_base::error::CoreResult;
        use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
        use zn_db::db::rusqlite_backend::RusqliteBackend;
        use zn_db::db::tags::remove_tags;
        use zn_ui_state::{BulkFieldEditMode, SharedFieldValue, ToastKind};

        struct QueryCountingDb {
            inner: RusqliteBackend,
            queries: Arc<AtomicUsize>,
        }

        impl SqlBackend for QueryCountingDb {
            fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
                self.queries.fetch_add(1, Ordering::SeqCst);
                self.inner.query_rows(sql, params)
            }
            fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
                self.inner.execute(sql, params)
            }
            fn execute_batch(&self, sql: &str) -> CoreResult<()> {
                self.inner.execute_batch(sql)
            }
            fn last_insert_rowid(&self) -> CoreResult<i64> {
                self.inner.last_insert_rowid()
            }
            fn begin_transaction(&self) -> CoreResult<()> {
                self.inner.begin_transaction()
            }
            fn commit(&self) -> CoreResult<()> {
                self.inner.commit()
            }
            fn rollback(&self) -> CoreResult<()> {
                self.inner.rollback()
            }
        }

        let queries = Arc::new(AtomicUsize::new(0));
        let db = QueryCountingDb {
            inner: RusqliteBackend::open_library(":memory:").expect("memory db"),
            queries: Arc::clone(&queries),
        };
        let state = cx.update(|cx| {
            cx.set_global(zn_ui_theme::ThemeTokens::default());
            let mut s =
                AppState::open_with_backend(Box::new(db), ":memory:".into(), true, false)
                    .expect("state");
            s.native_note_editor = false;
            cx.new(|_| s)
        });

        let keys: Vec<String> = state.update(cx, |s, _| {
            let mut ks = Vec::new();
            for i in 0..20 {
                let data = json!({
                    "itemType": "journalArticle",
                    "title": format!("Paper {i}"),
                    "publisher": "InitialPub",
                    "language": "en",
                });
                let k = create_item(
                    s.db(),
                    data.as_object().unwrap(),
                    Some(s.library_id),
                    CreateItemOptions::default(),
                )
                .unwrap()
                .data["key"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                ks.push(k);
            }
            s.reload_all_sync();
            s.selected_keys = ks[..18].to_vec();
            s.primary_selected = Some(ks[0].clone());
            ks
        });

        let st = state.clone();
        let (view, cx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));
        cx.simulate_resize(size(px(500.), px(900.)));
        cx.run_until_parked();

        let cached_publisher = |view: &Entity<ItemPaneView>, cx: &VisualTestContext| {
            cx.read(|cx| {
                let cache = view.read(cx).multi_select_cache.borrow();
                cache
                    .as_ref()
                    .unwrap()
                    .shared_fields
                    .iter()
                    .find(|(k, _, _)| *k == "publisher")
                    .map(|(_, _, v)| v.clone())
                    .unwrap()
            })
        };

        // Initial draw populated the cache.
        assert_eq!(
            cached_publisher(&view, cx),
            SharedFieldValue::Uniform("InitialPub".into())
        );

        // Redraw without changes does ZERO database reads.
        queries.store(0, Ordering::SeqCst);
        cx.update(|_w, cx| {
            view.update(cx, |_v, cx| cx.notify());
        });
        cx.run_until_parked();
        assert_eq!(
            queries.load(Ordering::SeqCst),
            0,
            "unchanged redraw must not touch the database"
        );

        // Pure toast notification does ZERO database reads.
        queries.store(0, Ordering::SeqCst);
        state.update(cx, |s, cx| {
            s.toast("Info toast", None, ToastKind::Info, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            queries.load(Ordering::SeqCst),
            0,
            "toast notification must not re-query the database"
        );

        // 1. Field edited updates the pane summary.
        state.update(cx, |s, cx| {
            s.bulk_edit_field_across_selected("publisher", BulkFieldEditMode::Set, "EditedPub", cx);
        });
        cx.run_until_parked();
        assert_eq!(
            cached_publisher(&view, cx),
            SharedFieldValue::Uniform("EditedPub".into())
        );

        // 2. Undo restores the previous field value in the pane summary.
        state.update(cx, |s, cx| {
            assert!(s.undo(cx));
        });
        cx.run_until_parked();
        assert_eq!(
            cached_publisher(&view, cx),
            SharedFieldValue::Uniform("InitialPub".into())
        );

        // 3. Tag added / Starred updates all_starred.
        state.update(cx, |s, cx| {
            let sel = s.selected_keys.clone();
            s.add_tag_to_items(&sel, "Starred", cx);
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).multi_select_cache.borrow().as_ref().unwrap().all_starred));

        // Unstar via DB + reload_all_sync + notify updates all_starred back to false.
        state.update(cx, |s, cx| {
            for k in &s.selected_keys {
                let _ = remove_tags(s.db(), k, &["Starred".into()]);
            }
            s.reload_all_sync();
            cx.notify();
        });
        cx.run_until_parked();
        assert!(!cx.read(|cx| view.read(cx).multi_select_cache.borrow().as_ref().unwrap().all_starred));

        // 4. Read state update flips all_read (mark all unread, then mark all read).
        state.update(cx, |s, cx| {
            let sel = s.selected_keys.clone();
            s.set_keys_read(&sel, false);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(!cx.read(|cx| view.read(cx).multi_select_cache.borrow().as_ref().unwrap().all_read));

        state.update(cx, |s, cx| {
            let sel = s.selected_keys.clone();
            s.set_keys_read(&sel, true);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).multi_select_cache.borrow().as_ref().unwrap().all_read));

        // 5. Outside change directly in SQLite + reload updates the summary.
        state.update(cx, |s, cx| {
            let raw = r#"{"itemType":"journalArticle","title":"Outside","publisher":"OutsidePub","language":"en"}"#;
            s.db()
                .execute(
                    "UPDATE items SET data = ? WHERE key = ?",
                    &[SqlValue::Text(raw.into()), SqlValue::Text(keys[0].clone())],
                )
                .unwrap();
            s.reload_all_sync();
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cached_publisher(&view, cx), SharedFieldValue::Mixed(2));

        // 6. Another selection of the same size (18 items, swapping interior key[5] while
        // keeping indices 0, len/2, len-1 identical AND mutating in place so ptr is unchanged).
        state.update(cx, |s, cx| {
            // Confirm indices 0, 9, 17 stay the same; swap index 5 to keys[19] (which has InitialPub).
            s.selected_keys[0] = keys[1].clone(); // remove the OutsidePub item from index 0
            s.reload_all_sync();
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            cached_publisher(&view, cx),
            SharedFieldValue::Uniform("InitialPub".into())
        );

        state.update(cx, |s, cx| {
            // In-place swap at index 5 (neither first, mid, nor last!) with keys[0] (OutsidePub).
            s.selected_keys[5] = keys[0].clone();
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cached_publisher(&view, cx), SharedFieldValue::Mixed(2));
    }
}
