use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use gpui::{
    div, list, px, AnyElement, AnyView, App, AppContext, ClickEvent, ClickTiming, Context, Div,
    Entity, FocusHandle, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, Pixels, Point, Render, Role, SharedString,
    StatefulInteractiveElement, Styled, Window,
};
use serde_json::Value;
use zn_i18n::MsgId;
use zn_ui_state::{
    AppState, CardDensity, CardTileMode, CardViewConfig, ChildOrder, ChildSummary, CitationCopy,
    DragItemsPayload, ItemSummary, LibraryView, MenuAction, ViewMode,
};
use zn_ui_theme::bidi::{bidi_isolate, field_direction, safe_truncate_chars, Dir};
use zn_ui_theme::{
    elastic_listener, focus_ring_shadows, format_number, glow_layer_rounded, icon,
    inertia_listener, item_type_icon, item_type_label, list_checkbox, localized_item_type_label,
    main_file_label, mix_hsla, parse_hex_color, pressable, stretch_layer, tr, with_alpha, DirExt,
    LogicalStyled, ScrollEdges, ThemeTokens, WhenExt,
};

use crate::a11y::{row_name, RowClick};
use crate::card_thumbs::{pdf_attachment_key, render_card_tile, resolve_card_tile, CardTile};
use crate::drag::{build_row_drag_payload, DragGhostView, MultiDragArm};
use crate::groups::{
    authors_text, child_label, child_look, extra_attachments, field_str,
    is_regular, is_starred, needs_full_text, open_icon, open_label, webpage_of,
    STAR_TAG,
};
use crate::menus::{item_context_menu, localized_column_label};
use crate::open::{open_child, open_item_in_place, open_note_of};
use crate::rows::{build_rows, ListRow};
use crate::ItemsPaneView;
use zn_ui_state::backend::is_plugin_column_id;
use zn_ui_state::backend::tag_columns::tag_of_column;

/// Vertical padding `(top, bottom)` of a group header row; always equal so content is centred.
pub(crate) fn group_header_padding(_scale: f32) -> (f32, f32) {
    (10.0, 10.0)
}

/// Responsive layout of a card, picked from the list pane's width before the UI scale.
/// - `Narrow`: the title block sits beside the tile; actions and the mark row (chips, star,
///   year) move to a footer row under the body.
/// - `Medium`: the mark row and icon-only actions sit in a right rail.
/// - `Wide`: as `Medium`, with the primary action labelled.
/// - `Spacious`: as `Wide`, with every action labelled.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CardTier {
    Narrow,
    Medium,
    Wide,
    Spacious,
}

impl CardTier {
    pub(crate) fn of(pane_w: f32, scale: f32) -> Self {
        // Not measured yet: lay out as Wide, so the first frame does not flash the narrow layout.
        if pane_w.is_nan() || pane_w <= 0.0 {
            return Self::Wide;
        }
        let logical = pane_w / scale.max(0.5);
        if logical < 540.0 {
            Self::Narrow
        } else if logical < 720.0 {
            Self::Medium
        } else if logical < 880.0 {
            Self::Wide
        } else {
            Self::Spacious
        }
    }

    fn actions_in_rail(self) -> bool {
        self != Self::Narrow
    }

    fn primary_labeled(self) -> bool {
        self != Self::Medium
    }

    fn secondary_labeled(self) -> bool {
        self == Self::Spacious
    }

    /// Wide layouts name the website in the source line of an item without a PDF.
    fn host_cue(self) -> bool {
        matches!(self, Self::Wide | Self::Spacious)
    }
}

/// Vertical padding the list row puts around a card (`pt(2)` + `pb(2)`).
const CARD_OUTER_PAD_Y: f32 = 4.0;
/// The card's 1 px border, top and bottom.
const CARD_BORDER_Y: f32 = 2.0;
/// Rounding allowance, so text laid out a fraction taller than estimated never clips.
const CARD_SLACK_Y: f32 = 2.0;
/// Room under the action buttons for their press shadow.
const ACTION_STRIP_PB: f32 = 4.0;
/// Side of the selection checkbox in the lead strip.
const CARD_CHECKBOX_W: f32 = 16.0;
/// Top inset of the checkbox and the icon column, so they line up with the title's first line.
const CARD_LEAD_PT: f32 = 3.0;
/// Gap between the action strip and the mark row in a narrow card's footer.
const CARD_FOOTER_GAP: f32 = 8.0;
/// Gap between the count chips, the star and the year in the mark row.
const MARK_GAP: f32 = 6.0;

/// Sizes (px) of every part of a card at one density and UI scale. Rendering and the height
/// estimate both read them, so a card's fixed row height always matches its content.
#[derive(Debug, Clone, Copy)]
struct CardMetrics {
    compact: bool,
    scale: f32,
    pad_t: f32,
    pad_b: f32,
    title_font: f32,
    title_lh: f32,
    meta_font: f32,
    meta_mt: f32,
    meta_lh: f32,
    pill_font: f32,
    pill_h: f32,
    source_h: f32,
    abs_font: f32,
    abs_mt: f32,
    abs_lh: f32,
    abs_h: f32,
    tags_mt: f32,
    tag_font: f32,
    tag_pill_h: f32,
    btn_h: f32,
    mark_font: f32,
    mark_h: f32,
    rail_gap: f32,
    foot_mt: f32,
    band_gap: f32,
    tile_w: f32,
    tile_h: f32,
    icon_sz: f32,
    twisty_mt: f32,
    twisty_sz: f32,
}

impl CardMetrics {
    fn new(compact: bool, scale: f32) -> Self {
        let pick = |c: f32, r: f32| if compact { c } else { r };
        let meta_font = pick(11.8, 12.8) * scale;
        let meta_lh = (meta_font * 1.45).ceil();
        let pill_font = pick(10.0, 10.6) * scale;
        let pill_h = pick(16.0, 18.0).max((pill_font * 1.45).ceil() + 2.0);
        let abs_lh = pick(14.5, 16.5) * scale;
        let tag_font = pick(10.2, 11.0) * scale;
        let mark_font = 12.0 * scale;
        Self {
            compact,
            scale,
            pad_t: pick(6.0, 10.0),
            pad_b: pick(6.0, 10.0),
            title_font: pick(14.0, 15.0) * scale,
            title_lh: (pick(19.5, 21.5) * scale).ceil(),
            meta_font,
            meta_mt: pick(2.0, 3.0),
            meta_lh,
            pill_font,
            pill_h,
            source_h: meta_lh.max(pill_h),
            abs_font: pick(11.0, 11.8) * scale,
            abs_mt: pick(2.0, 4.0),
            abs_lh,
            abs_h: (abs_lh * 2.0).ceil(),
            tags_mt: pick(3.0, 5.0),
            tag_font,
            tag_pill_h: pick(17.0, 20.0).max((tag_font * 1.45).ceil() + 2.0),
            btn_h: card_action_btn_height(compact, scale),
            mark_font,
            mark_h: pick(20.0, 22.0).max((mark_font * 1.45).ceil() + 4.0),
            rail_gap: pick(4.0, 6.0),
            foot_mt: pick(4.0, 7.0),
            band_gap: pick(10.0, 12.0),
            tile_w: pick(40.0, 44.0),
            tile_h: pick(52.0, 58.0),
            icon_sz: pick(16.0, 18.0),
            twisty_mt: pick(2.0, 6.0),
            twisty_sz: pick(16.0, 20.0),
        }
    }

    /// Height of the action strip: the buttons plus room for their press shadow.
    fn strip_h(&self) -> f32 {
        self.btn_h + ACTION_STRIP_PB
    }

    /// Height of the right rail: the mark row above the action strip.
    fn rail_h(&self, has_mark: bool, has_actions: bool) -> f32 {
        let mark = if has_mark { self.mark_h } else { 0.0 };
        let actions = if has_actions { self.strip_h() } else { 0.0 };
        let gap = if has_mark && has_actions {
            self.rail_gap
        } else {
            0.0
        };
        mark + gap + actions
    }

    /// Height of a narrow card's footer row (the mark row is centred on the buttons).
    fn footer_h(&self, has_mark: bool, has_actions: bool) -> f32 {
        if has_actions {
            self.strip_h()
        } else if has_mark {
            self.mark_h
        } else {
            0.0
        }
    }

    /// Height of the lead strip: the checkbox, and the icon column with the expand twisty.
    fn lead_h(&self, cfg: &CardViewConfig, has_children: bool) -> f32 {
        let checkbox = if cfg.show_checkbox {
            CARD_LEAD_PT + CARD_CHECKBOX_W
        } else {
            0.0
        };
        let icon_h = if cfg.show_icons { self.icon_sz } else { 0.0 };
        let twisty_h = match (has_children, cfg.show_icons) {
            (false, _) => 0.0,
            (true, true) => self.twisty_mt + self.twisty_sz,
            (true, false) => self.twisty_sz,
        };
        let column = if lead_column_shown(cfg, has_children) {
            CARD_LEAD_PT + icon_h + twisty_h
        } else {
            0.0
        };
        checkbox.max(column)
    }
}

/// Height of an action button in a card.
fn card_action_btn_height(compact: bool, scale: f32) -> f32 {
    let btn_font = 12.0 * scale;
    let base: f32 = if compact { 22.0 } else { 26.0 };
    base.max((btn_font * 1.45).ceil() + 6.0)
}

fn card_has_children(item: &ItemSummary) -> bool {
    (item.attachment_count + item.note_count) > 0
}

/// The icon column shows the item type icon, and the expand twisty of an item with children.
fn lead_column_shown(cfg: &CardViewConfig, has_children: bool) -> bool {
    cfg.show_icons || has_children
}

/// Whether [`authors_text`] is non-blank, without building the string.
fn has_authors(item: &ItemSummary) -> bool {
    match item.creators.as_deref() {
        // Two or more creators always join into visible text (the ", " separator at least).
        Some([only]) => !only.trim().is_empty(),
        Some(creators) if !creators.is_empty() => true,
        _ => !item.creators_summary.trim().is_empty(),
    }
}

#[inline]
fn trimmed_str(val: Option<&Value>) -> Option<&str> {
    match val {
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        _ => None,
    }
}

#[inline]
fn has_abstract_val(val: Option<&Value>) -> bool {
    match val {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Number(_)) => true,
        _ => false,
    }
}

/// Whether [`abstract_snippet`] returns a snippet, without collapsing the whole abstract.
fn has_abstract(item: &ItemSummary) -> bool {
    has_abstract_val(item.fields.as_ref().and_then(|f| f.get("abstractNote")))
}

/// Whether the item has a tag pill to draw (the star is drawn as the star button).
fn has_visible_tags(item: &ItemSummary) -> bool {
    item.tags
        .as_ref()
        .is_some_and(|tags| tags.iter().any(|t| t.tag != STAR_TAG))
}

fn venue_of(item: &ItemSummary) -> Option<&str> {
    item.publication
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn field_str_ref<'a>(item: &'a ItemSummary, field: &str) -> Option<&'a str> {
    let map = item.fields.as_ref()?;
    match map.get(field)? {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        _ => None,
    }
}

/// `raw` without these prefixes, each taken off as often as it is there. The height of every card
/// needs this, and `trim_start_matches` would set up a text search for each prefix.
fn without_prefixes<'a>(raw: &'a str, prefixes: &[&str]) -> &'a str {
    let mut rest = raw.trim();
    for prefix in prefixes {
        while let Some(shorter) = rest.strip_prefix(prefix) {
            rest = shorter;
        }
    }
    rest.trim()
}

fn clean_doi_str(raw: &str) -> Option<&str> {
    let clean = without_prefixes(raw, &["https://doi.org/", "http://doi.org/", "doi:", "DOI:"]);
    (!clean.is_empty()).then_some(clean)
}

/// The item's DOI without its `https://doi.org/` or `doi:` prefix.
fn clean_doi(item: &ItemSummary) -> Option<String> {
    if let Some(doi) = field_str_ref(item, "DOI") {
        return clean_doi_str(doi).map(str::to_owned);
    }
    let doi = field_str(item, "DOI")?;
    clean_doi_str(&doi).map(str::to_owned)
}

#[inline]
fn has_clean_doi_val(val: Option<&Value>) -> bool {
    match val {
        Some(Value::String(s)) => clean_doi_str(s).is_some(),
        Some(Value::Number(_)) => true,
        _ => false,
    }
}

fn has_clean_doi(item: &ItemSummary) -> bool {
    has_clean_doi_val(item.fields.as_ref().and_then(|m| m.get("DOI")))
}

fn citekey_from_extra(extra: &str) -> Option<&str> {
    for line in extra.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Citation Key:")
            .or_else(|| trimmed.strip_prefix("citation key:"))
        {
            let val = rest.trim();
            if !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

#[inline]
fn has_item_citekey_fields(map: Option<&serde_json::Map<String, Value>>) -> bool {
    let Some(map) = map else {
        return false;
    };
    match map.get("citationKey") {
        Some(Value::String(s)) if !s.trim().is_empty() => return true,
        Some(Value::Number(_)) => return true,
        _ => {}
    }
    if let Some(Value::String(extra)) = map.get("extra") {
        return citekey_from_extra(extra).is_some();
    }
    false
}

fn has_item_citekey(item: &ItemSummary) -> bool {
    has_item_citekey_fields(item.fields.as_ref())
}

#[inline]
fn contains_ascii_ci(haystack: &str, needle: &[u8]) -> bool {
    let h = haystack.as_bytes();
    if needle.is_empty() {
        return true;
    }
    h.windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

#[inline]
fn ends_with_pdf_ci(name: &str) -> bool {
    let b = name.trim().as_bytes();
    b.len() >= 4 && b[b.len() - 4..].eq_ignore_ascii_case(b".pdf")
}

#[inline]
fn starts_with_http_scheme(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() >= 7 && b[..7].eq_ignore_ascii_case(b"http://"))
        || (b.len() >= 8 && b[..8].eq_ignore_ascii_case(b"https://"))
}

fn clean_doi_for_url(raw: &str) -> Option<&str> {
    let cleaned = without_prefixes(
        raw,
        &[
            "https://doi.org/",
            "http://doi.org/",
            "https://dx.doi.org/",
            "http://dx.doi.org/",
            "doi:",
            "DOI:",
        ],
    );
    if cleaned.starts_with("10.") && !cleaned.contains(char::is_whitespace) {
        Some(cleaned)
    } else {
        None
    }
}

#[inline]
fn has_webpage_from_fields(
    item: &ItemSummary,
    url_str: Option<&str>,
    doi_str: Option<&str>,
) -> bool {
    if !is_regular(item) {
        return false;
    }
    if let Some(u) = url_str
        && starts_with_http_scheme(u)
    {
        return true;
    }
    if let Some(d) = doi_str
        && clean_doi_for_url(d).is_some()
    {
        return true;
    }
    false
}

/// Zero-allocation equivalent of `webpage_of(item).is_some()`.
#[allow(dead_code)]
fn has_webpage(item: &ItemSummary) -> bool {
    let fields = item.fields.as_ref();
    let url_str = fields.and_then(|m| trimmed_str(m.get("url")));
    let doi_str = fields.and_then(|m| trimmed_str(m.get("DOI")));
    has_webpage_from_fields(item, url_str, doi_str)
}

/// Zero-allocation equivalent of `card_thumbs::extract_host(raw).is_some()`.
fn has_valid_host(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let after_scheme = if let Some(idx) = trimmed.find("://") {
        let scheme = &trimmed[..idx];
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return false;
        }
        &trimmed[idx + 3..]
    } else if let Some(rest) = trimmed.strip_prefix("//") {
        rest
    } else if let Some((before_colon, _)) = trimmed.split_once(':')
        && !before_colon.is_empty()
        && before_colon.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return false;
    } else {
        trimmed
    };
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if authority.is_empty() {
        return false;
    }
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.starts_with('[') {
        return false;
    }
    let host_raw = host_port.split(':').next().unwrap_or("");
    let host = host_raw.trim_end_matches('.');
    !host.is_empty()
        && host.contains('.')
        && !host.starts_with('.')
        && !host.contains("..")
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

fn has_normalized_doi_for_tile_str(doi_str: Option<&str>) -> bool {
    let Some(raw) = doi_str else {
        return false;
    };
    let mut s = raw.trim();
    for prefix in [
        "https://doi.org/",
        "http://doi.org/",
        "https://dx.doi.org/",
        "http://dx.doi.org/",
        "doi:",
        "DOI:",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }
    s.starts_with("10.") && !s.contains(char::is_whitespace) && s.contains('/')
}

fn has_card_tile_from_fields(
    item: &ItemSummary,
    mode: CardTileMode,
    fields: Option<&serde_json::Map<String, Value>>,
    url_str: Option<&str>,
    doi_str: Option<&str>,
) -> bool {
    if matches!(mode, CardTileMode::Off) {
        return false;
    }
    if let Some(ref pa) = item.primary_attachment
        && contains_ascii_ci(&pa.content_type, b"pdf")
    {
        return true;
    }
    if item.item_type == "attachment" {
        let is_linked_url = fields
            .and_then(|m| trimmed_str(m.get("linkMode")))
            .is_some_and(|m| m.eq_ignore_ascii_case("linked_url"));
        if !is_linked_url {
            let ct = fields.and_then(|m| trimmed_str(m.get("contentType")));
            let filename = fields.and_then(|m| trimmed_str(m.get("filename")));
            let ct_pdf = ct.is_some_and(|s| contains_ascii_ci(s, b"pdf"));
            let fn_pdf = filename.is_some_and(ends_with_pdf_ci);
            let title_pdf = ends_with_pdf_ci(&item.title);
            let from_plugin = zn_ui_state::plugin_document_format(
                ct.unwrap_or(""),
                Some(filename.unwrap_or(&item.title)),
            )
            .is_some();
            if ct_pdf || fn_pdf || title_pdf || from_plugin {
                return true;
            }
        }
    }
    if matches!(mode, CardTileMode::PdfOnly) {
        return false;
    }
    if is_regular(item) {
        if let Some(u) = url_str
            && starts_with_http_scheme(u)
        {
            if has_valid_host(u) {
                return true;
            }
        } else if let Some(d) = doi_str
            && clean_doi_for_url(d).is_some()
        {
            return true;
        }
    }
    if let Some(raw_url) = url_str
        && has_valid_host(raw_url)
    {
        return true;
    }
    has_normalized_doi_for_tile_str(doi_str)
}

/// Zero-allocation equivalent of `resolve_card_tile(item, mode, webpage.as_deref()).is_some()`.
#[allow(dead_code)]
fn has_card_tile(item: &ItemSummary, mode: CardTileMode) -> bool {
    let fields = item.fields.as_ref();
    let (url_str, doi_str) = match (matches!(mode, CardTileMode::Off | CardTileMode::PdfOnly), fields) {
        (false, Some(map)) => (trimmed_str(map.get("url")), trimmed_str(map.get("DOI"))),
        _ => (None, None),
    };
    has_card_tile_from_fields(item, mode, fields, url_str, doi_str)
}

/// The website's host name (without `www.`) for the source line's host cue.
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

/// Whether the card draws its source line (venue and item type).
fn has_source_line(item: &ItemSummary, cfg: &CardViewConfig) -> bool {
    !item_type_label(&item.item_type).trim().is_empty()
        || (cfg.show_venue && venue_of(item).is_some())
}

/// Whether the card draws its optional full-width identifier pill row (DOI and/or citekey).
fn has_ident_row(item: &ItemSummary, cfg: &CardViewConfig) -> bool {
    (cfg.show_doi && has_clean_doi(item)) || (cfg.show_citekey && has_item_citekey(item))
}

/// Attachments the mark row's paperclip chip counts: the ones besides the primary attachment, or
/// all of them when none can be opened directly.
fn mark_attachment_count(item: &ItemSummary) -> i64 {
    let extra = extra_attachments(item);
    if extra > 0 {
        extra
    } else if item.attachment_count > 0 && item.primary_attachment.is_none() {
        item.attachment_count
    } else {
        0
    }
}

/// Whether the item shows a notes count button on the card's bottom row.
fn has_notes_button(item: &ItemSummary, cfg: &CardViewConfig) -> bool {
    (cfg.show_icons || cfg.on_new_tab) && item.note_count > 0
}

/// Whether the card draws its bottom tags/notes row (always in rail tiers when notes exist, or
/// whenever visible tags are shown).
fn has_tags_or_bottom_notes(item: &ItemSummary, cfg: &CardViewConfig, tier: CardTier) -> bool {
    (cfg.show_tags && has_visible_tags(item))
        || (tier.actions_in_rail() && has_notes_button(item, cfg))
}

/// Whether the card draws its mark row: extra attachment chip, the star and the year.
fn has_mark(item: &ItemSummary, cfg: &CardViewConfig) -> bool {
    item.year.is_some() || cfg.show_star || (cfg.show_icons && mark_attachment_count(item) > 0)
}

/// One button of a card's action strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CardAction {
    OpenAttachment,
    OpenNote,
    OpenInLibrary,
    FindPdf,
    Webpage,
    Cite,
    QuickCopy,
}

