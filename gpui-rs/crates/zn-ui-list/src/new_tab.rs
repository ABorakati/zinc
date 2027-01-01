//! Simplified Library Card View for `ActiveTab::NewTab(tab_id)`.
//!
//! Gives the New Tab page the full Library search surface (all 4 quick search modes, debounced
//! async search, active Advanced Search & Tag filter bars, compact Group/Sort controls) over a
//! smooth virtualized Quiet Paper card list with kinetic wheel inertia, elastic overscroll,
//! draggable scrollbar, and PDF/site visual tiles. Every launch replaces the New Tab slot in
//! place.

use std::cell::Cell;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::discriminant;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, Priority, WeakEntity};
use gpui::{
    AnyElement, App, AppContext, Bounds, ClickEvent, Context, Entity, FocusHandle,
    Focusable, FontWeight, HighlightStyle, Hsla, ImageSource, InteractiveElement, IntoElement,
    ListAlignment, ListOffset, ListState, MouseButton, MouseDownEvent, MouseMoveEvent,
    ObjectFit, ParentElement, Pixels, Render, RenderImage, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, StyledText, Subscription, Window, div, img,
    list, point, px, rgb,
};
use serde_json::Value;
use zn_ui_state::attachment_kind::primary_attachment;
use zn_ui_state::backend::saved_search_full;
use zn_ui_state::{
    ActiveAdvancedSearch, AppState, CardDensity, CardTileMode, CardViewConfig, GroupBy,
    ItemSummary, LibraryView, MenuAction, QuickSearchMode, SearchHit, SortLevel,
};
use zn_ui_theme::bidi::{
    Dir, auto_bidi, bidi_isolate, field_direction, is_rtl, safe_truncate_chars,
};
use zn_ui_theme::{
    ButtonVariant, ElasticScroll, ScrollEdges, ScrollInertia, TextInputEvent, ThemeTokens,
    WhenExt, ZnTextInput, button, clamp_scroll_step, elastic_listener, format_number,
    glow_layer_rounded, hot_call, icon, inertia_listener, item_type_icon, item_type_label,
    mix_hsla, parse_hex_color, pressable, spinner, stretch_layer, v_divider, with_alpha,
};

use crate::card_thumbs::{CardTile, pdf_attachment_key_and_path, resolve_card_tile};
use crate::cards::{CardTier, group_header_padding, tag_tooltip};
use crate::fulltext::{
    find_query_highlight_ranges, isolate_styled_snippet, merge_ranges, parse_snippet,
    truncate_snippet_preserving_ranges,
};
use crate::groups::{
    STAR_TAG, authors_text, compute_groups, extra_attachments, field_str, is_starred,
    open_icon, open_label, webpage_of,
};
use crate::menus::{group_by_menu, item_context_menu, quick_search_mode_menu, sort_level_menu};
use crate::scrollbar::{STRIP_W, ScrollModel, Thumb, offset_for_thumb_top, thumb_geometry};

const CARD_OUTER_PX: f32 = 12.0;
const CARD_OUTER_PAD_Y: f32 = 4.0;
const CARD_PX: f32 = 12.0;
const CARD_BORDER_Y: f32 = 2.0;
const CARD_SLACK_Y: f32 = 2.0;
const CARD_HEADER_H: f32 = 44.0;
const FULLTEXT_EST_H: f32 = 124.0;
#[cfg(not(target_arch = "wasm32"))]
const THUMB_MAX_CACHE: usize = 192;
#[cfg(not(target_arch = "wasm32"))]
const THUMB_MAX_IN_FLIGHT: usize = 2;
#[cfg(not(target_arch = "wasm32"))]
const THUMB_MAX_DROPS_PER_FRAME: usize = 32;
const NOTE_LOOKUP_LIMIT: usize = 200;

/// Quick scope filter pills at the top of the New Tab launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ScopeFilter {
    All,
    Pdfs,
    Notes,
}

impl ScopeFilter {
    const ALL: [Self; 3] = [Self::All, Self::Pdfs, Self::Notes];

    fn label(self) -> SharedString {
        use zn_i18n::MsgId;
        use zn_ui_theme::tr;
        match self {
            Self::All => tr(MsgId::ListCompactAll),
            Self::Pdfs => tr(MsgId::NewTabPdfsDocs),
            Self::Notes => tr(MsgId::ColNotes),
        }
    }

    const fn id(self) -> &'static str {
        match self {
            Self::All => "new-tab-filter-all",
            Self::Pdfs => "new-tab-card-pdf",
            Self::Notes => "new-tab-card-note",
        }
    }

    fn matches(self, item: &ItemSummary) -> bool {
        match self {
            Self::All => true,
            Self::Pdfs => item_has_pdf_or_doc(item),
            Self::Notes => item_has_note(item),
        }
    }
}

fn item_has_pdf_or_doc(item: &ItemSummary) -> bool {
    item.primary_attachment.is_some()
        || item.attachment_count > 0
        || item.item_type == "attachment"
}

fn item_has_note(item: &ItemSummary) -> bool {
    item.item_type == "note" || item.note_count > 0
}

fn item_has_readable_attachment(item: &ItemSummary) -> bool {
    item.primary_attachment.is_some() || item.item_type == "attachment"
}

fn compact_qmode_label(mode: QuickSearchMode) -> SharedString {
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    match mode {
        QuickSearchMode::TitleCreatorYear => tr(MsgId::ListCompactTitle),
        QuickSearchMode::Fields => tr(MsgId::ListCompactFields),
        QuickSearchMode::Everything => tr(MsgId::ListCompactAll),
        QuickSearchMode::Fulltext => tr(MsgId::ListCompactFulltext),
        QuickSearchMode::Semantic => tr(MsgId::ListCompactSemantic),
    }
}

fn search_placeholder_for_mode(mode: QuickSearchMode, narrow: bool) -> SharedString {
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    match (mode, narrow) {
        (QuickSearchMode::Fulltext, true) => tr(MsgId::ListSearchPlaceholderFulltextShort),
        (QuickSearchMode::Fulltext, false) => tr(MsgId::ListSearchPlaceholderFulltext),
        (QuickSearchMode::Semantic, true) => tr(MsgId::ListSearchPlaceholderSemanticShort),
        (QuickSearchMode::Semantic, false) => tr(MsgId::ListSearchPlaceholderSemantic),
        (_, true) => tr(MsgId::ToolbarSearchEllipsis),
        (_, false) => tr(MsgId::NewTabSearchPlaceholder),
    }
}

/// Flattened row model for the virtualized New Tab card list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NewTabRow {
    GroupHeader {
        label: String,
        count: i64,
        group_key: String,
        collapsed: bool,
    },
    Item {
        item_index: usize,
    },
    FulltextHit {
        hit_index: usize,
    },
    SemanticHit {
        hit_index: usize,
    },
}

/// Changes when the rows can change. The text in the search box is not part of it: the rows stay
/// until its results arrive, and those raise `rows_revision`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NewTabCacheKey {
    rows_revision: u64,
    items_len: usize,
    group_by: GroupBy,
    collapsed_hash: u64,
    scope: ScopeFilter,
    in_fulltext: bool,
    fulltext_len: usize,
    fulltext_ptr: usize,
    in_semantic: bool,
    semantic_len: usize,
    semantic_ptr: usize,
}

impl NewTabCacheKey {
    fn from_state(st: &AppState, scope: ScopeFilter) -> Self {
        let in_fulltext = is_fulltext_active(st);
        let in_semantic = is_semantic_active(st);
        Self {
            rows_revision: st.list_rows_revision(),
            items_len: st.items.len(),
            group_by: st.group_by,
            collapsed_hash: hash_str_set_xor(&st.collapsed_groups),
            scope,
            in_fulltext,
            fulltext_len: st.fulltext_hits.len(),
            fulltext_ptr: st.fulltext_hits.as_ptr() as usize,
            in_semantic,
            semantic_len: st.hybrid_search_hits.len(),
            semantic_ptr: st.hybrid_search_hits.as_ptr() as usize,
        }
    }
}

fn is_fulltext_active(st: &AppState) -> bool {
    st.qmode == QuickSearchMode::Fulltext && !st.filter_query.trim().is_empty()
}

fn is_semantic_active(st: &AppState) -> bool {
    st.is_semantic_results_mode()
}

fn hash_str_set_xor(set: &std::collections::HashSet<String>) -> u64 {
    let mut acc = 0u64;
    for s in set {
        let mut h = DefaultHasher::new();
        s.hash(&mut h);
        acc ^= h.finish();
    }
    acc
}

/// Compact snapshot of rendered `AppState` and `ThemeTokens` fields so unrelated state polls
/// never force a full New Tab repaint.
#[derive(Clone, Debug, PartialEq, Eq)]
struct NewTabObserveSnapshot {
    rows_revision: u64,
    items_len: usize,
    items_ptr: usize,
    groups_len: usize,
    group_by: GroupBy,
    sort_levels: Vec<SortLevel>,
    collapsed_hash: u64,
    qmode: QuickSearchMode,
    filter_query: String,
    active_advanced_search: Option<ActiveAdvancedSearch>,
    search_pending: bool,
    tag_filter: Vec<String>,
    tag_colors_hash: u64,
    card_cfg: CardViewConfig,
    elastic_scrolling: bool,
    fulltext_len: usize,
    fulltext_ptr: usize,
    fulltext_total: i64,
    in_semantic: bool,
    semantic_len: usize,
    semantic_ptr: usize,
    semantic_indexing: bool,
    db_path: String,
    library_id: i64,
    view: LibraryView,
    theme_sig: u64,
}

impl NewTabObserveSnapshot {
    fn from_state(st: &AppState, theme: Option<&ThemeTokens>) -> Self {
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
        let theme_sig = {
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
            if let Some(t) = theme {
                t.dark.hash(&mut h);
                t.scale.to_bits().hash(&mut h);
                t.primary.h.to_bits().hash(&mut h);
                t.primary.s.to_bits().hash(&mut h);
                t.primary.l.to_bits().hash(&mut h);
                t.background.l.to_bits().hash(&mut h);
                t.card.l.to_bits().hash(&mut h);
                t.foreground.l.to_bits().hash(&mut h);
                t.radius_lg.to_bits().hash(&mut h);
                t.font_sans.hash(&mut h);
                t.font_title.hash(&mut h);
            }
            h.finish()
        };
        Self {
            rows_revision: st.list_rows_revision(),
            items_len: st.items.len(),
            items_ptr: st.items.as_ptr() as usize,
            groups_len: st.groups.len(),
            group_by: st.group_by,
            sort_levels: st.sort_levels.clone(),
            collapsed_hash: hash_str_set_xor(&st.collapsed_groups),
            qmode: st.qmode,
            filter_query: st.filter_query.clone(),
            active_advanced_search: st.active_advanced_search.clone(),
            search_pending: st.search_pending,
            tag_filter: st.tag_filter.clone(),
            tag_colors_hash,
            card_cfg: st.card_view_config(),
            elastic_scrolling: st.elastic_scrolling,
            fulltext_len: st.fulltext_hits.len(),
            fulltext_ptr: st.fulltext_hits.as_ptr() as usize,
            fulltext_total: st.fulltext_total,
            in_semantic: st.is_semantic_results_mode(),
            semantic_len: st.hybrid_search_hits.len(),
            semantic_ptr: st.hybrid_search_hits.as_ptr() as usize,
            semantic_indexing: st.semantic.indexing,
            db_path: st.db_path.clone(),
            library_id: st.library_id,
            view: st.view.clone(),
            theme_sig,
        }
    }
}

/// Exact pixel metrics shared between card layout rendering and the scrollbar height model.
#[derive(Debug, Clone, Copy)]
struct NewTabMetrics {
    compact: bool,
    _scale: f32,
    pad_t: f32,
    pad_b: f32,
    title_font: f32,
    title_lh: f32,
    meta_font: f32,
    meta_mt: f32,
    meta_lh: f32,
    abs_font: f32,
    abs_mt: f32,
    abs_lh: f32,
    abs_h: f32,
    tags_mt: f32,
    tag_font: f32,
    tag_h: f32,
    btn_h: f32,
    foot_mt: f32,
    band_gap: f32,
    tile_w: f32,
    tile_h: f32,
    icon_sz: f32,
}

impl NewTabMetrics {
    fn new(compact: bool, scale: f32) -> Self {
        let pick = |c: f32, r: f32| if compact { c } else { r };
        let meta_font = pick(11.6, 12.4) * scale;
        let meta_lh = (meta_font * 1.42).ceil();
        let abs_lh = pick(14.5, 16.5) * scale;
        let tag_font = pick(10.2, 10.8) * scale;
        let btn_font = 12.0 * scale;
        let btn_h = pick(24.0, 28.0).max((btn_font * 1.45).ceil() + 6.0);
        Self {
            compact,
            _scale: scale,
            pad_t: pick(7.0, 10.0),
            pad_b: pick(7.0, 10.0),
            title_font: pick(13.8, 14.8) * scale,
            title_lh: (pick(19.0, 21.0) * scale).ceil(),
            meta_font,
            meta_mt: pick(2.0, 3.0),
            meta_lh,
            abs_font: pick(11.0, 11.8) * scale,
            abs_mt: pick(3.0, 4.0),
            abs_lh,
            abs_h: (abs_lh * 2.0).ceil(),
            tags_mt: pick(4.0, 5.0),
            tag_font,
            tag_h: pick(17.0, 19.0).max((tag_font * 1.45).ceil() + 2.0),
            btn_h,
            foot_mt: pick(5.0, 7.0),
            band_gap: pick(10.0, 12.0),
            tile_w: pick(38.0, 44.0),
            tile_h: pick(50.0, 58.0),
            icon_sz: pick(16.0, 18.0),
        }
    }
}

fn has_authors(item: &ItemSummary) -> bool {
    match item.creators.as_deref() {
        Some([only]) => !only.trim().is_empty(),
        Some(creators) if !creators.is_empty() => true,
        _ => !item.creators_summary.trim().is_empty(),
    }
}