impl CardAction {
    fn is_primary(self) -> bool {
        matches!(self, Self::OpenAttachment | Self::OpenNote | Self::OpenInLibrary | Self::FindPdf)
    }
}

/// The enabled actions for `item`, in strip order: the primary action, then the webpage, Cite
/// and Quick Copy.
fn card_actions(
    item: &ItemSummary,
    cfg: &CardViewConfig,
    has_webpage: bool,
) -> impl Iterator<Item = CardAction> + use<> {
    let on = cfg.show_actions;
    let regular = is_regular(item);
    let primary = if cfg.on_new_tab {
        Some(opens_on_new_tab(item))
    } else if !on || !cfg.actions.primary {
        None
    } else if item.primary_attachment.is_some() {
        Some(CardAction::OpenAttachment)
    } else if needs_full_text(item) {
        Some(CardAction::FindPdf)
    } else {
        None
    };
    let webpage = (on && cfg.actions.webpage && has_webpage).then_some(CardAction::Webpage);
    let cite = (on && cfg.actions.cite && regular).then_some(CardAction::Cite);
    let quick_copy = (on && cfg.actions.quick_copy && regular).then_some(CardAction::QuickCopy);
    [primary, webpage, cite, quick_copy].into_iter().flatten()
}

/// What [`crate::open::open_item_in_place`] opens.
fn opens_on_new_tab(item: &ItemSummary) -> CardAction {
    if item.item_type == "note" {
        CardAction::OpenNote
    } else if item.primary_attachment.is_some() || item.item_type == "attachment" {
        CardAction::OpenAttachment
    } else if item.note_count > 0 {
        CardAction::OpenNote
    } else {
        CardAction::OpenInLibrary
    }
}

/// The type of the file that the card opens.
fn file_type(item: &ItemSummary) -> Cow<'_, str> {
    match &item.primary_attachment {
        Some(file) => Cow::Borrowed(&file.content_type),
        None => field_str(item, "contentType").unwrap_or_default().into(),
    }
}

fn card_item_height_with_flags(
    item: &ItemSummary,
    cfg: &CardViewConfig,
    tier: CardTier,
    tile_present: bool,
    has_any_action: bool,
    ident_present: bool,
    abstract_present: bool,
    m: &CardMetrics,
) -> f32 {
    let mark = has_mark(item, cfg);

    let mut head_h = m.title_lh;
    if has_authors(item) {
        head_h += m.meta_mt + m.meta_lh;
    }
    if has_source_line(item, cfg) {
        head_h += m.meta_mt + m.source_h;
    }
    let rail_h = if tier.actions_in_rail() {
        m.rail_h(mark, has_any_action)
    } else {
        0.0
    };
    let tile_h = if tile_present { m.tile_h } else { 0.0 };
    let band_h = head_h.max(rail_h).max(tile_h);

    let ident_h = if ident_present {
        m.abs_mt + m.pill_h
    } else {
        0.0
    };
    let abstract_h = if abstract_present {
        m.abs_mt + m.abs_h
    } else {
        0.0
    };
    let tags_h = if has_tags_or_bottom_notes(item, cfg, tier) {
        m.tags_mt + m.tag_pill_h
    } else {
        0.0
    };
    let footer_notes = tier == CardTier::Narrow && has_notes_button(item, cfg);
    let footer_h = if tier == CardTier::Narrow && (has_any_action || mark || footer_notes) {
        m.foot_mt + m.footer_h(mark || footer_notes, has_any_action)
    } else {
        0.0
    };

    // Every card has the line once a field is chosen, so that the cards do not jump when a plugin answers.
    let extra_h = if cfg.extra_line { m.meta_mt + m.meta_lh } else { 0.0 };

    let main_h = band_h + ident_h + extra_h + abstract_h + tags_h + footer_h;
    let body_h = main_h.max(m.lead_h(cfg, card_has_children(item)));
    (CARD_OUTER_PAD_Y + CARD_BORDER_Y + m.pad_t + m.pad_b + body_h + CARD_SLACK_Y).ceil()
}

fn card_item_height_with_metrics(
    item: &ItemSummary,
    cfg: &CardViewConfig,
    tier: CardTier,
    tile_present: bool,
    has_any_action: bool,
    m: &CardMetrics,
) -> f32 {
    card_item_height_with_flags(
        item,
        cfg,
        tier,
        tile_present,
        has_any_action,
        has_ident_row(item, cfg),
        cfg.show_abstract && has_abstract(item),
        m,
    )
}

/// Height of one collapsed card row. Only the parts the card draws take space: the authors and
/// source lines, the abstract, the tags row and the narrow footer each add height only when the
/// item has something to show there, so no card carries an empty row.
#[cfg(test)]
pub(crate) fn card_item_height(
    item: &ItemSummary,
    cfg: &CardViewConfig,
    tier: CardTier,
    tile_present: bool,
    has_any_action: bool,
    scale: f32,
) -> f32 {
    let m = CardMetrics::new(cfg.density == CardDensity::Compact, scale);
    card_item_height_with_metrics(item, cfg, tier, tile_present, has_any_action, &m)
}

fn card_item_height_of_with_metrics(
    item: &ItemSummary,
    cfg: &CardViewConfig,
    tier: CardTier,
    m: &CardMetrics,
) -> f32 {
    let fields = item.fields.as_ref();
    let need_url_doi = !matches!(cfg.tile, CardTileMode::Off | CardTileMode::PdfOnly)
        || (cfg.show_actions && cfg.actions.webpage)
        || cfg.show_doi;
    let (url_str, doi_val, doi_str) = match (need_url_doi, fields) {
        (true, Some(map)) => {
            let doi_val = map.get("DOI");
            (trimmed_str(map.get("url")), doi_val, trimmed_str(doi_val))
        }
        _ => (None, None, None),
    };
    let tile_present = has_card_tile_from_fields(item, cfg.tile, fields, url_str, doi_str);
    let webpage_present = cfg.show_actions
        && cfg.actions.webpage
        && has_webpage_from_fields(item, url_str, doi_str);
    let has_any_action = card_actions(item, cfg, webpage_present).next().is_some();
    let ident_present = (cfg.show_doi && has_clean_doi_val(doi_val))
        || (cfg.show_citekey && has_item_citekey_fields(fields));
    let abstract_present = cfg.show_abstract
        && fields.is_some_and(|map| has_abstract_val(map.get("abstractNote")));
    card_item_height_with_flags(
        item,
        cfg,
        tier,
        tile_present,
        has_any_action,
        ident_present,
        abstract_present,
        m,
    )
}

/// [`card_item_height`] for an item as the list renders it: resolves its tile and actions the way
/// the card does, without heap-allocating per item.
#[allow(dead_code)]
pub(crate) fn card_item_height_of(
    item: &ItemSummary,
    cfg: &CardViewConfig,
    tier: CardTier,
    scale: f32,
) -> f32 {
    let m = CardMetrics::new(cfg.density == CardDensity::Compact, scale);
    card_item_height_of_with_metrics(item, cfg, tier, &m)
}

/// Snapshot of sidebar/inspector visibility, widths, and viewport width used to eagerly predict
/// the center pane width on Frame 1 before `on_children_prepainted` measures it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PaneLayoutSnapshot {
    pub(crate) left_open: bool,
    pub(crate) right_open: bool,
    pub(crate) sidebar_width_px: i32,
    pub(crate) itempane_width_px: i32,
    pub(crate) viewport_width_px: i32,
    /// What the app shows beside the library and its panes: AI Chat.
    pub(crate) beside_px: i32,
}

impl PaneLayoutSnapshot {
    pub(crate) fn from_state(st: &AppState, viewport_w: f32, beside_w: f32) -> Self {
        let (sidebar_w, itempane_w) = st.drawn_side_widths.unwrap_or((st.sidebar_width, st.itempane_width));
        Self {
            left_open: st.left_open,
            right_open: st.right_open,
            sidebar_width_px: sidebar_w.round() as i32,
            itempane_width_px: itempane_w.round() as i32,
            viewport_width_px: viewport_w.round() as i32,
            beside_px: beside_w.round() as i32,
        }
    }
}

/// Mirror `ZincApp::compute_responsive_library_panes_with_override` for viewports `>= 760px`
/// (where `narrow_override` is unused) and return the width consumed by side panes and handles
/// relative to a closed-sidebars baseline.
fn responsive_side_consumption(
    viewport_w: f32,
    left_open: bool,
    right_open: bool,
    sidebar_w: f32,
    itempane_w: f32,
) -> Option<f32> {
    const DESKTOP_FULL_W: f32 = 1050.0;
    const NARROW_COLLAPSE_W: f32 = 760.0;
    const MIN_CENTER_W: f32 = 460.0;
    const MIN_SIDEBAR_W: f32 = 170.0;
    const MIN_INSPECTOR_W: f32 = 240.0;
    const CHROME_OVERHEAD_3COL: f32 = 36.0;
    const CHROME_OVERHEAD_2COL: f32 = 24.0;
    const HANDLE_W: f32 = 12.0;

    if !viewport_w.is_finite() || viewport_w < NARROW_COLLAPSE_W {
        return None;
    }

    let mut eff_left = left_open;
    let mut eff_right = right_open;
    let mut eff_sw = sidebar_w.max(0.0);
    let mut eff_iw = itempane_w.max(0.0);

    if viewport_w < DESKTOP_FULL_W {
        if eff_left && eff_right {
            let avail_for_sides = (viewport_w - CHROME_OVERHEAD_3COL - MIN_CENTER_W).max(0.0);
            if eff_sw + eff_iw > avail_for_sides {
                if avail_for_sides >= MIN_SIDEBAR_W + MIN_INSPECTOR_W {
                    let total = (eff_sw + eff_iw).max(1.0);
                    let ratio = avail_for_sides / total;
                    eff_sw = (eff_sw * ratio).max(MIN_SIDEBAR_W);
                    eff_iw = (avail_for_sides - eff_sw).max(MIN_INSPECTOR_W);
                    eff_sw = (avail_for_sides - eff_iw).max(MIN_SIDEBAR_W);
                } else {
                    eff_right = false;
                }
            }
        }
        if eff_left && !eff_right {
            let avail_for_left = (viewport_w - CHROME_OVERHEAD_2COL - MIN_CENTER_W).max(0.0);
            if avail_for_left < MIN_SIDEBAR_W {
                eff_left = false;
            } else if eff_sw > avail_for_left {
                eff_sw = avail_for_left.max(MIN_SIDEBAR_W);
            }
        } else if !eff_left && eff_right {
            let avail_for_right = (viewport_w - CHROME_OVERHEAD_2COL - MIN_CENTER_W).max(0.0);
            if avail_for_right < MIN_INSPECTOR_W {
                eff_right = false;
            } else if eff_iw > avail_for_right {
                eff_iw = avail_for_right.max(MIN_INSPECTOR_W);
            }
        }
    }

    // In the default dock layout the left sidebar sits flush against the window edge (`pl = 0`
    // instead of `12`), so opening it adds `eff_sw + 12 handle - 12 outer_pad = eff_sw`. The
    // right inspector keeps `pr = 12`, so opening it adds `eff_iw + 12 handle`.
    let left_cost = if eff_left { eff_sw } else { 0.0 };
    let right_cost = if eff_right { eff_iw + HANDLE_W } else { 0.0 };
    Some(left_cost + right_cost)
}

/// Predict the new center pane width from a previously measured width and the change in sidebar /
/// inspector / viewport layout. Returns `None` when unmeasured, unchanged, or in narrow mode
/// (`< 760px`) where `ZincApp` owns a session-local single-pane override.
pub(crate) fn estimate_center_pane_width(
    prev_measured_w: f32,
    prev: PaneLayoutSnapshot,
    next: PaneLayoutSnapshot,
) -> Option<f32> {
    if !prev_measured_w.is_finite() || prev_measured_w <= 0.0 || prev == next {
        return None;
    }
    let prev_vp = prev.viewport_width_px as f32;
    let next_vp = next.viewport_width_px as f32;
    if prev_vp <= 0.0 || next_vp <= 0.0 {
        return None;
    }
    let prev_side = responsive_side_consumption(
        prev_vp,
        prev.left_open,
        prev.right_open,
        prev.sidebar_width_px as f32,
        prev.itempane_width_px as f32,
    )?;
    let next_side = responsive_side_consumption(
        next_vp,
        next.left_open,
        next.right_open,
        next.sidebar_width_px as f32,
        next.itempane_width_px as f32,
    )?;
    let beside = (next.beside_px - prev.beside_px) as f32;
    let delta = (next_vp - prev_vp) - (next_side - prev_side) - beside;
    if delta.abs() < 0.5 {
        return None;
    }
    Some((prev_measured_w + delta).max(160.0))
}

/// Whether a newly measured card list width should update the cached width and schedule a
/// reconciliation render. Ignores zero/invalid widths and sub-threshold rounding jitter when the
/// `CardTier` is unchanged.
fn should_notify_card_width_change(prev: f32, next: f32, scale: f32) -> bool {
    if !next.is_finite() || next <= 0.0 {
        return false;
    }
    if !prev.is_finite() || prev <= 0.0 {
        return true;
    }
    if CardTier::of(prev, scale) != CardTier::of(next, scale) {
        return true;
    }
    (next - prev).abs() > crate::WIDTH_NOTIFY_THRESHOLD_PX
}

/// Hash of everything a card's height depends on besides the item: the card options, whether
/// actions sit in the right rail (`Medium`/`Wide`/`Spacious` share identical row heights; only
/// `Narrow` adds a footer), and the UI scale.
fn card_layout_key(cfg: &CardViewConfig, tier: CardTier, scale: f32) -> u64 {
    let mut hasher = DefaultHasher::new();
    cfg.hash(&mut hasher);
    tier.actions_in_rail().hash(&mut hasher);
    scale.to_bits().hash(&mut hasher);
    hasher.finish()
}

/// Horizontal pixels a card adds around its tags row in the default layout: the outer row's
/// padding (10 px each side), the card's own padding (10 px each side), the icon column (22 px)
/// and the gap before the main column (12 px).
pub const CARD_TAGS_CHROME_W: f32 = 74.0;

/// Width a card's tags row may use at the given card width, in the default layout (icon column
/// shown, no checkbox).
pub fn tags_row_width(card_width: f32) -> f32 {
    (card_width - CARD_TAGS_CHROME_W).max(0.0)
}

/// Horizontal pixels a card spends outside its main column: the row and card padding, the
/// checkbox and the icon column (each with its gap) when shown.
fn card_chrome_w(cfg: &CardViewConfig, lead_column: bool) -> f32 {
    let checkbox = if cfg.show_checkbox {
        CARD_CHECKBOX_W + CARD_COL_GAP
    } else {
        0.0
    };
    let column = if lead_column {
        CARD_ICON_COL_W + CARD_COL_GAP
    } else {
        0.0
    };
    2.0 * CARD_OUTER_PX + 2.0 * CARD_PX + checkbox + column
}

// Card list geometry (px, before the UI scale) that a card and its child rows share, so the
// children line up with the card they belong to.
/// Padding the list row puts around a card, each side.
const CARD_OUTER_PX: f32 = 10.0;
/// Padding inside a card, each side.
const CARD_PX: f32 = 10.0;
/// Width of the card's left column (type icon and expand chevron).
const CARD_ICON_COL_W: f32 = 22.0;
/// Gap between the card's left column and its title column.
const CARD_COL_GAP: f32 = 12.0;
/// Width of the vertical guide line beside the child rows.
const CARD_GUIDE_W: f32 = 2.0;
/// Space below an expanded card's last line, before its first child row.
const CARD_EXPANDED_PB: f32 = 5.0;
/// Vertical padding of a child row, above and below its card.
const CARD_CHILD_PAD_Y: f32 = 3.0;
/// Extra padding below the last child so it ends where a card's own content ends (7 px more than
/// `CARD_CHILD_PAD_Y`, as `CARD_CHILD_TAIL` in the scrollbar model counts).
const CARD_CHILD_LAST_PB: f32 = 10.0;

/// Distances from a card's left content edge to the child guide line's left edge and to the
/// child cards' left edge. The guide sits centred under the expand chevron, and the child cards
/// start at the parent's title column.
pub(crate) fn child_row_offsets() -> (f32, f32) {
    (
        (CARD_ICON_COL_W - CARD_GUIDE_W) / 2.0,
        CARD_ICON_COL_W + CARD_COL_GAP,
    )
}

/// Estimated label advance of a tag pill as a fraction of its font size (sans, medium weight).
const TAG_CHAR_W: f32 = 0.56;

/// Gap between tag pills, matching the row's gap.
pub const TAG_PILL_GAP: f32 = 4.0;

/// Estimated width of the pill drawn for `tag`, padding and border included, capped at the pill's
/// `max_w` (164 px).
pub fn tag_pill_width(tag: &str, font_size: f32, pad_x: f32) -> f32 {
    let chars = tag.chars().count().max(1) as f32;
    (chars * font_size * TAG_CHAR_W + pad_x * 2.0 + 2.0)
        .ceil()
        .min(164.0)
}

/// Estimated width of the `+N` chip at `font_size`.
pub fn tag_overflow_chip_width(hidden: usize, font_size: f32) -> f32 {
    let chars = hidden.to_string().chars().count() as f32 + 1.0;
    (chars * font_size * TAG_CHAR_W).ceil()
}

/// Horizontal gap between action buttons in a card's action row.
pub const CARD_ACTION_GAP: f32 = 6.0;

/// Estimated width of a card action button (with or without its text label). An icon-only
/// button is square.
pub fn card_action_button_width(label: &str, labeled: bool, compact: bool, scale: f32) -> f32 {
    if !labeled {
        return card_action_btn_height(compact, scale);
    }
    let icon_w: f32 = if compact { 13.0 } else { 14.0 };
    let pad: f32 = if compact { 8.0 } else { 10.0 };
    let font_size = 12.0 * scale;
    let text_w = (label.chars().count() as f32 * font_size * 0.62).ceil();
    (pad * 2.0 + icon_w + 5.0 + text_w + 4.0).ceil()
}

/// Estimated width of a card count chip (notes or extra attachments).
pub fn card_count_chip_width(label: &str, is_notes: bool, compact: bool, scale: f32) -> f32 {
    let icon_w = if compact { 13.0 } else { 14.0 };
    let pad = if compact {
        6.0
    } else if is_notes {
        10.0
    } else {
        9.0
    };
    let font_size = 12.0 * scale;
    let text_w = (label.chars().count() as f32 * font_size * 0.62).ceil();
    (pad * 2.0 + icon_w + 5.0 + text_w + 4.0).ceil()
}

/// Responsive fit plan for a card's action strip so buttons never slice off at the right edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardActionFit {
    /// Keep text label on the primary button (`Open PDF` / `Find PDF`).
    pub primary_labeled: bool,
    /// Keep text labels on secondary buttons (`Web`, `Copy Reference`, `Quick Copy`).
    pub secondary_labeled: bool,
    /// How many items in the action row fit whole inside `available_width`.
    pub visible_count: usize,
}

fn row_total_width(widths: &[f32], gap: f32) -> f32 {
    if widths.is_empty() {
        return 0.0;
    }
    widths.iter().sum::<f32>() + gap * (widths.len().saturating_sub(1) as f32)
}

fn prefix_fit_count(widths: &[f32], available_width: f32, gap: f32) -> usize {
    let mut used = 0.0;
    let mut count = 0usize;
    for (idx, &w) in widths.iter().enumerate() {
        let next = used + w + if idx == 0 { 0.0 } else { gap };
        if next > available_width {
            break;
        }
        used = next;
        count += 1;
    }
    count
}

/// Fit a card's action buttons inside `available_width`:
/// 1. Full labels if everything fits.
/// 2. Primary CTA stays labeled; secondary buttons drop to icon-only (with tooltips).
/// 3. If still too wide, primary also drops to icon-only and only whole buttons that fit are drawn.
pub fn fit_card_actions(
    full_widths: &[f32],
    secondary_compact_widths: &[f32],
    all_compact_widths: &[f32],
    available_width: f32,
    gap: f32,
) -> CardActionFit {
    let total = full_widths.len();
    if total == 0 || !(available_width > 0.0) || !available_width.is_finite() {
        return CardActionFit {
            primary_labeled: true,
            secondary_labeled: true,
            visible_count: total,
        };
    }

    if row_total_width(full_widths, gap) <= available_width {
        return CardActionFit {
            primary_labeled: true,
            secondary_labeled: true,
            visible_count: total,
        };
    }

    if row_total_width(secondary_compact_widths, gap) <= available_width {
        return CardActionFit {
            primary_labeled: true,
            secondary_labeled: false,
            visible_count: total,
        };
    }

    let sec_fit = prefix_fit_count(secondary_compact_widths, available_width, gap);
    let all_fit = prefix_fit_count(all_compact_widths, available_width, gap);
    if all_fit > sec_fit || sec_fit == 0 {
        CardActionFit {
            primary_labeled: false,
            secondary_labeled: false,
            visible_count: all_fit.max(1).min(total),
        }
    } else {
        CardActionFit {
            primary_labeled: true,
            secondary_labeled: false,
            visible_count: sec_fit,
        }
    }
}

/// Which tag pills a card draws: `shown` pills (a prefix, in order), how many the `+N` chip hides,
/// and whether the first pill shrinks with an ellipsis instead of being cut mid-word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TagPillFit {
    pub shown: usize,
    pub hidden: usize,
    pub truncate_first: bool,
}

/// Fit `pill_widths` into `available_width` without ever cutting a pill mid-word: keep the widest
/// prefix that fits together with the `+N` chip for everything else. When not even the first pill
/// fits, it shrinks with an ellipsis (`truncate_first`) and the chip is dropped. A width of zero
/// or less (not measured yet) keeps every pill.
pub fn fit_tag_pills(
    pill_widths: &[f32],
    available_width: f32,
    gap: f32,
    chip_width: f32,
) -> TagPillFit {
    let total = pill_widths.len();
    if total == 0 {
        return TagPillFit {
            shown: 0,
            hidden: 0,
            truncate_first: false,
        };
    }
    if !(available_width > 0.0) || !available_width.is_finite() {
        return TagPillFit {
            shown: total,
            hidden: 0,
            truncate_first: false,
        };
    }

    let mut used = 0.0;
    let mut shown = 0usize;
    for (idx, width) in pill_widths.iter().enumerate() {
        let with_pill = used + width + if idx == 0 { 0.0 } else { gap };
        let hidden = total - (shown + 1);
        let needed = with_pill + if hidden > 0 { gap + chip_width } else { 0.0 };
        if needed > available_width {
            break;
        }
        used = with_pill;
        shown += 1;
    }

    if shown == 0 {
        TagPillFit {
            shown: 1,
            hidden: total - 1,
            truncate_first: true,
        }
    } else {
        TagPillFit {
            shown,
            hidden: total - shown,
            truncate_first: false,
        }
    }
}

/// One-line hover tooltip for a tag pill whose label is truncated.
struct CardTooltip(SharedString);

impl Render for CardTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .px(px(8.))
            .py(px(4.))
            .max_w(px(320.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.sm_shadow())
            .font_family(theme.font_sans.clone())
            .text_size(px(11.5 * theme.scale))
            .text_color(theme.popover_foreground)
            .child(self.0.clone())
    }
}

/// Hover tooltip showing a tag's full name.
pub(crate) fn tag_tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| cx.new(|_| CardTooltip(text.clone())).into()
}

pub(crate) fn item_citekey(item: &ItemSummary) -> Option<String> {
    if let Some(ck) = field_str_ref(item, "citationKey") {
        return Some(ck.to_owned());
    }
    if let Some(Value::Number(n)) = item.fields.as_ref().and_then(|m| m.get("citationKey")) {
        return Some(n.to_string());
    }
    if let Some(extra) = field_str_ref(item, "extra")
        && let Some(val) = citekey_from_extra(extra)
    {
        return Some(val.to_owned());
    }
    None
}

fn abstract_snippet(item: &ItemSummary) -> Option<String> {
    let raw = field_str(item, "abstractNote")?;
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(safe_truncate_chars(&collapsed, 220))
}

/// Pure flattening helper for grouping, collapsed groups, and expanded child attachment/note rows.

/// Which ends of the card list the view sits on. Read from the rows the list has laid out: the
/// first row at offset zero is the top, the last row's bottom at the view's bottom is the end.
/// A list whose rows all fit has no edges (it does not stretch).
fn card_list_edges(state: &gpui::ListState) -> ScrollEdges {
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

/// Snapshot of the last query, item content, and structural state synced into `card_list_state`,
/// used to:
/// - skip redundant O(N) rebuilds when a background reload returns identical rows,
/// - defer non-structural background reloads while active scrolling is in progress, and
/// - distinguish progressive hydration appends and local expand/collapse edits (which can
///   `splice` without resetting scroll or dropping wheel events) from view/filter/sort resets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CardListSyncState {
    pub(crate) base_query_sig: u64,
    pub(crate) items_len: usize,
    pub(crate) first_item_key: Option<String>,
    pub(crate) last_item_key: Option<String>,
    pub(crate) content_fingerprint: u64,
    pub(crate) structure_sig: u64,
    pub(crate) avg_card_h_bits: u32,
}

impl CardListSyncState {
    fn same_rows(&self, other: &Self) -> bool {
        self.base_query_sig == other.base_query_sig
            && self.items_len == other.items_len
            && self.first_item_key == other.first_item_key
            && self.last_item_key == other.last_item_key
            && self.content_fingerprint == other.content_fingerprint
            && self.structure_sig == other.structure_sig
    }

    fn est_row_height(&self, loaded_height: f32, row_count: usize) -> f32 {
        let avg_card = f32::from_bits(self.avg_card_h_bits);
        let avg = if loaded_height.is_finite() && loaded_height > 0.0 && row_count > 0 {
            loaded_height / row_count as f32
        } else {
            avg_card
        };
        if avg.is_finite() && avg > 0.0 {
            avg.max(24.0)
        } else {
            96.0
        }
    }
}

pub(crate) fn card_base_query_sig(st: &AppState) -> u64 {
    let mut hasher = DefaultHasher::new();
    match &st.view {
        LibraryView::MyLibrary => 0u8.hash(&mut hasher),
        LibraryView::Unfiled => 1u8.hash(&mut hasher),
        LibraryView::Publications => 2u8.hash(&mut hasher),
        LibraryView::Trash => 3u8.hash(&mut hasher),
        LibraryView::Duplicates => 4u8.hash(&mut hasher),
        LibraryView::Collection(k) => {
            5u8.hash(&mut hasher);
            k.hash(&mut hasher);
        }
        LibraryView::SavedSearch(k) => {
            6u8.hash(&mut hasher);
            k.hash(&mut hasher);
        }
    }
    st.group_by.label().hash(&mut hasher);
    st.sort_levels.len().hash(&mut hasher);
    for level in &st.sort_levels {
        level.key.hash(&mut hasher);
        level.dir.as_str().hash(&mut hasher);
    }
    if let Some(level) = &st.results_sort {
        (&level.key, level.dir.as_str()).hash(&mut hasher);
    }
    st.filter_query.hash(&mut hasher);
    st.qmode.label().hash(&mut hasher);
    st.tag_filter.hash(&mut hasher);
    st.active_advanced_search.hash(&mut hasher);
    format!("{:?}{:?}", st.active_advanced_search_tree, st.selected_views).hash(&mut hasher);
    hasher.finish()
}

fn hash_single<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Order-independent fingerprint of collapsed groups, expanded items, and their loaded child rows.
fn card_structure_sig(
    collapsed_groups: &HashSet<String>,
    expanded_items: &HashSet<String>,
    item_children: &HashMap<String, Vec<ChildSummary>>,
    child_order: ChildOrder,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    child_order.hash(&mut hasher);
    collapsed_groups.len().hash(&mut hasher);
    let mut collapsed_acc = 0u64;
    for key in collapsed_groups {
        collapsed_acc ^= hash_single(key);
    }
    collapsed_acc.hash(&mut hasher);

    expanded_items.len().hash(&mut hasher);
    let mut expanded_acc = 0u64;
    for key in expanded_items {
        let mut h = DefaultHasher::new();
        key.hash(&mut h);
        if let Some(children) = item_children.get(key) {
            children.len().hash(&mut h);
            for child in children {
                child.key.hash(&mut h);
                child.item_type.hash(&mut h);
                child.title.hash(&mut h);
                child.content_type.hash(&mut h);
                // Both can change which file is the main one.
                child.link_mode.hash(&mut h);
                child.has_file.hash(&mut h);
                child.annotation_count.hash(&mut h);
            }
        }
        expanded_acc ^= h.finish();
    }
    expanded_acc.hash(&mut hasher);
    hasher.finish()
}

/// Lightweight, allocation-free content fingerprint over loaded items and group buckets.
/// Only evaluated when `RowCacheKey` changes (never on scroll frames).
fn items_content_fingerprint(
    items: &[ItemSummary],
    groups: &[zn_ui_state::ItemGroup],
    total_items: i64,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    items.len().hash(&mut hasher);
    total_items.hash(&mut hasher);
    items.first().map(|it| it.key.as_str()).hash(&mut hasher);
    items.last().map(|it| it.key.as_str()).hash(&mut hasher);
    for item in items {
        let fields = item.fields.as_ref();
        item.key.hash(&mut hasher);
        item.item_type.hash(&mut hasher);
        item.title.hash(&mut hasher);
        item.creators_summary.hash(&mut hasher);
        item.year.hash(&mut hasher);
        item.publication.as_deref().hash(&mut hasher);
        item.date_added.hash(&mut hasher);
        fields
            .and_then(|m| trimmed_str(m.get("dateModified")))
            .hash(&mut hasher);
        if let Some(ref pa) = item.primary_attachment {
            1u8.hash(&mut hasher);
            pa.key.hash(&mut hasher);
            pa.content_type.hash(&mut hasher);
        } else {
            0u8.hash(&mut hasher);
        }
        item.attachment_count.hash(&mut hasher);
        item.note_count.hash(&mut hasher);
        if let Some(ref tags) = item.tags {
            tags.len().hash(&mut hasher);
            for t in tags {
                t.tag.hash(&mut hasher);
            }
        } else {
            0usize.hash(&mut hasher);
        }
        let doi_val = fields.and_then(|m| m.get("DOI"));
        let doi_str = trimmed_str(doi_val);
        let url_str = if is_regular(item) {
            fields.and_then(|m| trimmed_str(m.get("url")))
        } else {
            None
        };
        fields
            .is_some_and(|m| has_abstract_val(m.get("abstractNote")))
            .hash(&mut hasher);
        has_clean_doi_val(doi_val).hash(&mut hasher);
        has_item_citekey_fields(fields).hash(&mut hasher);
        has_webpage_from_fields(item, url_str, doi_str).hash(&mut hasher);
    }
    groups.len().hash(&mut hasher);
    for g in groups {
        g.value.as_deref().hash(&mut hasher);
        g.count.hash(&mut hasher);
    }
    hasher.finish()
}

fn card_sync_state(st: &AppState) -> CardListSyncState {
    CardListSyncState {
        base_query_sig: card_base_query_sig(st),
        items_len: st.items.len(),
        first_item_key: st.items.first().map(|it| it.key.clone()),
        last_item_key: st.items.last().map(|it| it.key.clone()),
        content_fingerprint: items_content_fingerprint(&st.items, &st.groups, st.total_items),
        structure_sig: card_structure_sig(
            &st.collapsed_groups,
            &st.expanded_items,
            &st.item_children,
            st.child_order,
        ),
        avg_card_h_bits: 0,
    }
}

/// True when a background reload arrived mid-scroll for the exact same view/query/sort/group and
/// expand/collapse state without shrinking or replacing the loaded prefix, so its O(N) row and
/// `ListState` rebuild can safely defer until scrolling settles.
fn can_defer_non_structural_reload(
    is_scrolling: bool,
    has_rendered_rows: bool,
    prev: &CardListSyncState,
    next_query_sig: u64,
    next_structure_sig: u64,
    next_items: &[ItemSummary],
) -> bool {
    is_scrolling
        && has_rendered_rows
        && prev.items_len > 0
        && prev.base_query_sig == next_query_sig
        && prev.structure_sig == next_structure_sig
        && next_items.len() >= prev.items_len
        && next_items.first().map(|it| it.key.as_str()) == prev.first_item_key.as_deref()
}

/// Update `card_thumbs` with the PDF attachment keys and site favicon hosts currently visible
/// (plus near-edge buffer) and pre-warm a directional prefetch band (`+16` rows ahead in scroll
/// direction, `+4` rows behind; on initial load before scrolling, first `24` rows below the
/// viewport).
pub(crate) fn sync_visible_thumb_keys(
    this: &mut ItemsPaneView,
    cx: &mut Context<ItemsPaneView>,
) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (this, cx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if this.card_rows.is_empty() {
            this.card_thumbs
                .set_visible_attachment_keys(std::iter::empty());
            this.card_thumbs
                .set_visible_favicon_hosts(std::iter::empty::<&str>());
            return;
        }
        let row_count = this.card_rows.len();
        let top = this.card_list_state.logical_scroll_top();
        let start_row = top.item_ix.min(row_count);
        let vh = f32::from(this.card_list_state.viewport_bounds().size.height);
        let end_row = if vh > 0.0 && this.scrollbar.model.rows() == row_count {
            let top_y = this
                .scrollbar
                .model
                .offset_of(start_row, f32::from(top.offset_in_item));
            let (last_vis, _) = this.scrollbar.model.row_at(top_y + vh + 200.0);
            (last_vis + 2).min(row_count)
        } else {
            (start_row + 20).min(row_count)
        };
        let vis_start = start_row.saturating_sub(2).min(end_row);

        // Directional prefetch band without widening GPUI's `ListState` overdraw:
        // - Initial load (dir == 0): pre-warm first 24 rows below the viewport.
        // - Scrolling down (dir > 0): +16 rows ahead (below), +4 rows behind (above).
        // - Scrolling up (dir < 0): +16 rows ahead (above), +4 rows behind (below).
        let (prefetch_above_start, prefetch_below_end) = match this.card_scroll_dir {
            d if d < 0 => (
                vis_start.saturating_sub(16),
                (end_row + 4).min(row_count),
            ),
            d if d > 0 => (
                vis_start.saturating_sub(4),
                (end_row + 16).min(row_count),
            ),
            _ => (
                vis_start.saturating_sub(4),
                (end_row + 24).min(row_count),
            ),
        };

        let (tile_w, tile_h, prefetch_targets, prefetch_favicon_hosts) = {
            let st = this.state.read(cx);
            let cfg = st.card_view_config();
            if matches!(cfg.tile, CardTileMode::Off) {
                this.card_thumbs
                    .set_visible_attachment_keys(std::iter::empty());
                this.card_thumbs
                    .set_visible_favicon_hosts(std::iter::empty::<&str>());
                return;
            }
            let (tile_w, tile_h) = if cfg.density == CardDensity::Compact {
                (40.0, 52.0)
            } else {
                (44.0, 58.0)
            };

            // Visible set stays strictly on-screen + near-edge so visible cards always beat
            // prefetched cards in queue scheduling, eviction, and GPU promotion.
            let keys = this.card_rows[vis_start..end_row]
                .iter()
                .filter_map(|row| {
                    let ListRow::Item { item_index, .. } = row else {
                        return None;
                    };
                    let item = st.items.get(*item_index)?;
                    crate::card_thumbs::pdf_attachment_key(item)
                });
            this.card_thumbs.set_visible_attachment_keys(keys);

            let fetch_site_icons =
                cfg.fetch_site_icons && !matches!(cfg.tile, CardTileMode::PdfOnly);
            if fetch_site_icons {
                let visible_hosts = this.card_rows[vis_start..end_row]
                    .iter()
                    .filter_map(|row| {
                        let ListRow::Item { item_index, .. } = row else {
                            return None;
                        };
                        let item = st.items.get(*item_index)?;
                        if crate::card_thumbs::pdf_attachment_key(item).is_some() {
                            return None;
                        }
                        match resolve_card_tile(item, cfg.tile, webpage_of(item).as_deref()) {
                            Some(CardTile::Site { host, .. }) => Some(host),
                            _ => None,
                        }
                    });
                this.card_thumbs.set_visible_favicon_hosts(visible_hosts);
            } else {
                this.card_thumbs
                    .set_visible_favicon_hosts(std::iter::empty::<&str>());
            }

            // Collect uncached directional prefetch rows ordered farthest-to-nearest in the
            // scroll direction so LIFO workers decode the closest incoming cards first.
            let mut targets: Vec<(String, Option<String>)> = Vec::new();
            let mut favicon_hosts: Vec<String> = Vec::new();
            let push_row = |row: &ListRow,
                            out_pdf: &mut Vec<(String, Option<String>)>,
                            out_fav: &mut Vec<String>| {
                let ListRow::Item { item_index, .. } = row else {
                    return;
                };
                let Some(item) = st.items.get(*item_index) else {
                    return;
                };
                if let Some((att_key, path_hint)) =
                    crate::card_thumbs::pdf_attachment_key_and_path(item)
                {
                    if !this.card_thumbs.has_exact_pdf_thumb(att_key, tile_w) {
                        out_pdf.push((att_key.to_owned(), path_hint.map(str::to_owned)));
                    }
                } else if fetch_site_icons
                    && let Some(CardTile::Site { host, .. }) =
                        resolve_card_tile(item, cfg.tile, webpage_of(item).as_deref())
                    && !this.card_thumbs.has_cached_site_favicon(&host)
                {
                    out_fav.push(host);
                }
            };

            if this.card_scroll_dir < 0 {
                for row in this.card_rows[end_row..prefetch_below_end].iter().rev() {
                    push_row(row, &mut targets, &mut favicon_hosts);
                }
                for row in &this.card_rows[prefetch_above_start..vis_start] {
                    push_row(row, &mut targets, &mut favicon_hosts);
                }
            } else {
                for row in &this.card_rows[prefetch_above_start..vis_start] {
                    push_row(row, &mut targets, &mut favicon_hosts);
                }
                for row in this.card_rows[end_row..prefetch_below_end].iter().rev() {
                    push_row(row, &mut targets, &mut favicon_hosts);
                }
            }

            (tile_w, tile_h, targets, favicon_hosts)
        };

        for (att_key, path_hint) in &prefetch_targets {
            this.card_thumbs.request_pdf_thumb_with_hint(
                att_key,
                path_hint.as_deref(),
                tile_w,
                tile_h,
                &this.state,
                cx,
            );
        }
        for host in &prefetch_favicon_hosts {
            this.card_thumbs.request_site_favicon(host, true, cx);
        }
    }
}