fn venue_of(item: &ItemSummary) -> Option<&str> {
    item.publication
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn abstract_snippet(item: &ItemSummary) -> Option<String> {
    let raw = field_str(item, "abstractNote")?;
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then(|| safe_truncate_chars(&collapsed, 220))
}

fn has_abstract(item: &ItemSummary) -> bool {
    item.fields
        .as_ref()
        .and_then(|f| f.get("abstractNote"))
        .is_some_and(|v| match v {
            Value::String(s) => !s.trim().is_empty(),
            Value::Number(_) => true,
            _ => false,
        })
}

fn visible_tags(item: &ItemSummary) -> Vec<&str> {
    item.tags
        .as_ref()
        .map(|tags| {
            tags.iter()
                .map(|t| t.tag.as_str())
                .filter(|t| *t != STAR_TAG && !t.trim().is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn has_visible_tags(item: &ItemSummary) -> bool {
    item.tags
        .as_ref()
        .is_some_and(|tags| tags.iter().any(|t| t.tag != STAR_TAG && !t.tag.trim().is_empty()))
}

fn card_row_height(
    item: &ItemSummary,
    cfg: &CardViewConfig,
    tier: CardTier,
    m: &NewTabMetrics,
) -> f32 {
    let tile_present = !matches!(cfg.tile, CardTileMode::Off)
        && resolve_card_tile(item, cfg.tile, webpage_of(item).as_deref()).is_some();
    let in_rail = tier != CardTier::Narrow;
    let has_abs = cfg.show_abstract && has_abstract(item);
    let has_tags = cfg.show_tags && has_visible_tags(item);
    let has_source = (cfg.show_venue && venue_of(item).is_some())
        || !item_type_label(&item.item_type).trim().is_empty()
        || item.year.is_some();

    let mut head_h = m.title_lh;
    if has_authors(item) {
        head_h += m.meta_mt + m.meta_lh;
    }
    if has_source {
        head_h += m.meta_mt + m.meta_lh;
    }

    let tile_h = if tile_present { m.tile_h } else { 0.0 };
    let rail_h = if in_rail {
        let mark_h = if item.year.is_some() || item.attachment_count > 1 || item.note_count > 0 {
            m.tag_h + 2.0
        } else {
            0.0
        };
        if mark_h > 0.0 {
            mark_h + 5.0 + m.btn_h
        } else {
            m.btn_h
        }
    } else {
        0.0
    };

    let band_h = head_h.max(tile_h).max(rail_h);
    let abs_h = if has_abs { m.abs_mt + m.abs_h } else { 0.0 };
    let tags_h = if has_tags { m.tags_mt + m.tag_h } else { 0.0 };
    let footer_h = if !in_rail { m.foot_mt + m.btn_h } else { 0.0 };

    let body_h = band_h + abs_h + tags_h + footer_h;
    (CARD_OUTER_PAD_Y + CARD_BORDER_Y + m.pad_t + m.pad_b + body_h + CARD_SLACK_Y).ceil()
}

fn new_tab_layout_key(cfg: &CardViewConfig, tier: CardTier, scale: f32) -> u64 {
    let mut h = DefaultHasher::new();
    cfg.hash(&mut h);
    tier.hash(&mut h);
    scale.to_bits().hash(&mut h);
    h.finish()
}

fn list_edges(state: &ListState) -> ScrollEdges {
    let count = state.item_count();
    if count == 0 {
        return ScrollEdges::default();
    }
    let first = state.logical_scroll_top();
    let view = state.viewport_bounds();
    let top = first.item_ix == 0 && f32::from(first.offset_in_item) <= 0.5;
    let bottom = state
        .bounds_for_item(count - 1)
        .is_some_and(|b| b.bottom() <= view.bottom() + px(1.0) && b.bottom() > view.top());
    if top && bottom {
        return ScrollEdges::default();
    }
    ScrollEdges { top, bottom }
}

fn url_host(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .rsplit('@')
        .next()
        .unwrap_or_default();
    let host = host.split(':').next().unwrap_or_default();
    let host = host.strip_prefix("www.").unwrap_or(host);
    (!host.is_empty()).then_some(host)
}

fn extract_page_index(snippet: &str) -> usize {
    let lower = snippet.to_ascii_lowercase();
    for prefix in ["page ", "p. ", "pp. "] {
        if let Some(pos) = lower.find(prefix) {
            let after = &snippet[pos + prefix.len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(num) = digits.parse::<usize>() {
                return num.saturating_sub(1);
            }
        }
    }
    0
}

fn extract_page_hint(snippet: &str) -> Option<String> {
    let lower = snippet.to_ascii_lowercase();
    for prefix in ["page ", "p. ", "pp. "] {
        if let Some(pos) = lower.find(prefix) {
            let after = &snippet[pos + prefix.len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return Some(
                    zn_ui_theme::tf(
                        zn_i18n::MsgId::ReaderPageAbbr,
                        &[("page", zn_i18n::Arg::Ltr(&digits))],
                    )
                    .to_string(),
                );
            }
        }
    }
    None
}

/// Lightweight bounded async PDF page-1 thumbnail cache for `NewTabView`.
/// Clean no-op on single-threaded `wasm32-unknown-unknown`.
struct NewTabThumbs {
    #[cfg(not(target_arch = "wasm32"))]
    cache: HashMap<String, Arc<RenderImage>>,
    #[cfg(not(target_arch = "wasm32"))]
    order: VecDeque<String>,
    #[cfg(not(target_arch = "wasm32"))]
    failed: HashSet<String>,
    #[cfg(not(target_arch = "wasm32"))]
    in_flight: HashSet<String>,
    #[cfg(not(target_arch = "wasm32"))]
    dropped: Vec<Arc<RenderImage>>,
    #[cfg(not(target_arch = "wasm32"))]
    db_path: String,
    #[cfg(not(target_arch = "wasm32"))]
    linked_base_dir: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    generation: u64,
}

impl NewTabThumbs {
    fn new() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            cache: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            order: VecDeque::new(),
            #[cfg(not(target_arch = "wasm32"))]
            failed: HashSet::new(),
            #[cfg(not(target_arch = "wasm32"))]
            in_flight: HashSet::new(),
            #[cfg(not(target_arch = "wasm32"))]
            dropped: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            db_path: String::new(),
            #[cfg(not(target_arch = "wasm32"))]
            linked_base_dir: None,
            #[cfg(not(target_arch = "wasm32"))]
            generation: 0,
        }
    }

    /// Starts again for another library, or when its linked files are in another folder than before.
    fn sync_library(&mut self, db_path: &str, linked_base_dir: Option<&str>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.db_path != db_path || self.linked_base_dir.as_deref() != linked_base_dir {
                self.clear();
                self.db_path = db_path.to_owned();
                self.linked_base_dir = linked_base_dir.map(str::to_owned);
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (db_path, linked_base_dir);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.in_flight.clear();
        self.failed.clear();
        self.order.clear();
        self.dropped.extend(self.cache.drain().map(|(_, img)| img));
    }

    fn drain_dropped(&mut self, window: &mut Window) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let take = self.dropped.len().min(THUMB_MAX_DROPS_PER_FRAME);
            for img in self.dropped.drain(..take) {
                let _ = window.drop_image(img);
            }
            if !self.dropped.is_empty() {
                window.request_animation_frame();
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = window;
        }
    }

    fn get(&self, att_key: &str) -> Option<Arc<RenderImage>> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.cache.get(att_key).cloned()
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = att_key;
            None
        }
    }

    fn request(
        &mut self,
        att_key: &str,
        raw_path_hint: Option<&str>,
        tile_w: f32,
        tile_h: f32,
        state: &Entity<AppState>,
        cx: &mut Context<NewTabView>,
    ) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (att_key, raw_path_hint, tile_w, tile_h, state, cx);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.cache.contains_key(att_key)
                || self.failed.contains(att_key)
                || self.in_flight.contains(att_key)
                || self.in_flight.len() >= THUMB_MAX_IN_FLIGHT
            {
                return;
            }
            let (db_path, attachments_base_dir, in_memory_resolved) = {
                let st = state.read(cx);
                let in_mem = st.db_path.is_empty() || st.db_path == ":memory:";
                let resolved = if in_mem {
                    st.resolve_attachment_path(att_key)
                } else {
                    None
                };
                (st.db_path.clone(), st.attachments_base_dir.clone(), resolved)
            };
            let key_owned = att_key.to_owned();
            let path_hint_owned = raw_path_hint.map(str::to_owned);
            let target_w = (tile_w * 2.0).round().clamp(64.0, 160.0) as u32;
            let target_h = (tile_h * 2.0).round().clamp(84.0, 220.0) as u32;
            let generation = self.generation;
            self.in_flight.insert(key_owned.clone());

            cx.spawn(async move |this: WeakEntity<NewTabView>, cx: &mut AsyncApp| {
                let key_bg = key_owned.clone();
                let rendered = cx
                    .background_executor()
                    .spawn_with_priority(Priority::Low, async move {
                        let resolved = in_memory_resolved.or_else(|| {
                            if db_path.is_empty() || db_path == ":memory:" {
                                None
                            } else {
                                zn_ui_state::backend::resolve_hinted_attachment_path(
                                    &db_path,
                                    attachments_base_dir.as_deref(),
                                    &key_bg,
                                    path_hint_owned.as_deref(),
                                )
                            }
                        })?;
                        let path = Path::new(&resolved);
                        if path.is_file() {
                            return zn_ui_reader::pdf_engine::rasterize_first_page_thumb_from_path(
                                path, target_w, target_h,
                            );
                        }
                        let raw = zn_ui_reader::pdf_engine::lookup_memory_pdf(&resolved)?;
                        let bytes = Arc::new(raw);
                        zn_ui_reader::pdf_engine::rasterize_first_page_thumb(
                            &bytes, target_w, target_h,
                        )
                    })
                    .await;

                let _ = this.update(cx, |view, cx| {
                    if view.thumbs.generation != generation {
                        return;
                    }
                    view.thumbs.in_flight.remove(&key_owned);
                    if let Some(image) = rendered {
                        if view.thumbs.cache.len() >= THUMB_MAX_CACHE
                            && let Some(oldest) = view.thumbs.order.pop_front()
                            && let Some(evicted) = view.thumbs.cache.remove(&oldest)
                        {
                            view.thumbs.dropped.push(evicted);
                        }
                        view.thumbs.order.push_back(key_owned.clone());
                        view.thumbs.cache.insert(key_owned, image);
                        cx.notify();
                    } else {
                        view.thumbs.failed.insert(key_owned);
                    }
                });
            })
            .detach();
        }
    }
}

#[derive(Default)]
struct NewTabScrollbar {
    model: ScrollModel,
    drag_grab: Option<f32>,
    hovered: bool,
}

impl NewTabScrollbar {
    fn dragging(&self) -> bool {
        self.drag_grab.is_some()
    }
}

struct ScrollMetrics {
    viewport: Bounds<Pixels>,
    offset: f64,
    loaded_max: f64,
}

/// Start page rendered for `ActiveTab::NewTab(tab_id)` as a simplified Library Card View.
pub struct NewTabView {
    tab_id: String,
    state: Entity<AppState>,
    search_input: Entity<ZnTextInput>,
    focus_handle: FocusHandle,
    scope: ScopeFilter,
    list_state: ListState,
    list_count: usize,
    rows: Vec<NewTabRow>,
    rows_cache_key: Option<NewTabCacheKey>,
    layout_key: Option<u64>,
    pane_width: Rc<Cell<f32>>,
    scrollbar: NewTabScrollbar,
    elastic: ElasticScroll,
    inertia: ScrollInertia,
    thumbs: NewTabThumbs,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for NewTabView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl NewTabView {
    pub fn new(
        tab_id: String,
        state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let list_state = ListState::new(0, ListAlignment::Top, px(180.));
        list_state.set_scroll_handler(|_ev, _window, _cx| {
            zn_ui_theme::notify_scroll_activity();
        });

        let (initial_query, initial_qmode) = {
            let st = state.read(cx);
            (st.filter_query.clone(), st.qmode)
        };

        let search_input = cx.new(|cx| {
            ZnTextInput::new(search_placeholder_for_mode(initial_qmode, false), cx)
                .with_value(initial_query)
                .with_transparent_bg()
                .with_font_size(13.0)
        });

        let state_for_input = state.clone();
        let sub_input = cx.subscribe(
            &search_input,
            move |this, input, event: &TextInputEvent, cx| {
                hot_call(|| match event {
                    TextInputEvent::Changed(q) => {
                        let q = q.clone();
                        state_for_input.update(cx, |st, cx| {
                            st.type_filter_query(q, cx);
                        });
                    }
                    TextInputEvent::Cancel => {
                        input.update(cx, |inp, cx| inp.set_text("", cx));
                        state_for_input.update(cx, |st, cx| {
                            if !st.filter_query.is_empty() {
                                st.set_filter_query(String::new(), cx);
                            }
                        });
                    }
                    TextInputEvent::Submit(_) => {
                        this.submit_query(cx);
                    }
                })
            },
        );

        let input_for_state = search_input.clone();
        let pane_width_obs = Rc::new(Cell::new(0.0_f32));
        let pane_width_sub = pane_width_obs.clone();
        let mut last_qmode = initial_qmode;
        let mut last_snapshot =
            NewTabObserveSnapshot::from_state(state.read(cx), cx.try_global::<ThemeTokens>());

        let sub_state = cx.observe(&state, move |_this, st_entity, cx| {
            hot_call(|| {
                let (query, qmode) = {
                    let st = st_entity.read(cx);
                    (st.filter_query.clone(), st.qmode)
                };
                let placeholder_changed = qmode != last_qmode;
                last_qmode = qmode;

                let text_differs = input_for_state.read(cx).text() != query;
                if placeholder_changed || text_differs {
                    let scale = cx.try_global::<ThemeTokens>().map_or(1.0, |t| t.scale);
                    let narrow = pane_width_sub.get() > 0.0
                        && pane_width_sub.get() / scale.max(0.5) < 500.0;
                    input_for_state.update(cx, |inp, cx| {
                        if placeholder_changed {
                            inp.set_placeholder(search_placeholder_for_mode(qmode, narrow), cx);
                        }
                        if inp.text() != query {
                            inp.set_text(query, cx);
                        }
                    });
                }

                let next_snapshot = NewTabObserveSnapshot::from_state(
                    st_entity.read(cx),
                    cx.try_global::<ThemeTokens>(),
                );
                if next_snapshot != last_snapshot {
                    last_snapshot = next_snapshot;
                    cx.notify();
                }
            })
        });

        let search_focus = {
            let app: &App = cx;
            search_input.read(app).focus_handle(app)
        };
        window.focus(&search_focus, cx);

        Self {
            tab_id,
            state,
            search_input,
            focus_handle,
            scope: ScopeFilter::All,
            list_state,
            list_count: 0,
            rows: Vec::new(),
            rows_cache_key: None,
            layout_key: None,
            pane_width: pane_width_obs,
            scrollbar: NewTabScrollbar::default(),
            elastic: ElasticScroll::new(),
            inertia: ScrollInertia::new(),
            thumbs: NewTabThumbs::new(),
            _subscriptions: vec![sub_input, sub_state],
        }
    }

    /// Index of the first row on screen, for tests.
    pub fn first_visible_row(&self) -> usize {
        self.list_state.logical_scroll_top().item_ix
    }

    pub fn tab_id(&self) -> &str {
        &self.tab_id
    }

    pub fn focus_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        let fh = {
            let app: &App = cx;
            self.search_input.read(app).focus_handle(app)
        };
        window.focus(&fh, cx);
    }