/// Compute a minimal `(old_start, old_end, new_count)` splice transforming `old` into `new`
/// while preserving unchanged leading and trailing rows. Returns `None` if no leading or
/// trailing row is shared.
fn diff_card_rows(old: &[ListRow], new: &[ListRow]) -> Option<(usize, usize, usize)> {
    let max_prefix = old.len().min(new.len());
    let prefix = old[..max_prefix]
        .iter()
        .zip(&new[..max_prefix])
        .take_while(|(a, b)| a == b)
        .count();
    let rem_old = old.len() - prefix;
    let rem_new = new.len() - prefix;
    let max_suffix = rem_old.min(rem_new);
    let suffix = old[old.len() - max_suffix..]
        .iter()
        .rev()
        .zip(new[new.len() - max_suffix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    if prefix == 0 && suffix == 0 {
        return None;
    }
    let old_end = old.len() - suffix;
    let new_mid = new.len() - prefix - suffix;
    Some((prefix, old_end, new_mid))
}

pub(crate) fn render_cards_view(
    this: &mut ItemsPaneView,
    theme: &ThemeTokens,
    stretch: f32,
    cx: &mut Context<ItemsPaneView>,
) -> gpui::AnyElement {
    let is_scrolling = this.card_thumbs.is_scrolling();
    let (
        row_key,
        show_loading_skeleton,
        dim_for_search,
        compact_density,
        is_empty,
        empty_msg,
        cur_sync,
        rows_rebuilt,
        deferred_reload,
        skipped_identical,
        splice_plan,
        all_selected,
    ) = {
        let st = this.state.read(cx);
        if st.selected_keys.len() <= 1 {
            this.scrollbar.drag_arm.clear();
        }
        let compact_density = st.card_density == CardDensity::Compact;
        let show_loading_skeleton = (st.view == LibraryView::Duplicates && st.duplicates_loading)
            || (st.search_pending && st.items.is_empty());
        let dim_for_search = st.search_pending && !st.items.is_empty();
        let key = crate::RowCacheKey::from_state(st);
        let mut rows_rebuilt = false;
        let mut deferred_reload = false;
        let mut skipped_identical = false;
        let mut cur_sync: Option<CardListSyncState> = None;
        let mut splice_plan: Option<(usize, usize, usize)> = None;
        if !show_loading_skeleton && this.card_rows_key != Some(key) {
            let has_rendered_rows =
                !this.card_rows.is_empty() && this.card_list_count == this.card_rows.len();
            let prev = &this.scrollbar.card_sync;
            // While a typed search waits for its results, the rows still belong to the last one.
            let next_query_sig = if st.search_pending && has_rendered_rows {
                prev.base_query_sig
            } else {
                card_base_query_sig(st)
            };
            let next_structure_sig = card_structure_sig(
                &st.collapsed_groups,
                &st.expanded_items,
                &st.item_children,
                st.child_order,
            );
            if can_defer_non_structural_reload(
                is_scrolling,
                has_rendered_rows,
                prev,
                next_query_sig,
                next_structure_sig,
                &st.items,
            ) {
                deferred_reload = true;
            } else {
                let sync = CardListSyncState {
                    base_query_sig: next_query_sig,
                    items_len: st.items.len(),
                    first_item_key: st.items.first().map(|it| it.key.clone()),
                    last_item_key: st.items.last().map(|it| it.key.clone()),
                    content_fingerprint: items_content_fingerprint(
                        &st.items,
                        &st.groups,
                        st.total_items,
                    ),
                    structure_sig: next_structure_sig,
                    avg_card_h_bits: prev.avg_card_h_bits,
                };
                if has_rendered_rows && prev.same_rows(&sync) {
                    // Background reload returned identical rows: skip rebuilding `card_rows`,
                    // `ScrollModel`, and `ListState`.
                    this.card_rows_key = Some(key);
                    skipped_identical = true;
                } else {
                    let new_rows = build_rows(st, this.scope());
                    let same_prefix = prev.items_len > 0
                        && this.card_list_count == this.card_rows.len()
                        && this.card_list_count > 0
                        && prev.base_query_sig == sync.base_query_sig
                        && st.items.len() >= prev.items_len
                        && st.items.first().map(|it| it.key.as_str())
                            == prev.first_item_key.as_deref()
                        && st
                            .items
                            .get(prev.items_len - 1)
                            .map(|it| it.key.as_str())
                            == prev.last_item_key.as_deref();
                    if same_prefix {
                        splice_plan = diff_card_rows(&this.card_rows, &new_rows);
                    }
                    this.card_rows = new_rows;
                    this.card_rows_key = Some(key);
                    cur_sync = Some(sync);
                    rows_rebuilt = true;
                }
            }
        }
        let is_empty = st.items.is_empty() || this.card_rows.is_empty();
        let empty_msg: gpui::SharedString = match st.view {
            LibraryView::Publications => tr(MsgId::ListEmptyPublications),
            LibraryView::Trash => tr(MsgId::ListEmptyTrashTitle),
            LibraryView::Duplicates => tr(MsgId::ListEmptyDuplicates),
            _ => crate::empty_list_message(st),
        };
        // Only the checkboxes show this, and `all_items_selected` reuses the selection cache.
        let all_selected = !is_empty && st.show_list_checkboxes && this.all_selected(st);
        (
            key,
            show_loading_skeleton,
            dim_for_search,
            compact_density,
            is_empty,
            empty_msg,
            cur_sync,
            rows_rebuilt,
            deferred_reload,
            skipped_identical,
            splice_plan,
            all_selected,
        )
    };

    if deferred_reload {
        this.card_thumbs.request_settle_notify(cx);
    }

    if show_loading_skeleton {
        this.inertia.cancel();
        if this.card_list_count != 0 {
            this.card_list_state.reset(0);
            this.card_list_count = 0;
        }
        this.scrollbar.card_sync = CardListSyncState::default();
        return div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .size_full()
            .overflow_hidden()
            .child(zn_ui_theme::skeleton::list_rows(8, compact_density, theme))
            .into_any_element();
    }

    let row_count = this.card_rows.len();

    if is_empty {
        this.inertia.cancel();
        if this.card_list_count != 0 {
            this.card_list_state.reset(0);
            this.card_list_count = 0;
        }
        this.scrollbar.card_sync = CardListSyncState::default();
        if this.new_tab.is_some() {
            return crate::new_tab::render_empty(this, theme, cx);
        }
        return div()
            .flex()
            .flex_1()
            .size_full()
            .items_start()
            .justify_center()
            .pt(px(40.))
            .child(
                div()
                    .max_w(px(420.))
                    .px(px(16.))
                    .text_center()
                    .text_size(px(13. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .debug_selector({
                        let message = empty_msg.clone();
                        move || format!("empty-list: {message}")
                    })
                    .child(empty_msg),
            )
            .into_any_element();
    }

    // A card's height follows its content, the card options, whether actions sit in the right rail
    // (`Medium`/`Wide`/`Spacious` are height-invariant), and the UI scale. Only when one of those
    // changes is every row measured again (keeping scroll position) and the scrollbar's height
    // model rebuilt.
    let tier = CardTier::of(this.card_pane_width.get(), theme.scale);
    let cfg = this.card_config(cx);
    let layout_key = card_layout_key(&cfg, tier, theme.scale);
    let layout_changed = this.card_layout_key != Some(layout_key);

    // Heights of every row (each card's own height, fixed header and child heights) are computed
    // in a SINGLE pass per rebuild and reused for both `ScrollModel` and `CardListSyncState`.
    // When a background reload returned identical rows (or was deferred mid-scroll), skip the
    // height pass completely.
    let effective_row_key = if deferred_reload {
        this.card_rows_key.unwrap_or(row_key)
    } else {
        row_key
    };
    let sb_key = (effective_row_key, ViewMode::Cards, theme.scale.to_bits());
    if skipped_identical && !layout_changed && this.scrollbar.model.rows() == row_count {
        this.scrollbar_model_key = Some(sb_key);
    }
    if layout_changed || this.scrollbar_model_key != Some(sb_key) {
        let st = this.state.read(cx);
        let m = CardMetrics::new(cfg.density == CardDensity::Compact, theme.scale);
        let (header_h, child_h, child_tail) =
            crate::scrollbar::card_heights(cfg.density == CardDensity::Compact, theme.scale);
        let unloaded = (st.total_items.max(0) as usize).saturating_sub(st.items.len());
        let fallback_h = st
            .items
            .first()
            .map(|item| card_item_height_of_with_metrics(item, &cfg, tier, &m))
            .unwrap_or(96.0);
        let (model, avg_card_h) = crate::scrollbar::card_model_single_pass(
            &this.card_rows,
            |ix| {
                st.items
                    .get(ix)
                    .map(|item| card_item_height_of_with_metrics(item, &cfg, tier, &m))
                    .unwrap_or(fallback_h)
            },
            fallback_h,
            header_h,
            child_h,
            child_tail,
            unloaded,
        );
        this.scrollbar.model = model;
        this.scrollbar.card_sync.avg_card_h_bits = avg_card_h.to_bits();
        this.scrollbar_model_key = Some(sb_key);
    }

    let est_row_h = this
        .scrollbar
        .card_sync
        .est_row_height(this.scrollbar.model.loaded_height(), row_count);

    let mut did_reset = false;
    let mut did_remeasure = false;
    if rows_rebuilt {
        if let Some((old_start, old_end, new_mid)) = splice_plan {
            if old_start != old_end || new_mid != 0 {
                this.card_list_state.splice(old_start..old_end, new_mid);
                // Populate uniform height hints on newly spliced unmeasured items without
                // setting `reset` or clearing `scroll_anchor`, so wheel events are never
                // dropped and fast flicks >180px never clamp to zero-height tails.
                let _ = this
                    .card_list_state
                    .clone()
                    .with_uniform_item_height(px(est_row_h));
            } else {
                this.card_list_state.remeasure();
                did_remeasure = true;
            }
        } else {
            this.card_list_state
                .reset_with_uniform_height(row_count, px(est_row_h));
            did_reset = true;
        }
        this.card_list_count = row_count;
        if let Some(mut sync) = cur_sync {
            sync.avg_card_h_bits = this.scrollbar.card_sync.avg_card_h_bits;
            this.scrollbar.card_sync = sync;
        }
    } else if !deferred_reload && this.card_list_count != row_count {
        this.card_list_state
            .reset_with_uniform_height(row_count, px(est_row_h));
        this.card_list_count = row_count;
        let mut sync = card_sync_state(this.state.read(cx));
        sync.avg_card_h_bits = this.scrollbar.card_sync.avg_card_h_bits;
        this.scrollbar.card_sync = sync;
        did_reset = true;
    }

    if did_reset {
        this.inertia.cancel();
    }

    if layout_changed {
        if !did_reset && !did_remeasure {
            this.card_list_state.remeasure();
        }
        if matches!(cfg.tile, CardTileMode::Off) {
            this.card_thumbs.clear();
        }
        this.card_layout_key = Some(layout_key);
    }

    sync_visible_thumb_keys(this, cx);

    let entity = cx.entity().clone();
    let row_theme = std::rc::Rc::new(theme.clone());
    let vlist = list(this.card_list_state.clone(), move |row_idx, window, cx| {
        let row_theme = row_theme.clone();
        let a11y = window.is_a11y_active();
        entity.update(cx, |this, cx| {
            let row = render_card_list_row(this, row_idx, all_selected, a11y, &row_theme, cx);
            #[cfg(not(target_arch = "wasm32"))]
            let row = {
                let paper_key = match this.card_rows.get(row_idx) {
                    Some(ListRow::Item { item_index, expanded: true }) => {
                        this.state.read(cx).items.get(*item_index).map(|item| item.key.clone())
                    }
                    Some(ListRow::Child { parent_key, .. }) => Some(parent_key.clone()),
                    _ => None,
                };
                match paper_key {
                    Some(key) => {
                        let list = this.card_list_state.clone();
                        crate::file_drop::paper_drop_row(
                            row,
                            &key,
                            None,
                            &this.state,
                            &this.file_drop_paper,
                            move || list.viewport_bounds(),
                            &row_theme,
                            cx,
                        )
                    }
                    None => row,
                }
            };
            row
        })
    });
    let scrollbar = crate::scrollbar::render_scrollbar(this, ViewMode::Cards, theme, cx);
    scrolling_list(this, vlist, scrollbar, stretch, dim_for_search, theme, cx)
}

/// The box around a list of cards or results: the wheel, the stretch at its ends, the scrollbar, and its width.
pub(crate) fn scrolling_list(
    this: &ItemsPaneView,
    vlist: gpui::List,
    scrollbar: Option<AnyElement>,
    stretch: f32,
    dim_for_search: bool,
    theme: &ThemeTokens,
    cx: &mut Context<ItemsPaneView>,
) -> AnyElement {
    let (edge_state, inertia_edge_state) = (this.scrolled_list().clone(), this.scrolled_list().clone());
    let inertia_wheel = inertia_listener(&this.inertia, move || card_list_edges(&inertia_edge_state));
    let wheel = elastic_listener(&this.elastic, move || card_list_edges(&edge_state));
    // The tag pills, the footer's actions and the layout tier follow the row's measured width, so
    // a resize re-renders the visible cards once with the new width and never cuts a pill or a
    // button mid-word.
    let measured_width = this.card_pane_width.clone();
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
            if should_notify_card_width_change(measured_width.get(), width, scale) {
                measured_width.set(width);
                crate::redraw_with_new_width(&entity_for_width, cx);
            }
        })
        .child(inertia_wheel)
        .child(wheel)
        .child(stretch_layer(stretch, vlist.size_full()))
        .children(scrollbar)
        .into_any_element()
}

fn render_card_list_row(
    this: &mut ItemsPaneView,
    row_idx: usize,
    all_selected: bool,
    a11y: bool,
    theme: &ThemeTokens,
    cx: &mut Context<ItemsPaneView>,
) -> AnyElement {
    let item_row = match this.card_rows.get(row_idx) {
        Some(ListRow::Item {
            item_index,
            expanded,
        }) => Some((*item_index, *expanded)),
        Some(_) => None,
        None => return div().into_any_element(),
    };
    if let Some((item_index, expanded)) = item_row {
        return render_card_item_row(this, row_idx, item_index, expanded, all_selected, a11y, theme, cx);
    }

    let compact = this.card_config(cx).density == CardDensity::Compact;
    match this.card_rows.get(row_idx) {
        Some(ListRow::GroupHeader {
            label,
            count,
            group_key,
            collapsed,
        }) => render_group_header(
            &this.state,
            row_idx,
            label,
            *count,
            group_key,
            *collapsed,
            a11y,
            theme,
        )
        .into_any_element(),
        Some(ListRow::Child {
            parent_index,
            parent_key,
            child,
            child_index,
            is_last,
            is_main,
        }) => render_card_child_row(
            &this.state,
            this.new_tab_id(),
            parent_key,
            child,
            *parent_index,
            *child_index,
            row_idx,
            *is_last,
            *is_main,
            compact,
            crate::scrollbar::card_child_height(compact, theme.scale),
            &this.focus_handle,
            &this.selected_child,
            a11y,
            theme,
        )
        .into_any_element(),
        Some(ListRow::Item { .. }) | None => div().into_any_element(),
    }
}

/// One card row. The tile's thumbnail or favicon is requested first (that needs the view
/// mutably), then the card is drawn from the state.
#[expect(clippy::too_many_arguments, reason = "the row's place in the list and what the pane decided for the frame")]
fn render_card_item_row(
    this: &mut ItemsPaneView,
    row_idx: usize,
    item_index: usize,
    expanded: bool,
    all_selected: bool,
    a11y: bool,
    theme: &ThemeTokens,
    cx: &mut Context<ItemsPaneView>,
) -> AnyElement {
    let tier = CardTier::of(this.card_pane_width.get(), theme.scale);
    if this.state.read(cx).shown_card_fields().any(is_plugin_column_id) {
        let state = this.state.clone();
        cx.defer(move |cx| state.update(cx, |st, cx| st.request_plugin_cells(&[item_index], cx)));
    }
    let prepared = {
        let st = this.state.read(cx);
        st.items.get(item_index).map(|item| {
            let cfg = this.card_config(cx);
            let webpage = webpage_of(item);
            let tile = if matches!(cfg.tile, CardTileMode::Off) {
                None
            } else {
                resolve_card_tile(item, cfg.tile, webpage.as_deref())
            };
            let tile_w = if cfg.density == CardDensity::Compact {
                40.0
            } else {
                44.0
            };
            let pdf_path_hint = if matches!(tile, Some(CardTile::Pdf { .. })) {
                crate::card_thumbs::pdf_attachment_key_and_path(item).and_then(|(key, path)| {
                    if this.card_thumbs.has_exact_pdf_thumb(key, tile_w) {
                        None
                    } else {
                        path.map(str::to_owned)
                    }
                })
            } else {
                None
            };
            (cfg, webpage, tile, pdf_path_hint)
        })
    };
    let Some((cfg, webpage, tile, pdf_path_hint)) = prepared else {
        return div().w_full().into_any_element();
    };
    let m = CardMetrics::new(cfg.density == CardDensity::Compact, theme.scale);

    let mut pdf_image = None;
    let mut site_favicon = None;
    match &tile {
        Some(CardTile::Pdf { att_key, .. }) => {
            this.card_thumbs.request_pdf_thumb_with_hint(
                att_key,
                pdf_path_hint.as_deref(),
                m.tile_w,
                m.tile_h,
                &this.state,
                cx,
            );
            pdf_image = this.card_thumbs.cached_pdf_thumb(att_key, m.tile_w);
        }
        Some(CardTile::Site { host, .. }) => {
            this.card_thumbs
                .request_site_favicon(host, cfg.fetch_site_icons, cx);
            site_favicon = this.card_thumbs.cached_site_favicon(host);
        }
        None => {}
    }

    let st = this.state.read(cx);
    let Some(item) = st.items.get(item_index) else {
        return div().w_full().into_any_element();
    };
    let tile_el = tile.map(|tile| {
        render_card_tile(
            &tile,
            row_idx,
            m.tile_w,
            m.tile_h,
            pdf_image,
            site_favicon,
            theme,
        )
    });
    let ctx = CardRowCtx {
        state: &this.state,
        st,
        cfg: &cfg,
        tier,
        m,
        focus_handle: &this.focus_handle,
        theme,
        card_width: this.card_pane_width.get(),
        all_selected,
        a11y,
        drag_arm: &this.scrollbar.drag_arm,
        selected_child: &this.selected_child,
        new_tab: this.new_tab_id(),
    };
    render_card_row(&ctx, item, item_index, row_idx, expanded, webpage, tile_el)
}

#[expect(clippy::too_many_arguments, reason = "plain values of one heading")]
fn render_group_header(
    state: &Entity<AppState>,
    row_idx: usize,
    label: &str,
    count: i64,
    group_key: &str,
    collapsed: bool,
    a11y: bool,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let state_c = state.clone();
    let gkey = group_key.to_owned();
    let glass = theme.glass;
    let head_bg = theme.section_header_bg();
    let hover_bg = theme.section_header_hover();
    let (pad_top, pad_bottom) = group_header_padding(theme.scale);

    // Natural height (padding + content): a fixed, bottom-anchored box used to clip the top
    // padding and push the label above centre.
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .justify_center()
        .child(
            div()
                .id(("card-group-hdr", row_idx))
                .role(Role::Heading)
                .aria_level(3)
                .when(a11y, |d| d.aria_label(format!("{label} ({count})")))
                .aria_expanded(!collapsed)
                .relative()
                .flex_row_dir(theme.dir)
                .flex_none()
                .w_full()
                .items_center()
                .gap(px(8.))
                .border_t_1()
                .border_b_1()
                .border_color(theme.section_header_border())
                .bg(head_bg)
                .px(px(20.))
                .pt(px(pad_top))
                .pb(px(pad_bottom))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| {
                    s.bg(glass.accordion_pressed_fill(head_bg))
                        .shadow(glass.accordion_pressed_shadows())
                })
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
                        .text_size(px(16.7 * theme.scale))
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
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary)
                                .whitespace_nowrap()
                                .child(format_number(count)),
                        ),
                )
                .child(div().flex_1())
                .child(icon(
                    if collapsed {
                        theme.dir.directional_icon("chevron-right")
                    } else {
                        "chevron-down"
                    },
                    16.,
                    theme.muted_foreground,
                )),
        )
}

/// What every card of one frame shares.
struct CardRowCtx<'a> {
    state: &'a Entity<AppState>,
    st: &'a AppState,
    cfg: &'a CardViewConfig,
    tier: CardTier,
    m: CardMetrics,
    focus_handle: &'a FocusHandle,
    theme: &'a ThemeTokens,
    /// Measured width of the list rows (0 until the first layout).
    card_width: f32,
    all_selected: bool,
    /// Something reads the accessibility tree, so rows need their names.
    a11y: bool,
    drag_arm: &'a MultiDragArm,
    selected_child: &'a Rc<RefCell<Option<(String, String)>>>,
    /// The New Tab page that shows the card: a click opens it there.
    new_tab: Option<&'a SharedString>,
}

/// One card in the Folio Split layout:
///
/// ```text
/// [checkbox] [type icon] | Title                         [mark row ] [tile]
///            [twisty   ] | Authors                       [actions  ]
///                        | Venue · Type  doi  @key
///                        | Abstract (2 lines), spanning under the rail and the tile
///                        | Tags
///                        | Narrow only: [actions]                [mark row]
/// ```
///
/// Every enabled control is visible at rest; hover only brightens the surface and the buttons.
fn render_card_row(
    ctx: &CardRowCtx<'_>,
    item: &ItemSummary,
    index: usize,
    row_idx: usize,
    expanded: bool,
    webpage: Option<String>,
    tile_el: Option<AnyElement>,
) -> AnyElement {
    let CardRowCtx {
        state,
        st,
        cfg,
        tier,
        m,
        focus_handle,
        theme,
        card_width,
        all_selected,
        a11y,
        drag_arm,
        selected_child: _,
        new_tab,
    } = *ctx;
    let key = item.key.clone();
    let title_str = if item.title.trim().is_empty() {
        tr(MsgId::ListUntitledItem).to_string()
    } else {
        item.title.clone()
    };
    let selected = all_selected || st.is_selected(&item.key);
    let unread = cfg.show_unread && st.is_unread(item);
    let has_children = card_has_children(item);
    let lead_column = lead_column_shown(cfg, has_children);
    let mark = has_mark(item, cfg);
    let actions: Vec<CardAction> = card_actions(item, cfg, webpage.is_some()).collect();
    let tile_present = tile_el.is_some();
    let row_h = card_item_height_with_metrics(item, cfg, tier, tile_present, !actions.is_empty(), &m);
    let hover_card_bg = theme.glass.row_hover;
    let hover_btn_bg = with_alpha(theme.foreground, 0.08);
    let item_lang = field_str(item, "language");
    let item_lang_opt = item_lang.as_deref();
    // Width of the main column; 0 until the list has been laid out once.
    let main_w = if card_width > 0.0 {
        (card_width - card_chrome_w(cfg, lead_column)).max(0.0)
    } else {
        0.0
    };

    // Lead column: item type icon, with the expand twisty beneath it.
    let lead_col = if lead_column {
        let mut col = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(CARD_ICON_COL_W))
            .items_center()
            .pt(px(CARD_LEAD_PT));
        if cfg.show_icons {
            col = col.child(icon(
                item_type_icon(&item.item_type),
                m.icon_sz,
                with_alpha(theme.muted_foreground, 0.80),
            ));
        }
        if has_children {
            let state_tw = state.clone();
            let key_tw = key.clone();
            let sel_child_tw = ctx.selected_child.clone();
            let tw_ring = focus_ring_shadows(theme);
            col = col.child(
                div()
                    .id(("card-twisty", row_idx))
                    .tab_index(0)
                    .role(Role::DisclosureTriangle)
                    .aria_label(if expanded {
                        tr(MsgId::ListCollapseChildren)
                    } else {
                        tr(MsgId::ListExpandChildren)
                    })
                    .aria_expanded(expanded)
                    .when(cfg.show_icons, |d| d.mt(px(m.twisty_mt)))
                    .flex()
                    .flex_none()
                    .size(px(m.twisty_sz))
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_sm))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_btn_bg))
                    .focus_visible(move |s| s.shadow(tw_ring))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_tw.update(cx, |st, cx| {
                            let closing = st.expanded_items.contains(&key_tw);
                            st.toggle_item_children(&key_tw, cx);
                            if closing {
                                let mut slot = sel_child_tw.borrow_mut();
                                if slot.as_ref().is_some_and(|(p, _)| p == &key_tw) {
                                    *slot = None;
                                }
                            }
                        });
                    })
                    .child(icon(
                        if expanded {
                            "chevron-down"
                        } else {
                            theme.dir.directional_icon("chevron-right")
                        },
                        m.twisty_sz - 4.,
                        theme.muted_foreground,
                    )),
            );
        }
        Some(col)
    } else {
        None
    };

    // Head: title, authors and source line.
    let title_dir = field_direction("title", None, item_lang_opt).resolve(&title_str);
    let title_display = if title_dir == Dir::Rtl {
        bidi_isolate(&title_str, Dir::Rtl)
    } else {
        title_str.clone()
    };
    let mut head = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(
            div()
                .min_w_0()
                .font_family(theme.font_title.clone())
                .text_size(px(m.title_font))
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(px(m.title_lh))
                .text_color(theme.foreground)
                .truncate()
                .when(title_dir == Dir::Rtl, |d| d.text_right())
                .child(title_display),
        );
    if has_authors(item) {
        let authors = authors_text(item).trim().to_owned();
        let authors_dir = field_direction("creator", None, item_lang_opt).resolve(&authors);
        let authors_display = if authors_dir == Dir::Rtl {
            bidi_isolate(&authors, Dir::Rtl)
        } else {
            authors
        };
        head = head.child(
            div()
                .mt(px(m.meta_mt))
                .min_w_0()
                .text_size(px(m.meta_font))
                .line_height(px(m.meta_lh))
                .text_color(theme.muted_foreground)
                .truncate()
                .when(authors_dir == Dir::Rtl, |d| d.text_right())
                .child(authors_display),
        );
    }
    if has_source_line(item, cfg) {
        head = head.child(render_source_line(
            item,
            cfg,
            tier,
            &m,
            webpage.as_deref(),
            item_lang_opt,
            theme,
        ));
    }

    // Labels follow the tier. The narrow footer also fits whole buttons beside the mark row.
    let footer_notes = !tier.actions_in_rail() && has_notes_button(item, cfg);
    let (primary_labeled, secondary_labeled, visible_actions) = if tier.actions_in_rail() {
        (
            tier.primary_labeled(),
            tier.secondary_labeled(),
            actions.len(),
        )
    } else {
        let width = |action: CardAction, labeled: bool| {
            let lbl = localized_action_label(action, item);
            card_action_button_width(lbl.as_ref(), labeled, m.compact, m.scale)
        };
        let planned: Vec<f32> = actions.iter().map(|&a| width(a, a.is_primary())).collect();
        let icons: Vec<f32> = actions.iter().map(|&a| width(a, false)).collect();
        let notes_w = if footer_notes {
            card_count_chip_width(&item.note_count.to_string(), true, m.compact, m.scale)
                + if mark { MARK_GAP } else { 0.0 }
        } else {
            0.0
        };
        let mark_w = if mark || footer_notes {
            (if mark {
                mark_row_width(item, cfg, &m)
            } else {
                0.0
            }) + notes_w
                + CARD_FOOTER_GAP
        } else {
            0.0
        };
        let available = if main_w > 0.0 {
            (main_w - mark_w).max(1.0)
        } else {
            0.0
        };
        let fit = fit_card_actions(&planned, &planned, &icons, available, CARD_ACTION_GAP);
        (fit.primary_labeled, false, fit.visible_count)
    };
    let visible = &actions[..visible_actions.min(actions.len())];
    let strip = (!visible.is_empty()).then(|| {
        render_action_strip(
            visible,
            primary_labeled,
            secondary_labeled,
            state,
            item,
            &title_str,
            webpage.as_deref(),
            new_tab,
            row_idx,
            &m,
            theme,
        )
    });
    let mark_row = mark.then(|| render_mark_row(state, item, cfg, index, row_idx, &m, theme));

    // Top band: head, then the rail (mark row above the actions), then the tile. The rail and the
    // tile size to what they hold, so turning a part off gives its width back to the head.
    let mut band = div().flex_row_dir(theme.dir).w_full().items_start().child(head);
    let mut footer_strip = None;
    let mut footer_mark = None;
    if tier.actions_in_rail() {
        if strip.is_some() || mark_row.is_some() {
            band = band.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .items_end_dir(theme.dir)
                    .gap(px(m.rail_gap))
                    .ms(theme.dir, px(m.band_gap))
                    .children(mark_row)
                    .children(strip),
            );
        }
    } else {
        footer_strip = strip;
        footer_mark = mark_row;
    }
    if let Some(tile_el) = tile_el {
        band = band.child(div().flex_none().ms(theme.dir, px(m.band_gap)).child(tile_el));
    }

    let mut main = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(band);

    // Optional full-width DOI & citekey pill row under the top band so long identifiers never
    // crowd the venue or clip at the right edge of the title column.
    if has_ident_row(item, cfg) {
        main = main.child(render_ident_row(item, cfg, &m, theme));
    }

    if cfg.extra_line {
        main = main.child(
            div()
                .flex_row_dir(theme.dir)
                .items_center()
                .gap(px(12.))
                .mt(px(m.meta_mt))
                .h(px(m.meta_lh))
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .text_size(px(m.meta_font))
                .line_height(px(m.meta_lh))
                .text_color(theme.muted_foreground)
                .children(tag_boxes(state, st, item, row_idx, focus_handle, &m, theme))
                .child(div().flex_1().min_w_0().text_start(theme.dir).truncate().child(extra_line(st, item))),
        );
    }

    // Optional muted 2-line abstract snippet, under the whole band.
    if cfg.show_abstract
        && let Some(snippet) = abstract_snippet(item)
    {
        let abs_dir = field_direction("abstractNote", None, item_lang_opt).resolve(&snippet);
        let abs_display = if abs_dir == Dir::Rtl {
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
                .child(abs_display),
        );
    }

    // Bottom tags + notes row: colored tag pills on the left, notes button flush-right in rail
    // tiers so the title and action strip keep their full width.
    let bottom_notes = tier.actions_in_rail() && has_notes_button(item, cfg);
    if has_tags_or_bottom_notes(item, cfg, tier) {
        main = main.child(render_tags_and_notes_row(
            state,
            new_tab,
            st,
            item,
            index,
            row_idx,
            main_w,
            cfg.show_tags && has_visible_tags(item),
            bottom_notes,
            item_lang_opt,
            &m,
            theme,
        ));
    }

    // Narrow footer: actions on the left, notes button + mark row flush with the card's right edge.
    if footer_strip.is_some() || footer_mark.is_some() || footer_notes {
        let has_strip = footer_strip.is_some();
        let notes_chip = footer_notes.then(|| {
            render_notes_button(state, new_tab, item, index, row_idx, false, m.mark_h, &m, theme)
        });
        main = main.child(
            div()
                .flex()
                .w_full()
                .items_start()
                .mt(px(m.foot_mt))
                .children(footer_strip)
                .child(div().flex_1().min_w_0())
                .when(notes_chip.is_some() || footer_mark.is_some(), |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(MARK_GAP))
                            .ml(px(CARD_FOOTER_GAP))
                            .when(has_strip, |d| d.h(px(m.btn_h)))
                            .children(notes_chip)
                            .children(footer_mark),
                    )
                }),
        );
    }

    // Card surface + click / double-click / right-click / drag handlers
    let state_click = state.clone();
    let key_click = key.clone();
    let title_dbl = title_str;
    let focus_click = focus_handle.clone();
    let drag_arm_click = drag_arm.clone();
    let sel_child_click = ctx.selected_child.clone();
    let new_tab_click = new_tab.cloned();
    let is_primary_active =
        st.primary_selected.as_deref() == Some(key.as_str()) && ctx.selected_child.borrow().is_none();

    let state_ctx = state.clone();
    let key_ctx = key.clone();
    let focus_ctx = focus_handle.clone();

    let several_selected = st.selected_keys.len() > 1;
    let multi_selected = selected && several_selected;
    let drag_payload = build_row_drag_payload(st, &item.key, selected, drag_arm);
    let state_drag = state.clone();
    let key_drag = key.clone();
    let drag_arm_on_drag = drag_arm.clone();

    let card = div()
        .id(("card-item", row_idx))
        .debug_selector(move || format!("card-surface-{row_idx}"))
        .role(Role::ListItem)
        .when(a11y, |d| d.aria_label(row_name(item, &title_dbl)))
        .aria_selected(selected)
        .when(has_children, |d| d.aria_expanded(expanded))
        .when(is_primary_active, |d| d.aria_active_descendant())
        .relative()
        .flex_row_dir(theme.dir)
        .when(!expanded, |d| d.flex_1())
        .when(expanded, |d| d.flex_none())
        .w_full()
        .items_start()
        .gap(px(CARD_COL_GAP))
        .px(px(CARD_PX))
        .pt(px(m.pad_t))
        .pb(px(if expanded { CARD_EXPANDED_PB } else { m.pad_b }))
        .overflow_hidden()
        .cursor_pointer()
        // Every card is rounded, whatever its state; the gap between rows separates them, so
        // no divider line is drawn. Selected adds only an outline. It is a border, not a box
        // shadow: GPUI paints a shadow under the whole card, and the translucent card fill
        // would let it show through as a grey fill. The border is always there (transparent
        // when not selected) so selecting a card does not shift its content by a pixel.
        .rounded(px(theme.radius_lg))
        .bg(theme.card_surface_bg())
        .border_1()
        .border_color(theme.card_surface_border(selected))
        .when(!selected, |d| d.hover(move |s| s.bg(hover_card_bg)))
        .when(multi_selected, |d| {
            let arm_hover = drag_arm.clone();
            let key_hover = key.clone();
            let arm_press = drag_arm.clone();
            let key_press = key.clone();
            d.on_hover(move |hovered: &bool, window: &mut Window, _cx: &mut App| {
                if arm_hover.set_hovered(&key_hover, *hovered) {
                    window.refresh();
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                move |_ev: &MouseDownEvent, _window: &mut Window, _cx: &mut App| {
                    arm_press.set_pressed(&key_press);
                },
            )
        })
        .on_drag(
            drag_payload,
            move |payload: &DragItemsPayload,
                  _pos: Point<Pixels>,
                  window: &mut Window,
                  cx: &mut App| {
                drag_arm_on_drag.clear_pressed();
                let quick_copy = window.modifiers().shift;
                if quick_copy {
                    let keys = payload.keys.clone();
                    state_drag.update(cx, |st, cx| {
                        st.trigger_quick_copy_drag(&keys, cx);
                    });
                }
                let ghost = {
                    let st = state_drag.read(cx);
                    DragGhostView::for_drag(payload, st, index, &key_drag, quick_copy)
                };
                cx.new(|_| ghost)
            },
        )
        // With several items selected, a drag must neither split them up nor deselect them, nor open one from a New Tab
        // page.
        .click_timing(if several_selected || new_tab.is_some() {
            ClickTiming::Release
        } else {
            ClickTiming::Press
        })
        .on_row_click(a11y, move |ev: &ClickEvent, window: &mut Window, cx: &mut App| {
            drag_arm_click.clear_pressed();
            *sel_child_click.borrow_mut() = None;
            focus_click.focus(window, cx);
            let mods = ev.modifiers();
            let ctrl = mods.control || mods.platform;
            let shift = mods.shift;
            if let Some(tab) = new_tab_click.as_ref().filter(|_| !ctrl && !shift) {
                state_click.update(cx, |st, cx| open_item_in_place(st, &key_click, tab, cx));
                return;
            }
            let mut open_url: Option<String> = None;
            state_click.update(cx, |st, cx| {
                st.select_item(key_click.clone(), index, shift, ctrl, cx);
                if ev.click_count() >= 2 && !shift && !ctrl {
                    let pa_key = st
                        .items
                        .get(index)
                        .filter(|it| it.key == key_click)
                        .or_else(|| st.items.iter().find(|it| it.key == key_click))
                        // A PDF that belongs to no paper is an item of its own.
                        .and_then(|it| st.main_file_to_open(it).or_else(|| pdf_attachment_key(it).map(str::to_owned)));
                    if let Some(pa_key) = pa_key {
                        st.open_attachment(&pa_key, &title_dbl, &key_click, cx);
                    } else if let Some(url) = &webpage {
                        open_url = Some(url.clone());
                    }
                }
            });
            if let Some(url) = open_url {
                cx.open_url(&url);
            }
        })
        .on_mouse_down(
            MouseButton::Right,
            move |ev: &MouseDownEvent, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                focus_ctx.focus(window, cx);
                state_ctx.update(cx, |st, cx| {
                    let found = st
                        .items
                        .get(index)
                        .filter(|it| it.key == key_ctx)
                        .map(|it| (index, it.clone()))
                        .or_else(|| {
                            st.items
                                .iter()
                                .enumerate()
                                .find(|(_, it)| it.key == key_ctx)
                                .map(|(i, it)| (i, it.clone()))
                        });
                    let Some((item_idx, item_ctx)) = found else {
                        return;
                    };
                    if !st.is_selected(&item_ctx.key) {
                        st.select_item(item_ctx.key.clone(), item_idx, false, false, cx);
                    }
                    let menu = item_context_menu(st, &item_ctx);
                    st.open_popup_menu(ev.position, 236., menu, cx);
                });
            },
        )
        // The glow follows the pointer on every card, selected or not; selection adds the outline.
        .child(glow_layer_rounded(theme, 10.))
        .when(unread, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(4.))
                    .left(px(3.))
                    .size(px(6.))
                    .rounded_full()
                    .bg(theme.primary),
            )
        })
        .when(cfg.show_checkbox, |d| {
            let state_cb = state.clone();
            let key_cb = key.clone();
            let focus_cb = focus_handle.clone();
            d.child(
                div()
                    .id(("card-checkbox-wrap", row_idx))
                    .flex()
                    .flex_none()
                    .items_start()
                    .justify_center()
                    .pt(px(CARD_LEAD_PT))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |ev: &ClickEvent, window: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        focus_cb.focus(window, cx);
                        let shift = ev.modifiers().shift;
                        state_cb.update(cx, |st, cx| {
                            st.toggle_select_item(key_cb.clone(), index, shift, cx);
                        });
                    })
                    .child(list_checkbox(
                        ("card-checkbox", row_idx),
                        selected,
                        false,
                        theme,
                    )),
            )
        })
        .children(lead_col)
        .child(main);

    // A collapsed card has the fixed height of its own content, which the list and the scrollbar
    // model both use. An expanded card takes its content's height, so the gap above its first
    // child does not depend on which rows (tags, abstract) the card shows.
    div()
        .flex()
        .flex_col()
        .flex_none()
        .when(!expanded, |d| d.h(px(row_h)))
        .w_full()
        .px(px(CARD_OUTER_PX))
        .pt(px(2.))
        .pb(px(if expanded { 0. } else { 2. }))
        .overflow_hidden()
        .child(card)
        .into_any_element()
}

/// The source line: venue · item type, the DOI and citekey pills, and (wide layouts, no PDF) the
/// website's host.
fn render_source_line(
    item: &ItemSummary,
    cfg: &CardViewConfig,
    tier: CardTier,
    m: &CardMetrics,
    webpage: Option<&str>,
    lang: Option<&str>,
    theme: &ThemeTokens,
) -> Div {
    let meta_size = px(m.meta_font);
    let mut row = div()
        .mt(px(m.meta_mt))
        .h(px(m.source_h))
        .flex_row_dir(theme.dir)
        .min_w_0()
        .items_center()
        .gap_x(px(4.))
        .overflow_hidden();

    let mut had_prev = false;
    if cfg.show_venue
        && let Some(venue) = venue_of(item)
    {
        let clipped = safe_truncate_chars(venue, 48);
        let venue_dir = field_direction("publicationTitle", None, lang).resolve(&clipped);
        let venue_display = if venue_dir == Dir::Rtl {
            bidi_isolate(&clipped, Dir::Rtl)
        } else {
            clipped
        };
        row = row.child(
            div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .text_size(meta_size)
                .line_height(px(m.meta_lh))
                .text_color(theme.journal)
                .whitespace_nowrap()
                .when(venue_dir == Dir::Rtl, |d| d.text_right())
                .child(venue_display),
        );
        had_prev = true;
    }

    let type_lbl_owned = localized_item_type_label(&item.item_type);
    let type_lbl = type_lbl_owned.trim();
    if !type_lbl.is_empty() {
        if had_prev {
            row = row.child(meta_sep(meta_size, theme));
        }
        row = row.child(
            div()
                .flex_none()
                .text_size(meta_size)
                .line_height(px(m.meta_lh))
                .text_color(theme.muted_foreground)
                .whitespace_nowrap()
                .child(bidi_isolate(type_lbl, theme.dir)),
        );
        had_prev = true;
    }

    if had_prev
        && tier.host_cue()
        && item.primary_attachment.is_none()
        && let Some(host) = webpage.and_then(url_host)
    {
        row = row.child(meta_sep(meta_size, theme)).child(
            div()
                .min_w_0()
                .text_size(meta_size)
                .line_height(px(m.meta_lh))
                .text_color(theme.muted_foreground)
                .truncate()
                .child(bidi_isolate(host, Dir::Ltr)),
        );
    }
    row
}