    fn set_scope(&mut self, scope: ScopeFilter, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.scope = scope;
            self.rows_cache_key = None;
            self.inertia.cancel();
            cx.notify();
        }
    }

    fn clear_all_filters(&mut self, cx: &mut Context<Self>) {
        self.scope = ScopeFilter::All;
        self.rows_cache_key = None;
        self.search_input.update(cx, |inp, cx| inp.set_text("", cx));
        self.state.update(cx, |st, cx| {
            st.clear_search_filters(cx);
            if !st.tag_filter.is_empty() {
                st.run_menu_action(MenuAction::ClearTagFilter, cx);
            }
        });
        cx.notify();
    }

    fn create_note(&mut self, initial_title: Option<String>, cx: &mut Context<Self>) {
        let tab_id = self.tab_id.clone();
        self.state.update(cx, |st, cx| {
            st.create_and_open_note_tab(initial_title.as_deref(), Some(&tab_id), cx);
        });
    }

    fn submit_query(&mut self, cx: &mut Context<Self>) {
        let pending = self.state.read(cx).search_pending;
        if pending {
            self.state.update(cx, |st, cx| st.flush_filter_query(cx));
            return;
        }

        let first_action = self.rows.iter().find_map(|r| match r {
            NewTabRow::Item { item_index } => Some((0u8, *item_index)),
            NewTabRow::FulltextHit { hit_index } => Some((1u8, *hit_index)),
            NewTabRow::SemanticHit { hit_index } => Some((2u8, *hit_index)),
            NewTabRow::GroupHeader { .. } => None,
        });

        let tab_id = self.tab_id.clone();
        let query = self.search_input.read(cx).text().trim().to_owned();

        if let Some((kind, idx)) = first_action {
            match kind {
                0 => {
                    self.state.update(cx, |st, cx| {
                        if let Some(item) = st.items.get(idx).cloned() {
                            open_primary_for_item(st, &item, idx, &tab_id, cx);
                        }
                    });
                }
                1 => {
                    self.state.update(cx, |st, cx| {
                        if let Some(hit) = st.fulltext_hits.get(idx).cloned() {
                            let page_idx = hit
                                .matched_page
                                .map(|p| p.saturating_sub(1) as usize)
                                .unwrap_or_else(|| {
                                    let (plain, _) = parse_snippet(&hit.snippet);
                                    extract_page_index(&plain)
                                });
                            open_fulltext_hit(st, &hit, page_idx, &query, &tab_id, cx);
                        }
                    });
                }
                _ => {
                    self.state.update(cx, |st, cx| {
                        if let Some(hit) = st.hybrid_search_hits.get(idx).cloned() {
                            let page_idx = hit
                                .matched_page
                                .map(|p| p.saturating_sub(1) as usize)
                                .unwrap_or(0);
                            open_semantic_hit(
                                st,
                                &hit.key,
                                hit.matched_attachment_key.as_deref(),
                                &hit.title,
                                page_idx,
                                &query,
                                &tab_id,
                                cx,
                            );
                        }
                    });
                }
            }
        } else if !query.is_empty() {
            self.create_note(Some(query), cx);
        }
    }

    fn build_rows_for(&self, st: &AppState) -> Vec<NewTabRow> {
        if is_semantic_active(st) {
            return (0..st.hybrid_search_hits.len())
                .map(|hit_index| NewTabRow::SemanticHit { hit_index })
                .collect();
        }
        if is_fulltext_active(st) {
            return (0..st.fulltext_hits.len())
                .map(|hit_index| NewTabRow::FulltextHit { hit_index })
                .collect();
        }

        if st.group_by != GroupBy::None {
            let groups = compute_groups(st);
            let mut rows = Vec::with_capacity(st.items.len() + groups.len());
            for g in groups {
                let matching: Vec<usize> = g
                    .item_indices
                    .into_iter()
                    .filter(|&idx| {
                        st.items
                            .get(idx)
                            .is_some_and(|item| self.scope.matches(item))
                    })
                    .collect();
                if matching.is_empty() {
                    continue;
                }
                let count = if self.scope == ScopeFilter::All {
                    g.count
                } else {
                    matching.len() as i64
                };
                let collapsed = st.collapsed_groups.contains(&g.key);
                rows.push(NewTabRow::GroupHeader {
                    label: g.label,
                    count,
                    group_key: g.key,
                    collapsed,
                });
                if !collapsed {
                    for item_index in matching {
                        rows.push(NewTabRow::Item { item_index });
                    }
                }
            }
            return rows;
        }

        st.items
            .iter()
            .enumerate()
            .filter(|(_, item)| self.scope.matches(item))
            .map(|(item_index, _)| NewTabRow::Item { item_index })
            .collect()
    }

    fn rebuild_scroll_model(&mut self, cfg: &CardViewConfig, tier: CardTier, scale: f32, cx: &App) {
        let st = self.state.read(cx);
        let m = NewTabMetrics::new(cfg.density == CardDensity::Compact, scale);
        let mut heights = Vec::with_capacity(self.rows.len());
        let mut headers = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            match row {
                NewTabRow::GroupHeader { .. } => {
                    headers.push(i);
                    heights.push(CARD_HEADER_H);
                }
                NewTabRow::Item { item_index } => {
                    let h = st
                        .items
                        .get(*item_index)
                        .map(|item| card_row_height(item, cfg, tier, &m))
                        .unwrap_or(96.0);
                    heights.push(h);
                }
                NewTabRow::FulltextHit { .. } | NewTabRow::SemanticHit { .. } => {
                    heights.push(FULLTEXT_EST_H * scale.max(0.85));
                }
            }
        }
        self.scrollbar.model = ScrollModel::new(heights, headers, 0.0);
    }

    fn apply_scroll_inertia(&mut self, elastic_on: bool, window: &Window, cx: &App) {
        if self.scrollbar.dragging() || self.list_count == 0 {
            self.inertia.cancel();
            return;
        }
        let Some(step) = self.inertia.frame(window, cx) else {
            return;
        };
        let cur_y = f32::from(self.list_state.scroll_px_offset_for_scrollbar().y);
        let max_y = f32::from(self.list_state.max_offset_for_scrollbar().y);
        let clamped = clamp_scroll_step(cur_y, max_y, step.dy);
        if clamped.applied_dy.abs() > 0.01 {
            self.list_state
                .set_offset_from_scrollbar(point(px(0.), px(clamped.next_y)));
            zn_ui_theme::notify_scroll_activity();
        }
        let hit_end = clamped.hit_boundary
            || (step.dy < 0.0 && self.list_state.is_scrolled_to_end() == Some(true));
        if hit_end {
            self.inertia.cancel();
            if elastic_on && !cx.reduce_motion() && step.velocity.abs() > 200.0 {
                self.elastic.bounce_from_momentum(step.dy, step.velocity);
            }
        }
    }

    fn unstretched(&self, mut bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        bounds.origin.y -= px(self.elastic.stretch());
        bounds
    }

    fn scroll_metrics(&self) -> Option<ScrollMetrics> {
        let viewport = self.unstretched(self.list_state.viewport_bounds());
        let vh = f64::from(f32::from(viewport.size.height));
        if vh <= 0.0 {
            return None;
        }
        let loaded_max = (self.scrollbar.model.loaded_height_f64() - vh).max(0.0);
        let at = self.list_state.logical_scroll_top();
        let mut offset = self
            .scrollbar
            .model
            .offset_of_f64(at.item_ix, f64::from(f32::from(at.offset_in_item)));
        if self.list_state.is_scrolled_to_end() == Some(true) {
            offset = loaded_max;
        }
        Some(ScrollMetrics {
            viewport,
            offset: offset.min(loaded_max),
            loaded_max,
        })
    }

    fn current_thumb(&self, m: &ScrollMetrics) -> Option<Thumb> {
        let track = f32::from(m.viewport.size.height);
        thumb_geometry(
            self.scrollbar.model.total_height(),
            track,
            m.offset as f32,
            track,
        )
    }

    fn scroll_to_offset(&mut self, offset: f64, loaded_max: f64) {
        if offset >= loaded_max - 0.5 {
            self.list_state.scroll_to_end();
        } else {
            let (row, within) = self.scrollbar.model.row_at_f64(offset);
            self.list_state.scroll_to(ListOffset {
                item_ix: row,
                offset_in_item: px(within as f32),
            });
        }
    }

    fn on_scrollbar_down(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        self.inertia.cancel();
        let Some(m) = self.scroll_metrics() else {
            return;
        };
        let Some(thumb) = self.current_thumb(&m) else {
            return;
        };
        let y = f32::from(ev.position.y - m.viewport.origin.y);
        let grab = if y >= thumb.top && y <= thumb.top + thumb.len {
            y - thumb.top
        } else {
            let grab = thumb.len / 2.0;
            let off = f64::from(offset_for_thumb_top(&thumb, y - grab));
            self.scroll_to_offset(off, m.loaded_max);
            grab
        };
        self.scrollbar.drag_grab = Some(grab);
        cx.stop_propagation();
        cx.notify();
    }

    fn on_scrollbar_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(grab) = self.scrollbar.drag_grab else {
            return;
        };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.end_scrollbar_drag(cx);
            return;
        }
        let Some(m) = self.scroll_metrics() else {
            return;
        };
        let Some(thumb) = self.current_thumb(&m) else {
            return;
        };
        let y = f32::from(ev.position.y - m.viewport.origin.y);
        let off = f64::from(offset_for_thumb_top(&thumb, y - grab));
        self.scroll_to_offset(off, m.loaded_max);
        cx.notify();
    }

    fn end_scrollbar_drag(&mut self, cx: &mut Context<Self>) {
        if self.scrollbar.drag_grab.take().is_some() {
            cx.notify();
        }
    }

    fn render_scrollbar(&mut self, theme: &ThemeTokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let m = self.scroll_metrics()?;
        let thumb = self.current_thumb(&m)?;
        let active = self.scrollbar.dragging() || self.scrollbar.hovered;
        let thumb_w = if active { 8.0 } else { 4.0 };
        let thumb_bg = if self.scrollbar.dragging() {
            with_alpha(theme.foreground, 0.42)
        } else if self.scrollbar.hovered {
            with_alpha(theme.foreground, 0.30)
        } else {
            with_alpha(theme.foreground, 0.18)
        };
        let entity = cx.entity().clone();
        let track = div()
            .id("new-tab-scrollbar")
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(STRIP_W))
            .cursor_pointer()
            .on_hover(move |hovered: &bool, _w: &mut Window, cx: &mut App| {
                let _ = entity.update(cx, |this, cx| {
                    if this.scrollbar.hovered != *hovered {
                        this.scrollbar.hovered = *hovered;
                        cx.notify();
                    }
                });
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _w, cx| {
                    this.on_scrollbar_down(ev, cx);
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(thumb.top))
                    .right(px(3.))
                    .w(px(thumb_w))
                    .h(px(thumb.len))
                    .rounded_full()
                    .bg(thumb_bg),
            );
        Some(track.into_any_element())
    }

    fn render_inner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.global::<ThemeTokens>().clone();
        let (elastic_on, db_path, in_fulltext, in_semantic, query, cfg) = {
            let st = self.state.read(cx);
            (
                st.elastic_scrolling,
                st.db_path.clone(),
                is_fulltext_active(st),
                is_semantic_active(st),
                st.filter_query.clone(),
                st.card_view_config(),
            )
        };
        let in_special = in_fulltext || in_semantic;

        self.thumbs
            .sync_library(&db_path, self.state.read(cx).attachments_base_dir.as_deref());
        self.thumbs.drain_dropped(window);

        let pane_w = self.pane_width.get();
        let tier = CardTier::of(pane_w, theme.scale);
        let narrow = pane_w > 0.0 && pane_w / theme.scale.max(0.5) < 500.0;

        self.apply_scroll_inertia(elastic_on, window, cx);
        let stretch = self.elastic.frame(elastic_on, window, cx);

        let (all_count, pdf_count, note_count) = {
            let st = self.state.read(cx);
            if in_semantic {
                let n = st.hybrid_search_hits.len();
                (n, 0, 0)
            } else if in_fulltext {
                let n = st.fulltext_hits.len();
                (n, 0, 0)
            } else {
                let mut pdfs = 0usize;
                let mut notes = 0usize;
                for item in &st.items {
                    if item_has_pdf_or_doc(item) {
                        pdfs += 1;
                    }
                    if item_has_note(item) {
                        notes += 1;
                    }
                }
                (st.items.len(), pdfs, notes)
            }
        };

        let header = self.render_launcher_header(
            all_count,
            pdf_count,
            note_count,
            in_special,
            &query,
            &theme,
            cx,
        );
        let search_bar = self.render_search_toolbar(narrow, &theme, cx);
        let search_filter_bar = self.render_search_filter_bar(&theme, cx);
        let tag_filter_bar = self.render_tag_filter_bar(&theme, cx);
        let sort_bar = if in_special {
            None
        } else {
            Some(self.render_compact_sort_bar(narrow, &theme, cx))
        };

        let body = self.render_list_body(&cfg, tier, in_fulltext, in_semantic, stretch, &theme, cx);

        let root_id = SharedString::from(format!("new-tab-page-{}", self.tab_id));
        let mut root = div()
            .id(root_id)
            .debug_selector(|| "new-tab-page".into())
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(theme.canvas)
            .font_family(theme.font_sans.clone())
            .text_color(theme.foreground)
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _w, cx| {
                this.on_scrollbar_move(ev, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _w, cx| this.end_scrollbar_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _w, cx| this.end_scrollbar_drag(cx)),
            )
            .child(header)
            .child(search_bar);

        if let Some(bar) = search_filter_bar {
            root = root.child(bar);
        }
        if let Some(bar) = tag_filter_bar {
            root = root.child(bar);
        }
        if let Some(bar) = sort_bar {
            root = root.child(bar);
        }

        root.child(body)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_launcher_header(
        &self,
        all_count: usize,
        pdf_count: usize,
        note_count: usize,
        in_fulltext: bool,
        query: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let mut pills = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(3.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.muted)
            .p(px(2.));

        for mode in ScopeFilter::ALL {
            let active = !in_fulltext && self.scope == mode;
            let count = match mode {
                ScopeFilter::All => all_count,
                ScopeFilter::Pdfs => pdf_count,
                ScopeFilter::Notes => note_count,
            };
            pills = pills.child(
                div()
                    .id(mode.id())
                    .debug_selector(move || mode.id().into())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .rounded(px(theme.radius_md))
                    .px(px(10.))
                    .py(px(4.))
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme.background).shadow(theme.sm_shadow()))
                    .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_scope(mode, cx);
                    }))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            })
                            .whitespace_nowrap()
                            .child(mode.label()),
                    )
                    .when(!in_fulltext || mode == ScopeFilter::All, |d| {
                        d.child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(format_number(count as i64)),
                        )
                    }),
            );
        }

        let trimmed_q = query.trim();
        let note_title = (!trimmed_q.is_empty()).then(|| trimmed_q.to_owned());

        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                button(
                    "new-tab-create-note",
                    zn_ui_theme::tr(zn_i18n::MsgId::MenuNewNote),
                    Some("plus"),
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .debug_selector(|| "new-tab-create-note".into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.create_note(note_title.clone(), cx);
                })),
            )
            .child(
                button(
                    "new-tab-open-pdf-file",
                    zn_ui_theme::tr(zn_i18n::MsgId::NewTabOpenPdfFile),
                    Some("upload"),
                    ButtonVariant::Outline,
                    30.,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.run_menu_action(MenuAction::OpenImportDialog, cx);
                    });
                })),
            )
            .child(
                button(
                    "new-tab-open-library",
                    zn_ui_theme::tr(zn_i18n::MsgId::SidebarLibrary),
                    Some("library"),
                    ButtonVariant::Ghost,
                    30.,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    let tab_id = this.tab_id.clone();
                    this.state.update(cx, |st, cx| {
                        st.close_new_tab(&tab_id, cx);
                    });
                })),
            );

        div()
            .id("new-tab-header")
            .flex()
            .flex_wrap()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_x(px(12.))
            .gap_y(px(8.))
            .px(px(16.))
            .pt(px(12.))
            .pb(px(10.))
            .border_b_1()
            .border_color(theme.border_soft)
            .bg(theme.background)
            .child(pills)
            .child(actions)
    }

    fn render_search_toolbar(
        &self,
        narrow: bool,
        theme: &ThemeTokens,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let st = self.state.read(cx);
        let qmode = st.qmode;
        let has_query = !st.filter_query.is_empty();
        let has_adv_search = st.active_advanced_search.is_some();
        let search_pending = st.search_pending;

        let hover_wash = with_alpha(theme.foreground, 0.05);
        let state_qm = self.state.clone();
        let mut qmode_btn = div()
            .id("new-tab-qmode-btn")
            .debug_selector(|| "new-tab-qmode-btn".into())
            .flex()
            .flex_none()
            .h(px(theme.fixed_height(30.)))
            .ml(px(3.))
            .pl(px(if narrow { 6. } else { 10. }))
            .pr(px(if narrow { 4. } else { 6. }))
            .items_center()
            .gap(px(if narrow { 3. } else { 5. }))
            .rounded(px(theme.radius_md))
            .cursor_pointer()
            .tooltip(tag_tooltip(zn_ui_theme::tf(
                    zn_i18n::MsgId::ListSearchInTooltip,
                    &[("mode", zn_i18n::Arg::Text(&qmode.display_label()))],
                )))
            .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                state_qm.update(cx, |st, cx| {
                    let items = quick_search_mode_menu(st);
                    st.open_popup_menu(ev.position(), 236., items, cx);
                });
            });

        if has_adv_search {
            qmode_btn = qmode_btn.child(
                div()
                    .flex_none()
                    .size(px(6.))
                    .rounded_full()
                    .bg(theme.primary),
            );
        }

        qmode_btn = qmode_btn
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(if narrow {
                        compact_qmode_label(qmode)
                    } else {
                        qmode.display_label()
                    }),
            )
            .child(icon("chevron-down", 12., theme.muted_foreground));
        let qmode_btn = pressable(qmode_btn, theme, hover_wash, false);

        let mut search_box = div()
            .id("new-tab-search-box")
            .flex()
            .flex_1()
            .min_w(px(120.))
            .h(px(36.))
            .rounded(px(theme.radius_md))
            .bg(theme.muted)
            .items_center()
            .overflow_hidden()
            .child(qmode_btn)
            .child(
                v_divider(18., theme)
                    .ml(px(if narrow { 3. } else { 6. }))
                    .mr(px(if narrow { 6. } else { 10. })),
            )
            .child(icon("search", 15., theme.muted_foreground))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .pl(px(8.))
                    .pr(px(if has_query { 4. } else { 12. }))
                    .child(self.search_input.clone()),
            );

        if search_pending {
            search_box = search_box.child(
                div()
                    .id("new-tab-search-busy")
                    .flex()
                    .flex_none()
                    .size(px(24.))
                    .items_center()
                    .justify_center()
                    .child(spinner(14., theme.muted_foreground)),
            );
        }

        if has_query {
            let state_clr = self.state.clone();
            let input_clr = self.search_input.clone();
            search_box = search_box.child(pressable(
                div()
                    .id("new-tab-search-clear")
                    .flex()
                    .flex_none()
                    .size(px(24.))
                    .mr(px(4.))
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_sm))
                    .cursor_pointer()
                    .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        input_clr.update(cx, |inp, cx| inp.set_text("", cx));
                        let fh = {
                            let app: &App = cx;
                            input_clr.read(app).focus_handle(app)
                        };
                        window.focus(&fh, cx);
                        state_clr.update(cx, |st, cx| {
                            if !st.filter_query.is_empty() {
                                st.set_filter_query(String::new(), cx);
                            }
                        });
                    })
                    .child(icon("x", 13., theme.muted_foreground)),
                theme,
                hover_wash,
                false,
            ));
        }

        div()
            .id("new-tab-search-toolbar")
            .flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .border_b_1()
            .border_color(theme.border_soft)
            .bg(theme.background)
            .px(px(16.))
            .py(px(10.))
            .child(search_box)
    }

    fn render_search_filter_bar(
        &self,
        theme: &ThemeTokens,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let (adv, collections) = {
            let st = self.state.read(cx);
            let adv = st.active_advanced_search.clone()?;
            (adv, st.collections.clone())
        };

        let chip_h = (22.0 * theme.scale).round().max(22.0);
        let label_font = 12.0 * theme.scale;
        let chip_font = 11.5 * theme.scale;
        let chip_hover_bg = with_alpha(theme.primary, 0.20);
        let remove_hover_bg = with_alpha(theme.primary, 0.22);
        let neutral_hover_bg = with_alpha(theme.foreground, 0.08);
        let clear_hover_bg = with_alpha(theme.foreground, 0.06);

        let mut row = div()
            .id("new-tab-adv-filter-bar")
            .flex()
            .flex_wrap()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .gap_x(px(6.))
            .gap_y(px(4.))
            .px(px(16.))
            .py(px(6.))
            .border_b_1()
            .border_color(theme.border_soft)
            .bg(theme.header_tint)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .items_center()
                    .gap(px(5.))
                    .child(icon("sliders-horizontal", 13., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(label_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ListAdvanced)),
                    ),
            );

        if adv.conditions.len() > 1 {
            let state_mode = self.state.clone();
            let mode_label = if adv.match_all {
                zn_ui_theme::tr(zn_i18n::MsgId::ListMatchAll)
            } else {
                zn_ui_theme::tr(zn_i18n::MsgId::ListMatchAny)
            };
            row = row.child(
                div()
                    .id("new-tab-adv-match-mode")
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.card)
                    .px(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(neutral_hover_bg))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_mode.update(cx, |st, cx| st.toggle_advanced_search_match_all(cx));
                    })
                    .child(
                        div()
                            .text_size(px(chip_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(mode_label),
                    ),
            );
        }

        for (idx, cond) in adv.conditions.iter().enumerate() {
            let summary = saved_search_full::format_condition_summary(cond, &collections);
            let tip = zn_ui_theme::tf(
                zn_i18n::MsgId::ListClickToEditTip,
                &[("summary", zn_i18n::Arg::Text(&summary))],
            );
            let state_edit = self.state.clone();
            let state_rm = self.state.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("new-tab-adv-chip-{idx}")))
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .max_w(px(280.))
                    .items_center()
                    .gap(px(4.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.primary_tint)
                    .pl(px(8.))
                    .pr(px(4.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(chip_hover_bg))
                    .tooltip(tag_tooltip(tip))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_edit.update(cx, |st, cx| {
                            st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx);
                        });
                    })
                    .child(
                        div()
                            .min_w_0()
                            .max_w(px(244.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(chip_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .child(summary),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("new-tab-adv-rm-{idx}")))
                            .flex()
                            .flex_none()
                            .size(px(16.))
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .cursor_pointer()
                            .hover(move |s| s.bg(remove_hover_bg))
                            .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                                cx.stop_propagation();
                                state_rm.update(cx, |st, cx| {
                                    st.remove_advanced_search_condition(idx, cx);
                                });
                            })
                            .child(icon("x", 10., theme.primary_deep)),
                    ),
            );
        }

        for (idx, (flag, opt_label)) in saved_search_full::format_option_chips(adv.options)
            .into_iter()
            .enumerate()
        {
            let state_rm = self.state.clone();
            let state_edit = self.state.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("new-tab-adv-opt-{idx}")))
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .items_center()
                    .gap(px(4.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.card)
                    .pl(px(8.))
                    .pr(px(4.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(neutral_hover_bg))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_edit.update(cx, |st, cx| {
                            st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx);
                        });
                    })
                    .child(
                        div()
                            .text_size(px(chip_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .child(opt_label),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("new-tab-adv-opt-rm-{idx}")))
                            .flex()
                            .flex_none()
                            .size(px(16.))
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .cursor_pointer()
                            .hover(move |s| s.bg(neutral_hover_bg))
                            .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                                cx.stop_propagation();
                                state_rm.update(cx, |st, cx| {
                                    st.disable_advanced_search_option(flag, cx);
                                });
                            })
                            .child(icon("x", 10., theme.muted_foreground)),
                    ),
            );
        }

        let state_edit_btn = self.state.clone();
        let state_clear_btn = self.state.clone();
        row = row
            .child(
                div()
                    .id("new-tab-adv-edit")
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .items_center()
                    .rounded_full()
                    .px(px(7.))
                    .cursor_pointer()
                    .text_color(theme.primary_deep)
                    .hover(move |s| s.bg(clear_hover_bg))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_edit_btn.update(cx, |st, cx| {
                            st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx);
                        });
                    })
                    .child(
                        div()
                            .text_size(px(chip_font))
                            .font_weight(FontWeight::MEDIUM)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonEdit)),
                    ),
            )
            .child(
                div()
                    .id("new-tab-adv-clear")
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .items_center()
                    .rounded_full()
                    .px(px(7.))
                    .cursor_pointer()
                    .text_color(theme.muted_foreground)
                    .hover(move |s| s.bg(clear_hover_bg))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_clear_btn.update(cx, |st, cx| st.clear_advanced_search(cx));
                    })
                    .child(
                        div()
                            .text_size(px(chip_font))
                            .font_weight(FontWeight::MEDIUM)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ListClear)),
                    ),
            );

        Some(row.into_any_element())
    }

    fn render_tag_filter_bar(
        &self,
        theme: &ThemeTokens,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let (active_tags, tag_colors) = {
            let st = self.state.read(cx);
            if st.tag_filter.is_empty() {
                return None;
            }
            (st.tag_filter.clone(), st.tag_colors.clone())
        };

        let chip_h = (22.0 * theme.scale).round().max(22.0);
        let label_font = 12.0 * theme.scale;
        let chip_font = 11.5 * theme.scale;
        let chip_hover_bg = with_alpha(theme.primary, 0.20);
        let remove_hover_bg = with_alpha(theme.primary, 0.22);
        let clear_hover_bg = with_alpha(theme.foreground, 0.06);

        let mut row = div()
            .id("new-tab-tag-filter-bar")
            .flex()
            .flex_wrap()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .gap_x(px(6.))
            .gap_y(px(4.))
            .px(px(16.))
            .py(px(6.))
            .border_b_1()
            .border_color(theme.border_soft)
            .bg(theme.header_tint)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .items_center()
                    .gap(px(5.))
                    .child(icon("tag", 13., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(label_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ListTagged)),
                    ),
            );

        for (idx, tag_name) in active_tags.iter().enumerate() {
            let dot_color = tag_colors
                .get(tag_name)
                .and_then(|c| parse_hex_color(&c.color));
            let tag_chip = tag_name.clone();
            let tag_rm = tag_name.clone();
            let state_chip = self.state.clone();
            let state_rm = self.state.clone();

            let mut chip = div()
                .id(SharedString::from(format!("new-tab-tag-chip-{idx}")))
                .flex()
                .flex_none()
                .h(px(chip_h))
                .max_w(px(180.))
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .border_1()
                .border_color(theme.primary_line)
                .bg(theme.primary_tint)
                .pl(px(8.))
                .pr(px(4.))
                .cursor_pointer()
                .hover(move |s| s.bg(chip_hover_bg))
                .tooltip(tag_tooltip(tag_name.clone()))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    let t = tag_chip.clone();
                    state_chip.update(cx, |st, cx| st.toggle_tag_filter(&t, cx));
                });
            if let Some(c) = dot_color {
                chip = chip.child(div().size(px(6.)).flex_none().rounded_full().bg(c));
            }
            chip = chip
                .child(
                    div()
                        .min_w_0()
                        .max_w(px(136.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(chip_font))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .when(is_rtl(tag_name), |d| d.text_right())
                        .child(auto_bidi(tag_name)),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("new-tab-tag-rm-{idx}")))
                        .flex()
                        .flex_none()
                        .size(px(16.))
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .cursor_pointer()
                        .hover(move |s| s.bg(remove_hover_bg))
                        .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                            cx.stop_propagation();
                            let t = tag_rm.clone();
                            state_rm.update(cx, |st, cx| st.remove_tag_filter(&t, cx));
                        })
                        .child(icon("x", 10., theme.primary_deep)),
                );
            row = row.child(chip);
        }

        let state_clear = self.state.clone();
        row = row.child(
            div()
                .id("new-tab-tag-clear")
                .flex()
                .flex_none()
                .h(px(chip_h))
                .items_center()
                .rounded_full()
                .px(px(7.))
                .cursor_pointer()
                .text_color(theme.muted_foreground)
                .hover(move |s| s.bg(clear_hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_clear.update(cx, |st, cx| {
                        st.run_menu_action(MenuAction::ClearTagFilter, cx);
                    });
                })
                .child(
                    div()
                        .text_size(px(chip_font))
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ListClear)),
                ),
        );

        Some(row.into_any_element())
    }

    fn render_compact_sort_bar(
        &self,
        narrow: bool,
        theme: &ThemeTokens,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let st = self.state.read(cx);
        let group_by = st.group_by;
        let primary_sort = st
            .sort_levels
            .iter()
            .enumerate()
            .find(|(_, l)| st.has_sort_column(&l.key))
            .map(|(i, l)| (i, l.clone()));
        let sort_count = st
            .sort_levels
            .iter()
            .filter(|l| st.has_sort_column(&l.key))
            .count();
        let visible_count = st
            .items
            .iter()
            .filter(|item| self.scope.matches(item))
            .count();

        let group_none = group_by == GroupBy::None;
        let hover_accent = with_alpha(theme.accent, 0.60);

        let state_grp = self.state.clone();
        let group_chip = pressable(
            div()
                .id("new-tab-group-chip")
                .flex()
                .flex_none()
                .h(px(theme.fixed_height(25.)))
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .border_1()
                .px(px(9.))
                .cursor_pointer()
                .when(group_none, |d| d.border_color(theme.border).bg(theme.card))
                .when(!group_none, |d| {
                    d.border_color(with_alpha(theme.primary, 0.25))
                        .bg(with_alpha(theme.primary, 0.10))
                })
                .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    let items = group_by_menu(group_by);
                    state_grp.update(cx, |st, cx| {
                        st.open_popup_menu(ev.position(), 180., items, cx);
                    });
                })
                .child(
                    div()
                        .text_size(px(11.8 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if group_none {
                            with_alpha(theme.foreground, 0.80)
                        } else {
                            theme.primary
                        })
                        .whitespace_nowrap()
                        .child(group_by.label()),
                )
                .child(icon(
                    "chevron-down",
                    12.,
                    with_alpha(
                        if group_none {
                            theme.foreground
                        } else {
                            theme.primary
                        },
                        0.70,
                    ),
                )),
            theme,
            if group_none {
                theme.accent
            } else {
                with_alpha(theme.primary, 0.16)
            },
            true,
        );

        let mut left = div()
            .flex()
            .flex_wrap()
            .min_w_0()
            .items_center()
            .gap_x(px(7.))
            .gap_y(px(4.))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .child(icon("layout-panel-top", 13., theme.muted_foreground))
                    .when(!narrow, |d| {
                        d.child(
                            div()
                                .text_size(px(11.8 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .whitespace_nowrap()
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::NewTabGroup)),
                        )
                    }),
            )
            .child(group_chip);

        if let Some((primary_idx, level)) = primary_sort {
            let locked = primary_idx == 0 && group_by != GroupBy::None;
            let removable = !locked && sort_count > 1;
            let key = level.key.clone();
            let dir = level.dir;
            let dir_label = st.sort_dir_label(&level);

            let mut field_part = div()
                .id("new-tab-sort-field")
                .flex()
                .h_full()
                .items_center()
                .gap(px(5.))
                .pl(px(9.))
                .pr(px(4.))
                .child(
                    div()
                        .text_size(px(11.8 * theme.scale))
                        .text_color(with_alpha(theme.foreground, 0.90))
                        .whitespace_nowrap()
                        .child(st.sort_key_label(&key)),
                );
            if !locked {
                let state_lv = self.state.clone();
                let key_c = key.clone();
                field_part = field_part
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_accent))
                    .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_lv.update(cx, |st, cx| {
                            let items = sort_level_menu(st, primary_idx, &key_c, removable);
                            st.open_popup_menu(ev.position(), 208., items, cx);
                        });
                    });
            }

            let state_dir = self.state.clone();
            let key_dir = key.clone();
            let dir_part = div()
                .id("new-tab-sort-dir")
                .flex()
                .flex_none()
                .h_full()
                .min_w(px(22.))
                .items_center()
                .justify_center()
                .pl(px(3.))
                .pr(px(9.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_accent))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    let next_dir = dir.flip();
                    state_dir.update(cx, |st, cx| {
                        st.run_menu_action(
                            MenuAction::SetSortLevel {
                                index: primary_idx,
                                key: key_dir.clone(),
                                dir: next_dir,
                            },
                            cx,
                        );
                    });
                })
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(dir_label),
                );

            left = left
                .child(v_divider(15., theme))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(5.))
                        .child(icon("arrow-down-up", 13., theme.muted_foreground))
                        .when(!narrow, |d| {
                            d.child(
                                div()
                                    .text_size(px(11.8 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::NewTabSort)),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .h(px(theme.fixed_height(25.)))
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.card)
                        .overflow_hidden()
                        .child(field_part)
                        .child(dir_part),
                );
        }

        let count_text = format!(
            "{} {}",
            format_number(visible_count as i64),
            if visible_count == 1 { "item" } else { "items" }
        );

        div()
            .id("new-tab-sort-bar")
            .flex()
            .flex_wrap()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_x(px(8.))
            .gap_y(px(5.))
            .border_b_1()
            .border_color(theme.border)
            .px(px(16.))
            .py(px(6.))
            .child(left)
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.8 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(count_text),
            )
    }

    fn render_list_body(
        &mut self,
        cfg: &CardViewConfig,
        tier: CardTier,
        in_fulltext: bool,
        in_semantic: bool,
        stretch: f32,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (cache_key, show_loading, dim_for_search, compact, query, has_any_filter) = {
            let st = self.state.read(cx);
            let ck = NewTabCacheKey::from_state(st, self.scope);
            let loading = st.search_pending
                && ((in_semantic && st.hybrid_search_hits.is_empty())
                    || (in_fulltext && st.fulltext_hits.is_empty())
                    || (!in_fulltext && !in_semantic && st.items.is_empty()));
            let dim = st.search_pending && !loading;
            let filtered = !st.filter_query.trim().is_empty()
                || st.active_advanced_search.is_some()
                || !st.tag_filter.is_empty()
                || self.scope != ScopeFilter::All;
            (
                ck,
                loading,
                dim,
                cfg.density == CardDensity::Compact,
                st.filter_query.trim().to_owned(),
                filtered,
            )
        };

        if show_loading {
            self.inertia.cancel();
            if self.list_count != 0 {
                self.list_state.reset(0);
                self.list_count = 0;
            }
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .size_full()
                .overflow_hidden()
                .child(zn_ui_theme::skeleton::list_rows(8, compact, theme))
                .into_any_element();
        }

        let lk = new_tab_layout_key(cfg, tier, theme.scale);
        let rows_changed = self.rows_cache_key.as_ref() != Some(&cache_key);
        let layout_changed = self.layout_key != Some(lk);

        if rows_changed {
            let new_rows = self.build_rows_for(self.state.read(cx));
            self.rows = new_rows;
            self.rows_cache_key = Some(cache_key);
        }

        if self.rows.is_empty() {
            self.inertia.cancel();
            if self.list_count != 0 {
                self.list_state.reset(0);
                self.list_count = 0;
            }
            self.scrollbar.model = ScrollModel::default();
            return self.render_empty_state(
                &query,
                has_any_filter,
                in_fulltext,
                in_semantic,
                theme,
                cx,
            );
        }

        if rows_changed || layout_changed {
            self.rebuild_scroll_model(cfg, tier, theme.scale, cx);
            let row_count = self.rows.len();
            let est_h = if row_count > 0 {
                (self.scrollbar.model.loaded_height_f64() / row_count as f64)
                    .max(40.0) as f32
            } else {
                96.0
            };
            if self.list_count != row_count || rows_changed {
                self.list_state
                    .reset_with_uniform_height(row_count, px(est_h));
                self.list_count = row_count;
                self.inertia.cancel();
            } else {
                self.list_state.remeasure();
            }
            self.layout_key = Some(lk);
        }

        let list_state = self.list_state.clone();
        let edge_state = self.list_state.clone();
        let inertia_edge_state = self.list_state.clone();
        let inertia_wheel = inertia_listener(&self.inertia, move || list_edges(&inertia_edge_state));
        let wheel = elastic_listener(&self.elastic, move || list_edges(&edge_state));
        let entity = cx.entity().clone();
        let row_theme = Rc::new(theme.clone());
        let row_cfg = Rc::new(cfg.clone());

        let vlist = list(list_state, move |row_idx, _window, cx| {
            let row_theme = row_theme.clone();
            let row_cfg = row_cfg.clone();
            entity.update(cx, |this, cx| {
                this.render_row(row_idx, &row_cfg, tier, &row_theme, cx)
            })
        })
        .size_full();

        let scrollbar = self.render_scrollbar(theme, cx);
        let measured_width = self.pane_width.clone();
        let entity_for_width = cx.entity().clone();
        let scale = theme.scale;

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .when(dim_for_search, |d| d.opacity(0.65))
            .on_children_prepainted(move |bounds, _window, cx| {
                let width = bounds
                    .iter()
                    .map(|b| f32::from(b.size.width))
                    .fold(0.0, f32::max);
                if width > 0.0 {
                    let prev = measured_width.get();
                    if CardTier::of(prev, scale) != CardTier::of(width, scale)
                        || (width - prev).abs() > 2.0
                    {
                        measured_width.set(width);
                        entity_for_width.update(cx, |_, cx| cx.notify());
                    }
                }
            })
            .child(inertia_wheel)
            .child(wheel)
            .child(stretch_layer(stretch, vlist))
            .children(scrollbar)
            .into_any_element()
    }

    fn render_row(
        &mut self,
        row_idx: usize,
        cfg: &CardViewConfig,
        tier: CardTier,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.rows.get(row_idx).cloned() else {
            return div().into_any_element();
        };
        match row {
            NewTabRow::GroupHeader {
                label,
                count,
                group_key,
                collapsed,
            } => render_group_header(&self.state, row_idx, &label, count, &group_key, collapsed, theme)
                .into_any_element(),
            NewTabRow::Item { item_index } => {
                self.render_item_card(row_idx, item_index, cfg, tier, theme, cx)
            }
            NewTabRow::FulltextHit { hit_index } => {
                self.render_fulltext_card(row_idx, hit_index, theme, cx)
            }
            NewTabRow::SemanticHit { hit_index } => {
                self.render_semantic_card(row_idx, hit_index, theme, cx)
            }
        }
    }

    fn render_item_card(
        &mut self,
        row_idx: usize,
        item_index: usize,
        cfg: &CardViewConfig,
        tier: CardTier,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let m = NewTabMetrics::new(cfg.density == CardDensity::Compact, theme.scale);
        let prepared = {
            let st = self.state.read(cx);
            st.items.get(item_index).map(|item| {
                let webpage = webpage_of(item);
                let tile = if matches!(cfg.tile, CardTileMode::Off) {
                    None
                } else {
                    resolve_card_tile(item, cfg.tile, webpage.as_deref())
                };
                let pdf_hint = if matches!(tile, Some(CardTile::Pdf { .. })) {
                    pdf_attachment_key_and_path(item)
                        .map(|(k, p)| (k.to_owned(), p.map(str::to_owned)))
                } else {
                    None
                };
                (item.clone(), webpage, tile, pdf_hint)
            })
        };
        let Some((item, webpage, tile, pdf_hint)) = prepared else {
            return div().w_full().into_any_element();
        };

        let mut pdf_img = None;
        if let Some((att_key, path_hint)) = pdf_hint {
            self.thumbs
                .request(&att_key, path_hint.as_deref(), m.tile_w, m.tile_h, &self.state, cx);
            pdf_img = self.thumbs.get(&att_key);
        }

        let row_h = card_row_height(&item, cfg, tier, &m);
        let title_str = if item.title.trim().is_empty() {
            zn_ui_theme::tr(zn_i18n::MsgId::ListUntitled).to_string()
        } else {
            item.title.clone()
        };
        let lang_opt = field_str(&item, "language");
        let lang_ref = lang_opt.as_deref();
        let title_dir = field_direction("title", None, lang_ref).resolve(&title_str);
        let title_display = if title_dir == Dir::Rtl {
            bidi_isolate(&title_str, Dir::Rtl)
        } else {
            title_str.clone()
        };

        let unread = cfg.show_unread && self.state.read(cx).is_key_unread_in_list(&item.key);
        let starred = cfg.show_star && is_starred(&item);
        let hover_card_bg = theme.glass.row_hover;
        let in_rail = tier != CardTier::Narrow;
        let show_host = matches!(tier, CardTier::Wide | CardTier::Spacious);

        // Tile (PDF preview / publisher plate) or item-type icon pill
        let tab_id_tile = self.tab_id.clone();
        let item_tile_clone = item.clone();
        let state_tile = self.state.clone();
        let tile_el = match tile {
            Some(CardTile::Pdf { .. }) => {
                let has_img = pdf_img.is_some();
                let inner = match pdf_img {
                    Some(arc_img) => img(ImageSource::Render(arc_img))
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .into_any_element(),
                    None => render_pdf_mini_placeholder(theme),
                };
                let tile_bg: Hsla = if has_img {
                    rgb(0xFFFFFF).into()
                } else {
                    mix_hsla(
                        theme.card,
                        if theme.dark { 0.04 } else { 0.55 },
                        rgb(0xFFFFFF).into(),
                    )
                };
                div()
                    .id(("new-tab-tile", row_idx))
                    .flex()
                    .flex_none()
                    .w(px(m.tile_w))
                    .h(px(m.tile_h))
                    .rounded(px(theme.radius_sm))
                    .overflow_hidden()
                    .bg(tile_bg)
                    .border_1()
                    .border_color(with_alpha(theme.foreground, 0.16))
                    .shadow(theme.sm_shadow())
                    .cursor_pointer()
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_tile.update(cx, |st, cx| {
                            open_primary_for_item(st, &item_tile_clone, item_index, &tab_id_tile, cx);
                        });
                    })
                    .child(inner)
                    .into_any_element()
            }
            Some(CardTile::Site {
                monogram,
                accent_rgb,
                ..
            }) => {
                let icon_sz = (m.tile_w - 4.0).clamp(32.0, 42.0);
                let mono_size = if monogram.chars().count() <= 1 {
                    15.0
                } else {
                    12.5
                };
                div()
                    .id(("new-tab-tile-site", row_idx))
                    .flex()
                    .flex_none()
                    .w(px(m.tile_w))
                    .h(px(m.tile_h))
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .size(px(icon_sz))
                            .items_center()
                            .justify_center()
                            .rounded(px(theme.radius_md))
                            .bg(rgb(accent_rgb))
                            .shadow(theme.sm_shadow())
                            .child(
                                div()
                                    .text_size(px(mono_size * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child(monogram),
                            ),
                    )
                    .into_any_element()
            }
            None => {
                let ic_name = if item.item_type == "note" {
                    "sticky-note"
                } else {
                    item_type_icon(&item.item_type)
                };
                let ic_fg = if item.item_type == "note" {
                    mix_hsla(theme.amber, 0.72, theme.foreground)
                } else if item.primary_attachment.is_some() {
                    theme.open_pill_fg
                } else {
                    theme.muted_foreground
                };
                div()
                    .flex()
                    .flex_none()
                    .size(px(m.tile_w.min(36.0)))
                    .mt(px(2.))
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .child(icon(ic_name, m.icon_sz, ic_fg))
                    .into_any_element()
            }
        };

        // Title + authors + venue/year line
        let mut head = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .font_family(theme.font_title.clone())
                    .text_size(px(m.title_font))
                    .line_height(px(m.title_lh))
                    .font_weight(if unread {
                        FontWeight::BOLD
                    } else {
                        FontWeight::SEMIBOLD
                    })
                    .text_color(theme.foreground)
                    .truncate()
                    .when(title_dir == Dir::Rtl, |d| d.text_right())
                    .child(title_display),
            );

        if has_authors(&item) {
            let auth = authors_text(&item);
            let auth_dir = field_direction("creator", None, lang_ref).resolve(&auth);
            let auth_disp = if auth_dir == Dir::Rtl {
                bidi_isolate(&auth, Dir::Rtl)
            } else {
                auth
            };
            head = head.child(
                div()
                    .mt(px(m.meta_mt))
                    .h(px(m.meta_lh))
                    .w_full()
                    .min_w_0()
                    .text_size(px(m.meta_font))
                    .line_height(px(m.meta_lh))
                    .text_color(with_alpha(theme.foreground, 0.72))
                    .truncate()
                    .when(auth_dir == Dir::Rtl, |d| d.text_right())
                    .child(auth_disp),
            );
        }

        let mut source_row = div()
            .mt(px(m.meta_mt))
            .h(px(m.meta_lh))
            .flex()
            .min_w_0()
            .items_center()
            .gap_x(px(4.))
            .overflow_hidden();
        let mut had_src = false;
        if cfg.show_venue
            && let Some(venue) = venue_of(&item)
        {
            let clipped = safe_truncate_chars(venue, 44);
            let vdir = field_direction("publicationTitle", None, lang_ref).resolve(&clipped);
            let vdisp = if vdir == Dir::Rtl {
                bidi_isolate(&clipped, Dir::Rtl)
            } else {
                clipped
            };
            source_row = source_row.child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(px(m.meta_font))
                    .line_height(px(m.meta_lh))
                    .text_color(theme.journal)
                    .whitespace_nowrap()
                    .when(vdir == Dir::Rtl, |d| d.text_right())
                    .child(vdisp),
            );
            had_src = true;
        }
        let type_lbl = item_type_label(&item.item_type).trim();
        if !type_lbl.is_empty() {
            if had_src {
                source_row = source_row.child(meta_sep(px(m.meta_font), theme));
            }
            source_row = source_row.child(
                div()
                    .flex_none()
                    .text_size(px(m.meta_font))
                    .line_height(px(m.meta_lh))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(bidi_isolate(type_lbl, Dir::Ltr)),
            );
            had_src = true;
        }
        if show_host
            && item.primary_attachment.is_none()
            && let Some(host) = webpage.as_deref().and_then(url_host)
        {
            if had_src {
                source_row = source_row.child(meta_sep(px(m.meta_font), theme));
            }
            source_row = source_row.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(m.meta_font))
                    .line_height(px(m.meta_lh))
                    .text_color(theme.muted_foreground)
                    .child(bidi_isolate(host, Dir::Ltr)),
            );
            had_src = true;
        }
        if let Some(year) = item.year
            && !in_rail
        {
            if had_src {
                source_row = source_row.child(meta_sep(px(m.meta_font), theme));
            }
            source_row = source_row.child(
                div()
                    .flex_none()
                    .text_size(px(m.meta_font))
                    .line_height(px(m.meta_lh))
                    .text_color(theme.muted_foreground)
                    .child(year.to_string()),
            );
            had_src = true;
        }
        if had_src {
            head = head.child(source_row);
        }

        // Right-side badges + primary/secondary launch buttons
        let (primary_label, primary_icon, primary_tint) = primary_action_look(&item);
        let state_pri = self.state.clone();
        let item_pri = item.clone();
        let tab_id_pri = self.tab_id.clone();
        let labeled_primary = tier != CardTier::Medium;
        let primary_btn = action_pill(
            ("new-tab-open-primary", row_idx),
            primary_icon,
            primary_label,
            primary_tint,
            labeled_primary,
            &m,
            theme,
            move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                state_pri.update(cx, |st, cx| {
                    open_primary_for_item(st, &item_pri, item_index, &tab_id_pri, cx);
                });
            },
        );

        let secondary_note_btn = (item_has_readable_attachment(&item) && item.note_count > 0).then(
            || {
                let state_note = self.state.clone();
                let parent_key = item.key.clone();
                let tab_id_note = self.tab_id.clone();
                let note_lbl = zn_ui_theme::tp(
                    zn_i18n::MsgId::ListNoteCount,
                    item.note_count,
                    &[("count", zn_i18n::Arg::Int(item.note_count))],
                );
                action_pill(
                    ("new-tab-open-note-chip", row_idx),
                    "sticky-note",
                    note_lbl,
                    PillTint::Amber,
                    tier == CardTier::Spacious || !in_rail,
                    &m,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_note.update(cx, |st, cx| {
                            open_child_note_for_item(st, &parent_key, &tab_id_note, cx);
                        });
                    },
                )
            },
        );

        let extra_atts = extra_attachments(&item);
        let show_mark_row = item.year.is_some()
            || starred
            || extra_atts > 0
            || (item.note_count > 0 && !item_has_readable_attachment(&item) && item.item_type != "note");
        let mark_row = show_mark_row.then(|| {
            let mut mr = div().flex().flex_none().items_center().gap(px(6.));
            if extra_atts > 0 {
                mr = mr.child(
                    div()
                        .flex()
                        .flex_none()
                        .h(px(m.tag_h))
                        .items_center()
                        .gap(px(3.))
                        .rounded(px(theme.radius_sm))
                        .border_1()
                        .border_color(theme.border_soft)
                        .bg(theme.muted)
                        .px(px(5.))
                        .child(icon("paperclip", 11., theme.muted_foreground))
                        .child(
                            div()
                                .text_size(px(m.tag_font))
                                .text_color(theme.muted_foreground)
                                .child(format_number(extra_atts)),
                        ),
                );
            }
            if item.note_count > 0 && !item_has_readable_attachment(&item) && item.item_type != "note"
            {
                mr = mr.child(
                    div()
                        .flex()
                        .flex_none()
                        .h(px(m.tag_h))
                        .items_center()
                        .gap(px(3.))
                        .rounded(px(theme.radius_sm))
                        .border_1()
                        .border_color(mix_hsla(theme.amber, 0.30, theme.card))
                        .bg(mix_hsla(theme.amber, 0.12, theme.card))
                        .px(px(5.))
                        .child(icon(
                            "sticky-note",
                            11.,
                            mix_hsla(theme.amber, 0.72, theme.foreground),
                        ))
                        .child(
                            div()
                                .text_size(px(m.tag_font))
                                .text_color(mix_hsla(theme.amber, 0.72, theme.foreground))
                                .child(format_number(item.note_count)),
                        ),
                );
            }
            if starred {
                mr = mr.child(icon("star", 12., theme.amber));
            }
            if in_rail
                && let Some(y) = item.year
            {
                mr = mr.child(
                    div()
                        .flex_none()
                        .text_size(px(11.8 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(y.to_string()),
                );
            }
            mr
        });

        let mut band = div()
            .flex()
            .w_full()
            .items_start()
            .gap(px(m.band_gap))
            .child(tile_el)
            .child(head);

        let mut primary_btn = Some(primary_btn);
        let mut secondary_note_btn = secondary_note_btn;
        let mut mark_row = mark_row;

        if in_rail {
            band = band.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .items_end()
                    .gap(px(5.))
                    .children(mark_row.take())
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .children(secondary_note_btn.take())
                            .children(primary_btn.take()),
                    ),
            );
        }

        let mut main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .child(band);

        if cfg.show_abstract
            && let Some(snippet) = abstract_snippet(&item)
        {
            let abs_dir = field_direction("abstractNote", None, lang_ref).resolve(&snippet);
            let abs_disp = if abs_dir == Dir::Rtl {
                bidi_isolate(&snippet, Dir::Rtl)
            } else {
                snippet
            };
            main = main.child(
                div()
                    .mt(px(m.abs_mt))
                    .h(px(m.abs_h))
                    .w_full()
                    .overflow_hidden()
                    .text_size(px(m.abs_font))
                    .line_height(px(m.abs_lh))
                    .text_color(theme.muted_foreground)
                    .when(abs_dir == Dir::Rtl, |d| d.text_right())
                    .child(abs_disp),
            );
        }

        if cfg.show_tags && has_visible_tags(&item) {
            let max_tags = match tier {
                CardTier::Narrow => 3,
                CardTier::Medium => 4,
                CardTier::Wide => 6,
                CardTier::Spacious => 8,
            };
            let tags = visible_tags(&item);
            let hidden = tags.len().saturating_sub(max_tags);
            let tag_colors = &self.state.read(cx).tag_colors;
            let mut tags_row = div()
                .mt(px(m.tags_mt))
                .h(px(m.tag_h))
                .flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(4.))
                .overflow_hidden();

            for (t_idx, tag_name) in tags.into_iter().take(max_tags).enumerate() {
                let color_opt = tag_colors
                    .get(tag_name)
                    .and_then(|tc| parse_hex_color(&tc.color));
                let (pill_bg, pill_border, pill_fg) = if let Some(c) = color_opt {
                    (
                        with_alpha(c, 0.14),
                        with_alpha(c, 0.30),
                        mix_hsla(c, 0.55, theme.foreground),
                    )
                } else {
                    (
                        with_alpha(theme.muted, 0.90),
                        theme.border_soft,
                        theme.muted_foreground,
                    )
                };
                let state_tag = self.state.clone();
                let tag_owned = tag_name.to_owned();
                let mut tag_el = div()
                    .id(SharedString::from(format!(
                        "new-tab-card-tag-{row_idx}-{t_idx}"
                    )))
                    .flex()
                    .flex_none()
                    .h(px(m.tag_h))
                    .max_w(px(140.))
                    .items_center()
                    .gap(px(4.))
                    .rounded_full()
                    .border_1()
                    .border_color(pill_border)
                    .bg(pill_bg)
                    .px(px(7.))
                    .cursor_pointer()
                    .tooltip(tag_tooltip(tag_name.to_owned()))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        let t = tag_owned.clone();
                        state_tag.update(cx, |st, cx| st.toggle_tag_filter(&t, cx));
                    });
                if let Some(c) = color_opt {
                    tag_el = tag_el.child(div().size(px(5.)).flex_none().rounded_full().bg(c));
                }
                tag_el = tag_el.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(m.tag_font))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pill_fg)
                        .child(auto_bidi(tag_name)),
                );
                tags_row = tags_row.child(tag_el);
            }
            if hidden > 0 {
                tags_row = tags_row.child(
                    div()
                        .flex_none()
                        .text_size(px(m.tag_font))
                        .text_color(theme.muted_foreground)
                        .child(format!("+{hidden}")),
                );
            }
            main = main.child(tags_row);
        }

        if !in_rail {
            let mut footer = div()
                .mt(px(m.foot_mt))
                .h(px(m.btn_h))
                .flex()
                .w_full()
                .items_center()
                .gap(px(6.));
            if let Some(btn) = primary_btn.take() {
                footer = footer.child(btn);
            }
            if let Some(note_btn) = secondary_note_btn.take() {
                footer = footer.child(note_btn);
            }
            footer = footer.child(div().flex_1().min_w_0());
            if let Some(mr) = mark_row.take() {
                footer = footer.child(mr);
            }
            main = main.child(footer);
        }

        let state_click = self.state.clone();
        let item_click = item.clone();
        let tab_id_click = self.tab_id.clone();
        let state_ctx = self.state.clone();
        let key_ctx = item.key.clone();

        let card = div()
            .id(("new-tab-card-item", row_idx))
            .debug_selector(move || format!("new-tab-card-item-{row_idx}"))
            .relative()
            .flex()
            .flex_1()
            .w_full()
            .items_start()
            .px(px(CARD_PX))
            .pt(px(m.pad_t))
            .pb(px(m.pad_b))
            .overflow_hidden()
            .cursor_pointer()
            .rounded(px(theme.radius_lg))
            .bg(theme.card_surface_bg())
            .border_1()
            .border_color(theme.card_surface_border(false))
            .hover(move |s| s.bg(hover_card_bg).border_color(theme.primary_line))
            .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                state_click.update(cx, |st, cx| {
                    open_primary_for_item(st, &item_click, item_index, &tab_id_click, cx);
                });
            })
            .on_mouse_down(
                MouseButton::Right,
                move |ev: &MouseDownEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_ctx.update(cx, |st, cx| {
                        let found = st
                            .items
                            .iter()
                            .enumerate()
                            .find(|(_, it)| it.key == key_ctx)
                            .map(|(i, it)| (i, it.clone()));
                        let Some((idx, item_ctx)) = found else {
                            return;
                        };
                        if !st.is_selected(&item_ctx.key) {
                            st.select_item(item_ctx.key.clone(), idx, false, false, cx);
                        }
                        let menu = item_context_menu(st, &item_ctx);
                        st.open_popup_menu(ev.position, 236., menu, cx);
                    });
                },
            )
            .child(glow_layer_rounded(theme, 10.))
            .when(unread, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(5.))
                        .left(px(4.))
                        .size(px(6.))
                        .rounded_full()
                        .bg(theme.primary),
                )
            })
            .child(main);

        div()
            .flex()
            .flex_col()
            .flex_none()
            .h(px(row_h))
            .w_full()
            .px(px(CARD_OUTER_PX))
            .pt(px(2.))
            .pb(px(2.))
            .overflow_hidden()
            .child(card)
            .into_any_element()
    }

    fn render_fulltext_card(
        &self,
        row_idx: usize,
        hit_index: usize,
        theme: &ThemeTokens,
        cx: &Context<Self>,
    ) -> AnyElement {
        let st = self.state.read(cx);
        let Some(hit) = st.fulltext_hits.get(hit_index) else {
            return div().w_full().into_any_element();
        };
        let query = st.filter_query.trim().to_owned();
        let title_str = if hit.title.trim().is_empty() {
            zn_ui_theme::tr(zn_i18n::MsgId::ListUntitled).to_string()
        } else {
            hit.title.clone()
        };

        let (raw_plain, raw_mark_ranges) = parse_snippet(&hit.snippet);
        let page_hint = hit
            .matched_page
            .map(|p| {
                zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderPageAbbr,
                    &[("page", zn_i18n::Arg::Int(p as i64))],
                )
                .to_string()
            })
            .or_else(|| extract_page_hint(&raw_plain));
        let page_idx = hit
            .matched_page
            .map(|p| p.saturating_sub(1) as usize)
            .unwrap_or_else(|| extract_page_index(&raw_plain));
        let (truncated_plain, mark_ranges) =
            truncate_snippet_preserving_ranges(&raw_plain, raw_mark_ranges, 380);
        let query_ranges = find_query_highlight_ranges(&truncated_plain, &query);
        let mut combined = mark_ranges;
        combined.extend(query_ranges);
        let merged = merge_ranges(combined);
        let match_count = merged.len();
        let (plain, shifted_ranges, snippet_rtl) =
            isolate_styled_snippet(truncated_plain, merged);

        let match_bg = mix_hsla(theme.amber, 0.34, theme.card);
        let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = shifted_ranges
            .into_iter()
            .map(|r| {
                (
                    r,
                    HighlightStyle {
                        background_color: Some(match_bg),
                        font_weight: Some(FontWeight::SEMIBOLD),
                        ..Default::default()
                    },
                )
            })
            .collect();

        let matched_sources: Vec<(&'static str, SharedString)> = hit
            .matched_in
            .iter()
            .map(|m| {
                let s = format!("{m:?}").to_ascii_lowercase();
                if s.contains("fulltext") || s.contains("full_text") || s.contains("pdf") {
                    ("file-text", zn_ui_theme::tr(zn_i18n::MsgId::ListFulltextPdfSource))
                } else if s.contains("note") {
                    ("sticky-note", zn_ui_theme::tr(zn_i18n::MsgId::ColNotes))
                } else if s.contains("title") {
                    ("book-open", zn_ui_theme::tr(zn_i18n::MsgId::ColTitle))
                } else {
                    ("tag", zn_ui_theme::tr(zn_i18n::MsgId::ListFulltextMetadataSource))
                }
            })
            .collect();

        let mut meta = hit.creators_summary.clone();
        if let Some(y) = hit.year {
            if !meta.is_empty() {
                meta.push(' ');
            }
            meta.push_str(&format!("({y})"));
        }

        let state_click = self.state.clone();
        let hit_click = hit.clone();
        let query_click = query.clone();
        let tab_id_click = self.tab_id.clone();

        let state_open = self.state.clone();
        let hit_open = hit.clone();
        let query_open = query.clone();
        let tab_id_open = self.tab_id.clone();

        let title_rtl = is_rtl(&title_str);
        let hover_bg = theme.glass.row_hover;
        let open_bg = mix_hsla(theme.orange, 0.11, theme.card);
        let open_border = mix_hsla(theme.orange, 0.32, theme.card);
        let open_fg = theme.open_pill_fg;
        let open_hover = mix_hsla(theme.orange, 0.18, theme.card);

        let mut header_row = div()
            .flex()
            .w_full()
            .items_start()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(theme.font_title.clone())
                    .text_size(px(14.8 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .truncate()
                    .when(title_rtl, |d| d.text_right())
                    .child(auto_bidi(&title_str)),
            );

        let mut right = div().flex().flex_none().items_center().gap(px(6.));
        if match_count > 0 {
            right = right.child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(theme.fixed_height(22.)))
                    .items_center()
                    .rounded_full()
                    .bg(theme.primary_soft)
                    .border_1()
                    .border_color(with_alpha(theme.primary, 0.24))
                    .px(px(8.))
                    .child(
                        div()
                            .text_size(px(10.8 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.primary_deep)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tp(
                                zn_i18n::MsgId::ListMatchCount,
                                match_count as i64,
                                &[("count", zn_i18n::Arg::Int(match_count as i64))],
                            )),
                    ),
            );
        }
        right = right.child(pressable(
            div()
                .id(("new-tab-ft-open", row_idx))
                .flex()
                .flex_none()
                .h(px(theme.fixed_height(24.)))
                .items_center()
                .gap(px(5.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(open_border)
                .bg(open_bg)
                .px(px(9.))
                .cursor_pointer()
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_open.update(cx, |st, cx| {
                        open_fulltext_hit(st, &hit_open, page_idx, &query_open, &tab_id_open, cx);
                    });
                })
                .child(icon("file-text", 13., open_fg))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(open_fg)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ItemMenuOpen)),
                ),
            theme,
            open_hover,
            true,
        ));
        header_row = header_row.child(right);

        let mut meta_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .mt(px(2.));
        if !meta.is_empty() {
            meta_row = meta_row.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .when(is_rtl(&meta), |d| d.text_right())
                    .child(auto_bidi(&meta)),
            );
        }
        for (ic_name, source_lbl) in matched_sources {
            meta_row = meta_row.child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(theme.fixed_height(18.)))
                    .items_center()
                    .gap(px(4.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(7.))
                    .child(icon(ic_name, 11., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(source_lbl),
                    ),
            );
        }
        if let Some(page_lbl) = page_hint {
            meta_row = meta_row.child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(theme.fixed_height(18.)))
                    .items_center()
                    .rounded_full()
                    .bg(with_alpha(theme.primary, 0.10))
                    .px(px(7.))
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .whitespace_nowrap()
                            .child(page_lbl),
                    ),
            );
        }

        let card = div()
            .id(("new-tab-ft-card", row_idx))
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .gap(px(4.))
            .rounded(px(theme.radius_lg))
            .px(px(14.))
            .py(px(10.))
            .cursor_pointer()
            .bg(theme.card_surface_bg())
            .border_1()
            .border_color(theme.card_surface_border(false))
            .hover(move |s| s.bg(hover_bg).border_color(theme.primary_line))
            .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                state_click.update(cx, |st, cx| {
                    open_fulltext_hit(st, &hit_click, page_idx, &query_click, &tab_id_click, cx);
                });
            })
            .child(header_row)
            .child(meta_row)
            .child(
                div()
                    .mt(px(3.))
                    .rounded(px(theme.radius_md))
                    .bg(with_alpha(theme.muted, 0.35))
                    .px(px(10.))
                    .py(px(7.))
                    .text_size(px(12.2 * theme.scale))
                    .line_height(px(18. * theme.scale))
                    .text_color(theme.foreground)
                    .when(snippet_rtl, |d| d.text_right())
                    .child(StyledText::new(plain).with_highlights(highlights)),
            );

        div()
            .w_full()
            .px(px(CARD_OUTER_PX))
            .py(px(2.))
            .child(card)
            .into_any_element()
    }

    fn render_semantic_card(
        &self,
        row_idx: usize,
        hit_index: usize,
        theme: &ThemeTokens,
        cx: &Context<Self>,
    ) -> AnyElement {
        let st = self.state.read(cx);
        let Some(hit) = st.hybrid_search_hits.get(hit_index) else {
            return div().w_full().into_any_element();
        };
        let query = st.filter_query.trim().to_owned();
        let title_str = if hit.title.trim().is_empty() {
            zn_ui_theme::tr(zn_i18n::MsgId::ListUntitled).to_string()
        } else {
            hit.title.clone()
        };

        let rel = if hit.relevance.is_finite() {
            hit.relevance.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let rel_pct = (rel * 100.0).round() as u32;
        let (badge_icon, badge_label, badge_accent) =
            match (hit.lexical_rank.is_some(), hit.semantic_score.is_some()) {
                (true, true) => ("sparkles", zn_ui_theme::tr(zn_i18n::MsgId::ListSemanticKeywordHybrid), true),
                (false, true) => ("sparkles", zn_ui_theme::tr(zn_i18n::MsgId::ListCompactSemantic), true),
                _ => ("search", zn_ui_theme::tr(zn_i18n::MsgId::ListSemanticKeyword), false),
            };
        let page_hint = hit.matched_page.map(|p| {
            zn_ui_theme::tf(
                zn_i18n::MsgId::ReaderPageAbbr,
                &[("page", zn_i18n::Arg::Int(p as i64))],
            )
            .to_string()
        });
        let page_idx = hit
            .matched_page
            .map(|p| p.saturating_sub(1) as usize)
            .unwrap_or(0);

        let match_bg = mix_hsla(theme.amber, 0.34, theme.card);
        let snippet_block = if !hit.snippet.trim().is_empty() {
            let (raw_plain, raw_mark_ranges) = parse_snippet(&hit.snippet);
            let (truncated_plain, mark_ranges) =
                truncate_snippet_preserving_ranges(&raw_plain, raw_mark_ranges, 380);
            let query_ranges = find_query_highlight_ranges(&truncated_plain, &query);
            let mut combined = mark_ranges;
            combined.extend(query_ranges);
            let merged = merge_ranges(combined);
            let (plain, shifted_ranges, snippet_rtl) =
                isolate_styled_snippet(truncated_plain, merged);
            let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = shifted_ranges
                .into_iter()
                .map(|r| {
                    (
                        r,
                        HighlightStyle {
                            background_color: Some(match_bg),
                            font_weight: Some(FontWeight::SEMIBOLD),
                            ..Default::default()
                        },
                    )
                })
                .collect();
            Some((plain, highlights, snippet_rtl))
        } else {
            None
        };

        let mut meta = hit.creators_summary.clone();
        if let Some(y) = hit.year {
            if !meta.is_empty() {
                meta.push(' ');
            }
            meta.push_str(&format!("({y})"));
        }

        let state_click = self.state.clone();
        let key_click = hit.key.clone();
        let att_click = hit.matched_attachment_key.clone();
        let title_click = title_str.clone();
        let query_click = query.clone();
        let tab_id_click = self.tab_id.clone();

        let state_open = self.state.clone();
        let key_open = hit.key.clone();
        let att_open = hit.matched_attachment_key.clone();
        let title_open = title_str.clone();
        let query_open = query.clone();
        let tab_id_open = self.tab_id.clone();

        let title_rtl = is_rtl(&title_str);
        let hover_bg = theme.glass.row_hover;
        let open_bg = mix_hsla(theme.orange, 0.11, theme.card);
        let open_border = mix_hsla(theme.orange, 0.32, theme.card);
        let open_fg = theme.open_pill_fg;
        let open_hover = mix_hsla(theme.orange, 0.18, theme.card);

        let right = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(theme.fixed_height(22.)))
                    .items_center()
                    .rounded_full()
                    .bg(theme.primary_soft)
                    .border_1()
                    .border_color(with_alpha(theme.primary, 0.24))
                    .px(px(8.))
                    .child(
                        div()
                            .text_size(px(10.8 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.primary_deep)
                            .whitespace_nowrap()
                            .child(format!("{rel_pct}%")),
                    ),
            )
            .child(pressable(
                div()
                    .id(("new-tab-sem-open", row_idx))
                    .flex()
                    .flex_none()
                    .h(px(theme.fixed_height(24.)))
                    .items_center()
                    .gap(px(5.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(open_border)
                    .bg(open_bg)
                    .px(px(9.))
                    .cursor_pointer()
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_open.update(cx, |st, cx| {
                            open_semantic_hit(
                                st,
                                &key_open,
                                att_open.as_deref(),
                                &title_open,
                                page_idx,
                                &query_open,
                                &tab_id_open,
                                cx,
                            );
                        });
                    })
                    .child(icon("file-text", 13., open_fg))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(open_fg)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ItemMenuOpen)),
                    ),
                theme,
                open_hover,
                true,
            ));

        let header_row = div()
            .flex()
            .w_full()
            .items_start()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(theme.font_title.clone())
                    .text_size(px(14.8 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .truncate()
                    .when(title_rtl, |d| d.text_right())
                    .child(auto_bidi(&title_str)),
            )
            .child(right);

        let mut meta_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .mt(px(2.));
        if !meta.is_empty() {
            meta_row = meta_row.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .when(is_rtl(&meta), |d| d.text_right())
                    .child(auto_bidi(&meta)),
            );
        }
        meta_row = meta_row.child(
            div()
                .flex()
                .flex_none()
                .h(px(theme.fixed_height(18.)))
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .border_1()
                .border_color(if badge_accent {
                    with_alpha(theme.primary, 0.24)
                } else {
                    theme.border
                })
                .bg(if badge_accent {
                    theme.primary_soft
                } else {
                    theme.muted
                })
                .px(px(7.))
                .child(icon(
                    badge_icon,
                    11.,
                    if badge_accent {
                        theme.primary_deep
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if badge_accent {
                            theme.primary_deep
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(badge_label),
                ),
        );
        if let Some(page_lbl) = page_hint {
            meta_row = meta_row.child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(theme.fixed_height(18.)))
                    .items_center()
                    .rounded_full()
                    .bg(with_alpha(theme.primary, 0.10))
                    .px(px(7.))
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .whitespace_nowrap()
                            .child(page_lbl),
                    ),
            );
        }

        let mut card = div()
            .id(("new-tab-sem-card", row_idx))
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .gap(px(4.))
            .rounded(px(theme.radius_lg))
            .px(px(14.))
            .py(px(10.))
            .cursor_pointer()
            .bg(theme.card_surface_bg())
            .border_1()
            .border_color(theme.card_surface_border(false))
            .hover(move |s| s.bg(hover_bg).border_color(theme.primary_line))
            .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                state_click.update(cx, |st, cx| {
                    open_semantic_hit(
                        st,
                        &key_click,
                        att_click.as_deref(),
                        &title_click,
                        page_idx,
                        &query_click,
                        &tab_id_click,
                        cx,
                    );
                });
            })
            .child(header_row)
            .child(meta_row);

        if let Some((plain, highlights, snippet_rtl)) = snippet_block {
            card = card.child(
                div()
                    .mt(px(3.))
                    .rounded(px(theme.radius_md))
                    .bg(with_alpha(theme.muted, 0.35))
                    .px(px(10.))
                    .py(px(7.))
                    .text_size(px(12.2 * theme.scale))
                    .line_height(px(18. * theme.scale))
                    .text_color(theme.foreground)
                    .when(snippet_rtl, |d| d.text_right())
                    .child(StyledText::new(plain).with_highlights(highlights)),
            );
        }

        div()
            .w_full()
            .px(px(CARD_OUTER_PX))
            .py(px(2.))
            .child(card)
            .into_any_element()
    }

    fn render_empty_state(
        &self,
        query: &str,
        has_any_filter: bool,
        in_fulltext: bool,
        in_semantic: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let trimmed = query.trim();
        let title_text = if in_semantic && !trimmed.is_empty() {
            zn_ui_theme::tf(
                zn_i18n::MsgId::NewTabNoSemanticMatchesFor,
                &[("query", zn_i18n::Arg::Text(trimmed))],
            )
        } else if in_fulltext && !trimmed.is_empty() {
            zn_ui_theme::tf(
                zn_i18n::MsgId::NewTabNoFulltextMatchesFor,
                &[("query", zn_i18n::Arg::Text(trimmed))],
            )
        } else if !trimmed.is_empty() {
            zn_ui_theme::tf(
                zn_i18n::MsgId::NewTabNoMatchesFor,
                &[("query", zn_i18n::Arg::Text(trimmed))],
            )
        } else {
            match self.scope {
                ScopeFilter::All => zn_ui_theme::tr(zn_i18n::MsgId::NewTabEmptyView),
                ScopeFilter::Pdfs => zn_ui_theme::tr(zn_i18n::MsgId::NewTabEmptyPdfs),
                ScopeFilter::Notes => zn_ui_theme::tr(zn_i18n::MsgId::NewTabEmptyNotes),
            }
        };
        let subtitle_text = if !trimmed.is_empty() {
            zn_ui_theme::tr(zn_i18n::MsgId::NewTabEmptyQueryHint)
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::NewTabEmptyDefaultHint)
        };
        let create_label = if !trimmed.is_empty() {
            let truncated = safe_truncate_chars(trimmed, 36);
            zn_ui_theme::tf(
                zn_i18n::MsgId::NewTabCreateNoteTitled,
                &[("title", zn_i18n::Arg::Text(&truncated))],
            )
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::MenuNewNote)
        };
        let note_title = (!trimmed.is_empty()).then(|| trimmed.to_owned());

        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(
                button(
                    "new-tab-empty-create-note",
                    create_label,
                    Some("plus"),
                    ButtonVariant::Primary,
                    32.,
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.create_note(note_title.clone(), cx);
                })),
            );

        if has_any_filter {
            actions = actions.child(
                button(
                    "new-tab-empty-clear-filters",
                    zn_ui_theme::tr(zn_i18n::MsgId::NewTabClearFilters),
                    Some("x"),
                    ButtonVariant::Outline,
                    32.,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.clear_all_filters(cx);
                })),
            );
        }

        actions = actions.child(
            button(
                "new-tab-empty-open-library",
                zn_ui_theme::tr(zn_i18n::MsgId::NewTabOpenLibrary),
                Some("library"),
                ButtonVariant::Ghost,
                32.,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                let tab_id = this.tab_id.clone();
                this.state.update(cx, |st, cx| {
                    st.close_new_tab(&tab_id, cx);
                });
            })),
        );

        div()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .justify_center()
            .p(px(28.))
            .child(
                div()
                    .w_full()
                    .max_w(px(500.))
                    .rounded(px(theme.radius_panel))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.card_surface_bg())
                    .px(px(24.))
                    .py(px(28.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .size(px(40.))
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(theme.muted)
                            .child(icon("search", 18., theme.muted_foreground)),
                    )
                    .child(
                        div()
                            .text_size(px(15. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .text_center()
                            .child(title_text),
                    )
                    .child(
                        div()
                            .text_size(px(12.8 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .text_center()
                            .child(subtitle_text),
                    )
                    .child(div().mt(px(6.)).child(actions)),
            )
            .into_any_element()
    }
}

impl Render for NewTabView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}

#[derive(Clone, Copy)]
enum PillTint {
    Orange,
    Amber,
    Neutral,
}

#[allow(clippy::too_many_arguments)]
fn action_pill(
    id: impl Into<gpui::ElementId>,
    icon_name: &'static str,
    label: impl Into<SharedString>,
    tint: PillTint,
    show_label: bool,
    m: &NewTabMetrics,
    theme: &ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (bg, border, fg, hover_bg) = match tint {
        PillTint::Orange => (
            mix_hsla(theme.orange, 0.11, theme.card),
            mix_hsla(theme.orange, 0.32, theme.card),
            theme.open_pill_fg,
            mix_hsla(theme.orange, 0.18, theme.card),
        ),
        PillTint::Amber => (
            mix_hsla(theme.amber, 0.12, theme.card),
            mix_hsla(theme.amber, 0.34, theme.card),
            mix_hsla(theme.amber, 0.72, theme.foreground),
            mix_hsla(theme.amber, 0.20, theme.card),
        ),
        PillTint::Neutral => (
            theme.card,
            theme.border,
            with_alpha(theme.foreground, 0.85),
            theme.accent,
        ),
    };
    let label_ss: SharedString = label.into();
    let tip = label_ss.clone();
    let mut el = div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(m.btn_h))
        .items_center()
        .justify_center()
        .gap(px(5.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(border)
        .bg(bg)
        .when(show_label, |d| d.px(px(if m.compact { 8. } else { 10. })))
        .when(!show_label, |d| d.w(px(m.btn_h)).tooltip(tag_tooltip(tip)))
        .cursor_pointer()
        .on_click(on_click)
        .child(icon(icon_name, if m.compact { 13. } else { 14. }, fg));
    if show_label {
        el = el.child(
            div()
                .text_size(px(11.8 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .whitespace_nowrap()
                .child(label_ss),
        );
    }
    pressable(el, theme, hover_bg, true)
}

fn primary_action_look(item: &ItemSummary) -> (SharedString, &'static str, PillTint) {
    if item.item_type == "note" {
        return (zn_ui_theme::tr(zn_i18n::MsgId::NewTabOpenNote), "file-pen", PillTint::Amber);
    }
    if let Some(ref pa) = item.primary_attachment {
        return (
            open_label(&pa.content_type),
            open_icon(&pa.content_type),
            PillTint::Orange,
        );
    }
    if item.item_type == "attachment" {
        let ct = field_str(item, "contentType").unwrap_or_default();
        return (open_label(&ct), open_icon(&ct), PillTint::Orange);
    }
    if item.note_count > 0 {
        return (zn_ui_theme::tr(zn_i18n::MsgId::NewTabOpenNote), "file-pen", PillTint::Amber);
    }
    (zn_ui_theme::tr(zn_i18n::MsgId::NewTabOpenInLibrary), "arrow-right", PillTint::Neutral)
}

fn open_primary_for_item(
    st: &mut AppState,
    item: &ItemSummary,
    item_index: usize,
    tab_id: &str,
    cx: &mut Context<AppState>,
) {
    let title = if item.title.trim().is_empty() {
        "(untitled)"
    } else {
        item.title.as_str()
    };

    if item.item_type == "note" {
        st.open_note_tab(&item.key, title, None, Some(tab_id), cx);
        return;
    }

    if let Some(main) = st.main_file_to_open(item) {
        st.open_attachment_replacing_new_tab(&main, title, &item.key, tab_id, cx);
        return;
    }

    if item.item_type == "attachment" {
        st.open_attachment_replacing_new_tab(&item.key, title, &item.key, tab_id, cx);
        return;
    }

    if item.note_count > 0 && open_child_note_for_item(st, &item.key, tab_id, cx) {
        return;
    }

    st.select_item(item.key.clone(), item_index, false, false, cx);
    st.close_new_tab(tab_id, cx);
}

fn open_child_note_for_item(
    st: &mut AppState,
    parent_key: &str,
    tab_id: &str,
    cx: &mut Context<AppState>,
) -> bool {
    if let Some((note_key, note_title)) = st
        .item_children
        .get(parent_key)
        .and_then(|kids| {
            kids.iter()
                .find(|c| c.item_type == "note")
                .map(|c| (c.key.clone(), c.title.clone()))
        })
    {
        st.open_note_tab(&note_key, &note_title, Some(parent_key.to_owned()), Some(tab_id), cx);
        return true;
    }

    if let Some((note_key, note_title)) = st
        .selected_detail
        .as_ref()
        .filter(|d| d.data.get("key").and_then(Value::as_str) == Some(parent_key))
        .and_then(|d| {
            d.children
                .iter()
                .find(|c| c.item_type == "note")
                .map(|c| (c.key.clone(), c.title.clone()))
        })
    {
        st.open_note_tab(&note_key, &note_title, Some(parent_key.to_owned()), Some(tab_id), cx);
        return true;
    }

    let (_, notes) = st.list_recent_pdfs_and_notes("", NOTE_LOOKUP_LIMIT);
    if let Some(note) = notes
        .into_iter()
        .find(|n| n.parent_key.as_deref() == Some(parent_key))
    {
        st.open_note_tab(
            &note.note_key,
            &note.title,
            note.parent_key,
            Some(tab_id),
            cx,
        );
        return true;
    }

    false
}

#[allow(clippy::too_many_arguments)]
fn open_semantic_hit(
    st: &mut AppState,
    item_key: &str,
    matched_attachment_key: Option<&str>,
    title: &str,
    page_idx: usize,
    query: &str,
    tab_id: &str,
    cx: &mut Context<AppState>,
) {
    let hit_title = if title.trim().is_empty() {
        "(untitled)"
    } else {
        title
    };
    let q_opt = (!query.trim().is_empty()).then(|| query.trim().to_owned());
    st.pending_reader_jump = Some((item_key.to_owned(), page_idx, q_opt));

    if let Some(att_key) = matched_attachment_key.filter(|k| !k.is_empty()) {
        st.open_attachment_replacing_new_tab(att_key, hit_title, item_key, tab_id, cx);
        return;
    }

    if let Some(att_key) = st.main_file_of(item_key) {
        st.open_attachment_replacing_new_tab(&att_key, hit_title, item_key, tab_id, cx);
        return;
    }

    if let Some(att_key) = st.item_children.get(item_key).and_then(|kids| {
        primary_attachment(kids)
            .or_else(|| kids.iter().find(|c| c.item_type == "attachment"))
            .map(|c| c.key.clone())
    }) {
        st.open_attachment_replacing_new_tab(&att_key, hit_title, item_key, tab_id, cx);
        return;
    }

    if let Some((note_key, note_title)) = st.item_children.get(item_key).and_then(|kids| {
        kids.iter()
            .find(|c| c.item_type == "note")
            .map(|c| (c.key.clone(), c.title.clone()))
    }) {
        st.open_note_tab(
            &note_key,
            &note_title,
            Some(item_key.to_owned()),
            Some(tab_id),
            cx,
        );
        return;
    }

    let (pdfs, notes) = st.list_recent_pdfs_and_notes("", NOTE_LOOKUP_LIMIT);
    if let Some(pdf) = pdfs
        .into_iter()
        .find(|p| p.item_key == item_key || p.att_key == item_key)
    {
        st.open_attachment_replacing_new_tab(&pdf.att_key, &pdf.title, &pdf.item_key, tab_id, cx);
        return;
    }
    if let Some(note) = notes
        .into_iter()
        .find(|n| n.note_key == item_key || n.parent_key.as_deref() == Some(item_key))
    {
        st.open_note_tab(
            &note.note_key,
            &note.title,
            note.parent_key,
            Some(tab_id),
            cx,
        );
        return;
    }

    let idx = st.items.iter().position(|i| i.key == item_key).unwrap_or(0);
    st.select_item(item_key.to_owned(), idx, false, false, cx);
    st.close_new_tab(tab_id, cx);
}

fn open_fulltext_hit(
    st: &mut AppState,
    hit: &SearchHit,
    page_idx: usize,
    query: &str,
    tab_id: &str,
    cx: &mut Context<AppState>,
) {
    let hit_title = if hit.title.trim().is_empty() {
        "(untitled)"
    } else {
        hit.title.as_str()
    };
    let q_opt = (!query.trim().is_empty()).then(|| query.trim().to_owned());
    st.pending_reader_jump = Some((hit.key.clone(), page_idx, q_opt));

    if let Some(att_key) = hit
        .matched_attachment_key
        .as_deref()
        .filter(|k| !k.is_empty())
    {
        st.open_attachment_replacing_new_tab(att_key, hit_title, &hit.key, tab_id, cx);
        return;
    }

    if let Some(att_key) = st.main_file_of(&hit.key) {
        st.open_attachment_replacing_new_tab(&att_key, hit_title, &hit.key, tab_id, cx);
        return;
    }

    if let Some(att_key) = st.item_children.get(&hit.key).and_then(|kids| {
        primary_attachment(kids)
            .or_else(|| kids.iter().find(|c| c.item_type == "attachment"))
            .map(|c| c.key.clone())
    }) {
        st.open_attachment_replacing_new_tab(&att_key, hit_title, &hit.key, tab_id, cx);
        return;
    }

    if let Some((note_key, note_title)) = st.item_children.get(&hit.key).and_then(|kids| {
        kids.iter()
            .find(|c| c.item_type == "note")
            .map(|c| (c.key.clone(), c.title.clone()))
    }) {
        st.open_note_tab(&note_key, &note_title, Some(hit.key.clone()), Some(tab_id), cx);
        return;
    }

    let (pdfs, notes) = st.list_recent_pdfs_and_notes("", NOTE_LOOKUP_LIMIT);
    if let Some(pdf) = pdfs
        .into_iter()
        .find(|p| p.item_key == hit.key || p.att_key == hit.key)
    {
        st.open_attachment_replacing_new_tab(&pdf.att_key, &pdf.title, &pdf.item_key, tab_id, cx);
        return;
    }
    if let Some(note) = notes
        .into_iter()
        .find(|n| n.note_key == hit.key || n.parent_key.as_deref() == Some(hit.key.as_str()))
    {
        st.open_note_tab(
            &note.note_key,
            &note.title,
            note.parent_key,
            Some(tab_id),
            cx,
        );
        return;
    }

    let idx = st.items.iter().position(|i| i.key == hit.key).unwrap_or(0);
    st.select_item(hit.key.clone(), idx, false, false, cx);
    st.close_new_tab(tab_id, cx);
}

fn render_group_header(
    state: &Entity<AppState>,
    row_idx: usize,
    label: &str,
    count: i64,
    group_key: &str,
    collapsed: bool,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let state_c = state.clone();
    let gkey = group_key.to_owned();
    let head_bg = theme.section_header_bg();
    let hover_bg = theme.section_header_hover();
    let (pad_top, pad_bottom) = group_header_padding(theme.scale);

    div()
        .flex()
        .flex_col()
        .flex_none()
        .h(px(CARD_HEADER_H))
        .w_full()
        .justify_center()
        .child(
            div()
                .id(("new-tab-group-hdr", row_idx))
                .flex()
                .flex_none()
                .w_full()
                .items_center()
                .gap(px(8.))
                .border_t_1()
                .border_b_1()
                .border_color(theme.section_header_border())
                .bg(head_bg)
                .px(px(18.))
                .pt(px(pad_top.min(8.0)))
                .pb(px(pad_bottom.min(8.0)))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_c.update(cx, |st, cx| {
                        if st.collapsed_groups.contains(&gkey) {
                            st.collapsed_groups.remove(&gkey);
                        } else {
                            st.collapsed_groups.insert(gkey.clone());
                        }
                        st.bump_items_revision();
                        cx.notify();
                    });
                })
                .child(
                    div()
                        .font_family(theme.font_title.clone())
                        .text_size(px(15.2 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.primary_deep)
                        .whitespace_nowrap()
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .rounded_full()
                        .bg(with_alpha(theme.primary, 0.10))
                        .px(px(8.))
                        .py(px(1.))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary)
                                .whitespace_nowrap()
                                .child(format_number(count)),
                        ),
                )
                .child(div().flex_1())
                .child(icon(
                    if collapsed {
                        "chevron-right"
                    } else {
                        "chevron-down"
                    },
                    15.,
                    theme.muted_foreground,
                )),
        )
}

fn render_pdf_mini_placeholder(theme: &ThemeTokens) -> AnyElement {
    let line_col = with_alpha(theme.foreground, if theme.dark { 0.14 } else { 0.12 });
    let badge_fg = theme.open_pill_fg;
    div()
        .size_full()
        .flex()
        .flex_col()
        .justify_between()
        .p(px(5.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(div().h(px(2.5)).w_full().rounded_full().bg(line_col))
                .child(div().h(px(2.0)).w(px(24.)).rounded_full().bg(line_col))
                .child(div().h(px(2.0)).w(px(18.)).rounded_full().bg(line_col)),
        )
        .child(
            div()
                .text_size(px(7.5 * theme.scale))
                .font_weight(FontWeight::BOLD)
                .text_color(badge_fg)
                .child("PDF"),
        )
        .into_any_element()
}

fn meta_sep(size: Pixels, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .flex_none()
        .text_size(size)
        .text_color(theme.muted_foreground)
        .child("·")
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use gpui::{AppContext as _, TestAppContext};
    use zn_ui_state::ActiveTab;

    use super::*;

    /// The library lists none of the items here, so the main file comes from the files that are already read.
    #[gpui::test]
    fn a_hit_opens_the_main_file_and_not_the_oldest_one(cx: &mut TestAppContext) {
        let file = |key: &str, content_type: &str| zn_ui_state::ChildSummary {
            key: key.to_owned(),
            item_type: "attachment".to_owned(),
            title: key.to_owned(),
            content_type: Some(content_type.to_owned()),
            link_mode: Some("imported_file".to_owned()),
            has_file: true,
            annotation_count: 0,
            agent_file: false,
        };
        for fulltext in [false, true] {
            let mut app = AppState::open(None, true).expect("demo state");
            app.items = Default::default();
            app.item_children.insert(
                "ARTICLE1".to_owned(),
                vec![file("WEBPAGE1", "text/html"), file("MAINPDF1", "application/pdf")],
            );
            let state = cx.new(|_| app);
            state.update(cx, |st, cx| {
                if fulltext {
                    let hit = SearchHit {
                        key: "ARTICLE1".to_owned(),
                        title: "An article".to_owned(),
                        creators_summary: String::new(),
                        year: None,
                        snippet: String::new(),
                        matched_in: Vec::new(),
                        rank: 0.0,
                        matched_attachment_key: None,
                        matched_page: None,
                    };
                    open_fulltext_hit(st, &hit, 0, "", "tab", cx);
                } else {
                    open_semantic_hit(st, "ARTICLE1", None, "An article", 0, "", "tab", cx);
                }
                assert_eq!(st.active_tab, ActiveTab::Reader("MAINPDF1".to_owned()), "fulltext: {fulltext}");
            });
        }
    }
}