/// The tags with a check box, before the other fields of that line. They are at the same place on every card.
fn tag_boxes(
    state: &Entity<AppState>,
    st: &AppState,
    item: &ItemSummary,
    row_idx: usize,
    focus_handle: &FocusHandle,
    m: &CardMetrics,
    theme: &ThemeTokens,
) -> Vec<Div> {
    let columns = st.shown_card_fields().filter_map(|id| st.tag_column(id));
    let boxes = columns.map(|column| {
        let id = SharedString::from(format!("card-tag-box-{row_idx}-{}", column.tag));
        let size = px((m.meta_lh - 3.).min(16.));
        div()
            .flex_row_dir(theme.dir)
            .flex_none()
            .items_center()
            .gap(px(5.))
            .child(
                crate::table::tag_checkbox(id, state, st, item, &column.tag, &column.title, focus_handle, theme)
                    .size(size),
            )
            .child(div().max_w(px(160. * theme.scale)).truncate().child(column.title.clone()))
    });
    boxes.collect()
}

/// The fields that were chosen besides the usual ones: "Volume 12 · Pages 3-9".
fn extra_line(st: &AppState, item: &ItemSummary) -> String {
    let mut line = String::new();
    for id in st.shown_card_fields().filter(|id| tag_of_column(id).is_none()) {
        let value = crate::table::cell_text(st, id, item);
        if value.is_empty() {
            continue;
        }
        if !line.is_empty() {
            line.push_str(" · ");
        }
        let name = st.plugins.columns.iter().find(|column| column.id == id).map(|column| column.label.clone());
        line.push_str(&name.unwrap_or_else(|| localized_column_label(id).to_string()));
        line.push(' ');
        line.push_str(&value);
    }
    line
}

/// Optional full-width identifier row for DOI and citekey pills.
fn render_ident_row(
    item: &ItemSummary,
    cfg: &CardViewConfig,
    m: &CardMetrics,
    theme: &ThemeTokens,
) -> Div {
    let mut row = div()
        .mt(px(m.abs_mt))
        .h(px(m.pill_h))
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .gap_x(px(6.))
        .overflow_hidden();

    if cfg.show_doi
        && let Some(doi) = clean_doi(item)
    {
        row = row.child(meta_pill(&format!("doi:{doi}"), 260., false, m, theme));
    }
    if cfg.show_citekey
        && let Some(ck) = item_citekey(item)
    {
        row = row.child(meta_pill(&format!("@{ck}"), 200., true, m, theme));
    }
    row
}

/// A small monospace pill in the identifier row (DOI, citekey).
fn meta_pill(text: &str, max_w: f32, accent: bool, m: &CardMetrics, theme: &ThemeTokens) -> Div {
    let (border, bg, fg) = if accent {
        (
            with_alpha(theme.primary, 0.24),
            with_alpha(theme.primary, 0.08),
            theme.primary_deep,
        )
    } else {
        (
            theme.border_soft,
            with_alpha(theme.muted, 0.75),
            theme.muted_foreground,
        )
    };
    div()
        .flex()
        .min_w_0()
        .overflow_hidden()
        .h(px(m.pill_h))
        .max_w(px(max_w))
        .items_center()
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_color(border)
        .bg(bg)
        .px(px(5.))
        .child(
            div()
                .min_w_0()
                .font_family(theme.font_mono.clone())
                .text_size(px(m.pill_font))
                .when(accent, |d| d.font_weight(FontWeight::MEDIUM))
                .text_color(fg)
                .truncate()
                .child(bidi_isolate(text, Dir::Ltr)),
        )
}

/// Button label of an action (the tooltip names it too when the button is icon-only).
fn localized_action_label(action: CardAction, item: &ItemSummary) -> SharedString {
    match action {
        CardAction::OpenAttachment => open_label(&file_type(item)),
        CardAction::OpenNote => tr(MsgId::NewTabOpenNote),
        CardAction::OpenInLibrary => tr(MsgId::NewTabOpenInLibrary),
        CardAction::FindPdf => tr(MsgId::ListCardFindPdf),
        CardAction::Webpage => tr(MsgId::ListCardActionWeb),
        CardAction::Cite => tr(MsgId::ItemMenuCopyBibliography),
        CardAction::QuickCopy => tr(MsgId::CardOptActionQuickCopy),
    }
}

/// The card's action buttons. Measured by tests through its `card-actions-row-{row}` selector,
/// in the rail and in the narrow footer alike.
#[allow(
    clippy::too_many_arguments,
    reason = "each button needs the item, its state handle and the frame's layout"
)]
fn render_action_strip(
    actions: &[CardAction],
    primary_labeled: bool,
    secondary_labeled: bool,
    state: &Entity<AppState>,
    item: &ItemSummary,
    title: &str,
    webpage: Option<&str>,
    new_tab: Option<&SharedString>,
    row_idx: usize,
    m: &CardMetrics,
    theme: &ThemeTokens,
) -> Div {
    let mut strip = div()
        .debug_selector(move || format!("card-actions-row-{row_idx}"))
        .flex_row_dir(theme.dir)
        .flex_none()
        .items_center()
        .gap(px(CARD_ACTION_GAP))
        .mx(px(-4.))
        .px(px(4.))
        .pb(px(ACTION_STRIP_PB))
        .overflow_hidden();

    for &action in actions {
        let labeled = if action.is_primary() {
            primary_labeled
        } else {
            secondary_labeled
        };
        let label = localized_action_label(action, item);
        if let Some(tab) = new_tab.filter(|_| action.is_primary()).cloned() {
            let (icon, tint) = match action {
                CardAction::OpenInLibrary => ("arrow-right", ActionTint::Neutral),
                CardAction::OpenNote => ("file-pen", ActionTint::Amber),
                _ => (open_icon(&file_type(item)), ActionTint::Orange),
            };
            let (state, key) = (state.clone(), item.key.clone());
            strip = strip.child(card_action_btn(
                ("card-open-here", row_idx),
                icon,
                label.clone(),
                label,
                tint,
                true,
                labeled,
                m,
                theme,
                move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state.update(cx, |st, cx| open_item_in_place(st, &key, &tab, cx));
                },
            ));
            continue;
        }
        match action {
            CardAction::OpenNote | CardAction::OpenInLibrary => {}
            CardAction::OpenAttachment => {
                let Some(pa) = item.primary_attachment.as_ref() else {
                    continue;
                };
                let state_open = state.clone();
                let att_key = pa.key.clone();
                let it_key = item.key.clone();
                let it_title = title.to_owned();
                strip = strip.child(card_action_btn(
                    ("card-open-pdf", row_idx),
                    open_icon(&pa.content_type),
                    label.clone(),
                    label,
                    ActionTint::Orange,
                    true,
                    labeled,
                    m,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_open.update(cx, |st, cx| {
                            let main = st.main_file_of(&it_key);
                            st.open_attachment(main.as_ref().unwrap_or(&att_key), &it_title, &it_key, cx);
                        });
                    },
                ));
            }
            CardAction::FindPdf => {
                let state_ft = state.clone();
                let key_ft = item.key.clone();
                strip = strip.child(card_action_btn(
                    ("card-find-ft", row_idx),
                    "download",
                    label.clone(),
                    label,
                    ActionTint::Blue,
                    true,
                    labeled,
                    m,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_ft.update(cx, |st, cx| {
                            st.run_menu_action(MenuAction::FindFullText(key_ft.clone()), cx);
                        });
                    },
                ));
            }
            CardAction::Webpage => {
                let Some(url) = webpage.map(str::to_owned) else {
                    continue;
                };
                strip = strip.child(card_action_btn(
                    ("card-open-web", row_idx),
                    "external-link",
                    label,
                    tr(MsgId::A11yOpenWebpage),
                    ActionTint::Neutral,
                    false,
                    labeled,
                    m,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        cx.open_url(&url);
                    },
                ));
            }
            CardAction::Cite => {
                let state_cite = state.clone();
                let key_cite = item.key.clone();
                strip = strip.child(card_action_btn(
                    ("card-cite", row_idx),
                    "copy",
                    label.clone(),
                    label,
                    ActionTint::Neutral,
                    false,
                    labeled,
                    m,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_cite.update(cx, |st, cx| st.copy_citation(&key_cite, true, cx));
                    },
                ));
            }
            CardAction::QuickCopy => {
                let state_qc = state.clone();
                let key_qc = item.key.clone();
                strip = strip.child(card_action_btn(
                    ("card-quick-copy", row_idx),
                    "clipboard-copy",
                    label.clone(),
                    label,
                    ActionTint::Neutral,
                    false,
                    labeled,
                    m,
                    theme,
                    move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_qc.update(cx, |st, cx| {
                            let keys = if st.is_selected(&key_qc) && st.selected_keys.len() > 1 {
                                st.selected_keys.clone()
                            } else {
                                vec![key_qc.clone()]
                            };
                            let toast_title = if keys.len() > 1 {
                                zn_i18n::tf(
                                    MsgId::ListQuickCopiedCitations,
                                    &[("count", zn_i18n::Arg::Int(keys.len() as i64))],
                                )
                            } else {
                                tr(MsgId::ListQuickCopiedCitation).to_string()
                            };
                            st.copy_citations(
                                CitationCopy {
                                    keys,
                                    bibliography: true,
                                    numbers: true,
                                    toast_title,
                                    start_drag: true,
                                },
                                cx,
                            );
                        });
                    },
                ));
            }
        }
    }
    strip
}

/// Estimated width of the year in the mark row.
fn mark_year_width(year: i64, m: &CardMetrics) -> f32 {
    (year.to_string().chars().count() as f32 * m.mark_font * 0.62).ceil()
}

/// Estimated width of the mark row: extra attachment chip, the star and the year.
fn mark_row_width(item: &ItemSummary, cfg: &CardViewConfig, m: &CardMetrics) -> f32 {
    let mut width = 0.0;
    let mut parts = 0usize;
    let mut add = |w: f32| {
        width += w;
        parts += 1;
    };
    let atts = mark_attachment_count(item);
    if cfg.show_icons && atts > 0 {
        add(card_count_chip_width(
            &atts.to_string(),
            false,
            m.compact,
            m.scale,
        ));
    }
    if cfg.show_star {
        add(m.mark_h);
    }
    if let Some(year) = item.year {
        add(mark_year_width(year, m));
    }
    width + MARK_GAP * parts.saturating_sub(1) as f32
}

/// The mark row: extra attachment chip, the star and the year, always visible.
fn render_mark_row(
    state: &Entity<AppState>,
    item: &ItemSummary,
    cfg: &CardViewConfig,
    _index: usize,
    row_idx: usize,
    m: &CardMetrics,
    theme: &ThemeTokens,
) -> Div {
    let mut row = div()
        .flex_row_dir(theme.dir)
        .flex_none()
        .items_center()
        .gap(px(MARK_GAP))
        .h(px(m.mark_h));

    let atts = mark_attachment_count(item);
    if cfg.show_icons && atts > 0 {
        let state_atts = state.clone();
        let key_atts = item.key.clone();
        row = row.child(count_chip(
            ("card-atts", row_idx),
            "paperclip",
            atts.to_string(),
            false,
            m,
            theme,
            move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                state_atts.update(cx, |st, cx| st.toggle_item_children(&key_atts, cx));
            },
        ));
    }
    if cfg.show_star {
        let starred = is_starred(item);
        let state_star = state.clone();
        let key_star = item.key.clone();
        let hover_bg = with_alpha(theme.foreground, 0.08);
        row = row.child(
            div()
                .id(("card-star", row_idx))
                .debug_selector(move || format!("card-star-{row_idx}"))
                .flex()
                .flex_none()
                .size(px(m.mark_h))
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_sm))
                .cursor_pointer()
                .tooltip(tag_tooltip(tr(if starred {
                    MsgId::ListUnstarTooltip
                } else {
                    MsgId::ListStarTooltip
                })))
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_star.update(cx, |st, cx| st.toggle_star(&key_star, cx));
                })
                .child(icon(
                    "star",
                    15.,
                    if starred {
                        theme.amber
                    } else {
                        with_alpha(theme.muted_foreground, 0.55)
                    },
                )),
        );
    }
    if let Some(year) = item.year {
        row = row.child(
            div()
                .flex_none()
                .min_w(px(mark_year_width(year, m)))
                .text_size(px(m.mark_font))
                .line_height(px(m.mark_h))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .text_right()
                .whitespace_nowrap()
                .child(year.to_string()),
        );
    }
    row
}

/// Colored tag pills, whole pills only, the rest counted by a "+N" chip.
/// Notes pill button placed on the card's bottom row (beside tags in rail tiers, or in the
/// narrow footer).
#[allow(
    clippy::too_many_arguments,
    reason = "needs item state, layout metrics and click handler target"
)]
fn render_notes_button(
    state: &Entity<AppState>,
    new_tab: Option<&SharedString>,
    item: &ItemSummary,
    index: usize,
    row_idx: usize,
    verbose_label: bool,
    height: f32,
    m: &CardMetrics,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let state_notes = state.clone();
    let key_notes = item.key.clone();
    let new_tab = new_tab.cloned();
    let count = item.note_count;
    let tip = zn_ui_theme::tp(
        zn_i18n::MsgId::ListNoteCount,
        count,
        &[("count", zn_i18n::Arg::Int(count))],
    );
    let label = if verbose_label {
        tip.clone()
    } else {
        SharedString::from(zn_ui_theme::format_number(count))
    };
    let fg = with_alpha(theme.foreground, 0.85);
    let pad_x = if m.compact { 6. } else { 8. };
    let icon_sz = if m.compact { 12. } else { 13. };
    let font_sz = if verbose_label {
        m.tag_font
    } else {
        m.mark_font
    };
    let chip = div()
        .id(("card-notes", row_idx))
        .flex()
        .flex_none()
        .h(px(height))
        .items_center()
        .gap(px(5.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .px(px(pad_x))
        .cursor_pointer()
        .tooltip(tag_tooltip(tip))
        .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            state_notes.update(cx, |st, cx| match &new_tab {
                Some(tab) => {
                    open_note_of(st, &key_notes, tab, cx);
                }
                None => st.open_item_notes_in_pane(key_notes.clone(), index, cx),
            });
        })
        .child(icon("sticky-note", icon_sz, fg))
        .child(
            div()
                .text_size(px(font_sz))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .whitespace_nowrap()
                .child(label),
        );
    pressable(chip, theme, theme.accent, true)
}

#[allow(
    clippy::too_many_arguments,
    reason = "the bottom row combines tag pills and the flush-right notes button"
)]
fn render_tags_and_notes_row(
    state: &Entity<AppState>,
    new_tab: Option<&SharedString>,
    st: &AppState,
    item: &ItemSummary,
    index: usize,
    row_idx: usize,
    main_w: f32,
    show_tags: bool,
    show_notes: bool,
    lang: Option<&str>,
    m: &CardMetrics,
    theme: &ThemeTokens,
) -> Div {
    let notes_label = zn_ui_theme::tp(
        zn_i18n::MsgId::ListNoteCount,
        item.note_count,
        &[("count", zn_i18n::Arg::Int(item.note_count))],
    );
    let notes_reserve = if show_notes {
        card_count_chip_width(&notes_label, true, m.compact, m.scale) + 8.0
    } else {
        0.0
    };
    let tags_budget = if main_w > 0.0 {
        (main_w - notes_reserve).max(0.0)
    } else {
        0.0
    };

    let mut tags_row = div()
        .flex_row_dir(theme.dir)
        .items_center()
        .gap(px(TAG_PILL_GAP))
        .mt(px(m.tags_mt))
        .h(px(m.tag_pill_h))
        .w_full()
        .min_w_0()
        .overflow_hidden();

    if show_tags {
        let mut badge_list: Vec<(String, Option<Hsla>, usize)> = Vec::new();
        for t in item.tags.iter().flatten() {
            if t.tag == STAR_TAG {
                continue;
            }
            if let Some(tc) = st.tag_colors.get(&t.tag) {
                badge_list.push((t.tag.clone(), parse_hex_color(&tc.color), tc.position));
            } else {
                badge_list.push((t.tag.clone(), None, usize::MAX));
            }
        }
        badge_list.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));

        let pill_pad = if m.compact { 6. } else { 8. };
        let pill_widths: Vec<f32> = badge_list
            .iter()
            .map(|(name, _, _)| tag_pill_width(name, m.tag_font, pill_pad))
            .collect();
        let chip_width = tag_overflow_chip_width(badge_list.len(), 10.5 * m.scale);
        let fit = fit_tag_pills(&pill_widths, tags_budget, TAG_PILL_GAP, chip_width);

        for (t_idx, (tag_name, color_opt, _)) in badge_list.into_iter().take(fit.shown).enumerate() {
            let (bg, border, text_c) = if let Some(c) = color_opt {
                (
                    with_alpha(c, 0.16),
                    with_alpha(c, 0.38),
                    mix_hsla(c, 0.62, theme.foreground),
                )
            } else {
                (theme.muted, theme.border, theme.muted_foreground)
            };
            let state_tag = state.clone();
            let tag_c = tag_name.clone();
            let tag_tip = tag_name.clone();
            let tag_dir = field_direction("tags", None, lang).resolve(&tag_name);
            let tag_display = if tag_dir == Dir::Rtl {
                bidi_isolate(&tag_name, Dir::Rtl)
            } else {
                tag_name
            };
            // One pill wider than the whole row shrinks with an ellipsis instead of being cut.
            let shrink = fit.truncate_first && t_idx == 0;
            let tag_id: SharedString = format!("card-tag-{row_idx}-{t_idx}").into();
            tags_row = tags_row.child(
                div()
                    .id(tag_id)
                    .flex()
                    .h(px(m.tag_pill_h))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    .px(px(pill_pad))
                    .cursor_pointer()
                    .tooltip(tag_tooltip(tag_tip))
                    .when(shrink, |d| d.flex_1().min_w_0().overflow_hidden())
                    .when(!shrink, |d| d.flex_none().max_w(px(164.)))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        state_tag.update(cx, |st, cx| st.toggle_tag_filter(&tag_c, cx));
                    })
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_size(px(m.tag_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text_c)
                            .truncate()
                            .when(tag_dir == Dir::Rtl, |d| d.text_right())
                            .child(tag_display),
                    ),
            );
        }

        if fit.hidden > 0 && !fit.truncate_first {
            tags_row = tags_row.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(px(10.5 * m.scale))
                    .text_color(theme.muted_foreground)
                    .child(format!("+{}", fit.hidden)),
            );
        }
    }

    if show_notes {
        tags_row = tags_row
            .child(div().flex_1().min_w_0())
            .child(render_notes_button(
                state,
                new_tab,
                item,
                index,
                row_idx,
                true,
                m.tag_pill_h,
                m,
                theme,
            ));
    }
    tags_row
}

#[allow(
    clippy::too_many_arguments,
    reason = "a child row lines up with its parent card and selects it on click"
)]
fn render_card_child_row(
    state: &Entity<AppState>,
    new_tab: Option<&SharedString>,
    parent_key: &str,
    child: &ChildSummary,
    parent_index: usize,
    child_index: usize,
    row_idx: usize,
    is_last: bool,
    is_main: bool,
    compact: bool,
    row_h: f32,
    focus_handle: &FocusHandle,
    selected_child: &Rc<RefCell<Option<(String, String)>>>,
    a11y: bool,
    theme: &ThemeTokens,
) -> impl IntoElement + use<> {
    let (ic_name, ic_color) = child_look(child, theme);
    let label = child_label(child);
    let ann_count = child.annotation_count;
    let is_attachment = child.item_type == "attachment";
    let hover_bg = theme.section_header_hover();
    let open_hover = mix_hsla(theme.orange, 0.17, theme.card);
    let child_selected = selected_child
        .borrow()
        .as_ref()
        .is_some_and(|(pk, ck)| pk == parent_key && ck == &child.key);

    let state_c = state.clone();
    let child_key = child.key.clone();
    let child_type = child.item_type.clone();
    let child_title = label.clone();
    let p_key = parent_key.to_owned();
    let (new_tab_c, new_tab_open) = (new_tab.cloned(), new_tab.cloned());
    let focus_c = focus_handle.clone();
    let sel_child_c = selected_child.clone();
    let (state_menu, focus_menu, sel_child_menu) = (state.clone(), focus_handle.clone(), selected_child.clone());
    let (p_key_menu, child_menu, child_open) = (parent_key.to_owned(), child.clone(), child.clone());
    let row_id: SharedString = format!("card-child-{parent_index}-{child_index}-{row_idx}").into();

    let kind_subtitle = if is_attachment {
        child
            .content_type
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| tr(MsgId::ListChildAttachment).to_string())
    } else {
        tr(MsgId::ListChildNote).to_string()
    };
    let main_note = if is_main { format!(", {}", tr(MsgId::ListChildMainFile)) } else { String::new() };

    let mut inner = div()
        .id(row_id)
        .debug_selector(|| "card-child-row".into())
        .role(Role::ListItem)
        .when(a11y, |d| d.aria_label(format!("{label}, {kind_subtitle}{main_note}")))
        .aria_selected(child_selected)
        .when(child_selected, |d| d.aria_active_descendant())
        .flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .gap(px(10.))
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(if child_selected {
            theme.primary_line
        } else {
            with_alpha(theme.border, 0.55)
        })
        .bg(if child_selected {
            theme.primary_soft
        } else {
            with_alpha(theme.muted, 0.30)
        })
        .pl(px(14.))
        .pr(px(12.))
        .py(px(if compact { 4. } else { 7. }))
        .cursor_pointer()
        .when(!child_selected, |d| d.hover(move |s| s.bg(hover_bg)))
        .on_row_click(a11y, move |ev: &ClickEvent, window: &mut Window, cx: &mut App| {
            if let Some(tab) = &new_tab_c {
                state_c.update(cx, |st, cx| open_child(st, &p_key, &child_title, &child_open, Some(tab), cx));
                return;
            }
            focus_c.focus(window, cx);
            *sel_child_c.borrow_mut() = Some((p_key.clone(), child_key.clone()));
            state_c.update(cx, |st, cx| {
                crate::select_child_in_state(
                    st,
                    parent_index,
                    &p_key,
                    &child_key,
                    &child_type,
                    true,
                    cx,
                );
                if ev.click_count() == 2 && child_type == "attachment" {
                    st.open_child(&p_key, &child_title, &child_open, cx);
                }
            });
        })
        .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, window: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            focus_menu.focus(window, cx);
            *sel_child_menu.borrow_mut() = Some((p_key_menu.clone(), child_menu.key.clone()));
            state_menu.update(cx, |st, cx| {
                crate::open_child_menu(st, parent_index, &p_key_menu, &child_menu, ev.position, cx);
            });
        })
        .child(glow_layer_rounded(theme, theme.radius_lg))
        .child(
            div()
                .flex()
                .flex_none()
                .size(px(28.))
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_md))
                .bg(with_alpha(ic_color, 0.12))
                .child(icon(ic_name, 15., ic_color)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(13. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .truncate()
                                .child(label.clone()),
                        )
                        .when(is_main, |d| d.child(main_file_label(theme))),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(kind_subtitle),
                ),
        );

    if ann_count > 0 {
        inner = inner.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .bg(with_alpha(theme.primary, 0.10))
                .px(px(8.))
                .py(px(2.))
                .child(icon("highlighter", 12., theme.primary))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .child(format_number(ann_count)),
                ),
        );
    }

    if is_attachment {
        let state_open = state.clone();
        let open_type = child.content_type.clone().unwrap_or_default();
        let child = child.clone();
        let open_title = label;
        let open_parent = parent_key.to_owned();
        inner = inner.child(
            div()
                .id(("card-child-open", row_idx))
                .flex()
                .flex_none()
                .h(px(theme.fixed_height(26.)))
                .items_center()
                .gap(px(5.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(mix_hsla(theme.orange, 0.32, theme.card))
                .bg(mix_hsla(theme.orange, 0.10, theme.card))
                .px(px(9.))
                .cursor_pointer()
                .hover(move |s| s.bg(open_hover))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_open.update(cx, |st, cx| {
                        open_child(st, &open_parent, &open_title, &child, new_tab_open.as_deref(), cx);
                    });
                })
                .child(icon(
                    open_icon(&open_type),
                    13.,
                    theme.open_pill_fg,
                ))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.open_pill_fg)
                        .whitespace_nowrap()
                        .child(tr(MsgId::CommonOpen)),
                ),
        );
    }

    // The row is as wide as the parent's list row, so the child card ends at the parent's content
    // right edge. The guide line spans the whole row (the last row stops at its card), which
    // makes one unbroken line down the children.
    let (guide_left, content_left) = child_row_offsets();
    let last_pb = if is_last {
        CARD_CHILD_LAST_PB
    } else {
        CARD_CHILD_PAD_Y
    };
    let tail = if is_last {
        crate::scrollbar::card_child_tail(theme.scale)
    } else {
        0.0
    };
    div()
        .flex()
        .flex_col()
        .flex_none()
        .h(px(row_h + tail))
        .w_full()
        .px(px(CARD_OUTER_PX))
        .pb(px(if is_last { 2. } else { 0. }))
        .overflow_hidden()
        .child(
            div()
                .relative()
                .flex()
                .flex_1()
                .w_full()
                .items_center()
                .px(px(CARD_PX))
                .pt(px(CARD_CHILD_PAD_Y))
                .pb(px(last_pb))
                .when(is_last, |d| {
                    d.border_b_1().border_color(with_alpha(theme.border, 0.60))
                })
                .child(
                    div()
                        .absolute()
                        .inset_s(theme.dir, px(CARD_PX + guide_left))
                        .top(px(0.))
                        .bottom(px(if is_last { last_pb } else { 0. }))
                        .w(px(CARD_GUIDE_W))
                        .bg(with_alpha(theme.primary, 0.25)),
                )
                .child(inner.ms(theme.dir, px(content_left))),
        )
}

#[derive(Clone, Copy)]
enum ActionTint {
    Orange,
    Amber,
    Blue,
    Neutral,
}

/// An action button: icon and label, or a square icon-only button with `tip` as its tooltip.
#[allow(
    clippy::too_many_arguments,
    reason = "one builder for every action button's look and handler"
)]
fn card_action_btn(
    id: impl Into<gpui::ElementId>,
    icon_name: &'static str,
    label: impl Into<SharedString>,
    tip: impl Into<SharedString>,
    tint: ActionTint,
    strong: bool,
    show_label: bool,
    m: &CardMetrics,
    theme: &ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (bg, border, fg, hover_bg) = match tint {
        ActionTint::Orange => (
            mix_hsla(theme.orange, 0.11, theme.card),
            mix_hsla(theme.orange, 0.32, theme.card),
            theme.open_pill_fg,
            mix_hsla(theme.orange, 0.17, theme.card),
        ),
        ActionTint::Amber => (
            mix_hsla(theme.amber, 0.12, theme.card),
            mix_hsla(theme.amber, 0.34, theme.card),
            mix_hsla(theme.amber, 0.72, theme.foreground),
            mix_hsla(theme.amber, 0.20, theme.card),
        ),
        ActionTint::Blue => (
            mix_hsla(theme.primary, 0.09, theme.card),
            mix_hsla(theme.primary, 0.28, theme.card),
            mix_hsla(theme.primary, 0.85, theme.foreground),
            mix_hsla(theme.primary, 0.15, theme.card),
        ),
        ActionTint::Neutral => (
            theme.card,
            theme.border,
            with_alpha(theme.foreground, 0.85),
            theme.accent,
        ),
    };

    let compact = m.compact;
    let id: gpui::ElementId = id.into();
    let mut el = div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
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
        .when(show_label, |d| d.px(px(if compact { 8. } else { 10. })))
        .when(!show_label, |d| d.w(px(m.btn_h)).tooltip(tag_tooltip(tip)))
        .cursor_pointer()
        .on_click(on_click)
        .child(icon(icon_name, if compact { 13. } else { 14. }, fg));
    el = pressable(el, theme, hover_bg, true);

    if show_label {
        el = el.child(
            div()
                .text_size(px(12. * theme.scale))
                .font_weight(if strong {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(fg)
                .whitespace_nowrap()
                .child(label.into()),
        );
    }

    el
}

/// A note or attachment count chip in the mark row (sized as [`card_count_chip_width`]).
fn count_chip(
    id: impl Into<gpui::ElementId>,
    icon_name: &'static str,
    label: String,
    is_notes: bool,
    m: &CardMetrics,
    theme: &ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let compact = m.compact;
    let fg = if is_notes {
        with_alpha(theme.foreground, 0.85)
    } else {
        theme.muted_foreground
    };
    let hover_bg = theme.accent;
    let pad_x = if compact {
        6.
    } else if is_notes {
        10.
    } else {
        9.
    };

    let chip = div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(m.mark_h))
        .items_center()
        .gap(px(5.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .px(px(pad_x))
        .cursor_pointer()
        .on_click(on_click)
        .child(icon(icon_name, if compact { 13. } else { 14. }, fg))
        .child(
            div()
                .text_size(px(m.mark_font))
                .text_color(fg)
                .whitespace_nowrap()
                .child(label),
        );
    pressable(chip, theme, hover_bg, true)
}

fn meta_sep(size: gpui::Pixels, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .flex_none()
        .text_size(size)
        .text_color(theme.muted_foreground)
        .child("·")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groups::DisplayGroup;
    use crate::rows::{Scope, build_rows_from};
    use zn_ui_state::GroupBy;

    fn sample_item(
        key: &str,
        title: &str,
        year: Option<i64>,
        atts: i64,
        notes: i64,
    ) -> ItemSummary {
        ItemSummary {
            key: key.into(),
            item_type: "journalArticle".into(),
            title: title.into(),
            creators_summary: "Smith".into(),
            year,
            publication: Some("Nature".into()),
            date_added: "2026-01-01T00:00:00Z".into(),
            primary_attachment: None,
            attachment_count: atts,
            note_count: notes,
            fields: None,
            creators: None,
            tags: None,
        }
    }

    #[test]
    fn the_cards_are_built_again_when_another_file_becomes_the_main_one() {
        let sig = |has_file: bool, link_mode: &str| {
            let mut child = sample_child("PDF00001", "attachment", "One");
            child.has_file = has_file;
            child.link_mode = Some(link_mode.to_owned());
            let open = HashSet::from(["ITEM0001".to_owned()]);
            let children = HashMap::from([("ITEM0001".to_owned(), vec![child])]);
            card_structure_sig(&HashSet::new(), &open, &children, ChildOrder::ByDate)
        };
        assert_eq!(sig(true, "linked_file"), sig(true, "linked_file"));
        assert_ne!(sig(true, "linked_file"), sig(false, "linked_file"));
        assert_ne!(sig(true, "linked_file"), sig(true, "linked_url"));
    }

    fn sample_child(key: &str, item_type: &str, title: &str) -> ChildSummary {
        ChildSummary {
            key: key.into(),
            item_type: item_type.into(),
            title: title.into(),
            content_type: if item_type == "attachment" {
                Some("application/pdf".into())
            } else {
                None
            },
            link_mode: None,
            has_file: item_type == "attachment",
            annotation_count: 2,
            agent_file: false,
        }
    }

    #[test]
    fn flattens_grouped_items_collapsed_groups_and_expanded_children() {
        let items = vec![
            sample_item("A1", "Paper 1", Some(2026), 1, 1),
            sample_item("A2", "Paper 2", Some(2026), 0, 0),
            sample_item("B1", "Paper 3", Some(2025), 1, 0),
        ];
        let groups = vec![
            DisplayGroup {
                key: "2026".into(),
                label: "2026".into(),
                count: 2,
                item_indices: vec![0, 1],
            },
            DisplayGroup {
                key: "2025".into(),
                label: "2025".into(),
                count: 1,
                item_indices: vec![2],
            },
        ];

        let mut collapsed_groups = HashSet::new();
        collapsed_groups.insert("2025".to_owned());

        let mut expanded_items = HashSet::new();
        expanded_items.insert("A1".to_owned());

        let mut item_children = HashMap::new();
        item_children.insert(
            "A1".to_owned(),
            vec![
                sample_child("C1", "attachment", "paper.pdf"),
                sample_child("C2", "note", "Summary note"),
            ],
        );

        let rows = build_rows_from(
            &items,
            GroupBy::Year,
            &groups,
            &collapsed_groups,
            &expanded_items,
            &item_children,
            ChildOrder::default(),
            Scope::All,
        );

        assert_eq!(rows.len(), 6);
        assert!(matches!(
            &rows[0],
            ListRow::GroupHeader { group_key, collapsed: false, count: 2, .. } if group_key == "2026"
        ));
        assert!(matches!(
            &rows[1],
            ListRow::Item {
                item_index: 0,
                expanded: true
            }
        ));
        assert!(matches!(
            &rows[2],
            ListRow::Child { parent_index: 0, child_index: 0, is_last: false, child, .. } if child.key == "C1"
        ));
        assert!(matches!(
            &rows[3],
            ListRow::Child { parent_index: 0, child_index: 1, is_last: true, child, .. } if child.key == "C2"
        ));
        assert!(matches!(
            &rows[4],
            ListRow::Item {
                item_index: 1,
                expanded: false
            }
        ));
        assert!(matches!(
            &rows[5],
            ListRow::GroupHeader { group_key, collapsed: true, count: 1, .. } if group_key == "2025"
        ));
    }

    #[test]
    fn flattens_ungrouped_items_with_children() {
        let items = vec![
            sample_item("X1", "First", Some(2024), 1, 0),
            sample_item("X2", "Second", Some(2023), 0, 0),
        ];
        let mut expanded = HashSet::new();
        expanded.insert("X1".to_owned());
        expanded.insert("X2".to_owned()); // has no children, so must stay unexpanded

        let mut children = HashMap::new();
        children.insert(
            "X1".to_owned(),
            vec![sample_child("P1", "attachment", "doc.pdf")],
        );

        let rows = build_rows_from(
            &items,
            GroupBy::None,
            &[],
            &HashSet::new(),
            &expanded,
            &children,
            ChildOrder::default(),
            Scope::All,
        );

        assert_eq!(rows.len(), 3);
        assert!(matches!(
            rows[0],
            ListRow::Item {
                item_index: 0,
                expanded: true
            }
        ));
        assert!(matches!(
            rows[1],
            ListRow::Child {
                parent_index: 0,
                is_last: true,
                ..
            }
        ));
        assert!(matches!(
            rows[2],
            ListRow::Item {
                item_index: 1,
                expanded: false
            }
        ));
    }

    #[test]
    fn child_rows_line_up_with_the_card_above() {
        let (guide_left, content_left) = child_row_offsets();
        // The guide is centred under the chevron, which is centred in the icon column.
        assert_eq!(guide_left + CARD_GUIDE_W / 2.0, CARD_ICON_COL_W / 2.0);
        // Child cards start where the title column starts.
        assert_eq!(content_left, CARD_ICON_COL_W + CARD_COL_GAP);
        // The width constants the tag row's budget assumes are the ones the layout uses.
        assert_eq!(
            CARD_TAGS_CHROME_W,
            2.0 * CARD_OUTER_PX + 2.0 * CARD_PX + CARD_ICON_COL_W + CARD_COL_GAP
        );
    }

    #[test]
    fn abstract_snippet_truncates_utf8_arabic_cjk_and_emoji_safely() {
        let mut item = sample_item("U1", "Arabic & CJK", Some(2026), 0, 0);
        let long_text = "👩‍🔬🧬研究مرحبا ".repeat(40);
        let mut fields = serde_json::Map::new();
        fields.insert("abstractNote".into(), serde_json::Value::String(long_text));
        item.fields = Some(fields);
        let snippet = abstract_snippet(&item).expect("snippet");
        assert!(snippet.ends_with('…'));
        assert!(snippet.chars().count() <= 221);
    }

    fn config(density: CardDensity) -> CardViewConfig {
        CardViewConfig {
            density,
            show_abstract: true,
            show_tags: true,
            tile: CardTileMode::Off,
            child_order: ChildOrder::default(),
            fetch_site_icons: false,
            show_checkbox: false,
            show_star: true,
            show_venue: true,
            show_doi: false,
            show_citekey: false,
            extra_line: false,
            show_icons: true,
            show_actions: true,
            show_unread: true,
            actions: zn_ui_state::CardActions {
                primary: true,
                webpage: true,
                cite: true,
                quick_copy: true,
            },
            on_new_tab: false,
        }
    }

    fn with_abstract(mut item: ItemSummary, text: &str) -> ItemSummary {
        let mut fields = item.fields.take().unwrap_or_default();
        fields.insert(
            "abstractNote".into(),
            serde_json::Value::String(text.into()),
        );
        item.fields = Some(fields);
        item
    }

    fn with_tags(mut item: ItemSummary, tags: &[&str]) -> ItemSummary {
        item.tags = Some(
            tags.iter()
                .map(|t| {
                    serde_json::from_value(serde_json::json!({ "tag": t, "type": 0 })).expect("tag")
                })
                .collect(),
        );
        item
    }

    #[test]
    fn tier_follows_the_pane_width_before_the_ui_scale() {
        assert_eq!(CardTier::of(400.0, 1.0), CardTier::Narrow);
        assert_eq!(CardTier::of(539.0, 1.0), CardTier::Narrow);
        assert_eq!(CardTier::of(540.0, 1.0), CardTier::Medium);
        assert_eq!(CardTier::of(719.0, 1.0), CardTier::Medium);
        assert_eq!(CardTier::of(720.0, 1.0), CardTier::Wide);
        assert_eq!(CardTier::of(879.0, 1.0), CardTier::Wide);
        assert_eq!(CardTier::of(880.0, 1.0), CardTier::Spacious);

        // A larger UI scale needs a wider pane for the same tier, a smaller one less.
        assert_eq!(CardTier::of(650.0, 1.25), CardTier::Narrow);
        assert_eq!(CardTier::of(700.0, 1.25), CardTier::Medium);
        assert_eq!(CardTier::of(1100.0, 1.25), CardTier::Spacious);
        assert_eq!(CardTier::of(1099.0, 1.25), CardTier::Wide);
        assert_eq!(CardTier::of(470.0, 0.85), CardTier::Medium);
        assert_eq!(CardTier::of(750.0, 0.85), CardTier::Spacious);

        // A zero or broken scale is treated as 0.5 rather than dividing by zero.
        assert_eq!(CardTier::of(300.0, 0.0), CardTier::Medium);
        assert_eq!(CardTier::of(300.0, f32::NAN), CardTier::Medium);

        // Not measured yet: the wide layout, never a narrow flash.
        assert_eq!(CardTier::of(0.0, 1.0), CardTier::Wide);
        assert_eq!(CardTier::of(-5.0, 1.0), CardTier::Wide);
        assert_eq!(CardTier::of(f32::NAN, 1.0), CardTier::Wide);
    }

    #[test]
    fn a_card_only_takes_height_for_the_rows_it_draws() {
        let cfg = config(CardDensity::Comfortable);
        let plain = sample_item("P", "Plain", Some(2024), 0, 0);
        let abs = with_abstract(plain.clone(), "A short abstract.");
        let tagged = with_tags(plain.clone(), &["ml"]);
        let both = with_tags(abs.clone(), &["ml"]);
        let starred_only = with_tags(plain.clone(), &[STAR_TAG]);
        let blank_abstract = with_abstract(plain.clone(), "   \n ");

        for tier in [
            CardTier::Narrow,
            CardTier::Medium,
            CardTier::Wide,
            CardTier::Spacious,
        ] {
            let h = |item: &ItemSummary| card_item_height(item, &cfg, tier, false, true, 1.0);
            assert!(h(&plain) < h(&abs), "{tier:?}: abstract adds height");
            assert!(h(&plain) < h(&tagged), "{tier:?}: tags add height");
            assert!(h(&abs) < h(&both) && h(&tagged) < h(&both), "{tier:?}");
            // No empty rows: the star tag and a blank abstract draw nothing, so add nothing.
            assert_eq!(
                h(&plain),
                h(&starred_only),
                "{tier:?}: star is not a tag pill"
            );
            assert_eq!(h(&plain), h(&blank_abstract), "{tier:?}: blank abstract");
        }

        // Turning the rows off gives the height back even when the item has the content.
        let mut off = config(CardDensity::Comfortable);
        off.show_abstract = false;
        off.show_tags = false;
        let h_off = card_item_height(&both, &off, CardTier::Wide, false, true, 1.0);
        let h_plain = card_item_height(&plain, &cfg, CardTier::Wide, false, true, 1.0);
        assert_eq!(h_off, h_plain);
    }

    #[test]
    fn only_the_narrow_tier_adds_a_footer() {
        let cfg = config(CardDensity::Comfortable);
        let item = with_tags(
            with_abstract(sample_item("N", "Narrow", Some(2024), 1, 2), "Abstract."),
            &["ml"],
        );
        let h = |tier| card_item_height(&item, &cfg, tier, false, true, 1.0);
        let m = CardMetrics::new(false, 1.0);
        assert!(h(CardTier::Narrow) > h(CardTier::Wide));
        assert_eq!(
            h(CardTier::Narrow) - h(CardTier::Wide),
            m.foot_mt + m.strip_h()
        );
        assert_eq!(h(CardTier::Medium), h(CardTier::Wide));
        assert_eq!(h(CardTier::Wide), h(CardTier::Spacious));

        // Nothing to put in the footer: no footer row at all.
        let mut bare = config(CardDensity::Comfortable);
        bare.show_star = false;
        bare.show_icons = false;
        bare.show_actions = false;
        let mut undated = item.clone();
        undated.year = None;
        assert_eq!(
            card_item_height(&undated, &bare, CardTier::Narrow, false, false, 1.0),
            card_item_height(&undated, &bare, CardTier::Wide, false, false, 1.0),
        );
    }

    #[test]
    fn compact_cards_are_shorter_and_the_tile_and_rail_set_a_floor() {
        let item = with_abstract(sample_item("C", "Compact", Some(2024), 0, 0), "Abstract.");
        for tier in [CardTier::Narrow, CardTier::Wide] {
            for scale in [0.85_f32, 1.0, 1.25] {
                let compact = card_item_height(
                    &item,
                    &config(CardDensity::Compact),
                    tier,
                    true,
                    true,
                    scale,
                );
                let comfortable = card_item_height(
                    &item,
                    &config(CardDensity::Comfortable),
                    tier,
                    true,
                    true,
                    scale,
                );
                assert!(compact < comfortable, "{tier:?} @ {scale}");
            }
        }

        // An item with only a title still fits the tile beside it.
        let mut bare = sample_item("T", "Title only", None, 0, 0);
        bare.creators_summary = String::new();
        bare.publication = None;
        let cfg = config(CardDensity::Comfortable);
        let m = CardMetrics::new(false, 1.0);
        let with_tile = card_item_height(&bare, &cfg, CardTier::Wide, true, false, 1.0);
        let chrome = CARD_OUTER_PAD_Y + CARD_BORDER_Y + m.pad_t + m.pad_b + CARD_SLACK_Y;
        assert!(with_tile >= chrome + m.tile_h);
        // The rail with a labelled action needs the mark row above the action strip.
        let with_rail = card_item_height(&bare, &cfg, CardTier::Wide, false, true, 1.0);
        assert!(with_rail >= chrome + m.rail_h(true, true));
    }

    #[test]
    fn disabled_actions_leave_the_strip_empty() {
        let item = sample_item("A", "Actions", Some(2024), 0, 0);
        let mut cfg = config(CardDensity::Comfortable);
        let all: Vec<_> = card_actions(&item, &cfg, true).collect();
        assert_eq!(
            all,
            vec![
                CardAction::FindPdf,
                CardAction::Webpage,
                CardAction::Cite,
                CardAction::QuickCopy
            ]
        );
        cfg.actions.webpage = false;
        cfg.actions.quick_copy = false;
        let some: Vec<_> = card_actions(&item, &cfg, true).collect();
        assert_eq!(some, vec![CardAction::FindPdf, CardAction::Cite]);
        cfg.show_actions = false;
        assert_eq!(card_actions(&item, &cfg, true).count(), 0);
        assert_eq!(localized_action_label(CardAction::FindPdf, &item), "Find PDF");

        // Notes sit on the bottom tags/footer row (never in the top mark row or action strip).
        let mut noted = sample_item("N1", "Noted Paper", None, 0, 2);
        let mut no_star = config(CardDensity::Comfortable);
        no_star.show_star = false;
        assert!(!has_mark(&noted, &no_star));
        assert!(has_notes_button(&noted, &no_star));
        assert!(has_tags_or_bottom_notes(&noted, &no_star, CardTier::Wide));
        assert!(!has_tags_or_bottom_notes(&noted, &no_star, CardTier::Narrow));
        no_star.show_actions = false;
        assert_eq!(card_actions(&noted, &no_star, false).count(), 0);
        noted.note_count = 0;
        assert!(!has_notes_button(&noted, &no_star));
        assert!(!has_tags_or_bottom_notes(&noted, &no_star, CardTier::Wide));
    }

    #[test]
    fn helper_predicates_match_what_the_card_draws() {
        let mut item = sample_item("H", "Helpers", Some(2024), 0, 0);
        assert!(has_authors(&item));
        item.creators_summary = "  ".into();
        assert!(!has_authors(&item));
        item.creators = Some(vec!["".into(), "".into()]);
        assert_eq!(has_authors(&item), !authors_text(&item).trim().is_empty());
        item.creators = Some(vec![" ".into()]);
        assert_eq!(has_authors(&item), !authors_text(&item).trim().is_empty());

        let blank = with_abstract(item.clone(), " \t ");
        assert_eq!(has_abstract(&blank), abstract_snippet(&blank).is_some());
        let real = with_abstract(item.clone(), " text ");
        assert_eq!(has_abstract(&real), abstract_snippet(&real).is_some());

        assert_eq!(
            url_host("https://www.example.org/paper?x=1"),
            Some("example.org")
        );
        assert_eq!(
            url_host("http://user@arxiv.org:8080/abs"),
            Some("arxiv.org")
        );
        assert_eq!(url_host("https://"), None);
    }

    #[test]
    fn the_default_chrome_matches_the_public_tags_row_width() {
        let mut cfg = config(CardDensity::Comfortable);
        assert_eq!(card_chrome_w(&cfg, true), CARD_TAGS_CHROME_W);
        assert_eq!(tags_row_width(360.0), 360.0 - card_chrome_w(&cfg, true));
        // Hidden icons and checkbox give their width back to the tags row.
        assert!(card_chrome_w(&cfg, false) < CARD_TAGS_CHROME_W);
        cfg.show_checkbox = true;
        assert_eq!(
            card_chrome_w(&cfg, true),
            CARD_TAGS_CHROME_W + CARD_CHECKBOX_W + CARD_COL_GAP
        );
    }

    #[test]
    fn zero_alloc_height_predicates_match_full_resolvers() {
        let mut pdf_item = sample_item("P1", "PDF Paper", Some(2025), 1, 0);
        pdf_item.primary_attachment = Some(
            serde_json::from_value(serde_json::json!({
                "key": "ATT1",
                "contentType": "application/pdf"
            }))
            .expect("primary attachment"),
        );

        let mut url_item = sample_item("U1", "Web Paper", Some(2024), 0, 0);
        let mut url_fields = serde_json::Map::new();
        url_fields.insert("url".into(), Value::String("https://arxiv.org/abs/2401.00001".into()));
        url_fields.insert("DOI".into(), Value::String("https://doi.org/10.1000/xyz".into()));
        url_fields.insert("extra".into(), Value::String("Citation Key: smith2024".into()));
        url_item.fields = Some(url_fields);

        let mut tricky_item = sample_item("T1", "Localhost + Bare DOI", Some(2023), 0, 0);
        let mut tricky_fields = serde_json::Map::new();
        tricky_fields.insert("url".into(), Value::String("https://localhost/doc".into()));
        tricky_fields.insert("DOI".into(), Value::String("10.1234".into()));
        tricky_item.fields = Some(tricky_fields);

        let mut standalone_pdf = sample_item("S1", "manual.PDF", None, 0, 0);
        standalone_pdf.item_type = "attachment".into();

        let mut linked_att = sample_item("L1", "link.pdf", None, 0, 0);
        linked_att.item_type = "attachment".into();
        let mut linked_fields = serde_json::Map::new();
        linked_fields.insert("linkMode".into(), Value::String("linked_url".into()));
        linked_att.fields = Some(linked_fields);

        for item in [&pdf_item, &url_item, &tricky_item, &standalone_pdf, &linked_att] {
            let wp = webpage_of(item);
            assert_eq!(has_webpage(item), wp.is_some(), "has_webpage for {}", item.key);
            assert_eq!(
                has_clean_doi(item),
                clean_doi(item).is_some(),
                "has_clean_doi for {}",
                item.key
            );
            assert_eq!(
                has_item_citekey(item),
                item_citekey(item).is_some(),
                "has_item_citekey for {}",
                item.key
            );
            for tile_mode in [CardTileMode::Off, CardTileMode::PdfOnly, CardTileMode::PdfOrSite] {
                let mut cfg = config(CardDensity::Comfortable);
                cfg.tile = tile_mode;
                cfg.show_doi = true;
                cfg.show_citekey = true;
                let expected_tile = resolve_card_tile(item, tile_mode, wp.as_deref()).is_some();
                assert_eq!(
                    has_card_tile(item, tile_mode),
                    expected_tile,
                    "has_card_tile for {} in {:?}",
                    item.key,
                    tile_mode
                );
                let expected_actions = card_actions(item, &cfg, wp.is_some()).next().is_some();
                let expected_h =
                    card_item_height(item, &cfg, CardTier::Wide, expected_tile, expected_actions, 1.0);
                assert_eq!(
                    card_item_height_of(item, &cfg, CardTier::Wide, 1.0),
                    expected_h,
                    "card_item_height_of for {} in {:?}",
                    item.key,
                    tile_mode
                );
            }
        }
    }

    #[test]
    fn diff_card_rows_computes_minimal_splices() {
        let row = |i| ListRow::Item {
            item_index: i,
            expanded: false,
        };
        let hdr = |k: &str, c: i64| ListRow::GroupHeader {
            label: k.into(),
            count: c,
            group_key: k.into(),
            collapsed: false,
        };

        // Pure ungrouped hydration append
        let old = vec![row(0), row(1), row(2)];
        let new = vec![row(0), row(1), row(2), row(3), row(4)];
        assert_eq!(diff_card_rows(&old, &new), Some((3, 3, 2)));

        // Grouped hydration inserting into an earlier group while trailing headers match
        let old_g = vec![hdr("2026", 2), row(0), hdr("2025", 1)];
        let new_g = vec![hdr("2026", 2), row(0), row(1), hdr("2025", 1)];
        assert_eq!(diff_card_rows(&old_g, &new_g), Some((2, 2, 1)));

        // Local expand toggling one row and inserting a child
        let old_exp = vec![row(0), row(1), row(2)];
        let new_exp = vec![
            row(0),
            ListRow::Item {
                item_index: 1,
                expanded: true,
            },
            ListRow::Child {
                parent_index: 1,
                parent_key: "B".into(),
                child: sample_child("C1", "note", "N"),
                child_index: 0,
                is_last: true,
                is_main: false,
            },
            row(2),
        ];
        assert_eq!(diff_card_rows(&old_exp, &new_exp), Some((1, 2, 2)));

        // Identical rows produce a zero-width no-op splice
        assert_eq!(diff_card_rows(&old, &old), Some((3, 3, 0)));

        // Completely disjoint rows signal full reset
        assert_eq!(diff_card_rows(&[hdr("2026", 1)], &[hdr("2020", 1)]), None);
    }

    #[test]
    fn doi_prefixes_are_taken_off() {
        for (raw, short, link) in [
            ("10.1/a", Some("10.1/a"), Some("10.1/a")),
            (" https://doi.org/10.1/a ", Some("10.1/a"), Some("10.1/a")),
            ("doi:doi: 10.1/a", Some("10.1/a"), Some("10.1/a")),
            ("http://doi.org/DOI:10.1/a", Some("10.1/a"), Some("10.1/a")),
            (
                "https://dx.doi.org/10.1/a",
                Some("https://dx.doi.org/10.1/a"),
                Some("10.1/a"),
            ),
            ("10.1/a b", Some("10.1/a b"), None),
            ("doi:", None, None),
            ("", None, None),
        ] {
            assert_eq!(clean_doi_str(raw), short, "{raw:?}");
            assert_eq!(clean_doi_for_url(raw), link, "{raw:?}");
        }
    }

    #[test]
    fn content_fingerprint_and_scroll_deferral_distinguish_identical_and_structural_reloads() {
        let item_a = sample_item("A1", "Paper 1", Some(2026), 1, 0);
        let item_b = sample_item("B1", "Paper 2", Some(2025), 0, 1);
        let items = vec![item_a.clone(), item_b.clone()];

        let fp1 = items_content_fingerprint(&items, &[], 2);
        let fp2 = items_content_fingerprint(&items, &[], 2);
        assert_eq!(fp1, fp2, "identical reloads produce the same fingerprint");

        // Changing dateModified or primary_attachment must invalidate the fingerprint.
        let mut modified = items.clone();
        let mut fields = serde_json::Map::new();
        fields.insert(
            "dateModified".into(),
            Value::String("2026-06-01T00:00:00Z".into()),
        );
        modified[0].fields = Some(fields);
        assert_ne!(fp1, items_content_fingerprint(&modified, &[], 2));

        let mut with_pdf = items.clone();
        with_pdf[0].primary_attachment = Some(
            serde_json::from_value(serde_json::json!({
                "key": "ATT1",
                "contentType": "application/pdf"
            }))
            .expect("primary attachment"),
        );
        assert_ne!(fp1, items_content_fingerprint(&with_pdf, &[], 2));

        // Non-structural hydration append defers while scrolling, but structural or query changes do not.
        let prev = CardListSyncState {
            base_query_sig: 42,
            items_len: 2,
            first_item_key: Some("A1".into()),
            last_item_key: Some("B1".into()),
            content_fingerprint: fp1,
            structure_sig: 7,
            avg_card_h_bits: 110.0_f32.to_bits(),
        };
        let mut hydrated = items.clone();
        hydrated.push(sample_item("C1", "Paper 3", Some(2024), 0, 0));

        assert!(can_defer_non_structural_reload(
            true, true, &prev, 42, 7, &hydrated
        ));
        assert!(!can_defer_non_structural_reload(
            false, true, &prev, 42, 7, &hydrated
        ));
        assert!(
            !can_defer_non_structural_reload(true, true, &prev, 99, 7, &hydrated),
            "query/sort/view change must never defer"
        );
        assert!(
            !can_defer_non_structural_reload(true, true, &prev, 42, 8, &hydrated),
            "expand/collapse interaction must never defer"
        );
        assert!(
            !can_defer_non_structural_reload(true, true, &prev, 42, 7, &items[..1]),
            "shrinking items must never defer"
        );
    }

    #[test]
    fn height_invariant_tiers_share_layout_key_and_heights() {
        let mut pdf_item = with_tags(
            with_abstract(sample_item("PDF", "PDF Paper", Some(2025), 2, 1), "Summary."),
            &["ml", "rust"],
        );
        pdf_item.primary_attachment = Some(
            serde_json::from_value(serde_json::json!({
                "key": "ATT1",
                "contentType": "application/pdf"
            }))
            .expect("primary attachment"),
        );
        let mut web_item = sample_item("WEB", "Web Paper", Some(2024), 0, 2);
        let mut fields = serde_json::Map::new();
        fields.insert("url".into(), Value::String("https://example.org/paper".into()));
        fields.insert("DOI".into(), Value::String("10.1000/xyz".into()));
        fields.insert("extra".into(), Value::String("Citation Key: web2024".into()));
        web_item.fields = Some(fields);

        let mut bare_item = sample_item("BARE", "Title only", None, 0, 0);
        bare_item.creators_summary.clear();
        bare_item.publication = None;

        for density in [CardDensity::Comfortable, CardDensity::Compact] {
            for scale in [0.85_f32, 1.0, 1.25] {
                let mut cfg = config(density);
                cfg.tile = CardTileMode::PdfOrSite;
                cfg.show_doi = true;
                cfg.show_citekey = true;
                cfg.show_checkbox = true;

                let k_narrow = card_layout_key(&cfg, CardTier::Narrow, scale);
                let k_med = card_layout_key(&cfg, CardTier::Medium, scale);
                let k_wide = card_layout_key(&cfg, CardTier::Wide, scale);
                let k_spacious = card_layout_key(&cfg, CardTier::Spacious, scale);
                assert_eq!(k_med, k_wide);
                assert_eq!(k_wide, k_spacious);
                assert_ne!(k_narrow, k_wide);

                for item in [&pdf_item, &web_item, &bare_item] {
                    let h_med = card_item_height_of(item, &cfg, CardTier::Medium, scale);
                    let h_wide = card_item_height_of(item, &cfg, CardTier::Wide, scale);
                    let h_spacious = card_item_height_of(item, &cfg, CardTier::Spacious, scale);
                    assert_eq!(h_med, h_wide, "{} @ {density:?}/{scale}", item.key);
                    assert_eq!(h_wide, h_spacious, "{} @ {density:?}/{scale}", item.key);
                }
            }
        }
    }

    #[test]
    fn estimate_center_pane_width_tracks_sidebar_toggles_and_resizes() {
        let base = PaneLayoutSnapshot {
            left_open: true,
            right_open: true,
            sidebar_width_px: 240,
            itempane_width_px: 360,
            viewport_width_px: 1400,
            beside_px: 0,
        };
        // Closing flush left sidebar returns exactly `sidebar_width` (`+240`).
        let no_left = PaneLayoutSnapshot {
            left_open: false,
            ..base
        };
        assert_eq!(estimate_center_pane_width(764.0, base, no_left), Some(1004.0));
        assert_eq!(estimate_center_pane_width(1004.0, no_left, base), Some(764.0));

        // Closing right inspector returns `itempane_width + 12px handle` (`+372`).
        let no_right = PaneLayoutSnapshot {
            right_open: false,
            ..base
        };
        assert_eq!(estimate_center_pane_width(764.0, base, no_right), Some(1136.0));
        assert_eq!(estimate_center_pane_width(1136.0, no_right, base), Some(764.0));

        // Dragging the left sidebar wider by 60px narrows the center pane by 60px.
        let wider_left = PaneLayoutSnapshot {
            sidebar_width_px: 300,
            ..base
        };
        assert_eq!(estimate_center_pane_width(764.0, base, wider_left), Some(704.0));

        // Window resize shifts the center pane directly on desktop.
        let wider_win = PaneLayoutSnapshot {
            viewport_width_px: 1520,
            ..base
        };
        assert_eq!(estimate_center_pane_width(764.0, base, wider_win), Some(884.0));

        // Medium-narrow (900px) clamps away the right inspector when sides don't fit.
        let med_both = PaneLayoutSnapshot {
            viewport_width_px: 900,
            ..base
        };
        let med_no_right = PaneLayoutSnapshot {
            right_open: false,
            ..med_both
        };
        assert_eq!(estimate_center_pane_width(636.0, med_both, med_no_right), None);

        // Unmeasured, unchanged, or narrow `< 760px` layouts return `None`.
        // AI Chat opens beside the library, and closes.
        let with_chat = PaneLayoutSnapshot {
            beside_px: 368,
            ..base
        };
        assert_eq!(estimate_center_pane_width(764.0, base, with_chat), Some(396.0));
        assert_eq!(estimate_center_pane_width(396.0, with_chat, base), Some(764.0));

        assert_eq!(estimate_center_pane_width(0.0, base, no_left), None);
        assert_eq!(estimate_center_pane_width(764.0, base, base), None);
        let narrow = PaneLayoutSnapshot {
            viewport_width_px: 620,
            ..base
        };
        assert_eq!(estimate_center_pane_width(764.0, base, narrow), None);
    }

    #[test]
    fn should_notify_card_width_change_filters_jitter_and_zero_widths() {
        assert!(!should_notify_card_width_change(764.0, 0.0, 1.0));
        assert!(!should_notify_card_width_change(764.0, f32::NAN, 1.0));
        assert!(should_notify_card_width_change(0.0, 764.0, 1.0));
        assert!(!should_notify_card_width_change(764.0, 765.0, 1.0));
        assert!(should_notify_card_width_change(764.0, 766.0, 1.0));
        // Even a sub-threshold delta crossing a CardTier boundary must notify.
        assert!(should_notify_card_width_change(719.4, 720.4, 1.0));
    }
}
